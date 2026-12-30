//! Reusable per-channel PDH retry and exponential backoff state machine, plus
//! thin Windows PDH handle helpers shared by CPU, Disk, and GPU channels.

use std::time::{Duration, Instant};

use crate::probes::ProbeError;

/// Exponential backoff schedule (`2s -> 5s -> 15s -> 60s`, capped at `60s`)
/// applied after the single immediate retry fails.
pub(crate) const PDH_BACKOFF_SCHEDULE: [Duration; 4] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(60),
];

/// Outcome of driving a PDH channel through [`PdhChannelState::poll`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PdhPollOutcome<T> {
    /// Fresh formatted sample from a healthy PDH query.
    Value(T),
    /// Query is healthy (or just recovered) and established a new baseline;
    /// callers must treat this tick as unavailable for differential readings.
    BaselineEstablished,
    /// Query is currently in exponential backoff (`2s -> 5s -> 15s -> 60s`).
    InBackoff { permission_restricted: bool },
}

/// Target driven by [`PdhChannelState::poll`].
pub(crate) trait PdhPollTarget {
    type Output;

    fn open(&mut self) -> Result<(), ProbeError>;
    fn close(&mut self);
    fn collect(&mut self) -> Result<Self::Output, ProbeError>;
}

/// Independent per-channel PDH lifecycle and retry/backoff state machine.
///
/// Each PDH-backed channel (CPU, Disk, GPU) owns its own `PdhChannelState` so
/// failures and backoff timers never leak across channels.
#[derive(Debug)]
pub(crate) struct PdhChannelState {
    is_open: bool,
    has_baseline: bool,
    awaiting_value_after_retry: bool,
    consecutive_needs_baseline: u8,
    backoff_index: usize,
    next_retry_at: Option<Instant>,
    last_permission_restricted: bool,
}

impl PdhChannelState {
    pub(crate) fn new(opened_successfully: bool, open_error: Option<&ProbeError>) -> Self {
        Self {
            is_open: opened_successfully,
            has_baseline: false,
            awaiting_value_after_retry: false,
            consecutive_needs_baseline: 0,
            backoff_index: 0,
            next_retry_at: None,
            last_permission_restricted: matches!(
                open_error,
                Some(ProbeError::PermissionRestricted)
            ),
        }
    }

    /// Clears backoff timers and invalidates the current differential baseline
    /// so wake-from-sleep (`reset_baseline`) recovers immediately and forces a
    /// fresh baseline before emitting differential values.
    pub(crate) fn reset_baseline_and_backoff(&mut self) {
        self.has_baseline = false;
        self.awaiting_value_after_retry = false;
        self.consecutive_needs_baseline = 0;
        self.backoff_index = 0;
        self.next_retry_at = None;
    }

    /// Clears only backoff timers so device hotplug (`refresh_devices`) retries
    /// broken queries immediately without discarding a healthy channel's baseline.
    pub(crate) fn clear_backoff(&mut self) {
        self.awaiting_value_after_retry = false;
        self.consecutive_needs_baseline = 0;
        self.backoff_index = 0;
        self.next_retry_at = None;
    }

    /// Drives one sampling tick for a PDH channel:
    /// - If currently in backoff and `now < next_retry_at`, skips PDH calls.
    /// - If not open (initial failure or backoff elapsed), attempts `open()` once.
    /// - If open, calls `collect()`; on handle/query failure (or consecutive
    ///   `NeedsBaseline` persisting beyond a single baseline-priming tick),
    ///   performs 1 immediate `close() + open()` retry, then enters
    ///   `2s -> 5s -> 15s -> 60s` backoff if recovery fails.
    pub(crate) fn poll<P: PdhPollTarget + ?Sized>(
        &mut self,
        now: Instant,
        target: &mut P,
    ) -> PdhPollOutcome<P::Output> {
        if !self.is_open {
            if let Some(retry_at) = self.next_retry_at
                && now < retry_at
            {
                return PdhPollOutcome::InBackoff {
                    permission_restricted: self.last_permission_restricted,
                };
            }

            return self.attempt_open_and_prime(now, target);
        }

        // Handle is open: collect current sample.
        match target.collect() {
            Ok(value) => {
                self.consecutive_needs_baseline = 0;
                if !self.has_baseline {
                    self.has_baseline = true;
                    PdhPollOutcome::BaselineEstablished
                } else {
                    self.awaiting_value_after_retry = false;
                    self.backoff_index = 0;
                    PdhPollOutcome::Value(value)
                }
            }
            Err(ProbeError::NeedsBaseline) if self.consecutive_needs_baseline == 0 => {
                self.consecutive_needs_baseline = 1;
                self.has_baseline = true;
                PdhPollOutcome::BaselineEstablished
            }
            Err(err) => {
                // Handle/query failed (or `NeedsBaseline` persisted consecutively).
                target.close();
                self.is_open = false;
                self.has_baseline = false;
                self.consecutive_needs_baseline = 0;

                if self.awaiting_value_after_retry {
                    // The previous immediate retry or backoff reopen still failed
                    // to produce a valid sample; enter backoff instead of looping.
                    self.awaiting_value_after_retry = false;
                    self.enter_backoff(now, &err);
                    return PdhPollOutcome::InBackoff {
                        permission_restricted: self.last_permission_restricted,
                    };
                }

                // Perform exactly 1 immediate retry.
                self.attempt_open_and_prime(now, target)
            }
        }
    }

    fn attempt_open_and_prime<P: PdhPollTarget + ?Sized>(
        &mut self,
        now: Instant,
        target: &mut P,
    ) -> PdhPollOutcome<P::Output> {
        match target.open() {
            Ok(()) => {
                self.is_open = true;
                self.next_retry_at = None;
                self.last_permission_restricted = false;
                self.prime_baseline(now, target)
            }
            Err(err) => {
                self.enter_backoff(now, &err);
                PdhPollOutcome::InBackoff {
                    permission_restricted: self.last_permission_restricted,
                }
            }
        }
    }

    fn prime_baseline<P: PdhPollTarget + ?Sized>(
        &mut self,
        now: Instant,
        target: &mut P,
    ) -> PdhPollOutcome<P::Output> {
        match target.collect() {
            Ok(_) => {
                self.has_baseline = true;
                self.awaiting_value_after_retry = true;
                self.consecutive_needs_baseline = 0;
                PdhPollOutcome::BaselineEstablished
            }
            Err(ProbeError::NeedsBaseline) => {
                self.has_baseline = true;
                self.awaiting_value_after_retry = true;
                self.consecutive_needs_baseline = 1;
                PdhPollOutcome::BaselineEstablished
            }
            Err(err) => {
                target.close();
                self.is_open = false;
                self.has_baseline = false;
                self.awaiting_value_after_retry = false;
                self.consecutive_needs_baseline = 0;
                self.enter_backoff(now, &err);
                PdhPollOutcome::InBackoff {
                    permission_restricted: self.last_permission_restricted,
                }
            }
        }
    }

    fn enter_backoff(&mut self, now: Instant, err: &ProbeError) {
        let idx = self.backoff_index.min(PDH_BACKOFF_SCHEDULE.len() - 1);
        let delay = PDH_BACKOFF_SCHEDULE[idx];
        self.next_retry_at = Some(now + delay);
        if self.backoff_index + 1 < PDH_BACKOFF_SCHEDULE.len() {
            self.backoff_index += 1;
        }
        self.last_permission_restricted = matches!(err, ProbeError::PermissionRestricted);
    }
}

#[cfg(windows)]
pub(crate) mod win32 {
    use std::ptr;

    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Performance::{
        PDH_ACCESS_DENIED, PDH_CALC_NEGATIVE_DENOMINATOR, PDH_CALC_NEGATIVE_VALUE,
        PDH_CSTATUS_INVALID_DATA, PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA,
        PDH_FMT_COUNTERVALUE, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_FMT_LARGE,
        PDH_INVALID_DATA, PDH_MORE_DATA, PDH_NO_DATA, PdhAddEnglishCounterW, PdhCloseQuery,
        PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhGetFormattedCounterValue,
        PdhOpenQueryW,
    };

    use crate::probes::ProbeError;

    pub(crate) type PdhCounterHandle = isize;

    /// Encodes a Rust `&str` as a NUL-terminated UTF-16 buffer for Win32 `*W` APIs.
    pub(crate) fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Maps a PDH status code into [`ProbeError`].
    pub(crate) fn map_pdh_status(status: u32, context: &str) -> ProbeError {
        if status == PDH_ACCESS_DENIED {
            ProbeError::PermissionRestricted
        } else if status == PDH_NO_DATA
            || status == PDH_INVALID_DATA
            || status == PDH_CSTATUS_INVALID_DATA
            || status == PDH_CALC_NEGATIVE_DENOMINATOR
            || status == PDH_CALC_NEGATIVE_VALUE
        {
            ProbeError::NeedsBaseline
        } else {
            ProbeError::Unavailable(format!("{context} failed with PDH status 0x{status:08X}"))
        }
    }

    /// Maps a `PdhCollectQueryData` error status into [`ProbeError`].
    ///
    /// Unlike formatted counter reads, `PDH_NO_DATA` from `PdhCollectQueryData`
    /// indicates a stale or empty query handle (e.g. after GPU TDR or disk
    /// removal) rather than a normal differential warmup tick, so it must
    /// trigger `close() + open()` recovery / backoff.
    pub(crate) fn map_collect_query_status(status: u32) -> ProbeError {
        if status == PDH_NO_DATA {
            ProbeError::Unavailable(format!(
                "PdhCollectQueryData failed with PDH_NO_DATA (0x{status:08X})"
            ))
        } else {
            map_pdh_status(status, "PdhCollectQueryData")
        }
    }

    /// RAII wrapper around an independent `PDH_HQUERY`.
    pub(crate) struct PdhQuery {
        handle: isize,
    }

    impl PdhQuery {
        pub(crate) fn open() -> Result<Self, ProbeError> {
            let mut handle: isize = 0;
            // SAFETY: `PdhOpenQueryW` accepts null data source for live system
            // queries and writes the query handle into `handle`.
            let status = unsafe { PdhOpenQueryW(ptr::null(), 0, &mut handle) };
            if status != ERROR_SUCCESS {
                return Err(map_pdh_status(status, "PdhOpenQueryW"));
            }
            Ok(Self { handle })
        }

        pub(crate) fn add_english_counter(&mut self, path: &str) -> Result<PdhCounterHandle, ProbeError> {
            let wide = to_wide_null(path);
            let mut counter: PdhCounterHandle = 0;
            // SAFETY: `self.handle` is a valid open query and `wide` is NUL-terminated.
            let status = unsafe {
                PdhAddEnglishCounterW(self.handle, wide.as_ptr(), 0, &mut counter)
            };
            if status != ERROR_SUCCESS {
                return Err(map_pdh_status(status, "PdhAddEnglishCounterW"));
            }
            Ok(counter)
        }

        pub(crate) fn collect(&mut self) -> Result<(), ProbeError> {
            // SAFETY: `self.handle` is a valid open query.
            let status = unsafe { PdhCollectQueryData(self.handle) };
            if status != ERROR_SUCCESS {
                return Err(map_collect_query_status(status));
            }
            Ok(())
        }

        pub(crate) fn get_double(counter: PdhCounterHandle) -> Result<f64, ProbeError> {
            let mut value: PDH_FMT_COUNTERVALUE = unsafe { std::mem::zeroed() };
            // SAFETY: `counter` belongs to a collected query and `value` is valid writable storage.
            let status = unsafe {
                PdhGetFormattedCounterValue(
                    counter,
                    PDH_FMT_DOUBLE,
                    ptr::null_mut(),
                    &mut value,
                )
            };
            if status != ERROR_SUCCESS {
                return Err(map_pdh_status(status, "PdhGetFormattedCounterValue"));
            }
            if value.CStatus != PDH_CSTATUS_VALID_DATA && value.CStatus != PDH_CSTATUS_NEW_DATA {
                return Err(map_pdh_status(value.CStatus, "PDH counter status"));
            }
            // SAFETY: `PDH_FMT_DOUBLE` populates `Anonymous.doubleValue`.
            Ok(unsafe { value.Anonymous.doubleValue })
        }

        pub(crate) fn get_double_array(
            counter: PdhCounterHandle,
        ) -> Result<Vec<(String, f64)>, ProbeError> {
            Self::get_counter_array(counter, PDH_FMT_DOUBLE, |val| {
                // SAFETY: `PDH_FMT_DOUBLE` populates `Anonymous.doubleValue`.
                unsafe { val.Anonymous.doubleValue }
            })
        }

        pub(crate) fn get_large_array(
            counter: PdhCounterHandle,
        ) -> Result<Vec<(String, i64)>, ProbeError> {
            Self::get_counter_array(counter, PDH_FMT_LARGE, |val| {
                // SAFETY: `PDH_FMT_LARGE` populates `Anonymous.largeValue`.
                unsafe { val.Anonymous.largeValue }
            })
        }

        fn get_counter_array<T>(
            counter: PdhCounterHandle,
            format: u32,
            extract: impl Fn(&PDH_FMT_COUNTERVALUE) -> T,
        ) -> Result<Vec<(String, T)>, ProbeError> {
            let mut buffer_size: u32 = 0;
            let mut item_count: u32 = 0;

            // SAFETY: Querying required buffer size with null output pointer.
            let status = unsafe {
                PdhGetFormattedCounterArrayW(
                    counter,
                    format,
                    &mut buffer_size,
                    &mut item_count,
                    ptr::null_mut(),
                )
            };

            if status == ERROR_SUCCESS && item_count == 0 {
                return Ok(Vec::new());
            }
            if status != PDH_MORE_DATA {
                return Err(map_pdh_status(status, "PdhGetFormattedCounterArrayW(size)"));
            }
            if buffer_size == 0 {
                return Ok(Vec::new());
            }

            // `Vec<u64>` provides 8-byte alignment suitable for `PDH_FMT_COUNTERVALUE_ITEM_W`.
            let word_len = (buffer_size as usize).div_ceil(std::mem::size_of::<u64>());
            let mut storage = vec![0u64; word_len];
            let mut actual_size = (word_len * std::mem::size_of::<u64>()) as u32;
            let mut actual_count: u32 = 0;

            // SAFETY: `storage` is 8-byte aligned and at least `buffer_size` bytes long.
            let status = unsafe {
                PdhGetFormattedCounterArrayW(
                    counter,
                    format,
                    &mut actual_size,
                    &mut actual_count,
                    storage.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W,
                )
            };
            if status != ERROR_SUCCESS {
                return Err(map_pdh_status(status, "PdhGetFormattedCounterArrayW(data)"));
            }

            // SAFETY: `PdhGetFormattedCounterArrayW` populated `actual_count` items in `storage`.
            let items = unsafe {
                std::slice::from_raw_parts(
                    storage.as_ptr() as *const PDH_FMT_COUNTERVALUE_ITEM_W,
                    actual_count as usize,
                )
            };

            let mut results = Vec::with_capacity(items.len());
            for item in items {
                let cstatus = item.FmtValue.CStatus;
                if cstatus != PDH_CSTATUS_VALID_DATA && cstatus != PDH_CSTATUS_NEW_DATA {
                    continue;
                }
                if item.szName.is_null() {
                    continue;
                }
                let name = wide_ptr_to_string(item.szName);
                results.push((name, extract(&item.FmtValue)));
            }

            Ok(results)
        }
    }

    fn wide_ptr_to_string(ptr: *const u16) -> String {
        let mut len = 0usize;
        // SAFETY: PDH returns NUL-terminated UTF-16 strings inside the caller buffer.
        unsafe {
            while *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            String::from_utf16_lossy(slice)
        }
    }

    impl Drop for PdhQuery {
        fn drop(&mut self) {
            if self.handle != 0 {
                // SAFETY: `self.handle` was opened by `PdhOpenQueryW` and is closed once on drop.
                unsafe {
                    PdhCloseQuery(self.handle);
                }
                self.handle = 0;
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn collect_query_pdh_no_data_maps_to_unavailable() {
            assert!(matches!(
                map_collect_query_status(PDH_NO_DATA),
                ProbeError::Unavailable(_)
            ));
            assert_eq!(
                map_collect_query_status(PDH_ACCESS_DENIED),
                ProbeError::PermissionRestricted
            );
        }
    }
}
