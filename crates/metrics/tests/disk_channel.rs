#[cfg(windows)]
#[test]
fn native_disk_channel_smoke_warms_up_and_resets_baseline() {
    use std::thread;
    use std::time::{Duration, Instant};

    use contracts::{MetricValue, MetricsSelection};
    use metrics::MetricsSampler;

    let mut sampler =
        MetricsSampler::new(MetricsSelection::default()).expect("native sampler setup");

    let first = sampler.sample(Instant::now());
    assert_eq!(first.disk, MetricValue::Unsupported);

    thread::sleep(Duration::from_millis(60));
    let second = sampler.sample(Instant::now());
    assert!(
        second.disk.is_available(),
        "expected live Windows PhysicalDisk(_Total) throughput after warmup, got {:?}",
        second.disk
    );

    sampler.reset_baseline();
    let after_reset = sampler.sample(Instant::now());
    assert_eq!(after_reset.disk, MetricValue::Unsupported);
}

#[cfg(feature = "test-support")]
mod scripted {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use contracts::{CpuMetrics, DiskMetrics, MemoryMetrics, MetricValue, MetricsSelection};
    use metrics::MetricsSampler;
    use metrics::test_support::{
        CpuPdhProbe, CpuPdhSample, DiskPdhProbe, DiskPdhSample, MemoryProbe, MemoryRawSample,
        ProbeBundle, ProbeError,
    };

    struct FixedMemoryProbe {
        total_bytes: u64,
        avail_bytes: u64,
    }

    impl MemoryProbe for FixedMemoryProbe {
        fn read_memory(&mut self) -> Result<MemoryRawSample, ProbeError> {
            Ok(MemoryRawSample {
                total_bytes: self.total_bytes,
                avail_bytes: self.avail_bytes,
            })
        }
    }

    struct HealthyCpuPdhProbe {
        sample: CpuPdhSample,
    }

    impl CpuPdhProbe for HealthyCpuPdhProbe {
        fn open(&mut self) -> Result<(), ProbeError> {
            Ok(())
        }

        fn close(&mut self) {}

        fn collect(&mut self) -> Result<CpuPdhSample, ProbeError> {
            Ok(self.sample)
        }
    }

    #[derive(Default)]
    struct DiskPdhScriptState {
        open_calls: usize,
        close_calls: usize,
        collect_calls: usize,
        open_results: VecDeque<Result<(), ProbeError>>,
        collect_results: VecDeque<Result<DiskPdhSample, ProbeError>>,
        default_open: Option<Result<(), ProbeError>>,
        default_collect: Option<Result<DiskPdhSample, ProbeError>>,
    }

    #[derive(Clone)]
    struct ScriptedDiskPdhProbe {
        state: Arc<Mutex<DiskPdhScriptState>>,
    }

    impl ScriptedDiskPdhProbe {
        fn new(
            default_open: Result<(), ProbeError>,
            default_collect: Result<DiskPdhSample, ProbeError>,
        ) -> (Self, Arc<Mutex<DiskPdhScriptState>>) {
            let state = Arc::new(Mutex::new(DiskPdhScriptState {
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

    impl DiskPdhProbe for ScriptedDiskPdhProbe {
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

        fn collect(&mut self) -> Result<DiskPdhSample, ProbeError> {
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

    #[test]
    fn disk_reports_aggregated_throughput_after_baseline_warmup() {
        let (disk_pdh, disk_state) = ScriptedDiskPdhProbe::new(
            Ok(()),
            Ok(DiskPdhSample {
                read_bytes_per_sec: 12_345_678.4,
                write_bytes_per_sec: 9_876_543.6,
            }),
        );
        {
            let mut s = disk_state.lock().unwrap();
            s.collect_results.push_back(Err(ProbeError::NeedsBaseline));
        }

        let probes = ProbeBundle::default().with_disk_pdh(disk_pdh);
        let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes)
            .expect("disk setup ok");

        let t0 = Instant::now();
        // First sample establishes differential baseline -> Unsupported.
        let s0 = sampler.sample(t0);
        assert_eq!(s0.disk, MetricValue::Unsupported);

        // Second sample after forward dt -> aggregated physical R/W bytes/sec.
        let s1 = sampler.sample(t0 + Duration::from_secs(1));
        assert_eq!(
            s1.disk,
            MetricValue::Available(DiskMetrics {
                read_bytes_per_sec: 12_345_678,
                write_bytes_per_sec: 9_876_544,
            })
        );
    }

    #[test]
    fn disk_pdh_retries_once_immediately_then_backs_off_2_5_15_60_without_affecting_cpu_or_memory()
    {
        let (disk_pdh, disk_state) = ScriptedDiskPdhProbe::new(
            Err(ProbeError::Unavailable("disk handle broken".into())),
            Err(ProbeError::Unavailable("disk collect failed".into())),
        );
        {
            let mut s = disk_state.lock().unwrap();
            // Initial open in new() succeeds, warmup collect succeeds, then collect fails.
            s.open_results.push_back(Ok(()));
            s.collect_results.push_back(Err(ProbeError::NeedsBaseline));
            s.collect_results
                .push_back(Err(ProbeError::Unavailable("handle invalidated".into())));
        }

        let probes = ProbeBundle::default()
            .with_memory(FixedMemoryProbe {
                total_bytes: 16_000,
                avail_bytes: 4_000,
            })
            .with_cpu_pdh(HealthyCpuPdhProbe {
                sample: CpuPdhSample {
                    utility_percent: 30.0,
                    performance_percent: Some(100.0),
                    base_frequency_mhz: Some(3500.0),
                },
            })
            .with_disk_pdh(disk_pdh);

        let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();
        assert_eq!(disk_state.lock().unwrap().open_calls, 1);

        let t0 = Instant::now();
        // Baseline tick: Disk warms up; Memory already Available.
        let s0 = sampler.sample(t0);
        assert_eq!(s0.disk, MetricValue::Unsupported);
        assert!(s0.memory.is_available());
        assert_eq!(disk_state.lock().unwrap().open_calls, 1);

        // t_fail: collect fails -> 1 immediate retry (open_calls = 2) -> fails -> 2s backoff.
        // CPU and Memory stay healthy and unaffected.
        let t_fail = t0 + Duration::from_secs(1);
        let s_fail = sampler.sample(t_fail);
        assert_eq!(s_fail.disk, MetricValue::Unsupported);
        assert_eq!(disk_state.lock().unwrap().open_calls, 2);
        assert_eq!(disk_state.lock().unwrap().close_calls, 1);
        assert_eq!(
            s_fail.memory,
            MetricValue::Available(MemoryMetrics {
                usage_percent: 75.0,
                used_bytes: 12_000,
                total_bytes: 16_000,
            })
        );
        assert_eq!(
            s_fail.cpu,
            MetricValue::Available(CpuMetrics {
                usage_percent: 30.0,
                frequency_ghz: MetricValue::Available(3.5),
            })
        );

        // t_fail + 1s (< 2s): still in 2s backoff; no new open() call.
        let s_b1 = sampler.sample(t_fail + Duration::from_secs(1));
        assert_eq!(s_b1.disk, MetricValue::Unsupported);
        assert!(s_b1.cpu.is_available());
        assert!(s_b1.memory.is_available());
        assert_eq!(disk_state.lock().unwrap().open_calls, 2);

        // t_fail + 2s: 2s elapsed -> retry (open_calls = 3), fails -> +5s (t_fail + 7s).
        let _ = sampler.sample(t_fail + Duration::from_secs(2));
        assert_eq!(disk_state.lock().unwrap().open_calls, 3);

        // t_fail + 6s (< 7s): still in 5s backoff.
        let _ = sampler.sample(t_fail + Duration::from_secs(6));
        assert_eq!(disk_state.lock().unwrap().open_calls, 3);

        // t_fail + 7s: 5s elapsed -> retry (open_calls = 4), fails -> +15s (t_fail + 22s).
        let _ = sampler.sample(t_fail + Duration::from_secs(7));
        assert_eq!(disk_state.lock().unwrap().open_calls, 4);

        // t_fail + 21s (< 22s): still in 15s backoff.
        let _ = sampler.sample(t_fail + Duration::from_secs(21));
        assert_eq!(disk_state.lock().unwrap().open_calls, 4);

        // t_fail + 22s: 15s elapsed -> retry (open_calls = 5), fails -> +60s (t_fail + 82s).
        let _ = sampler.sample(t_fail + Duration::from_secs(22));
        assert_eq!(disk_state.lock().unwrap().open_calls, 5);

        // t_fail + 81s (< 82s): still in 60s backoff.
        let _ = sampler.sample(t_fail + Duration::from_secs(81));
        assert_eq!(disk_state.lock().unwrap().open_calls, 5);

        // t_fail + 82s: 60s elapsed -> retry (open_calls = 6), fails -> capped at +60s (t_fail + 142s).
        let _ = sampler.sample(t_fail + Duration::from_secs(82));
        assert_eq!(disk_state.lock().unwrap().open_calls, 6);

        // t_fail + 141s (< 142s): still capped at 60s.
        let _ = sampler.sample(t_fail + Duration::from_secs(141));
        assert_eq!(disk_state.lock().unwrap().open_calls, 6);

        // refresh_devices() clears the 60s backoff timer so the next sample retries immediately.
        sampler.refresh_devices();
        let s_refresh =
            sampler.sample(t_fail + Duration::from_secs(141) + Duration::from_millis(100));
        assert_eq!(disk_state.lock().unwrap().open_calls, 7);
        assert_eq!(s_refresh.disk, MetricValue::Unsupported);
        assert!(s_refresh.cpu.is_available());
        assert!(s_refresh.memory.is_available());
    }

    #[test]
    fn disk_pdh_recovers_after_backoff_and_warms_up_baseline_before_reporting() {
        let (disk_pdh, disk_state) = ScriptedDiskPdhProbe::new(
            Ok(()),
            Ok(DiskPdhSample {
                read_bytes_per_sec: 4_096_000.0,
                write_bytes_per_sec: 2_048_000.0,
            }),
        );
        {
            let mut s = disk_state.lock().unwrap();
            // Initial open in new() fails, immediate retry fails, +2s retry succeeds.
            s.open_results
                .push_back(Err(ProbeError::Unavailable("boot fail".into())));
            s.open_results
                .push_back(Err(ProbeError::Unavailable("immediate retry fail".into())));
            s.open_results.push_back(Ok(()));
        }

        let probes = ProbeBundle::default()
            .with_memory(FixedMemoryProbe {
                total_bytes: 16_000,
                avail_bytes: 8_000,
            })
            .with_disk_pdh(disk_pdh);
        let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();

        let t0 = Instant::now();
        // First tick: immediate retry fails -> enters 2s backoff.
        assert_eq!(sampler.sample(t0).disk, MetricValue::Unsupported);
        // +2s: open succeeds and primes baseline -> Unsupported on warmup tick.
        assert_eq!(
            sampler.sample(t0 + Duration::from_secs(2)).disk,
            MetricValue::Unsupported
        );
        // +3s: live Disk throughput returned.
        assert_eq!(
            sampler.sample(t0 + Duration::from_secs(3)).disk,
            MetricValue::Available(DiskMetrics {
                read_bytes_per_sec: 4_096_000,
                write_bytes_per_sec: 2_048_000,
            })
        );
    }

    #[test]
    fn disk_maps_access_denied_to_permission_restricted_and_missing_counter_to_unsupported() {
        let t0 = Instant::now();

        // Case 1: Explicit PDH access-denied -> PermissionRestricted while CPU/Memory stay Available.
        let (denied_disk, _) = ScriptedDiskPdhProbe::new(
            Err(ProbeError::PermissionRestricted),
            Err(ProbeError::PermissionRestricted),
        );
        let probes_denied = ProbeBundle::default()
            .with_memory(FixedMemoryProbe {
                total_bytes: 16_000,
                avail_bytes: 8_000,
            })
            .with_cpu_pdh(HealthyCpuPdhProbe {
                sample: CpuPdhSample {
                    utility_percent: 22.0,
                    performance_percent: Some(100.0),
                    base_frequency_mhz: Some(3000.0),
                },
            })
            .with_disk_pdh(denied_disk);

        let mut sampler =
            MetricsSampler::with_probes(MetricsSelection::default(), probes_denied).unwrap();
        let s0 = sampler.sample(t0);
        assert_eq!(s0.disk, MetricValue::PermissionRestricted);
        assert!(s0.memory.is_available());

        let s1 = sampler.sample(t0 + Duration::from_secs(1));
        assert_eq!(s1.disk, MetricValue::PermissionRestricted);
        assert!(s1.cpu.is_available());
        assert!(s1.memory.is_available());

        // Case 2: Missing counter (Unavailable) -> Unsupported during failure and backoff.
        let (missing_disk, _) = ScriptedDiskPdhProbe::new(
            Err(ProbeError::Unavailable(
                "PDH_CSTATUS_NO_COUNTER (0xC0000BB9)".into(),
            )),
            Err(ProbeError::Unavailable("not open".into())),
        );
        let probes_missing = ProbeBundle::default()
            .with_memory(FixedMemoryProbe {
                total_bytes: 16_000,
                avail_bytes: 8_000,
            })
            .with_disk_pdh(missing_disk);

        let mut sampler =
            MetricsSampler::with_probes(MetricsSelection::default(), probes_missing).unwrap();
        assert_eq!(sampler.sample(t0).disk, MetricValue::Unsupported);
        assert_eq!(
            sampler.sample(t0 + Duration::from_secs(1)).disk,
            MetricValue::Unsupported
        );
    }

    #[test]
    fn disk_reset_baseline_suppresses_next_sample_and_clears_active_backoff() {
        // Part A: Healthy Disk + reset_baseline() + zero/backwards dt.
        let (disk_pdh, _) = ScriptedDiskPdhProbe::new(
            Ok(()),
            Ok(DiskPdhSample {
                read_bytes_per_sec: 1_000_000.0,
                write_bytes_per_sec: 500_000.0,
            }),
        );
        let probes = ProbeBundle::default()
            .with_memory(FixedMemoryProbe {
                total_bytes: 16_000,
                avail_bytes: 8_000,
            })
            .with_disk_pdh(disk_pdh);
        let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();

        let t0 = Instant::now();
        assert_eq!(sampler.sample(t0).disk, MetricValue::Unsupported);

        let t1 = t0 + Duration::from_secs(1);
        assert!(sampler.sample(t1).disk.is_available());

        // Zero dt -> Unsupported.
        assert_eq!(sampler.sample(t1).disk, MetricValue::Unsupported);

        // Backwards timestamp -> Unsupported.
        assert_eq!(sampler.sample(t0).disk, MetricValue::Unsupported);

        // Forward tick resumes.
        let t2 = t1 + Duration::from_secs(1);
        assert!(sampler.sample(t2).disk.is_available());

        // reset_baseline() -> next sample Unsupported, subsequent sample resumes.
        sampler.reset_baseline();
        let t3 = t2 + Duration::from_secs(1);
        let s3 = sampler.sample(t3);
        assert_eq!(s3.disk, MetricValue::Unsupported);
        assert!(s3.memory.is_available());

        let t4 = t3 + Duration::from_secs(1);
        assert_eq!(
            sampler.sample(t4).disk,
            MetricValue::Available(DiskMetrics {
                read_bytes_per_sec: 1_000_000,
                write_bytes_per_sec: 500_000,
            })
        );

        // Part B: Active Disk backoff cleared immediately by reset_baseline().
        let (backoff_disk, backoff_state) = ScriptedDiskPdhProbe::new(
            Ok(()),
            Ok(DiskPdhSample {
                read_bytes_per_sec: 2_000_000.0,
                write_bytes_per_sec: 3_000_000.0,
            }),
        );
        {
            let mut s = backoff_state.lock().unwrap();
            s.open_results
                .push_back(Err(ProbeError::Unavailable("initial fail".into())));
            s.open_results
                .push_back(Err(ProbeError::Unavailable("first retry fail".into())));
            // Next open() after reset_baseline() succeeds.
            s.open_results.push_back(Ok(()));
        }

        let probes_backoff = ProbeBundle::default()
            .with_memory(FixedMemoryProbe {
                total_bytes: 16_000,
                avail_bytes: 8_000,
            })
            .with_disk_pdh(backoff_disk);
        let mut sampler =
            MetricsSampler::with_probes(MetricsSelection::default(), probes_backoff).unwrap();

        // First sample fails immediate retry -> enters 2s backoff (open_calls == 2).
        assert_eq!(sampler.sample(t0).disk, MetricValue::Unsupported);
        assert_eq!(backoff_state.lock().unwrap().open_calls, 2);

        // 500ms later (< 2s), reset_baseline() clears backoff so sample retries immediately.
        sampler.reset_baseline();
        let s_recovered_warmup = sampler.sample(t0 + Duration::from_millis(500));
        assert_eq!(backoff_state.lock().unwrap().open_calls, 3);
        assert_eq!(s_recovered_warmup.disk, MetricValue::Unsupported);

        // Next forward tick reports live readings.
        let s_recovered_live = sampler.sample(t0 + Duration::from_millis(1500));
        assert_eq!(
            s_recovered_live.disk,
            MetricValue::Available(DiskMetrics {
                read_bytes_per_sec: 2_000_000,
                write_bytes_per_sec: 3_000_000,
            })
        );
    }

    #[test]
    fn disk_sanitizes_nan_inf_negative_and_negative_denominator_statuses() {
        let (disk_pdh, disk_state) = ScriptedDiskPdhProbe::new(
            Ok(()),
            Ok(DiskPdhSample {
                read_bytes_per_sec: 0.0,
                write_bytes_per_sec: 0.0,
            }),
        );
        {
            let mut s = disk_state.lock().unwrap();
            // Tick 0: warmup
            s.collect_results.push_back(Err(ProbeError::NeedsBaseline));
            // Tick 1: NaN read -> Unsupported
            s.collect_results.push_back(Ok(DiskPdhSample {
                read_bytes_per_sec: f64::NAN,
                write_bytes_per_sec: 100.0,
            }));
            // Tick 2: +Inf write -> Unsupported
            s.collect_results.push_back(Ok(DiskPdhSample {
                read_bytes_per_sec: 100.0,
                write_bytes_per_sec: f64::INFINITY,
            }));
            // Tick 3: -Inf read -> Unsupported
            s.collect_results.push_back(Ok(DiskPdhSample {
                read_bytes_per_sec: f64::NEG_INFINITY,
                write_bytes_per_sec: 100.0,
            }));
            // Tick 4: negative read -> Unsupported
            s.collect_results.push_back(Ok(DiskPdhSample {
                read_bytes_per_sec: -1.0,
                write_bytes_per_sec: 100.0,
            }));
            // Tick 5: negative write -> Unsupported
            s.collect_results.push_back(Ok(DiskPdhSample {
                read_bytes_per_sec: 100.0,
                write_bytes_per_sec: -0.01,
            }));
            // Tick 6: negative-denominator PDH status (mapped to NeedsBaseline) -> Unsupported without closing query
            s.collect_results.push_back(Err(ProbeError::NeedsBaseline));
            // Tick 7: idle zero / -0.0 -> Available(0, 0)
            s.collect_results.push_back(Ok(DiskPdhSample {
                read_bytes_per_sec: -0.0,
                write_bytes_per_sec: 0.0,
            }));
        }

        let probes = ProbeBundle::default().with_disk_pdh(disk_pdh);
        let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();

        let t0 = Instant::now();
        for step in 0..=6u64 {
            let snap = sampler.sample(t0 + Duration::from_secs(step));
            assert_eq!(
                snap.disk,
                MetricValue::Unsupported,
                "tick {step} must not leak invalid or negative DiskMetrics"
            );
        }

        // Query was never closed or rebuilt for NeedsBaseline / sanitization rejections.
        assert_eq!(disk_state.lock().unwrap().close_calls, 0);
        assert_eq!(disk_state.lock().unwrap().open_calls, 1);

        // Tick 7: valid zero throughput resumes cleanly.
        let snap7 = sampler.sample(t0 + Duration::from_secs(7));
        assert_eq!(
            snap7.disk,
            MetricValue::Available(DiskMetrics {
                read_bytes_per_sec: 0,
                write_bytes_per_sec: 0,
            })
        );
    }
}
