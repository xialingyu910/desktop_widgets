//! Live physical memory channel backed by `GlobalMemoryStatusEx`.

use contracts::{MemoryMetrics, MetricValue};

use crate::probes::{MemoryProbe, MemoryRawSample, ProbeError, sanitize_percent};

pub(crate) struct MemoryChannel {
    probe: Box<dyn MemoryProbe>,
    setup_ok: bool,
}

impl MemoryChannel {
    pub(crate) fn new(mut probe: Box<dyn MemoryProbe>) -> Self {
        let setup_ok = probe.check_setup().is_ok();
        Self { probe, setup_ok }
    }

    pub(crate) const fn is_setup_ok(&self) -> bool {
        self.setup_ok
    }

    pub(crate) fn sample(&mut self) -> MetricValue<MemoryMetrics> {
        match self.probe.read_memory() {
            Ok(raw) => format_memory(raw),
            Err(ProbeError::PermissionRestricted) => MetricValue::PermissionRestricted,
            Err(ProbeError::Unavailable(_) | ProbeError::NeedsBaseline) => MetricValue::Unsupported,
        }
    }
}

fn format_memory(raw: MemoryRawSample) -> MetricValue<MemoryMetrics> {
    if raw.total_bytes == 0 {
        return MetricValue::Unsupported;
    }

    let used_bytes = raw.total_bytes.saturating_sub(raw.avail_bytes);
    let pct = (used_bytes as f64 / raw.total_bytes as f64) * 100.0;
    let Some(usage_percent) = sanitize_percent(pct) else {
        return MetricValue::Unsupported;
    };

    MetricValue::Available(MemoryMetrics {
        usage_percent,
        used_bytes,
        total_bytes: raw.total_bytes,
    })
}

#[cfg(windows)]
pub(crate) fn native_memory_probe() -> Box<dyn MemoryProbe> {
    Box::new(Win32MemoryProbe)
}

#[cfg(not(windows))]
pub(crate) fn native_memory_probe() -> Box<dyn MemoryProbe> {
    Box::new(UnsupportedMemoryProbe)
}

#[cfg(not(windows))]
struct UnsupportedMemoryProbe;

#[cfg(not(windows))]
impl MemoryProbe for UnsupportedMemoryProbe {
    fn check_setup(&mut self) -> Result<(), ProbeError> {
        Err(ProbeError::Unavailable("non-windows host".into()))
    }

    fn read_memory(&mut self) -> Result<MemoryRawSample, ProbeError> {
        Err(ProbeError::Unavailable("non-windows host".into()))
    }
}

#[cfg(windows)]
struct Win32MemoryProbe;

#[cfg(windows)]
impl MemoryProbe for Win32MemoryProbe {
    fn check_setup(&mut self) -> Result<(), ProbeError> {
        self.read_memory().map(|_| ())
    }

    fn read_memory(&mut self) -> Result<MemoryRawSample, ProbeError> {
        use std::mem::size_of;

        use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, GetLastError};
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

        let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;

        // SAFETY: `status` is properly sized with `dwLength` set as required by `GlobalMemoryStatusEx`.
        let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err == ERROR_ACCESS_DENIED {
                return Err(ProbeError::PermissionRestricted);
            }
            return Err(ProbeError::Unavailable(format!(
                "GlobalMemoryStatusEx failed with Win32 error {err}"
            )));
        }

        Ok(MemoryRawSample {
            total_bytes: status.ullTotalPhys,
            avail_bytes: status.ullAvailPhys,
        })
    }
}
