#![cfg(feature = "test-support")]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use contracts::{CpuMetrics, MemoryMetrics, MetricValue, MetricsSelection};
use metrics::test_support::{
    CpuFallbackProbe, CpuPdhProbe, CpuPdhSample, MemoryProbe, MemoryRawSample, ProbeBundle,
    ProbeError, SystemTimesSample,
};
use metrics::{MetricsInitError, MetricsSampler};

// ---------------------------------------------------------------------------
// Deterministic probe doubles
// ---------------------------------------------------------------------------

struct FixedMemoryProbe {
    setup: Result<(), ProbeError>,
    reading: Result<MemoryRawSample, ProbeError>,
}

impl FixedMemoryProbe {
    fn ok(total_bytes: u64, avail_bytes: u64) -> Self {
        Self {
            setup: Ok(()),
            reading: Ok(MemoryRawSample {
                total_bytes,
                avail_bytes,
            }),
        }
    }
}

impl MemoryProbe for FixedMemoryProbe {
    fn check_setup(&mut self) -> Result<(), ProbeError> {
        self.setup.clone()
    }

    fn read_memory(&mut self) -> Result<MemoryRawSample, ProbeError> {
        self.reading.clone()
    }
}

#[derive(Default)]
struct PdhScriptState {
    open_calls: usize,
    close_calls: usize,
    collect_calls: usize,
    open_results: VecDeque<Result<(), ProbeError>>,
    collect_results: VecDeque<Result<CpuPdhSample, ProbeError>>,
    default_open: Option<Result<(), ProbeError>>,
    default_collect: Option<Result<CpuPdhSample, ProbeError>>,
}

#[derive(Clone)]
struct ScriptedCpuPdhProbe {
    state: Arc<Mutex<PdhScriptState>>,
}

impl ScriptedCpuPdhProbe {
    fn new(
        default_open: Result<(), ProbeError>,
        default_collect: Result<CpuPdhSample, ProbeError>,
    ) -> (Self, Arc<Mutex<PdhScriptState>>) {
        let state = Arc::new(Mutex::new(PdhScriptState {
            default_open: Some(default_open),
            default_collect: Some(default_collect),
            ..Default::default()
        }));
        (
            Self {
                state: Arc::clone(&state),
            },
            state,
        )
    }
}

impl CpuPdhProbe for ScriptedCpuPdhProbe {
    fn open(&mut self) -> Result<(), ProbeError> {
        let mut s = self.state.lock().unwrap();
        s.open_calls += 1;
        if let Some(next) = s.open_results.pop_front() {
            next
        } else {
            s.default_open
                .clone()
                .unwrap_or(Err(ProbeError::Unavailable("no open result".into())))
        }
    }

    fn close(&mut self) {
        let mut s = self.state.lock().unwrap();
        s.close_calls += 1;
    }

    fn collect(&mut self) -> Result<CpuPdhSample, ProbeError> {
        let mut s = self.state.lock().unwrap();
        s.collect_calls += 1;
        if let Some(next) = s.collect_results.pop_front() {
            next
        } else {
            s.default_collect
                .clone()
                .unwrap_or(Err(ProbeError::Unavailable("no collect result".into())))
        }
    }
}

#[derive(Default)]
struct FallbackScriptState {
    setup: Option<Result<(), ProbeError>>,
    times: VecDeque<Result<SystemTimesSample, ProbeError>>,
    freq_mhz: VecDeque<Result<f64, ProbeError>>,
    default_times: Option<Result<SystemTimesSample, ProbeError>>,
    default_freq_mhz: Option<Result<f64, ProbeError>>,
}

#[derive(Clone)]
struct ScriptedCpuFallbackProbe {
    state: Arc<Mutex<FallbackScriptState>>,
}

impl ScriptedCpuFallbackProbe {
    fn new(setup: Result<(), ProbeError>) -> (Self, Arc<Mutex<FallbackScriptState>>) {
        let state = Arc::new(Mutex::new(FallbackScriptState {
            setup: Some(setup),
            ..Default::default()
        }));
        (
            Self {
                state: Arc::clone(&state),
            },
            state,
        )
    }
}

impl CpuFallbackProbe for ScriptedCpuFallbackProbe {
    fn check_setup(&mut self) -> Result<(), ProbeError> {
        self.state
            .lock()
            .unwrap()
            .setup
            .clone()
            .unwrap_or(Ok(()))
    }

    fn read_system_times(&mut self) -> Result<SystemTimesSample, ProbeError> {
        let mut s = self.state.lock().unwrap();
        if let Some(next) = s.times.pop_front() {
            next
        } else {
            s.default_times
                .clone()
                .unwrap_or(Err(ProbeError::Unavailable("no system times".into())))
        }
    }

    fn read_frequency_mhz(&mut self) -> Result<f64, ProbeError> {
        let mut s = self.state.lock().unwrap();
        if let Some(next) = s.freq_mhz.pop_front() {
            next
        } else {
            s.default_freq_mhz
                .clone()
                .unwrap_or(Err(ProbeError::Unavailable("no frequency".into())))
        }
    }
}

fn approx_eq(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

// ---------------------------------------------------------------------------
// 1. Setup & stub isolation
// ---------------------------------------------------------------------------

#[test]
fn new_returns_error_only_when_all_channels_fail_setup() {
    let result = MetricsSampler::with_probes(MetricsSelection::default(), ProbeBundle::default());
    let Err(err) = result else {
        panic!("all channels failed setup must return ChannelSetupFailed");
    };

    assert!(matches!(err, MetricsInitError::ChannelSetupFailed(_)));
}

#[test]
fn new_succeeds_when_only_memory_channel_sets_up_and_stubs_return_unsupported() {
    let probes = ProbeBundle::default().with_memory(FixedMemoryProbe::ok(
        16 * 1024 * 1024 * 1024,
        8 * 1024 * 1024 * 1024,
    ));

    let mut sampler =
        MetricsSampler::with_probes(MetricsSelection::default(), probes).expect("memory ok");
    let snap = sampler.sample(Instant::now());

    assert!(snap.memory.is_available());
    assert_eq!(snap.cpu, MetricValue::Unsupported);
    assert_eq!(snap.gpu, MetricValue::Unsupported);
    assert_eq!(snap.disk, MetricValue::Unsupported);
    assert_eq!(snap.network, MetricValue::Unsupported);
    assert!(snap.available_gpus.is_empty());
    assert!(snap.available_nics.is_empty());
}

#[test]
fn new_succeeds_when_only_cpu_channel_sets_up_even_if_memory_fails() {
    let (pdh, _) = ScriptedCpuPdhProbe::new(
        Ok(()),
        Ok(CpuPdhSample {
            utility_percent: 25.0,
            performance_percent: Some(100.0),
            base_frequency_mhz: Some(3600.0),
        }),
    );

    let probes = ProbeBundle::default().with_cpu_pdh(pdh);
    let mut sampler =
        MetricsSampler::with_probes(MetricsSelection::default(), probes).expect("cpu ok");
    let snap = sampler.sample(Instant::now());

    assert_eq!(snap.memory, MetricValue::Unsupported);
    assert_eq!(snap.cpu, MetricValue::Unsupported);
}

#[test]
fn new_succeeds_when_cpu_pdh_fails_setup_but_cpu_fallback_succeeds() {
    let (fb, _) = ScriptedCpuFallbackProbe::new(Ok(()));
    let probes = ProbeBundle::default().with_cpu_fallback(fb);
    let sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes);
    assert!(sampler.is_ok());
}

// ---------------------------------------------------------------------------
// 2. Memory channel behavior & degradation
// ---------------------------------------------------------------------------

#[test]
fn memory_reports_valid_metrics_on_first_sample() {
    let total = 32 * 1024 * 1024 * 1024u64;
    let avail = 8 * 1024 * 1024 * 1024u64;
    let expected_used = total - avail;

    let probes = ProbeBundle::default().with_memory(FixedMemoryProbe::ok(total, avail));
    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();

    let snap = sampler.sample(Instant::now());
    assert_eq!(
        snap.memory,
        MetricValue::Available(MemoryMetrics {
            usage_percent: 75.0,
            used_bytes: expected_used,
            total_bytes: total,
        })
    );
}

#[test]
fn memory_degrades_cleanly_on_zero_total_os_error_and_access_denied() {
    let (pdh, _) = ScriptedCpuPdhProbe::new(
        Ok(()),
        Ok(CpuPdhSample {
            utility_percent: 20.0,
            performance_percent: Some(100.0),
            base_frequency_mhz: Some(3000.0),
        }),
    );

    // Zero total_bytes -> Unsupported (no NaN/Inf).
    let probes_zero = ProbeBundle::default()
        .with_memory(FixedMemoryProbe::ok(0, 0))
        .with_cpu_pdh(pdh.clone());
    let mut sampler =
        MetricsSampler::with_probes(MetricsSelection::default(), probes_zero).unwrap();
    let t0 = Instant::now();
    let s0 = sampler.sample(t0);
    assert_eq!(s0.memory, MetricValue::Unsupported);

    // Access denied -> PermissionRestricted without affecting CPU.
    let probes_denied = ProbeBundle::default()
        .with_memory(FixedMemoryProbe {
            setup: Err(ProbeError::PermissionRestricted),
            reading: Err(ProbeError::PermissionRestricted),
        })
        .with_cpu_pdh(pdh.clone());
    let mut sampler =
        MetricsSampler::with_probes(MetricsSelection::default(), probes_denied).unwrap();
    let _ = sampler.sample(t0);
    let s1 = sampler.sample(t0 + Duration::from_secs(1));
    assert_eq!(s1.memory, MetricValue::PermissionRestricted);
    assert!(s1.cpu.is_available());

    // Generic OS failure -> Unsupported without affecting CPU.
    let probes_err = ProbeBundle::default()
        .with_memory(FixedMemoryProbe {
            setup: Err(ProbeError::Unavailable("os error".into())),
            reading: Err(ProbeError::Unavailable("os error".into())),
        })
        .with_cpu_pdh(pdh);
    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes_err).unwrap();
    let _ = sampler.sample(t0);
    let s1 = sampler.sample(t0 + Duration::from_secs(1));
    assert_eq!(s1.memory, MetricValue::Unsupported);
    assert!(s1.cpu.is_available());
}

// ---------------------------------------------------------------------------
// 3. CPU PDH clamping, frequency, baseline, reset_baseline, and dt safety
// ---------------------------------------------------------------------------

#[test]
fn cpu_pdh_clamps_utilization_computes_frequency_and_rejects_non_finite() {
    let (pdh, pdh_state) = ScriptedCpuPdhProbe::new(
        Ok(()),
        Ok(CpuPdhSample {
            utility_percent: 42.5,
            performance_percent: Some(125.0),
            base_frequency_mhz: Some(3600.0),
        }),
    );

    {
        let mut s = pdh_state.lock().unwrap();
        // Sample 0: baseline
        s.collect_results.push_back(Err(ProbeError::NeedsBaseline));
        // Sample 1: turbo > 100% -> clamped to 100.0, freq = 3600 * 1.25 / 1000 = 4.5 GHz
        s.collect_results.push_back(Ok(CpuPdhSample {
            utility_percent: 138.4,
            performance_percent: Some(125.0),
            base_frequency_mhz: Some(3600.0),
        }));
        // Sample 2: negative utility -> clamped to 0.0, missing frequency -> Unsupported
        s.collect_results.push_back(Ok(CpuPdhSample {
            utility_percent: -3.2,
            performance_percent: None,
            base_frequency_mhz: Some(3600.0),
        }));
        // Sample 3: NaN utility -> Unsupported (never leaks NaN)
        s.collect_results.push_back(Ok(CpuPdhSample {
            utility_percent: f64::NAN,
            performance_percent: Some(100.0),
            base_frequency_mhz: Some(3600.0),
        }));
        // Sample 4: Inf frequency -> usage Available, frequency Unsupported
        s.collect_results.push_back(Ok(CpuPdhSample {
            utility_percent: 55.0,
            performance_percent: Some(f64::INFINITY),
            base_frequency_mhz: Some(3600.0),
        }));
    }

    let probes = ProbeBundle::default()
        .with_memory(FixedMemoryProbe::ok(16_000, 8_000))
        .with_cpu_pdh(pdh);
    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();

    let t0 = Instant::now();
    let snap0 = sampler.sample(t0);
    assert_eq!(snap0.cpu, MetricValue::Unsupported);
    assert!(snap0.memory.is_available());

    let snap1 = sampler.sample(t0 + Duration::from_secs(1));
    match snap1.cpu {
        MetricValue::Available(CpuMetrics {
            usage_percent,
            frequency_ghz: MetricValue::Available(freq),
        }) => {
            assert_eq!(usage_percent, 100.0);
            assert!(approx_eq(freq, 4.5, 1e-4), "expected ~4.5 GHz, got {freq}");
        }
        other => panic!("unexpected snap1.cpu: {other:?}"),
    }

    let snap2 = sampler.sample(t0 + Duration::from_secs(2));
    assert_eq!(
        snap2.cpu,
        MetricValue::Available(CpuMetrics {
            usage_percent: 0.0,
            frequency_ghz: MetricValue::Unsupported,
        })
    );

    let snap3 = sampler.sample(t0 + Duration::from_secs(3));
    assert_eq!(snap3.cpu, MetricValue::Unsupported);

    let snap4 = sampler.sample(t0 + Duration::from_secs(4));
    assert_eq!(
        snap4.cpu,
        MetricValue::Available(CpuMetrics {
            usage_percent: 55.0,
            frequency_ghz: MetricValue::Unsupported,
        })
    );
}

#[test]
fn reset_baseline_and_zero_dt_suppress_differential_cpu_while_memory_stays_available() {
    let (pdh, _) = ScriptedCpuPdhProbe::new(
        Ok(()),
        Ok(CpuPdhSample {
            utility_percent: 33.0,
            performance_percent: Some(100.0),
            base_frequency_mhz: Some(3000.0),
        }),
    );

    let probes = ProbeBundle::default()
        .with_memory(FixedMemoryProbe::ok(16_000, 4_000))
        .with_cpu_pdh(pdh);
    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();

    let t0 = Instant::now();
    // First sample after new() -> CPU Unsupported, Memory Available.
    let s0 = sampler.sample(t0);
    assert_eq!(s0.cpu, MetricValue::Unsupported);
    assert!(s0.memory.is_available());

    // Normal forward tick -> CPU Available.
    let t1 = t0 + Duration::from_secs(1);
    let s1 = sampler.sample(t1);
    assert!(s1.cpu.is_available());
    assert!(s1.memory.is_available());

    // Zero dt (same Instant) -> CPU Unsupported, Memory Available.
    let s_zero_dt = sampler.sample(t1);
    assert_eq!(s_zero_dt.cpu, MetricValue::Unsupported);
    assert!(s_zero_dt.memory.is_available());

    // Non-monotonic timestamp (earlier than t1) -> CPU Unsupported, Memory Available.
    let s_backwards = sampler.sample(t0);
    assert_eq!(s_backwards.cpu, MetricValue::Unsupported);
    assert!(s_backwards.memory.is_available());

    // Forward again -> CPU resumes.
    let t2 = t1 + Duration::from_secs(1);
    let s2 = sampler.sample(t2);
    assert!(s2.cpu.is_available());

    // reset_baseline() -> next sample returns Unsupported for CPU, Memory Available.
    sampler.reset_baseline();
    let t3 = t2 + Duration::from_secs(1);
    let s3 = sampler.sample(t3);
    assert_eq!(s3.cpu, MetricValue::Unsupported);
    assert!(s3.memory.is_available());

    // Subsequent sample after baseline established -> CPU Available again.
    let t4 = t3 + Duration::from_secs(1);
    let s4 = sampler.sample(t4);
    assert!(s4.cpu.is_available());
}

// ---------------------------------------------------------------------------
// 4. PDH 1 immediate retry -> 2s -> 5s -> 15s -> 60s backoff & fallback
// ---------------------------------------------------------------------------

#[test]
fn cpu_pdh_retries_once_immediately_then_backs_off_2_5_15_60_while_falling_back() {
    let (pdh, pdh_state) = ScriptedCpuPdhProbe::new(
        Err(ProbeError::Unavailable("handle broken".into())),
        Err(ProbeError::Unavailable("collect failed".into())),
    );
    {
        let mut s = pdh_state.lock().unwrap();
        // Initial open in new() succeeds, then baseline collect succeeds, then collect fails.
        s.open_results.push_back(Ok(()));
        s.collect_results.push_back(Err(ProbeError::NeedsBaseline));
        s.collect_results
            .push_back(Err(ProbeError::Unavailable("handle invalidated".into())));
    }

    let (fb, fb_state) = ScriptedCpuFallbackProbe::new(Ok(()));
    {
        let mut s = fb_state.lock().unwrap();
        // First fallback tick establishes baseline, second yields 50% busy:
        // kernel includes idle: delta_idle = 500, delta_kernel = 700, delta_user = 300
        // => total = 1000, busy = 500 => 50.0%
        s.times.push_back(Ok(SystemTimesSample {
            idle: 1000,
            kernel: 2000,
            user: 500,
        }));
        s.times.push_back(Ok(SystemTimesSample {
            idle: 1500,
            kernel: 2700,
            user: 800,
        }));
        s.default_times = Some(Ok(SystemTimesSample {
            idle: 1500,
            kernel: 2700,
            user: 800,
        }));
        s.default_freq_mhz = Some(Ok(3400.0));
    }

    let probes = ProbeBundle::default()
        .with_memory(FixedMemoryProbe::ok(16_000, 8_000))
        .with_cpu_pdh(pdh)
        .with_cpu_fallback(fb);
    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();

    // open_calls == 1 (from new())
    assert_eq!(pdh_state.lock().unwrap().open_calls, 1);

    let t0 = Instant::now();
    // Baseline sample: collect succeeds (NeedsBaseline), no retry.
    let _ = sampler.sample(t0);
    assert_eq!(pdh_state.lock().unwrap().open_calls, 1);

    // t0 + 1s: collect fails -> 1 immediate retry (open_calls becomes 2) -> fails -> 2s backoff.
    let t_fail = t0 + Duration::from_secs(1);
    let snap_fail = sampler.sample(t_fail);
    assert_eq!(pdh_state.lock().unwrap().open_calls, 2);
    assert_eq!(pdh_state.lock().unwrap().close_calls, 1);
    assert!(snap_fail.memory.is_available());
    // Fallback took its baseline on this tick -> Unsupported.
    assert_eq!(snap_fail.cpu, MetricValue::Unsupported);

    // t_fail + 1s (< 2s): still in backoff -> open_calls stays 2, fallback returns 50% @ 3.4 GHz!
    let snap_fb = sampler.sample(t_fail + Duration::from_secs(1));
    assert_eq!(pdh_state.lock().unwrap().open_calls, 2);
    assert!(snap_fb.memory.is_available());
    match snap_fb.cpu {
        MetricValue::Available(CpuMetrics {
            usage_percent,
            frequency_ghz: MetricValue::Available(freq),
        }) => {
            assert!(approx_eq(usage_percent, 50.0, 1e-3));
            assert!(approx_eq(freq, 3.4, 1e-3));
        }
        other => panic!("expected fallback CPU metrics during backoff, got {other:?}"),
    }

    // t_fail + 2s: backoff elapsed -> retry (open_calls = 3), fails -> next retry in +5s (t_fail + 7s).
    let _ = sampler.sample(t_fail + Duration::from_secs(2));
    assert_eq!(pdh_state.lock().unwrap().open_calls, 3);

    // t_fail + 6s (< 7s): still in 5s backoff.
    let _ = sampler.sample(t_fail + Duration::from_secs(6));
    assert_eq!(pdh_state.lock().unwrap().open_calls, 3);

    // t_fail + 7s: retry (open_calls = 4), fails -> next retry in +15s (t_fail + 22s).
    let _ = sampler.sample(t_fail + Duration::from_secs(7));
    assert_eq!(pdh_state.lock().unwrap().open_calls, 4);

    // t_fail + 21s (< 22s): still in 15s backoff.
    let _ = sampler.sample(t_fail + Duration::from_secs(21));
    assert_eq!(pdh_state.lock().unwrap().open_calls, 4);

    // t_fail + 22s: retry (open_calls = 5), fails -> next retry in +60s (t_fail + 82s).
    let _ = sampler.sample(t_fail + Duration::from_secs(22));
    assert_eq!(pdh_state.lock().unwrap().open_calls, 5);

    // t_fail + 81s (< 82s): still in 60s backoff.
    let _ = sampler.sample(t_fail + Duration::from_secs(81));
    assert_eq!(pdh_state.lock().unwrap().open_calls, 5);

    // t_fail + 82s: retry (open_calls = 6), fails -> capped at +60s (t_fail + 142s).
    let _ = sampler.sample(t_fail + Duration::from_secs(82));
    assert_eq!(pdh_state.lock().unwrap().open_calls, 6);

    // t_fail + 141s (< 142s): still capped at 60s.
    let _ = sampler.sample(t_fail + Duration::from_secs(141));
    assert_eq!(pdh_state.lock().unwrap().open_calls, 6);

    // refresh_devices() clears the 60s backoff timer so the very next sample retries immediately.
    sampler.refresh_devices();
    let _ = sampler.sample(t_fail + Duration::from_secs(141) + Duration::from_millis(100));
    assert_eq!(pdh_state.lock().unwrap().open_calls, 7);

    // reset_baseline() also clears the backoff timer immediately.
    sampler.reset_baseline();
    let _ = sampler.sample(t_fail + Duration::from_secs(141) + Duration::from_millis(200));
    assert_eq!(pdh_state.lock().unwrap().open_calls, 8);
}

#[test]
fn cpu_pdh_recovers_after_backoff_and_resumes_pdh_values() {
    let (pdh, pdh_state) = ScriptedCpuPdhProbe::new(
        Ok(()),
        Ok(CpuPdhSample {
            utility_percent: 64.0,
            performance_percent: Some(100.0),
            base_frequency_mhz: Some(4000.0),
        }),
    );
    {
        let mut s = pdh_state.lock().unwrap();
        // Initial open fails, immediate retry fails, then +2s retry succeeds!
        s.open_results
            .push_back(Err(ProbeError::Unavailable("boot fail".into())));
        s.open_results
            .push_back(Err(ProbeError::Unavailable("immediate retry fail".into())));
        s.open_results.push_back(Ok(()));
    }

    let probes = ProbeBundle::default()
        .with_memory(FixedMemoryProbe::ok(16_000, 8_000))
        .with_cpu_pdh(pdh);
    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();

    let t0 = Instant::now();
    // Immediate retry fails -> enters 2s backoff.
    assert_eq!(sampler.sample(t0).cpu, MetricValue::Unsupported);
    // +2s -> open succeeds and primes baseline -> Unsupported on warmup tick.
    assert_eq!(
        sampler.sample(t0 + Duration::from_secs(2)).cpu,
        MetricValue::Unsupported
    );
    // +3s -> live PDH value returned!
    let snap = sampler.sample(t0 + Duration::from_secs(3));
    assert_eq!(
        snap.cpu,
        MetricValue::Available(CpuMetrics {
            usage_percent: 64.0,
            frequency_ghz: MetricValue::Available(4.0),
        })
    );
}

#[test]
fn cpu_fallback_handles_counter_wrap_and_permission_denied_safely() {
    let (pdh, _) = ScriptedCpuPdhProbe::new(
        Err(ProbeError::PermissionRestricted),
        Err(ProbeError::PermissionRestricted),
    );
    let (fb, fb_state) = ScriptedCpuFallbackProbe::new(Ok(()));
    {
        let mut s = fb_state.lock().unwrap();
        s.times.push_back(Ok(SystemTimesSample {
            idle: 2000,
            kernel: 3000,
            user: 1000,
        }));
        // Counter wrap / backwards tick -> must return Unsupported (no underflow/NaN).
        s.times.push_back(Ok(SystemTimesSample {
            idle: 1000,
            kernel: 2500,
            user: 1000,
        }));
        // Next tick valid: delta_idle = 250, delta_kernel = 500, delta_user = 500 => 75%
        s.times.push_back(Ok(SystemTimesSample {
            idle: 1250,
            kernel: 3000,
            user: 1500,
        }));
        s.default_freq_mhz = Some(Err(ProbeError::PermissionRestricted));
    }

    let probes = ProbeBundle::default()
        .with_memory(FixedMemoryProbe::ok(16_000, 8_000))
        .with_cpu_pdh(pdh)
        .with_cpu_fallback(fb);
    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();

    let t0 = Instant::now();
    // Baseline tick
    assert_eq!(sampler.sample(t0).cpu, MetricValue::Unsupported);
    // Backwards counter -> Unsupported
    assert_eq!(
        sampler.sample(t0 + Duration::from_secs(1)).cpu,
        MetricValue::Unsupported
    );
    // Valid tick with CallNtPowerInformation access denied -> usage Available, freq PermissionRestricted
    let snap = sampler.sample(t0 + Duration::from_secs(2));
    assert_eq!(
        snap.cpu,
        MetricValue::Available(CpuMetrics {
            usage_percent: 75.0,
            frequency_ghz: MetricValue::PermissionRestricted,
        })
    );
}
