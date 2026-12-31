//! Black-box module acceptance suite for `metrics` (Module Spec #13 / #25).
//!
//! Exercises `metrics` strictly through its public entrypoint (`crates/metrics/src/lib.rs`)
//! against `C-01@v1` and `C-05@v1`:
//! - Default-feature tests verify the exact `C-01@v1` public surface without `test-support`.
//! - `test-support` tests verify 5-channel simultaneous isolation, independent PDH backoff
//!   reset after recovery, all-channel `reset_baseline()` and clock anomaly safety,
//!   partial setup vs. `ChannelSetupFailed`, and `C-05@v1` boundary inputs.

use std::error::Error;
use std::thread;
use std::time::{Duration, Instant};

use contracts::{MetricSnapshot, MetricValue, MetricsSelection};
use metrics::{MetricsInitError, MetricsSampler};

fn assert_snapshot_numerically_safe(snap: &MetricSnapshot) {
    if let MetricValue::Available(cpu) = &snap.cpu {
        assert!(cpu.usage_percent.is_finite());
        assert!((0.0..=100.0).contains(&cpu.usage_percent));
        if let MetricValue::Available(freq) = cpu.frequency_ghz {
            assert!(freq.is_finite() && freq >= 0.0);
        }
    }
    if let MetricValue::Available(mem) = &snap.memory {
        assert!(mem.usage_percent.is_finite());
        assert!((0.0..=100.0).contains(&mem.usage_percent));
        assert!(mem.used_bytes <= mem.total_bytes);
    }
    if let MetricValue::Available(gpu) = &snap.gpu {
        if let MetricValue::Available(pct) = gpu.usage_percent {
            assert!(pct.is_finite());
            assert!((0.0..=100.0).contains(&pct));
        }
        if let MetricValue::Available(temp) = gpu.temperature_celsius {
            assert!(temp.is_finite());
        }
    }
}

#[test]
fn c01_v1_error_type_implements_debug_display_and_std_error() {
    let err = MetricsInitError::ChannelSetupFailed("synthetic failure".into());
    let display = format!("{err}");
    let debug = format!("{err:?}");
    assert!(display.contains("synthetic failure"));
    assert!(debug.contains("ChannelSetupFailed"));
    let std_err: &dyn Error = &err;
    assert!(std_err.source().is_none());
}

#[cfg(windows)]
#[test]
fn c01_v1_default_feature_five_channel_live_smoke() {
    let selection = MetricsSelection::default();
    let mut sampler = MetricsSampler::new(selection.clone())
        .expect("native MetricsSampler::new should succeed on Windows");

    let t0 = Instant::now();
    let s0 = sampler.sample(t0);
    assert_snapshot_numerically_safe(&s0);

    // Instantaneous Memory is available immediately; differential channels warm up first.
    assert!(s0.memory.is_available());
    assert_eq!(s0.cpu, MetricValue::Unsupported);
    assert_eq!(s0.disk, MetricValue::Unsupported);
    assert_eq!(s0.network, MetricValue::Unsupported);

    thread::sleep(Duration::from_millis(60));
    let s1 = sampler.sample(Instant::now());
    assert_snapshot_numerically_safe(&s1);
    assert!(s1.memory.is_available());
    assert!(s1.cpu.is_available());
    assert!(s1.disk.is_available());
    assert!(s1.network.is_available());

    sampler.update_selection(selection);
    sampler.refresh_devices();
    sampler.reset_baseline();

    let s2 = sampler.sample(Instant::now());
    assert_snapshot_numerically_safe(&s2);
    assert!(s2.memory.is_available());
    assert_eq!(s2.cpu, MetricValue::Unsupported);
    assert_eq!(s2.disk, MetricValue::Unsupported);
    assert_eq!(s2.network, MetricValue::Unsupported);
    if let MetricValue::Available(gpu) = &s2.gpu {
        assert_eq!(gpu.usage_percent, MetricValue::Unsupported);
    }
}

#[cfg(feature = "test-support")]
mod acceptance {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use contracts::{
        CpuMetrics, DiskMetrics, GpuMetrics, MemoryMetrics, MetricValue, MetricsSelection,
        NetworkMetrics,
    };
    use metrics::test_support::{
        CpuFallbackProbe, CpuPdhProbe, CpuPdhSample, DiskPdhProbe, DiskPdhSample, GpuAdapterInfo,
        GpuDiscoveryProbe, GpuEngineEntry, GpuLuid, GpuMemoryEntry, GpuPdhProbe, GpuPdhSample,
        GpuPowerState, GpuPowerStateProbe, MemoryProbe, MemoryRawSample, NetworkProbe, NvmlBackend,
        NvmlLoadError, ProbeBundle, ProbeError, RawNetworkInterface, SystemTimesSample,
    };
    use metrics::{MetricsInitError, MetricsSampler};

    use super::assert_snapshot_numerically_safe;

    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB: u64 = 1024 * 1024;

    // -----------------------------------------------------------------------
    // Minimal contract-faithful probe doubles for 5-channel harness
    // -----------------------------------------------------------------------

    #[derive(Clone)]
    struct FixedMemory {
        setup: Result<(), ProbeError>,
        sample: Result<MemoryRawSample, ProbeError>,
    }

    impl FixedMemory {
        fn healthy() -> Self {
            Self {
                setup: Ok(()),
                sample: Ok(MemoryRawSample {
                    total_bytes: 32 * GIB,
                    avail_bytes: 16 * GIB,
                }),
            }
        }
    }

    impl MemoryProbe for FixedMemory {
        fn check_setup(&mut self) -> Result<(), ProbeError> {
            self.setup.clone()
        }

        fn read_memory(&mut self) -> Result<MemoryRawSample, ProbeError> {
            self.sample.clone()
        }
    }

    #[derive(Clone)]
    struct FixedCpuPdh {
        open: Result<(), ProbeError>,
        sample: Result<CpuPdhSample, ProbeError>,
    }

    impl FixedCpuPdh {
        fn healthy() -> Self {
            Self {
                open: Ok(()),
                sample: Ok(CpuPdhSample {
                    utility_percent: 40.0,
                    performance_percent: Some(100.0),
                    base_frequency_mhz: Some(3600.0),
                }),
            }
        }
    }

    impl CpuPdhProbe for FixedCpuPdh {
        fn open(&mut self) -> Result<(), ProbeError> {
            self.open.clone()
        }

        fn close(&mut self) {}

        fn collect(&mut self) -> Result<CpuPdhSample, ProbeError> {
            self.sample.clone()
        }
    }

    struct FixedCpuFallback {
        setup: Result<(), ProbeError>,
    }

    impl CpuFallbackProbe for FixedCpuFallback {
        fn check_setup(&mut self) -> Result<(), ProbeError> {
            self.setup.clone()
        }

        fn read_system_times(&mut self) -> Result<SystemTimesSample, ProbeError> {
            Err(ProbeError::Unavailable("not used".into()))
        }

        fn read_frequency_mhz(&mut self) -> Result<f64, ProbeError> {
            Err(ProbeError::Unavailable("not used".into()))
        }
    }

    #[derive(Default)]
    struct ScriptedDiskState {
        open_calls: usize,
        open_results: VecDeque<Result<(), ProbeError>>,
        collect_results: VecDeque<Result<DiskPdhSample, ProbeError>>,
        default_open: Option<Result<(), ProbeError>>,
        default_collect: Option<Result<DiskPdhSample, ProbeError>>,
    }

    #[derive(Clone)]
    struct ScriptedDiskPdh {
        state: Arc<Mutex<ScriptedDiskState>>,
    }

    impl ScriptedDiskPdh {
        fn healthy() -> (Self, Arc<Mutex<ScriptedDiskState>>) {
            Self::new(
                Ok(()),
                Ok(DiskPdhSample {
                    read_bytes_per_sec: 1_500_000.0,
                    write_bytes_per_sec: 750_000.0,
                }),
            )
        }

        fn new(
            default_open: Result<(), ProbeError>,
            default_collect: Result<DiskPdhSample, ProbeError>,
        ) -> (Self, Arc<Mutex<ScriptedDiskState>>) {
            let state = Arc::new(Mutex::new(ScriptedDiskState {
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

    impl DiskPdhProbe for ScriptedDiskPdh {
        fn open(&mut self) -> Result<(), ProbeError> {
            let mut s = self.state.lock().unwrap();
            s.open_calls += 1;
            s.open_results
                .pop_front()
                .unwrap_or_else(|| s.default_open.clone().unwrap())
        }

        fn close(&mut self) {}

        fn collect(&mut self) -> Result<DiskPdhSample, ProbeError> {
            let mut s = self.state.lock().unwrap();
            s.collect_results
                .pop_front()
                .unwrap_or_else(|| s.default_collect.clone().unwrap())
        }
    }

    type GpuDiscoveryState = Arc<Mutex<Result<Vec<GpuAdapterInfo>, ProbeError>>>;

    #[derive(Clone)]
    struct DynamicGpuDiscovery {
        adapters: GpuDiscoveryState,
    }

    impl DynamicGpuDiscovery {
        fn new(adapters: Result<Vec<GpuAdapterInfo>, ProbeError>) -> (Self, GpuDiscoveryState) {
            let state = Arc::new(Mutex::new(adapters));
            (
                Self {
                    adapters: Arc::clone(&state),
                },
                state,
            )
        }
    }

    impl GpuDiscoveryProbe for DynamicGpuDiscovery {
        fn enumerate_adapters(&mut self) -> Result<Vec<GpuAdapterInfo>, ProbeError> {
            self.adapters.lock().unwrap().clone()
        }
    }

    struct FixedGpuPdh {
        open: Result<(), ProbeError>,
        sample: Result<GpuPdhSample, ProbeError>,
    }

    impl GpuPdhProbe for FixedGpuPdh {
        fn open(&mut self) -> Result<(), ProbeError> {
            self.open.clone()
        }

        fn close(&mut self) {}

        fn collect(&mut self) -> Result<GpuPdhSample, ProbeError> {
            self.sample.clone()
        }
    }

    struct FixedPowerState(Result<GpuPowerState, ProbeError>);

    impl GpuPowerStateProbe for FixedPowerState {
        fn query_power_state(
            &mut self,
            _pnp_instance_id: &str,
        ) -> Result<GpuPowerState, ProbeError> {
            self.0.clone()
        }
    }

    struct FixedNvml {
        result: Result<f32, ProbeError>,
    }

    impl NvmlBackend for FixedNvml {
        fn load_and_init(&mut self) -> Result<(), NvmlLoadError> {
            Ok(())
        }

        fn read_temperature_by_pci_bdf(&mut self, _pci_bdf: &str) -> Result<f32, ProbeError> {
            self.result.clone()
        }
    }

    struct AdvancingNetwork {
        setup: Result<(), ProbeError>,
        snapshots: VecDeque<Result<Vec<RawNetworkInterface>, ProbeError>>,
        step: u64,
        nic_id: String,
    }

    impl AdvancingNetwork {
        fn healthy(nic_id: &str) -> Self {
            Self {
                setup: Ok(()),
                snapshots: VecDeque::new(),
                step: 0,
                nic_id: nic_id.to_string(),
            }
        }

        fn scripted(
            setup: Result<(), ProbeError>,
            snapshots: Vec<Result<Vec<RawNetworkInterface>, ProbeError>>,
        ) -> Self {
            Self {
                setup,
                snapshots: snapshots.into(),
                step: 0,
                nic_id: "11111111-1111-1111-1111-111111111111".into(),
            }
        }
    }

    impl NetworkProbe for AdvancingNetwork {
        fn check_setup(&mut self) -> Result<(), ProbeError> {
            self.setup.clone()
        }

        fn read_interfaces(&mut self) -> Result<Vec<RawNetworkInterface>, ProbeError> {
            if let Some(next) = self.snapshots.pop_front() {
                return next;
            }
            self.step += 1;
            Ok(vec![RawNetworkInterface {
                interface_guid: self.nic_id.clone(),
                name: "Ethernet".into(),
                is_loopback: false,
                is_hardware: true,
                is_filter: false,
                is_oper_up: true,
                in_octets: 10_000 + self.step * 2_000,
                out_octets: 5_000 + self.step * 1_000,
            }])
        }
    }

    fn healthy_gpu_adapter() -> GpuAdapterInfo {
        GpuAdapterInfo {
            name: "NVIDIA GeForce RTX 4080".into(),
            luid: GpuLuid { high: 0, low: 0x10 },
            vendor_id: 0x10DE,
            device_id: 0x2704,
            subsys_id: 0,
            revision: 1,
            dedicated_vram_bytes: 16 * GIB,
            is_software: false,
            pnp_instance_id: Some(r"PCI\VEN_10DE&DEV_2704\1".into()),
            pci_bus: Some(1),
            pci_bdf: Some("0000:01:00.0".into()),
        }
    }

    fn healthy_gpu_pdh() -> FixedGpuPdh {
        let luid = GpuLuid { high: 0, low: 0x10 };
        FixedGpuPdh {
            open: Ok(()),
            sample: Ok(GpuPdhSample {
                engine_entries: vec![GpuEngineEntry {
                    luid,
                    engine_type: "3D".into(),
                    utilization_percent: 55.0,
                }],
                memory_entries: vec![GpuMemoryEntry {
                    luid,
                    dedicated_used_bytes: 4 * GIB,
                }],
                ..Default::default()
            }),
        }
    }

    fn healthy_five_channel_bundle_with_nvml(nvml: FixedNvml) -> ProbeBundle {
        let (disk, _) = ScriptedDiskPdh::healthy();
        let (gpu_disc, _) = DynamicGpuDiscovery::new(Ok(vec![healthy_gpu_adapter()]));
        ProbeBundle::default()
            .with_memory(FixedMemory::healthy())
            .with_cpu_pdh(FixedCpuPdh::healthy())
            .with_gpu_discovery(gpu_disc)
            .with_gpu_pdh(healthy_gpu_pdh())
            .with_gpu_power_state(FixedPowerState(Ok(GpuPowerState::D0)))
            .with_nvml_backend(nvml)
            .with_disk_pdh(disk)
            .with_network(AdvancingNetwork::healthy(
                "11111111-1111-1111-1111-111111111111",
            ))
    }

    fn healthy_five_channel_bundle() -> ProbeBundle {
        healthy_five_channel_bundle_with_nvml(FixedNvml { result: Ok(62.0) })
    }

    // -----------------------------------------------------------------------
    // 1. All 5 channels active simultaneously + systematic 1-of-5 isolation
    // -----------------------------------------------------------------------

    #[test]
    fn all_five_channels_run_simultaneously_and_isolate_single_channel_faults() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(1);

        // Baseline: all 5 channels healthy.
        let mut healthy =
            MetricsSampler::with_probes(MetricsSelection::default(), healthy_five_channel_bundle())
                .expect("all 5 channels healthy");
        let _ = healthy.sample(t0);
        let s1 = healthy.sample(t1);
        assert_snapshot_numerically_safe(&s1);
        assert_eq!(
            s1.memory,
            MetricValue::Available(MemoryMetrics {
                usage_percent: 50.0,
                used_bytes: 16 * GIB,
                total_bytes: 32 * GIB,
            })
        );
        assert_eq!(
            s1.cpu,
            MetricValue::Available(CpuMetrics {
                usage_percent: 40.0,
                frequency_ghz: MetricValue::Available(3.6),
            })
        );
        assert_eq!(
            s1.gpu,
            MetricValue::Available(GpuMetrics {
                active_gpu_id: Some(r"PCI\VEN_10DE&DEV_2704\1".into()),
                active_gpu_name: Some("NVIDIA GeForce RTX 4080".into()),
                usage_percent: MetricValue::Available(55.0),
                vram_used_bytes: MetricValue::Available(4 * GIB),
                vram_total_bytes: MetricValue::Available(16 * GIB),
                temperature_celsius: MetricValue::Available(62.0),
            })
        );
        assert_eq!(
            s1.disk,
            MetricValue::Available(DiskMetrics {
                read_bytes_per_sec: 1_500_000,
                write_bytes_per_sec: 750_000,
            })
        );
        assert_eq!(
            s1.network,
            MetricValue::Available(NetworkMetrics {
                download_bytes_per_sec: 2_000,
                upload_bytes_per_sec: 1_000,
            })
        );

        // Fault each of the 5 channels individually with Unavailable and PermissionRestricted.
        for (err, expected_mem, expected_cpu, expected_gpu, expected_disk, expected_net) in [
            (
                ProbeError::Unavailable("channel down".into()),
                MetricValue::Unsupported,
                MetricValue::Unsupported,
                MetricValue::Unsupported,
                MetricValue::Unsupported,
                MetricValue::Unsupported,
            ),
            (
                ProbeError::PermissionRestricted,
                MetricValue::PermissionRestricted,
                MetricValue::PermissionRestricted,
                MetricValue::PermissionRestricted,
                MetricValue::PermissionRestricted,
                MetricValue::PermissionRestricted,
            ),
        ] {
            // 1) Memory faulted -> CPU, GPU, Disk, Network stay Available.
            let mut s = MetricsSampler::with_probes(
                MetricsSelection::default(),
                healthy_five_channel_bundle().with_memory(FixedMemory {
                    setup: Err(err.clone()),
                    sample: Err(err.clone()),
                }),
            )
            .unwrap();
            let _ = s.sample(t0);
            let snap = s.sample(t1);
            assert_eq!(snap.memory, expected_mem);
            assert!(snap.cpu.is_available());
            assert!(snap.gpu.is_available());
            assert!(snap.disk.is_available());
            assert!(snap.network.is_available());

            // 2) CPU faulted -> Memory, GPU, Disk, Network stay Available.
            let mut s = MetricsSampler::with_probes(
                MetricsSelection::default(),
                healthy_five_channel_bundle().with_cpu_pdh(FixedCpuPdh {
                    open: Err(err.clone()),
                    sample: Err(err.clone()),
                }),
            )
            .unwrap();
            let _ = s.sample(t0);
            let snap = s.sample(t1);
            assert!(snap.memory.is_available());
            assert_eq!(snap.cpu, expected_cpu);
            assert!(snap.gpu.is_available());
            assert!(snap.disk.is_available());
            assert!(snap.network.is_available());

            // 3) GPU faulted -> Memory, CPU, Disk, Network stay Available.
            match &err {
                ProbeError::Unavailable(_) => {
                    let (bad_gpu_disc, _) = DynamicGpuDiscovery::new(Err(err.clone()));
                    let mut s = MetricsSampler::with_probes(
                        MetricsSelection::default(),
                        healthy_five_channel_bundle().with_gpu_discovery(bad_gpu_disc),
                    )
                    .unwrap();
                    let _ = s.sample(t0);
                    let snap = s.sample(t1);
                    assert!(snap.memory.is_available());
                    assert!(snap.cpu.is_available());
                    assert_eq!(snap.gpu, expected_gpu);
                    assert!(snap.disk.is_available());
                    assert!(snap.network.is_available());
                }
                ProbeError::PermissionRestricted => {
                    let mut s = MetricsSampler::with_probes(
                        MetricsSelection::default(),
                        healthy_five_channel_bundle_with_nvml(FixedNvml {
                            result: Err(ProbeError::PermissionRestricted),
                        })
                        .with_gpu_pdh(FixedGpuPdh {
                            open: Err(ProbeError::PermissionRestricted),
                            sample: Err(ProbeError::PermissionRestricted),
                        }),
                    )
                    .unwrap();
                    let _ = s.sample(t0);
                    let snap = s.sample(t1);
                    assert!(snap.memory.is_available());
                    assert!(snap.cpu.is_available());
                    let MetricValue::Available(gpu) = snap.gpu else {
                        panic!("expected Available GPU wrapper with PermissionRestricted fields");
                    };
                    assert_eq!(gpu.usage_percent, MetricValue::PermissionRestricted);
                    assert_eq!(gpu.vram_used_bytes, MetricValue::PermissionRestricted);
                    assert_eq!(gpu.temperature_celsius, MetricValue::PermissionRestricted);
                    assert!(snap.disk.is_available());
                    assert!(snap.network.is_available());
                }
                ProbeError::NeedsBaseline => unreachable!(),
            }

            // 4) Disk faulted -> Memory, CPU, GPU, Network stay Available.
            let (bad_disk, _) = ScriptedDiskPdh::new(Err(err.clone()), Err(err.clone()));
            let mut s = MetricsSampler::with_probes(
                MetricsSelection::default(),
                healthy_five_channel_bundle().with_disk_pdh(bad_disk),
            )
            .unwrap();
            let _ = s.sample(t0);
            let snap = s.sample(t1);
            assert!(snap.memory.is_available());
            assert!(snap.cpu.is_available());
            assert!(snap.gpu.is_available());
            assert_eq!(snap.disk, expected_disk);
            assert!(snap.network.is_available());

            // 5) Network faulted -> Memory, CPU, GPU, Disk stay Available.
            let mut s = MetricsSampler::with_probes(
                MetricsSelection::default(),
                healthy_five_channel_bundle().with_network(AdvancingNetwork::scripted(
                    Err(err.clone()),
                    vec![Err(err.clone()), Err(err.clone())],
                )),
            )
            .unwrap();
            let _ = s.sample(t0);
            let snap = s.sample(t1);
            assert!(snap.memory.is_available());
            assert!(snap.cpu.is_available());
            assert!(snap.gpu.is_available());
            assert!(snap.disk.is_available());
            assert_eq!(snap.network, expected_net);
        }
    }

    // -----------------------------------------------------------------------
    // 2. Declared error mode: ChannelSetupFailed iff all 5 channels fail setup
    // -----------------------------------------------------------------------

    #[test]
    fn each_individual_channel_alone_is_sufficient_for_setup_while_all_five_failing_errors() {
        let all_fail =
            MetricsSampler::with_probes(MetricsSelection::default(), ProbeBundle::default());
        assert!(matches!(
            all_fail,
            Err(MetricsInitError::ChannelSetupFailed(ref msg)) if !msg.is_empty()
        ));

        // Memory alone
        assert!(
            MetricsSampler::with_probes(
                MetricsSelection::default(),
                ProbeBundle::default().with_memory(FixedMemory::healthy()),
            )
            .is_ok()
        );
        // CPU PDH alone
        assert!(
            MetricsSampler::with_probes(
                MetricsSelection::default(),
                ProbeBundle::default().with_cpu_pdh(FixedCpuPdh::healthy()),
            )
            .is_ok()
        );
        // CPU fallback alone
        assert!(
            MetricsSampler::with_probes(
                MetricsSelection::default(),
                ProbeBundle::default().with_cpu_fallback(FixedCpuFallback { setup: Ok(()) }),
            )
            .is_ok()
        );
        // GPU discovery alone
        let (gpu_disc, _) = DynamicGpuDiscovery::new(Ok(vec![healthy_gpu_adapter()]));
        assert!(
            MetricsSampler::with_probes(
                MetricsSelection::default(),
                ProbeBundle::default().with_gpu_discovery(gpu_disc),
            )
            .is_ok()
        );
        // Disk PDH alone
        let (disk, _) = ScriptedDiskPdh::healthy();
        assert!(
            MetricsSampler::with_probes(
                MetricsSelection::default(),
                ProbeBundle::default().with_disk_pdh(disk),
            )
            .is_ok()
        );
        // Network alone
        assert!(
            MetricsSampler::with_probes(
                MetricsSelection::default(),
                ProbeBundle::default().with_network(AdvancingNetwork::healthy(
                    "11111111-1111-1111-1111-111111111111",
                )),
            )
            .is_ok()
        );
    }

    // -----------------------------------------------------------------------
    // 3. Independent PDH backoff + backoff reset after recovery
    // -----------------------------------------------------------------------

    #[test]
    fn pdh_backoff_does_not_stall_other_channels_and_resets_schedule_after_recovery() {
        let (disk, disk_state) = ScriptedDiskPdh::new(
            Err(ProbeError::Unavailable("open fail".into())),
            Err(ProbeError::Unavailable("collect fail".into())),
        );
        {
            let mut s = disk_state.lock().unwrap();
            // 1) Initial open succeeds, warmup succeeds, then collect fails.
            s.open_results.push_back(Ok(()));
            s.collect_results.push_back(Err(ProbeError::NeedsBaseline));
            s.collect_results
                .push_back(Err(ProbeError::Unavailable("handle lost".into())));
            // 2) Immediate retry fails -> 2s backoff; +2s retry fails -> 5s backoff; +5s retry SUCCEEDS!
            s.open_results
                .push_back(Err(ProbeError::Unavailable("immediate fail".into())));
            s.open_results
                .push_back(Err(ProbeError::Unavailable("2s fail".into())));
            s.open_results.push_back(Ok(()));
            // After +5s recovery: warmup collect succeeds, then live collect succeeds, then fails again!
            s.collect_results.push_back(Err(ProbeError::NeedsBaseline));
            s.collect_results.push_back(Ok(DiskPdhSample {
                read_bytes_per_sec: 500_000.0,
                write_bytes_per_sec: 250_000.0,
            }));
            s.collect_results
                .push_back(Err(ProbeError::Unavailable("second outage".into())));
        }

        let probes = healthy_five_channel_bundle().with_disk_pdh(disk);
        let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();

        let t0 = Instant::now();
        let _ = sampler.sample(t0);

        // t0 + 1s: Disk fails -> immediate retry (open_calls = 2) -> enters 2s backoff.
        // All other 4 channels remain Available!
        let t_fail1 = t0 + Duration::from_secs(1);
        let s = sampler.sample(t_fail1);
        assert_eq!(s.disk, MetricValue::Unsupported);
        assert!(s.memory.is_available());
        assert!(s.cpu.is_available());
        assert!(s.gpu.is_available());
        assert!(s.network.is_available());
        assert_eq!(disk_state.lock().unwrap().open_calls, 2);

        // t_fail1 + 2s: 2s retry fails (open_calls = 3) -> enters 5s backoff.
        let s = sampler.sample(t_fail1 + Duration::from_secs(2));
        assert_eq!(s.disk, MetricValue::Unsupported);
        assert!(s.cpu.is_available() && s.gpu.is_available() && s.network.is_available());
        assert_eq!(disk_state.lock().unwrap().open_calls, 3);

        // t_fail1 + 7s (+5s): retry succeeds (open_calls = 4) and warms up baseline.
        let s = sampler.sample(t_fail1 + Duration::from_secs(7));
        assert_eq!(s.disk, MetricValue::Unsupported);
        assert_eq!(disk_state.lock().unwrap().open_calls, 4);

        // t_fail1 + 8s: Disk produces live reading -> backoff state must be reset!
        let s = sampler.sample(t_fail1 + Duration::from_secs(8));
        assert_eq!(
            s.disk,
            MetricValue::Available(DiskMetrics {
                read_bytes_per_sec: 500_000,
                write_bytes_per_sec: 250_000,
            })
        );

        // t_fail1 + 9s: Second outage -> must do immediate retry (open_calls = 5) and start
        // fresh at 2s backoff (NOT 15s!).
        let t_fail2 = t_fail1 + Duration::from_secs(9);
        let _ = sampler.sample(t_fail2);
        assert_eq!(disk_state.lock().unwrap().open_calls, 5);

        // +1s (< 2s): still waiting
        let _ = sampler.sample(t_fail2 + Duration::from_secs(1));
        assert_eq!(disk_state.lock().unwrap().open_calls, 5);

        // +2s: retries at 2s, proving backoff reset after recovery!
        let _ = sampler.sample(t_fail2 + Duration::from_secs(2));
        assert_eq!(disk_state.lock().unwrap().open_calls, 6);
    }

    // -----------------------------------------------------------------------
    // 4. All-channel reset_baseline() & clock anomalies (zero/backwards dt)
    // -----------------------------------------------------------------------

    #[test]
    fn reset_baseline_and_clock_anomalies_across_all_five_channels() {
        let mut sampler =
            MetricsSampler::with_probes(MetricsSelection::default(), healthy_five_channel_bundle())
                .unwrap();

        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(1);
        let _ = sampler.sample(t0);
        let s1 = sampler.sample(t1);
        assert!(s1.memory.is_available());
        assert!(s1.cpu.is_available());
        assert!(s1.gpu.is_available());
        assert!(s1.disk.is_available());
        assert!(s1.network.is_available());

        // Zero dt and backwards Instant: differential channels return Unsupported,
        // instantaneous Memory stays Available, no NaN/Inf/panic.
        for bad_t in [t1, t0] {
            let snap = sampler.sample(bad_t);
            assert_snapshot_numerically_safe(&snap);
            assert!(snap.memory.is_available());
            assert_eq!(snap.cpu, MetricValue::Unsupported);
            assert_eq!(snap.disk, MetricValue::Unsupported);
            assert_eq!(snap.network, MetricValue::Unsupported);
            if let MetricValue::Available(gpu) = &snap.gpu {
                assert_eq!(gpu.usage_percent, MetricValue::Unsupported);
            }
        }

        // Next forward tick resumes all 5 channels cleanly.
        let t2 = t1 + Duration::from_secs(1);
        let s2 = sampler.sample(t2);
        assert_snapshot_numerically_safe(&s2);
        assert!(s2.cpu.is_available());
        assert!(s2.disk.is_available());
        assert!(s2.network.is_available());

        // reset_baseline() -> first post-reset tick suppresses all differential channels.
        sampler.reset_baseline();
        let t3 = t2 + Duration::from_secs(1);
        let s3 = sampler.sample(t3);
        assert_snapshot_numerically_safe(&s3);
        assert!(s3.memory.is_available());
        assert_eq!(s3.cpu, MetricValue::Unsupported);
        assert_eq!(s3.disk, MetricValue::Unsupported);
        assert_eq!(s3.network, MetricValue::Unsupported);
        if let MetricValue::Available(gpu) = &s3.gpu {
            assert_eq!(gpu.usage_percent, MetricValue::Unsupported);
        }

        // Second post-reset tick restores all 5 channels cleanly.
        let t4 = t3 + Duration::from_secs(1);
        let s4 = sampler.sample(t4);
        assert_snapshot_numerically_safe(&s4);
        assert!(s4.memory.is_available());
        assert!(s4.cpu.is_available());
        assert!(s4.disk.is_available());
        assert!(s4.network.is_available());
        if let MetricValue::Available(gpu) = &s4.gpu {
            assert!(gpu.usage_percent.is_available());
        }
    }

    // -----------------------------------------------------------------------
    // 5. Consumed contract C-05@v1 boundary inputs & numeric edge cases
    // -----------------------------------------------------------------------

    #[test]
    fn handles_empty_and_unknown_selection_ids_memory_avail_gt_total_and_zero_active_nics() {
        let (gpu_disc, gpu_state) = DynamicGpuDiscovery::new(Ok(vec![healthy_gpu_adapter()]));
        let (disk, _) = ScriptedDiskPdh::healthy();

        // Memory avail_bytes > total_bytes (malformed OS reading) must not underflow.
        let bad_mem = FixedMemory {
            setup: Ok(()),
            sample: Ok(MemoryRawSample {
                total_bytes: 16 * GIB,
                avail_bytes: 20 * GIB,
            }),
        };

        // Network with only virtual/loopback + one DOWN physical NIC, then huge counter jump on tiny dt.
        let net = AdvancingNetwork::scripted(
            Ok(()),
            vec![
                Ok(vec![
                    RawNetworkInterface {
                        interface_guid: "00000000-0000-0000-0000-000000000001".into(),
                        name: "Loopback".into(),
                        is_loopback: true,
                        is_hardware: true,
                        is_filter: false,
                        is_oper_up: true,
                        in_octets: 100,
                        out_octets: 100,
                    },
                    RawNetworkInterface {
                        interface_guid: "00000000-0000-0000-0000-000000000002".into(),
                        name: "VPN Tunnel".into(),
                        is_loopback: false,
                        is_hardware: false,
                        is_filter: false,
                        is_oper_up: true,
                        in_octets: 500,
                        out_octets: 500,
                    },
                    RawNetworkInterface {
                        interface_guid: "11111111-1111-1111-1111-111111111111".into(),
                        name: "Ethernet".into(),
                        is_loopback: false,
                        is_hardware: true,
                        is_filter: false,
                        is_oper_up: false,
                        in_octets: 1_000,
                        out_octets: 1_000,
                    },
                ]),
                Ok(vec![RawNetworkInterface {
                    interface_guid: "11111111-1111-1111-1111-111111111111".into(),
                    name: "Ethernet".into(),
                    is_loopback: false,
                    is_hardware: true,
                    is_filter: false,
                    is_oper_up: false,
                    in_octets: 2_000,
                    out_octets: 2_000,
                }]),
                Ok(vec![RawNetworkInterface {
                    interface_guid: "11111111-1111-1111-1111-111111111111".into(),
                    name: "Ethernet".into(),
                    is_loopback: false,
                    is_hardware: true,
                    is_filter: false,
                    is_oper_up: true,
                    in_octets: u64::MAX,
                    out_octets: u64::MAX,
                }]),
            ],
        );

        let probes = ProbeBundle::default()
            .with_memory(bad_mem)
            .with_cpu_pdh(FixedCpuPdh::healthy())
            .with_gpu_discovery(gpu_disc)
            .with_gpu_pdh(healthy_gpu_pdh())
            .with_disk_pdh(disk)
            .with_network(net);

        // Construct with empty-string selection IDs.
        let mut sampler = MetricsSampler::with_probes(
            MetricsSelection {
                gpu_id: Some(String::new()),
                nic_id: Some(String::new()),
            },
            probes,
        )
        .unwrap();

        let t0 = Instant::now();
        let s0 = sampler.sample(t0);
        assert_snapshot_numerically_safe(&s0);
        // Memory saturates cleanly to 0 used / 0% usage.
        assert_eq!(
            s0.memory,
            MetricValue::Available(MemoryMetrics {
                usage_percent: 0.0,
                used_bytes: 0,
                total_bytes: 16 * GIB,
            })
        );
        // GPU falls back to primary dGPU even with empty-string gpu_id.
        assert!(matches!(
            s0.gpu,
            MetricValue::Available(GpuMetrics {
                active_gpu_id: Some(ref id),
                ..
            }) if id == r"PCI\VEN_10DE&DEV_2704\1"
        ));
        // Only physical NIC appears in available_nics; locked empty nic_id -> Unsupported.
        assert_eq!(s0.available_nics.len(), 1);
        assert_eq!(s0.network, MetricValue::Unsupported);

        // Switch to default aggregate mode while the only physical NIC is DOWN -> Available(0, 0).
        sampler.update_selection(MetricsSelection::default());
        let s1 = sampler.sample(t0 + Duration::from_secs(1));
        assert_snapshot_numerically_safe(&s1);
        assert_eq!(
            s1.network,
            MetricValue::Available(NetworkMetrics {
                download_bytes_per_sec: 0,
                upload_bytes_per_sec: 0,
            })
        );

        // Extreme counter jump over 1 nanosecond -> saturates cleanly without panic/NaN/Inf.
        let s2 = sampler.sample(t0 + Duration::from_secs(1) + Duration::from_nanos(1));
        assert_snapshot_numerically_safe(&s2);
        assert!(s2.network.is_available());

        // All GPUs disappear on refresh_devices() -> GPU degrades to Unsupported while others stay OK.
        *gpu_state.lock().unwrap() = Ok(vec![]);
        sampler.refresh_devices();
        let s3 = sampler.sample(t0 + Duration::from_secs(2));
        assert_snapshot_numerically_safe(&s3);
        assert!(s3.available_gpus.is_empty());
        assert_eq!(s3.gpu, MetricValue::Unsupported);
        assert!(s3.memory.is_available());
        assert!(s3.cpu.is_available());
        assert!(s3.disk.is_available());
    }

    #[test]
    fn gpu_vram_used_and_total_stay_consistent_across_selection_switch() {
        let igpu = GpuAdapterInfo {
            name: "Intel UHD".into(),
            luid: GpuLuid { high: 0, low: 0x01 },
            vendor_id: 0x8086,
            device_id: 0x4680,
            subsys_id: 0,
            revision: 1,
            dedicated_vram_bytes: 512 * MIB,
            is_software: false,
            pnp_instance_id: Some(r"PCI\VEN_8086\0".into()),
            pci_bus: Some(0),
            pci_bdf: Some("0000:00:02.0".into()),
        };
        let dgpu = healthy_gpu_adapter();
        let (gpu_disc, _) = DynamicGpuDiscovery::new(Ok(vec![igpu, dgpu]));

        let probes = ProbeBundle::default()
            .with_gpu_discovery(gpu_disc)
            .with_gpu_pdh(healthy_gpu_pdh());
        let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();

        let t0 = Instant::now();
        let s0 = sampler.sample(t0);
        assert_eq!(s0.available_gpus.len(), 2);
        let MetricValue::Available(g0) = s0.gpu else {
            panic!("expected Available");
        };
        assert_eq!(
            g0.active_gpu_id.as_deref(),
            Some(r"PCI\VEN_10DE&DEV_2704\1")
        );

        // Unknown manual ID falls back to primary dGPU.
        sampler.update_selection(MetricsSelection {
            gpu_id: Some("NON-EXISTENT-GPU".into()),
            nic_id: None,
        });
        let MetricValue::Available(g1) = sampler.sample(t0 + Duration::from_secs(1)).gpu else {
            panic!("expected Available");
        };
        assert_eq!(
            g1.active_gpu_id.as_deref(),
            Some(r"PCI\VEN_10DE&DEV_2704\1")
        );

        // Valid manual ID switches to iGPU.
        sampler.update_selection(MetricsSelection {
            gpu_id: Some(r"PCI\VEN_8086\0".into()),
            nic_id: None,
        });
        let MetricValue::Available(g2) = sampler.sample(t0 + Duration::from_secs(2)).gpu else {
            panic!("expected Available");
        };
        assert_eq!(g2.active_gpu_id.as_deref(), Some(r"PCI\VEN_8086\0"));
        assert_eq!(g2.vram_total_bytes, MetricValue::Available(512 * MIB));
    }

    #[derive(Default)]
    struct ScriptedCpuPdhState {
        open_calls: usize,
        close_calls: usize,
        open_results: VecDeque<Result<(), ProbeError>>,
        collect_results: VecDeque<Result<CpuPdhSample, ProbeError>>,
        default_open: Option<Result<(), ProbeError>>,
        default_collect: Option<Result<CpuPdhSample, ProbeError>>,
    }

    #[derive(Clone)]
    struct ScriptedCpuPdh {
        state: Arc<Mutex<ScriptedCpuPdhState>>,
    }

    impl ScriptedCpuPdh {
        fn new(
            default_open: Result<(), ProbeError>,
            default_collect: Result<CpuPdhSample, ProbeError>,
        ) -> (Self, Arc<Mutex<ScriptedCpuPdhState>>) {
            let state = Arc::new(Mutex::new(ScriptedCpuPdhState {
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

    impl CpuPdhProbe for ScriptedCpuPdh {
        fn open(&mut self) -> Result<(), ProbeError> {
            let mut s = self.state.lock().unwrap();
            s.open_calls += 1;
            s.open_results
                .pop_front()
                .unwrap_or_else(|| s.default_open.clone().unwrap())
        }

        fn close(&mut self) {
            self.state.lock().unwrap().close_calls += 1;
        }

        fn collect(&mut self) -> Result<CpuPdhSample, ProbeError> {
            let mut s = self.state.lock().unwrap();
            s.collect_results
                .pop_front()
                .unwrap_or_else(|| s.default_collect.clone().unwrap())
        }
    }

    struct SteppingCpuFallback {
        step: u64,
    }

    impl CpuFallbackProbe for SteppingCpuFallback {
        fn check_setup(&mut self) -> Result<(), ProbeError> {
            Ok(())
        }

        fn read_system_times(&mut self) -> Result<SystemTimesSample, ProbeError> {
            self.step += 1;
            // Each step advances total by 1000 and idle by 600 -> 40% busy.
            Ok(SystemTimesSample {
                idle: self.step * 600,
                kernel: self.step * 800,
                user: self.step * 200,
            })
        }

        fn read_frequency_mhz(&mut self) -> Result<f64, ProbeError> {
            Ok(3400.0)
        }
    }

    #[derive(Default)]
    struct ScriptedGpuPdhState {
        open_calls: usize,
        close_calls: usize,
        open_results: VecDeque<Result<(), ProbeError>>,
        collect_results: VecDeque<Result<GpuPdhSample, ProbeError>>,
        default_open: Option<Result<(), ProbeError>>,
        default_collect: Option<Result<GpuPdhSample, ProbeError>>,
    }

    #[derive(Clone)]
    struct ScriptedGpuPdh {
        state: Arc<Mutex<ScriptedGpuPdhState>>,
    }

    impl ScriptedGpuPdh {
        fn new(
            default_open: Result<(), ProbeError>,
            default_collect: Result<GpuPdhSample, ProbeError>,
        ) -> (Self, Arc<Mutex<ScriptedGpuPdhState>>) {
            let state = Arc::new(Mutex::new(ScriptedGpuPdhState {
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

    impl GpuPdhProbe for ScriptedGpuPdh {
        fn open(&mut self) -> Result<(), ProbeError> {
            let mut s = self.state.lock().unwrap();
            s.open_calls += 1;
            s.open_results
                .pop_front()
                .unwrap_or_else(|| s.default_open.clone().unwrap())
        }

        fn close(&mut self) {
            self.state.lock().unwrap().close_calls += 1;
        }

        fn collect(&mut self) -> Result<GpuPdhSample, ProbeError> {
            let mut s = self.state.lock().unwrap();
            s.collect_results
                .pop_front()
                .unwrap_or_else(|| s.default_collect.clone().unwrap())
        }
    }

    #[test]
    fn repeated_needs_baseline_triggers_retry_backoff_cpu_fallback_and_disk_gpu_recovery() {
        // CPU PDH opens successfully every time, but collect() always returns NeedsBaseline
        // (simulating broken/disabled PDH counters). Fallback must become active once backoff starts.
        let (cpu_pdh, cpu_state) = ScriptedCpuPdh::new(Ok(()), Err(ProbeError::NeedsBaseline));

        // Disk PDH: single NeedsBaseline on priming tick works normally, then repeated
        // NeedsBaseline triggers retry + 2s backoff, and recovers on reopen.
        let (disk_pdh, disk_state) = ScriptedDiskPdh::new(
            Ok(()),
            Ok(DiskPdhSample {
                read_bytes_per_sec: 12_000.0,
                write_bytes_per_sec: 8_000.0,
            }),
        );
        {
            let mut d = disk_state.lock().unwrap();
            // t0: single NeedsBaseline primes baseline normally.
            d.collect_results.push_back(Err(ProbeError::NeedsBaseline));
            // t1: healthy sample proves single NeedsBaseline worked.
            d.collect_results.push_back(Ok(DiskPdhSample {
                read_bytes_per_sec: 1000.0,
                write_bytes_per_sec: 2000.0,
            }));
            // t2: 1st transient NeedsBaseline -> tolerated without closing query.
            d.collect_results.push_back(Err(ProbeError::NeedsBaseline));
            // t3: 2nd consecutive NeedsBaseline -> immediate retry (open #2) + prime (NeedsBaseline).
            d.collect_results.push_back(Err(ProbeError::NeedsBaseline));
            d.collect_results.push_back(Err(ProbeError::NeedsBaseline));
            // t4: NeedsBaseline persists after retry -> enters 2s backoff (no open #3).
            d.collect_results.push_back(Err(ProbeError::NeedsBaseline));
            // t6 (t4 + 2s): backoff elapses -> open #3 + prime (NeedsBaseline), then t7 recovers with default Ok!
            d.collect_results.push_back(Err(ProbeError::NeedsBaseline));
        }

        // GPU PDH: single NeedsBaseline on priming tick works normally, then repeated
        // NeedsBaseline triggers retry + 2s backoff, and recovers on reopen.
        let healthy_gpu_sample = GpuPdhSample {
            engine_entries: vec![GpuEngineEntry {
                luid: GpuLuid { high: 0, low: 0x10 },
                engine_type: "3D".into(),
                utilization_percent: 55.0,
            }],
            memory_entries: vec![GpuMemoryEntry {
                luid: GpuLuid { high: 0, low: 0x10 },
                dedicated_used_bytes: 3 * GIB,
            }],
            ..Default::default()
        };
        let (gpu_pdh, gpu_pdh_state) = ScriptedGpuPdh::new(Ok(()), Ok(healthy_gpu_sample.clone()));
        {
            let mut g = gpu_pdh_state.lock().unwrap();
            // t0: single NeedsBaseline primes baseline normally.
            g.collect_results.push_back(Err(ProbeError::NeedsBaseline));
            // t1: healthy sample.
            g.collect_results.push_back(Ok(healthy_gpu_sample));
            // t2: 1st transient NeedsBaseline -> tolerated without closing query.
            g.collect_results.push_back(Err(ProbeError::NeedsBaseline));
            // t3: 2nd consecutive NeedsBaseline -> immediate retry (open #2) + prime (NeedsBaseline).
            g.collect_results.push_back(Err(ProbeError::NeedsBaseline));
            g.collect_results.push_back(Err(ProbeError::NeedsBaseline));
            // t4: NeedsBaseline persists after retry -> enters 2s backoff.
            g.collect_results.push_back(Err(ProbeError::NeedsBaseline));
            // t6 (t4 + 2s): backoff elapses -> open #3 + prime (NeedsBaseline), then t7 recovers!
            g.collect_results.push_back(Err(ProbeError::NeedsBaseline));
        }

        let (gpu_disc, _) = DynamicGpuDiscovery::new(Ok(vec![healthy_gpu_adapter()]));
        let probes = ProbeBundle::default()
            .with_memory(FixedMemory::healthy())
            .with_cpu_pdh(cpu_pdh)
            .with_cpu_fallback(SteppingCpuFallback { step: 0 })
            .with_disk_pdh(disk_pdh)
            .with_gpu_discovery(gpu_disc)
            .with_gpu_pdh(gpu_pdh)
            .with_gpu_power_state(FixedPowerState(Ok(GpuPowerState::D0)))
            .with_nvml_backend(FixedNvml { result: Ok(60.0) })
            .with_network(AdvancingNetwork::healthy("nic-1"));

        let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes)
            .expect("sampler setup should succeed");

        let t0 = Instant::now();
        // t0: single NeedsBaseline primes CPU, Disk, GPU normally.
        let s0 = sampler.sample(t0);
        assert_eq!(s0.cpu, MetricValue::Unsupported);
        assert_eq!(s0.disk, MetricValue::Unsupported);
        assert_eq!(cpu_state.lock().unwrap().open_calls, 1);
        assert_eq!(disk_state.lock().unwrap().open_calls, 1);
        assert_eq!(gpu_pdh_state.lock().unwrap().open_calls, 1);

        // t1: Disk & GPU emit Available (proving single NeedsBaseline worked);
        // CPU gets 2nd consecutive NeedsBaseline -> performs 1 immediate retry (open #2) + prime -> Unsupported.
        let t1 = t0 + Duration::from_secs(1);
        let s1 = sampler.sample(t1);
        assert_eq!(
            s1.disk,
            MetricValue::Available(DiskMetrics {
                read_bytes_per_sec: 1000,
                write_bytes_per_sec: 2000,
            })
        );
        let MetricValue::Available(g1) = &s1.gpu else {
            panic!("expected Available GPU on t1");
        };
        assert_eq!(g1.usage_percent, MetricValue::Available(55.0));
        assert_eq!(s1.cpu, MetricValue::Unsupported);
        assert_eq!(cpu_state.lock().unwrap().open_calls, 2);

        // t2: CPU gets NeedsBaseline again after immediate retry -> enters 2s backoff (no open #3),
        // unblocking CPU fallback (primes GetSystemTimes baseline -> Unsupported on this tick).
        // Disk & GPU get 1st transient NeedsBaseline -> tolerated without closing query.
        let t2 = t1 + Duration::from_secs(1);
        let s2 = sampler.sample(t2);
        assert_eq!(s2.cpu, MetricValue::Unsupported);
        assert_eq!(cpu_state.lock().unwrap().open_calls, 2);
        assert_eq!(s2.disk, MetricValue::Unsupported);
        assert_eq!(disk_state.lock().unwrap().open_calls, 1);
        assert_eq!(gpu_pdh_state.lock().unwrap().open_calls, 1);

        // t3 (t2 + 1s): CPU is still in 2s backoff -> fallback produces Available(40%, 3.4 GHz)!
        // Disk & GPU get 2nd consecutive NeedsBaseline -> immediate retry (open #2) + prime.
        let t3 = t2 + Duration::from_secs(1);
        let s3 = sampler.sample(t3);
        assert_eq!(cpu_state.lock().unwrap().open_calls, 2);
        assert_eq!(
            s3.cpu,
            MetricValue::Available(CpuMetrics {
                usage_percent: 40.0,
                frequency_ghz: MetricValue::Available(3.4),
            })
        );
        assert_eq!(s3.disk, MetricValue::Unsupported);
        assert_eq!(disk_state.lock().unwrap().open_calls, 2);
        assert_eq!(gpu_pdh_state.lock().unwrap().open_calls, 2);

        // t4 (t3 + 1s): Disk & GPU get NeedsBaseline again after retry -> enter 2s backoff (open_calls stay 2).
        let t4 = t3 + Duration::from_secs(1);
        let s4 = sampler.sample(t4);
        assert_eq!(s4.disk, MetricValue::Unsupported);
        assert_eq!(disk_state.lock().unwrap().open_calls, 2);
        assert_eq!(gpu_pdh_state.lock().unwrap().open_calls, 2);

        // t5 (t4 + 1s): Disk & GPU still in 2s backoff -> no reopen yet.
        let t5 = t4 + Duration::from_secs(1);
        let _ = sampler.sample(t5);
        assert_eq!(disk_state.lock().unwrap().open_calls, 2);
        assert_eq!(gpu_pdh_state.lock().unwrap().open_calls, 2);

        // t6 (t4 + 2s): Disk & GPU 2s backoff elapses -> reopen (open #3) + prime.
        let t6 = t4 + Duration::from_secs(2);
        let s6 = sampler.sample(t6);
        assert_eq!(s6.disk, MetricValue::Unsupported);
        assert_eq!(disk_state.lock().unwrap().open_calls, 3);
        assert_eq!(gpu_pdh_state.lock().unwrap().open_calls, 3);

        // t7 (t6 + 1s): Disk & GPU recover cleanly with fresh values!
        let t7 = t6 + Duration::from_secs(1);
        let s7 = sampler.sample(t7);
        assert_eq!(
            s7.disk,
            MetricValue::Available(DiskMetrics {
                read_bytes_per_sec: 12_000,
                write_bytes_per_sec: 8_000,
            })
        );
        let MetricValue::Available(g7) = &s7.gpu else {
            panic!("expected Available GPU after recovery");
        };
        assert_eq!(g7.usage_percent, MetricValue::Available(55.0));
        assert_eq!(g7.vram_used_bytes, MetricValue::Available(3 * GIB));
    }
}
