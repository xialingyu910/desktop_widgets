//! Aggregated physical disk read/write throughput channel.
//!
//! Uses an independent PDH query (`\PhysicalDisk(_Total)\Disk Read Bytes/sec`
//! and `\PhysicalDisk(_Total)\Disk Write Bytes/sec`) with `1 immediate retry ->
//! 2s -> 5s -> 15s -> 60s` exponential backoff so Disk counter failures or
//! permission restrictions never affect other channels.

use std::time::Instant;

use contracts::{DiskMetrics, MetricValue};

use crate::pdh::{PdhChannelState, PdhPollOutcome, PdhPollTarget};
use crate::probes::{DiskPdhProbe, DiskPdhSample, ProbeError, sanitize_bytes_per_sec};

impl PdhPollTarget for dyn DiskPdhProbe {
    type Output = DiskPdhSample;

    fn open(&mut self) -> Result<(), ProbeError> {
        DiskPdhProbe::open(self)
    }

    fn close(&mut self) {
        DiskPdhProbe::close(self)
    }

    fn collect(&mut self) -> Result<DiskPdhSample, ProbeError> {
        DiskPdhProbe::collect(self)
    }
}

pub(crate) struct DiskChannel {
    pdh_probe: Box<dyn DiskPdhProbe>,
    pdh_state: PdhChannelState,
    setup_ok: bool,
}

impl DiskChannel {
    pub(crate) fn new(mut pdh_probe: Box<dyn DiskPdhProbe>) -> Self {
        let pdh_open = pdh_probe.open();
        let pdh_ok = pdh_open.is_ok();
        let pdh_state = PdhChannelState::new(pdh_ok, pdh_open.as_ref().err());

        Self {
            pdh_probe,
            pdh_state,
            setup_ok: pdh_ok,
        }
    }

    pub(crate) const fn is_setup_ok(&self) -> bool {
        self.setup_ok
    }

    pub(crate) fn reset_baseline(&mut self) {
        self.pdh_state.reset_baseline_and_backoff();
    }

    pub(crate) fn refresh_devices(&mut self) {
        self.pdh_state.clear_backoff();
    }

    pub(crate) fn sample(&mut self, now: Instant, dt_valid: bool) -> MetricValue<DiskMetrics> {
        let outcome = self.pdh_state.poll(now, self.pdh_probe.as_mut());

        match outcome {
            PdhPollOutcome::Value(sample) => {
                if !dt_valid {
                    return MetricValue::Unsupported;
                }
                format_pdh_disk(sample)
            }
            PdhPollOutcome::BaselineEstablished => MetricValue::Unsupported,
            PdhPollOutcome::InBackoff {
                permission_restricted: true,
            } => MetricValue::PermissionRestricted,
            PdhPollOutcome::InBackoff {
                permission_restricted: false,
            } => MetricValue::Unsupported,
        }
    }
}

fn format_pdh_disk(sample: DiskPdhSample) -> MetricValue<DiskMetrics> {
    let Some(read_bytes_per_sec) = sanitize_bytes_per_sec(sample.read_bytes_per_sec) else {
        return MetricValue::Unsupported;
    };
    let Some(write_bytes_per_sec) = sanitize_bytes_per_sec(sample.write_bytes_per_sec) else {
        return MetricValue::Unsupported;
    };

    MetricValue::Available(DiskMetrics {
        read_bytes_per_sec,
        write_bytes_per_sec,
    })
}

#[cfg(windows)]
pub(crate) fn native_disk_pdh_probe() -> Box<dyn DiskPdhProbe> {
    Box::new(Win32DiskPdhProbe::default())
}

#[cfg(not(windows))]
pub(crate) fn native_disk_pdh_probe() -> Box<dyn DiskPdhProbe> {
    Box::new(UnsupportedDiskPdhProbe)
}

#[cfg(not(windows))]
struct UnsupportedDiskPdhProbe;

#[cfg(not(windows))]
impl DiskPdhProbe for UnsupportedDiskPdhProbe {
    fn open(&mut self) -> Result<(), ProbeError> {
        Err(ProbeError::Unavailable("non-windows host".into()))
    }

    fn close(&mut self) {}

    fn collect(&mut self) -> Result<DiskPdhSample, ProbeError> {
        Err(ProbeError::Unavailable("non-windows host".into()))
    }
}

#[cfg(windows)]
#[derive(Default)]
struct Win32DiskPdhProbe {
    query: Option<crate::pdh::win32::PdhQuery>,
    read_counter: crate::pdh::win32::PdhCounterHandle,
    write_counter: crate::pdh::win32::PdhCounterHandle,
}

#[cfg(windows)]
impl DiskPdhProbe for Win32DiskPdhProbe {
    fn open(&mut self) -> Result<(), ProbeError> {
        use crate::pdh::win32::PdhQuery;

        self.close();

        let mut query = PdhQuery::open()?;
        let read_counter =
            query.add_english_counter(r"\PhysicalDisk(_Total)\Disk Read Bytes/sec")?;
        let write_counter =
            query.add_english_counter(r"\PhysicalDisk(_Total)\Disk Write Bytes/sec")?;

        self.query = Some(query);
        self.read_counter = read_counter;
        self.write_counter = write_counter;
        Ok(())
    }

    fn close(&mut self) {
        self.query = None;
        self.read_counter = 0;
        self.write_counter = 0;
    }

    fn collect(&mut self) -> Result<DiskPdhSample, ProbeError> {
        use crate::pdh::win32::PdhQuery;

        let Some(query) = self.query.as_mut() else {
            return Err(ProbeError::Unavailable("Disk PDH query not open".into()));
        };

        query.collect()?;
        let read_bytes_per_sec = PdhQuery::get_double(self.read_counter)?;
        let write_bytes_per_sec = PdhQuery::get_double(self.write_counter)?;

        Ok(DiskPdhSample {
            read_bytes_per_sec,
            write_bytes_per_sec,
        })
    }
}
