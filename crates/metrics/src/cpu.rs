//! Live CPU utilization and clock frequency channel.
//!
//! Primary path uses an independent PDH query (`% Processor Utility`,
//! `% Processor Performance`, `Processor Frequency`) with `1 immediate retry ->
//! 2s -> 5s -> 15s -> 60s` backoff. Whenever PDH is in backoff, CPU falls back
//! to `GetSystemTimes` differential utilization and `CallNtPowerInformation`
//! clock frequency without blocking other channels.

use std::time::Instant;

use contracts::{CpuMetrics, MetricValue};

use crate::pdh::{PdhChannelState, PdhPollOutcome, PdhPollTarget};
use crate::probes::{
    CpuFallbackProbe, CpuPdhProbe, CpuPdhSample, ProbeError, SystemTimesSample,
    sanitize_frequency_ghz, sanitize_percent,
};

impl PdhPollTarget for dyn CpuPdhProbe {
    type Output = CpuPdhSample;

    fn open(&mut self) -> Result<(), ProbeError> {
        CpuPdhProbe::open(self)
    }

    fn close(&mut self) {
        CpuPdhProbe::close(self)
    }

    fn collect(&mut self) -> Result<CpuPdhSample, ProbeError> {
        CpuPdhProbe::collect(self)
    }
}

pub(crate) struct CpuChannel {
    pdh_probe: Box<dyn CpuPdhProbe>,
    fallback_probe: Box<dyn CpuFallbackProbe>,
    pdh_state: PdhChannelState,
    prev_system_times: Option<SystemTimesSample>,
    setup_ok: bool,
}

impl CpuChannel {
    pub(crate) fn new(
        mut pdh_probe: Box<dyn CpuPdhProbe>,
        mut fallback_probe: Box<dyn CpuFallbackProbe>,
    ) -> Self {
        let pdh_open = pdh_probe.open();
        let pdh_ok = pdh_open.is_ok();
        let pdh_state = PdhChannelState::new(pdh_ok, pdh_open.as_ref().err());
        let fallback_ok = fallback_probe.check_setup().is_ok();

        Self {
            pdh_probe,
            fallback_probe,
            pdh_state,
            prev_system_times: None,
            setup_ok: pdh_ok || fallback_ok,
        }
    }

    pub(crate) const fn is_setup_ok(&self) -> bool {
        self.setup_ok
    }

    pub(crate) fn reset_baseline(&mut self) {
        self.pdh_state.reset_baseline_and_backoff();
        self.prev_system_times = None;
    }

    pub(crate) fn refresh_devices(&mut self) {
        self.pdh_state.clear_backoff();
    }

    pub(crate) fn sample(&mut self, now: Instant, dt_valid: bool) -> MetricValue<CpuMetrics> {
        let outcome = self.pdh_state.poll(now, self.pdh_probe.as_mut());

        match outcome {
            PdhPollOutcome::Value(sample) => {
                self.prev_system_times = None;
                if !dt_valid {
                    return MetricValue::Unsupported;
                }
                format_pdh_cpu(sample)
            }
            PdhPollOutcome::BaselineEstablished => {
                self.prev_system_times = None;
                MetricValue::Unsupported
            }
            PdhPollOutcome::InBackoff {
                permission_restricted: pdh_denied,
            } => self.sample_fallback(dt_valid, pdh_denied),
        }
    }

    fn sample_fallback(&mut self, dt_valid: bool, pdh_denied: bool) -> MetricValue<CpuMetrics> {
        if !dt_valid && self.prev_system_times.is_some() {
            return MetricValue::Unsupported;
        }

        let current = match self.fallback_probe.read_system_times() {
            Ok(times) => times,
            Err(ProbeError::PermissionRestricted) => return MetricValue::PermissionRestricted,
            Err(ProbeError::Unavailable(_) | ProbeError::NeedsBaseline) => {
                return if pdh_denied {
                    MetricValue::PermissionRestricted
                } else {
                    MetricValue::Unsupported
                };
            }
        };

        let Some(prev) = self.prev_system_times.replace(current) else {
            return MetricValue::Unsupported;
        };

        let Some(usage_percent) = compute_system_times_usage(prev, current) else {
            return MetricValue::Unsupported;
        };

        let frequency_ghz = match self.fallback_probe.read_frequency_mhz() {
            Ok(mhz) => match sanitize_frequency_ghz(mhz / 1000.0) {
                Some(ghz) => MetricValue::Available(ghz),
                None => MetricValue::Unsupported,
            },
            Err(ProbeError::PermissionRestricted) => MetricValue::PermissionRestricted,
            Err(ProbeError::Unavailable(_) | ProbeError::NeedsBaseline) => MetricValue::Unsupported,
        };

        MetricValue::Available(CpuMetrics {
            usage_percent,
            frequency_ghz,
        })
    }
}

fn format_pdh_cpu(sample: CpuPdhSample) -> MetricValue<CpuMetrics> {
    let Some(usage_percent) = sanitize_percent(sample.utility_percent) else {
        return MetricValue::Unsupported;
    };

    let frequency_ghz = match (sample.base_frequency_mhz, sample.performance_percent) {
        (Some(base_mhz), Some(perf_pct))
            if base_mhz.is_finite()
                && perf_pct.is_finite()
                && base_mhz > 0.0
                && perf_pct > 0.0 =>
        {
            let ghz = (base_mhz * (perf_pct / 100.0)) / 1000.0;
            match sanitize_frequency_ghz(ghz) {
                Some(val) => MetricValue::Available(val),
                None => MetricValue::Unsupported,
            }
        }
        _ => MetricValue::Unsupported,
    };

    MetricValue::Available(CpuMetrics {
        usage_percent,
        frequency_ghz,
    })
}

fn compute_system_times_usage(prev: SystemTimesSample, curr: SystemTimesSample) -> Option<f32> {
    let idle_delta = curr.idle.checked_sub(prev.idle)?;
    let kernel_delta = curr.kernel.checked_sub(prev.kernel)?;
    let user_delta = curr.user.checked_sub(prev.user)?;

    // On Windows, `kernel` includes `idle`.
    let total_delta = kernel_delta.checked_add(user_delta)?;
    if total_delta == 0 {
        return None;
    }

    let busy_delta = total_delta.saturating_sub(idle_delta);
    let pct = (busy_delta as f64 / total_delta as f64) * 100.0;
    sanitize_percent(pct)
}

#[cfg(windows)]
pub(crate) fn native_cpu_pdh_probe() -> Box<dyn CpuPdhProbe> {
    Box::new(Win32CpuPdhProbe::default())
}

#[cfg(not(windows))]
pub(crate) fn native_cpu_pdh_probe() -> Box<dyn CpuPdhProbe> {
    Box::new(UnsupportedCpuPdhProbe)
}

#[cfg(windows)]
pub(crate) fn native_cpu_fallback_probe() -> Box<dyn CpuFallbackProbe> {
    Box::new(Win32CpuFallbackProbe)
}

#[cfg(not(windows))]
pub(crate) fn native_cpu_fallback_probe() -> Box<dyn CpuFallbackProbe> {
    Box::new(UnsupportedCpuFallbackProbe)
}

#[cfg(not(windows))]
struct UnsupportedCpuPdhProbe;

#[cfg(not(windows))]
impl CpuPdhProbe for UnsupportedCpuPdhProbe {
    fn open(&mut self) -> Result<(), ProbeError> {
        Err(ProbeError::Unavailable("non-windows host".into()))
    }
    fn close(&mut self) {}
    fn collect(&mut self) -> Result<CpuPdhSample, ProbeError> {
        Err(ProbeError::Unavailable("non-windows host".into()))
    }
}

#[cfg(not(windows))]
struct UnsupportedCpuFallbackProbe;

#[cfg(not(windows))]
impl CpuFallbackProbe for UnsupportedCpuFallbackProbe {
    fn check_setup(&mut self) -> Result<(), ProbeError> {
        Err(ProbeError::Unavailable("non-windows host".into()))
    }
    fn read_system_times(&mut self) -> Result<SystemTimesSample, ProbeError> {
        Err(ProbeError::Unavailable("non-windows host".into()))
    }
    fn read_frequency_mhz(&mut self) -> Result<f64, ProbeError> {
        Err(ProbeError::Unavailable("non-windows host".into()))
    }
}

#[cfg(windows)]
#[derive(Default)]
struct Win32CpuPdhProbe {
    query: Option<crate::pdh::win32::PdhQuery>,
    utility_counter: crate::pdh::win32::PdhCounterHandle,
    performance_counter: crate::pdh::win32::PdhCounterHandle,
    frequency_counter: crate::pdh::win32::PdhCounterHandle,
}

#[cfg(windows)]
impl CpuPdhProbe for Win32CpuPdhProbe {
    fn open(&mut self) -> Result<(), ProbeError> {
        use crate::pdh::win32::PdhQuery;

        self.close();

        let mut query = PdhQuery::open()?;
        let utility_counter =
            query.add_english_counter(r"\Processor Information(_Total)\% Processor Utility")?;
        let performance_counter = query
            .add_english_counter(r"\Processor Information(_Total)\% Processor Performance")
            .unwrap_or(0);
        let frequency_counter = query
            .add_english_counter(r"\Processor Information(_Total)\Processor Frequency")
            .unwrap_or(0);

        self.query = Some(query);
        self.utility_counter = utility_counter;
        self.performance_counter = performance_counter;
        self.frequency_counter = frequency_counter;
        Ok(())
    }

    fn close(&mut self) {
        self.query = None;
        self.utility_counter = 0;
        self.performance_counter = 0;
        self.frequency_counter = 0;
    }

    fn collect(&mut self) -> Result<CpuPdhSample, ProbeError> {
        use crate::pdh::win32::PdhQuery;

        let Some(query) = self.query.as_mut() else {
            return Err(ProbeError::Unavailable("CPU PDH query not open".into()));
        };

        query.collect()?;
        let utility_percent = PdhQuery::get_double(self.utility_counter)?;

        let performance_percent = if self.performance_counter == 0 {
            None
        } else {
            PdhQuery::get_double(self.performance_counter).ok()
        };

        let base_frequency_mhz = if self.frequency_counter == 0 {
            None
        } else {
            PdhQuery::get_double(self.frequency_counter).ok()
        };

        Ok(CpuPdhSample {
            utility_percent,
            performance_percent,
            base_frequency_mhz,
        })
    }
}

#[cfg(windows)]
struct Win32CpuFallbackProbe;

#[cfg(windows)]
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcessorPowerInformation {
    number: u32,
    max_mhz: u32,
    current_mhz: u32,
    mhz_limit: u32,
    max_idle_state: u32,
    current_idle_state: u32,
}

#[cfg(windows)]
fn filetime_to_u64(ft: windows_sys::Win32::Foundation::FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

#[cfg(windows)]
impl CpuFallbackProbe for Win32CpuFallbackProbe {
    fn check_setup(&mut self) -> Result<(), ProbeError> {
        self.read_system_times().map(|_| ())
    }

    fn read_system_times(&mut self) -> Result<SystemTimesSample, ProbeError> {
        use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, FILETIME, GetLastError};
        use windows_sys::Win32::System::Threading::GetSystemTimes;

        let mut idle = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut kernel = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut user = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };

        // SAFETY: Output pointers refer to valid stack-allocated `FILETIME` structs.
        let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err == ERROR_ACCESS_DENIED {
                return Err(ProbeError::PermissionRestricted);
            }
            return Err(ProbeError::Unavailable(format!(
                "GetSystemTimes failed with Win32 error {err}"
            )));
        }

        Ok(SystemTimesSample {
            idle: filetime_to_u64(idle),
            kernel: filetime_to_u64(kernel),
            user: filetime_to_u64(user),
        })
    }

    fn read_frequency_mhz(&mut self) -> Result<f64, ProbeError> {
        use std::ffi::c_void;
        use std::mem::size_of;

        use windows_sys::Win32::Foundation::{STATUS_ACCESS_DENIED, STATUS_SUCCESS};
        use windows_sys::Win32::System::Power::{CallNtPowerInformation, ProcessorInformation};
        use windows_sys::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};

        let mut sys_info: SYSTEM_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: `sys_info` is a valid writable `SYSTEM_INFO` struct.
        unsafe { GetSystemInfo(&mut sys_info) };
        let num_cpus = (sys_info.dwNumberOfProcessors as usize).max(1);

        let mut entries = vec![ProcessorPowerInformation::default(); num_cpus];
        let out_bytes = (entries.len() * size_of::<ProcessorPowerInformation>()) as u32;

        // SAFETY: `entries` is sized for `num_cpus` elements of `ProcessorPowerInformation`.
        let status = unsafe {
            CallNtPowerInformation(
                ProcessorInformation,
                std::ptr::null(),
                0,
                entries.as_mut_ptr() as *mut c_void,
                out_bytes,
            )
        };

        if status == STATUS_ACCESS_DENIED {
            return Err(ProbeError::PermissionRestricted);
        }
        if status != STATUS_SUCCESS {
            return Err(ProbeError::Unavailable(format!(
                "CallNtPowerInformation failed with NTSTATUS 0x{:08X}",
                status as u32
            )));
        }

        let mut sum_mhz = 0u64;
        let mut count = 0u64;
        for entry in &entries {
            if entry.current_mhz > 0 {
                sum_mhz += entry.current_mhz as u64;
                count += 1;
            }
        }
        if count == 0 {
            return Err(ProbeError::Unavailable(
                "CallNtPowerInformation returned zero MHz".into(),
            ));
        }

        Ok(sum_mhz as f64 / count as f64)
    }
}
