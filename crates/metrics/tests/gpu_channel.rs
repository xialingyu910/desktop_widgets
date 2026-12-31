#![cfg(feature = "test-support")]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use contracts::{GpuDescriptor, GpuMetrics, MetricValue, MetricsSelection};
use metrics::MetricsSampler;
use metrics::test_support::{
    GpuAdapterInfo, GpuDiscoveryProbe, GpuEngineEntry, GpuLuid, GpuMemoryEntry, GpuPdhProbe,
    GpuPdhSample, MemoryProbe, MemoryRawSample, ProbeBundle, ProbeError,
};

const GIB: u64 = 1024 * 1024 * 1024;
const MIB: u64 = 1024 * 1024;

struct OkMemoryProbe;

impl MemoryProbe for OkMemoryProbe {
    fn read_memory(&mut self) -> Result<MemoryRawSample, ProbeError> {
        Ok(MemoryRawSample {
            total_bytes: 16 * GIB,
            avail_bytes: 8 * GIB,
        })
    }
}

type DiscoveryState = Arc<Mutex<Result<Vec<GpuAdapterInfo>, ProbeError>>>;

#[derive(Clone)]
struct ScriptedGpuDiscoveryProbe {
    adapters: DiscoveryState,
}

impl ScriptedGpuDiscoveryProbe {
    fn new(adapters: Vec<GpuAdapterInfo>) -> (Self, DiscoveryState) {
        let state = Arc::new(Mutex::new(Ok(adapters)));
        (
            Self {
                adapters: Arc::clone(&state),
            },
            state,
        )
    }
}

impl GpuDiscoveryProbe for ScriptedGpuDiscoveryProbe {
    fn enumerate_adapters(&mut self) -> Result<Vec<GpuAdapterInfo>, ProbeError> {
        self.adapters.lock().unwrap().clone()
    }
}

#[derive(Default)]
struct GpuPdhScriptState {
    open_calls: usize,
    close_calls: usize,
    collect_calls: usize,
    open_results: VecDeque<Result<(), ProbeError>>,
    collect_results: VecDeque<Result<GpuPdhSample, ProbeError>>,
    default_open: Option<Result<(), ProbeError>>,
    default_collect: Option<Result<GpuPdhSample, ProbeError>>,
}

#[derive(Clone)]
struct ScriptedGpuPdhProbe {
    state: Arc<Mutex<GpuPdhScriptState>>,
}

impl ScriptedGpuPdhProbe {
    fn new(
        default_open: Result<(), ProbeError>,
        default_collect: Result<GpuPdhSample, ProbeError>,
    ) -> (Self, Arc<Mutex<GpuPdhScriptState>>) {
        let state = Arc::new(Mutex::new(GpuPdhScriptState {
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

impl GpuPdhProbe for ScriptedGpuPdhProbe {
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

    fn collect(&mut self) -> Result<GpuPdhSample, ProbeError> {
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

fn approx_eq(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

// ---------------------------------------------------------------------------
// Slice 1: Software exclusion, reboot-stable IDs, is_discrete classification,
//          and no-hardware-GPU Unsupported behavior
// ---------------------------------------------------------------------------

#[test]
fn excludes_software_adapters_normalizes_pnp_ids_and_classifies_discrete_gpus() {
    let (discovery, _) = ScriptedGpuDiscoveryProbe::new(vec![
        // Software adapter -> must be excluded from available_gpus.
        GpuAdapterInfo {
            name: "Microsoft Basic Render Driver".into(),
            luid: GpuLuid { high: 0, low: 1 },
            vendor_id: 0x1414,
            device_id: 0x008C,
            subsys_id: 0,
            revision: 0,
            dedicated_vram_bytes: 0,
            is_software: true,
            pnp_instance_id: None,
            pci_bus: None,
            pci_bdf: None,
        },
        // Intel iGPU on PCI bus 0 with lowercase PnP ID -> normalized uppercase, is_discrete = false.
        GpuAdapterInfo {
            name: "Intel(R) UHD Graphics 770".into(),
            luid: GpuLuid { high: 0, low: 2 },
            vendor_id: 0x8086,
            device_id: 0x4680,
            subsys_id: 0x0000_0000,
            revision: 0x0C,
            dedicated_vram_bytes: 128 * MIB,
            is_software: false,
            pnp_instance_id: Some(
                r" pci\ven_8086&dev_4680&subsys_00000000&rev_0c\3&11583659&0&10 ".into(),
            ),
            pci_bus: Some(0),
            pci_bdf: Some("0000:00:02.0".into()),
        },
        // AMD dGPU on PCI bus 3 -> is_discrete = true even with < 1 GiB or any VRAM.
        GpuAdapterInfo {
            name: "AMD Radeon RX 7900 XTX".into(),
            luid: GpuLuid { high: 0, low: 3 },
            vendor_id: 0x1002,
            device_id: 0x744C,
            subsys_id: 0x0E3B_1002,
            revision: 0xC8,
            dedicated_vram_bytes: 24 * GIB,
            is_software: false,
            pnp_instance_id: Some(
                r"PCI\VEN_1002&DEV_744C&SUBSYS_0E3B1002&REV_C8\6&1234&0&0000".into(),
            ),
            pci_bus: Some(3),
            pci_bdf: Some("0000:03:00.0".into()),
        },
        // NVIDIA GPU without PnP ID or PCI bus -> fallback ID with ordinal, is_discrete = true via NVIDIA vendor ID.
        GpuAdapterInfo {
            name: "NVIDIA GeForce RTX 4070".into(),
            luid: GpuLuid { high: 0, low: 4 },
            vendor_id: 0x10DE,
            device_id: 0x2786,
            subsys_id: 0x1234_5678,
            revision: 0xA1,
            dedicated_vram_bytes: 512 * MIB, // deliberately < 1 GiB to prove NVIDIA vendor rule wins
            is_software: false,
            pnp_instance_id: None,
            pci_bus: None,
            pci_bdf: None,
        },
        // Unknown vendor without PnP/PCI bus -> fallback ID + VRAM >= 1 GiB rule => is_discrete = true.
        GpuAdapterInfo {
            name: "VendorX Discrete Card".into(),
            luid: GpuLuid { high: 0, low: 5 },
            vendor_id: 0x1234,
            device_id: 0xABCD,
            subsys_id: 0x0001_0002,
            revision: 0x01,
            dedicated_vram_bytes: GIB,
            is_software: false,
            pnp_instance_id: None,
            pci_bus: None,
            pci_bdf: None,
        },
    ]);

    let probes = ProbeBundle::default().with_gpu_discovery(discovery);
    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes)
        .expect("GPU discovery alone is sufficient for setup");

    let snap = sampler.sample(Instant::now());
    assert_eq!(
        snap.available_gpus,
        vec![
            GpuDescriptor {
                id: r"PCI\VEN_8086&DEV_4680&SUBSYS_00000000&REV_0C\3&11583659&0&10".into(),
                name: "Intel(R) UHD Graphics 770".into(),
                is_discrete: false,
            },
            GpuDescriptor {
                id: r"PCI\VEN_1002&DEV_744C&SUBSYS_0E3B1002&REV_C8\6&1234&0&0000".into(),
                name: "AMD Radeon RX 7900 XTX".into(),
                is_discrete: true,
            },
            GpuDescriptor {
                id: "ven_10de_dev_2786_subsys_12345678_rev_a1_2".into(),
                name: "NVIDIA GeForce RTX 4070".into(),
                is_discrete: true,
            },
            GpuDescriptor {
                id: "ven_1234_dev_abcd_subsys_00010002_rev_01_3".into(),
                name: "VendorX Discrete Card".into(),
                is_discrete: true,
            },
        ]
    );
    assert!(snap.gpu.is_available());
}

#[test]
fn returns_gpu_unsupported_when_only_software_or_no_hardware_gpus_exist() {
    let (discovery, _) = ScriptedGpuDiscoveryProbe::new(vec![GpuAdapterInfo {
        name: "Microsoft Basic Render Driver".into(),
        luid: GpuLuid { high: 0, low: 1 },
        vendor_id: 0x1414,
        device_id: 0x008C,
        subsys_id: 0,
        revision: 0,
        dedicated_vram_bytes: 0,
        is_software: true,
        pnp_instance_id: None,
        pci_bus: None,
        pci_bdf: None,
    }]);

    let probes = ProbeBundle::default()
        .with_memory(OkMemoryProbe)
        .with_gpu_discovery(discovery);
    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();

    let snap = sampler.sample(Instant::now());
    assert!(snap.available_gpus.is_empty());
    assert_eq!(snap.gpu, MetricValue::Unsupported);
    assert!(snap.memory.is_available());
}

// ---------------------------------------------------------------------------
// Slice 2: Auto-selection (primary dGPU, largest VRAM tie-breaker, enum order,
//          iGPU fallback)
// ---------------------------------------------------------------------------

fn make_gpu(
    name: &str,
    low_luid: u32,
    vendor_id: u32,
    vram_bytes: u64,
    pnp_id: &str,
    pci_bus: Option<u32>,
) -> GpuAdapterInfo {
    GpuAdapterInfo {
        name: name.into(),
        luid: GpuLuid {
            high: 0,
            low: low_luid,
        },
        vendor_id,
        device_id: low_luid,
        subsys_id: 0,
        revision: 1,
        dedicated_vram_bytes: vram_bytes,
        is_software: false,
        pnp_instance_id: Some(pnp_id.into()),
        pci_bus,
        pci_bdf: pci_bus.map(|b| format!("0000:{b:02x}:00.0")),
    }
}

#[test]
fn auto_selection_prefers_discrete_gpu_with_largest_vram_then_enumeration_order() {
    // iGPU listed first, then 8 GiB dGPU, then two tied 16 GiB dGPUs.
    // Must pick the FIRST 16 GiB dGPU ("RTX 4080 Primary").
    let (discovery, _) = ScriptedGpuDiscoveryProbe::new(vec![
        make_gpu("Intel UHD", 1, 0x8086, 512 * MIB, r"PCI\IGPU\0", Some(0)),
        make_gpu("RTX 4060", 2, 0x10DE, 8 * GIB, r"PCI\DGPU_8G\1", Some(1)),
        make_gpu(
            "RTX 4080 Primary",
            3,
            0x10DE,
            16 * GIB,
            r"PCI\DGPU_16G_A\2",
            Some(2),
        ),
        make_gpu(
            "RX 7800 XT Tie",
            4,
            0x1002,
            16 * GIB,
            r"PCI\DGPU_16G_B\3",
            Some(3),
        ),
    ]);

    let probes = ProbeBundle::default().with_gpu_discovery(discovery);
    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();

    let snap = sampler.sample(Instant::now());
    let MetricValue::Available(gpu) = snap.gpu else {
        panic!("expected Available GPU metrics, got {:?}", snap.gpu);
    };
    assert_eq!(gpu.active_gpu_id.as_deref(), Some(r"PCI\DGPU_16G_A\2"));
    assert_eq!(gpu.active_gpu_name.as_deref(), Some("RTX 4080 Primary"));
    assert_eq!(gpu.vram_total_bytes, MetricValue::Available(16 * GIB));
    assert_eq!(gpu.temperature_celsius, MetricValue::Unsupported);
}

#[test]
fn auto_selection_falls_back_to_integrated_gpu_when_no_discrete_gpu_exists() {
    let (discovery, _) = ScriptedGpuDiscoveryProbe::new(vec![make_gpu(
        "AMD Radeon(TM) Graphics",
        10,
        0x1002,
        512 * MIB,
        r"PCI\VEN_1002&DEV_164E\IGPU",
        Some(0),
    )]);

    let probes = ProbeBundle::default().with_gpu_discovery(discovery);
    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();

    let snap = sampler.sample(Instant::now());
    let MetricValue::Available(gpu) = snap.gpu else {
        panic!("expected Available GPU metrics, got {:?}", snap.gpu);
    };
    assert_eq!(
        gpu.active_gpu_id.as_deref(),
        Some(r"PCI\VEN_1002&DEV_164E\IGPU")
    );
    assert_eq!(
        gpu.active_gpu_name.as_deref(),
        Some("AMD Radeon(TM) Graphics")
    );
    assert_eq!(gpu.vram_total_bytes, MetricValue::Available(512 * MIB));
}

// ---------------------------------------------------------------------------
// Slice 3: Manual selection, disappearance fallback without mutating
//          MetricsSelection, and re-attachment on refresh_devices()
// ---------------------------------------------------------------------------

#[test]
fn manual_selection_falls_back_on_disappearance_and_reattaches_after_refresh_devices() {
    let igpu = make_gpu("Intel UHD", 1, 0x8086, 512 * MIB, r"PCI\IGPU\0", Some(0));
    let dgpu_main = make_gpu("RTX 4090", 2, 0x10DE, 24 * GIB, r"PCI\DGPU_MAIN\1", Some(1));
    let egpu = make_gpu("RTX 4070 eGPU", 3, 0x10DE, 12 * GIB, r"PCI\EGPU\2", Some(5));

    let (discovery, discovery_state) =
        ScriptedGpuDiscoveryProbe::new(vec![igpu.clone(), dgpu_main.clone(), egpu.clone()]);

    let selection = MetricsSelection {
        gpu_id: Some(r"pci\egpu\2".into()), // case-insensitive PnP match
        nic_id: None,
    };
    let probes = ProbeBundle::default().with_gpu_discovery(discovery);
    let mut sampler = MetricsSampler::with_probes(selection, probes).unwrap();

    // 1. Initially attached to manually selected eGPU.
    let s0 = sampler.sample(Instant::now());
    let MetricValue::Available(g0) = s0.gpu else {
        panic!("expected Available");
    };
    assert_eq!(g0.active_gpu_id.as_deref(), Some(r"PCI\EGPU\2"));
    assert_eq!(g0.active_gpu_name.as_deref(), Some("RTX 4070 eGPU"));

    // 2. eGPU disconnects -> refresh_devices() -> falls back to primary dGPU (RTX 4090).
    *discovery_state.lock().unwrap() = Ok(vec![igpu.clone(), dgpu_main.clone()]);
    sampler.refresh_devices();
    let s1 = sampler.sample(Instant::now());
    let MetricValue::Available(g1) = s1.gpu else {
        panic!("expected Available");
    };
    assert_eq!(g1.active_gpu_id.as_deref(), Some(r"PCI\DGPU_MAIN\1"));
    assert_eq!(s1.available_gpus.len(), 2);

    // 3. Primary dGPU also disappears -> falls back to iGPU.
    *discovery_state.lock().unwrap() = Ok(vec![igpu.clone()]);
    sampler.refresh_devices();
    let s2 = sampler.sample(Instant::now());
    let MetricValue::Available(g2) = s2.gpu else {
        panic!("expected Available");
    };
    assert_eq!(g2.active_gpu_id.as_deref(), Some(r"PCI\IGPU\0"));

    // 4. eGPU reconnects -> refresh_devices() -> automatically re-attaches to stored selection!
    *discovery_state.lock().unwrap() = Ok(vec![igpu.clone(), dgpu_main.clone(), egpu]);
    sampler.refresh_devices();
    let s3 = sampler.sample(Instant::now());
    let MetricValue::Available(g3) = s3.gpu else {
        panic!("expected Available");
    };
    assert_eq!(g3.active_gpu_id.as_deref(), Some(r"PCI\EGPU\2"));

    // 5. update_selection(None) switches back to auto-selection (RTX 4090).
    sampler.update_selection(MetricsSelection {
        gpu_id: None,
        nic_id: None,
    });
    let s4 = sampler.sample(Instant::now());
    let MetricValue::Available(g4) = s4.gpu else {
        panic!("expected Available");
    };
    assert_eq!(g4.active_gpu_id.as_deref(), Some(r"PCI\DGPU_MAIN\1"));
}

// ---------------------------------------------------------------------------
// Slice 4: GPU PDH utilization aggregation (per LUID & engine type, max across
//          engine types, clamping, NaN/Inf rejection), VRAM used/total,
//          per-field degradation, baseline & dt_valid safety
// ---------------------------------------------------------------------------

#[test]
fn aggregates_gpu_engine_usage_per_luid_and_engine_type_and_clamps_sanitized_values() {
    let luid_dgpu = GpuLuid {
        high: 0,
        low: 0x200,
    };
    let luid_igpu = GpuLuid {
        high: 0,
        low: 0x100,
    };

    let (discovery, _) = ScriptedGpuDiscoveryProbe::new(vec![
        make_gpu(
            "Intel UHD",
            0x100,
            0x8086,
            512 * MIB,
            r"PCI\IGPU\0",
            Some(0),
        ),
        make_gpu("RTX 4080", 0x200, 0x10DE, 16 * GIB, r"PCI\DGPU\1", Some(1)),
    ]);

    let (pdh, pdh_state) = ScriptedGpuPdhProbe::new(Ok(()), Ok(GpuPdhSample::default()));
    {
        let mut s = pdh_state.lock().unwrap();
        // Tick 0: baseline
        s.collect_results.push_back(Err(ProbeError::NeedsBaseline));
        // Tick 1:
        //   dGPU 3D: 25.0 + 30.5 = 55.5%
        //   dGPU VideoDecode: 40.0 + 32.0 = 72.0%  <- max across engine types!
        //   iGPU 3D: 95.0% (different LUID -> must be ignored!)
        //   dGPU VRAM: 4 GiB
        s.collect_results.push_back(Ok(GpuPdhSample {
            engine_entries: vec![
                GpuEngineEntry {
                    luid: luid_dgpu,
                    engine_type: "3D".into(),
                    utilization_percent: 25.0,
                },
                GpuEngineEntry {
                    luid: luid_dgpu,
                    engine_type: "3D".into(),
                    utilization_percent: 30.5,
                },
                GpuEngineEntry {
                    luid: luid_dgpu,
                    engine_type: "VideoDecode".into(),
                    utilization_percent: 40.0,
                },
                GpuEngineEntry {
                    luid: luid_dgpu,
                    engine_type: "VideoDecode".into(),
                    utilization_percent: 32.0,
                },
                GpuEngineEntry {
                    luid: luid_igpu,
                    engine_type: "3D".into(),
                    utilization_percent: 95.0,
                },
            ],
            memory_entries: vec![
                GpuMemoryEntry {
                    luid: luid_igpu,
                    dedicated_used_bytes: 100 * MIB,
                },
                GpuMemoryEntry {
                    luid: luid_dgpu,
                    dedicated_used_bytes: 4 * GIB,
                },
            ],
            ..Default::default()
        }));
        // Tick 2: sum exceeds 100% -> clamped to 100.0; non-finite entries ignored;
        //         memory counter permission-restricted while engine succeeds.
        s.collect_results.push_back(Ok(GpuPdhSample {
            engine_entries: vec![
                GpuEngineEntry {
                    luid: luid_dgpu,
                    engine_type: "3D".into(),
                    utilization_percent: 70.0,
                },
                GpuEngineEntry {
                    luid: luid_dgpu,
                    engine_type: "3D".into(),
                    utilization_percent: 55.0,
                },
                GpuEngineEntry {
                    luid: luid_dgpu,
                    engine_type: "Copy".into(),
                    utilization_percent: f64::NAN,
                },
                GpuEngineEntry {
                    luid: luid_dgpu,
                    engine_type: "Compute".into(),
                    utilization_percent: f64::INFINITY,
                },
            ],
            memory_entries: vec![],
            engine_permission_restricted: false,
            memory_permission_restricted: true,
        }));
        // Tick 3: only NaN/Inf engine entries -> usage Unsupported (never leaks NaN/Inf).
        s.collect_results.push_back(Ok(GpuPdhSample {
            engine_entries: vec![GpuEngineEntry {
                luid: luid_dgpu,
                engine_type: "3D".into(),
                utilization_percent: f64::NAN,
            }],
            memory_entries: vec![GpuMemoryEntry {
                luid: luid_dgpu,
                dedicated_used_bytes: 2 * GIB,
            }],
            ..Default::default()
        }));
    }

    let probes = ProbeBundle::default()
        .with_gpu_discovery(discovery)
        .with_gpu_pdh(pdh);
    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();

    let t0 = Instant::now();
    // Tick 0 (baseline): GPU Available with metadata + total VRAM, usage/used Unsupported.
    let s0 = sampler.sample(t0);
    assert_eq!(
        s0.gpu,
        MetricValue::Available(GpuMetrics {
            active_gpu_id: Some(r"PCI\DGPU\1".into()),
            active_gpu_name: Some("RTX 4080".into()),
            usage_percent: MetricValue::Unsupported,
            vram_used_bytes: MetricValue::Unsupported,
            vram_total_bytes: MetricValue::Available(16 * GIB),
            temperature_celsius: MetricValue::Unsupported,
        })
    );

    // Tick 1: max(55.5, 72.0) = 72.0%, VRAM used = 4 GiB.
    let s1 = sampler.sample(t0 + Duration::from_secs(1));
    let MetricValue::Available(g1) = s1.gpu else {
        panic!("expected Available");
    };
    match g1.usage_percent {
        MetricValue::Available(pct) => assert!(approx_eq(pct, 72.0, 1e-3), "got {pct}"),
        other => panic!("expected Available usage, got {other:?}"),
    }
    assert_eq!(g1.vram_used_bytes, MetricValue::Available(4 * GIB));
    assert_eq!(g1.vram_total_bytes, MetricValue::Available(16 * GIB));
    assert_eq!(g1.temperature_celsius, MetricValue::Unsupported);

    // Tick 2: clamped to 100.0%, memory PermissionRestricted.
    let s2 = sampler.sample(t0 + Duration::from_secs(2));
    let MetricValue::Available(g2) = s2.gpu else {
        panic!("expected Available");
    };
    assert_eq!(g2.usage_percent, MetricValue::Available(100.0));
    assert_eq!(g2.vram_used_bytes, MetricValue::PermissionRestricted);

    // Tick 3: NaN engine entry -> usage Unsupported, VRAM still Available.
    let s3 = sampler.sample(t0 + Duration::from_secs(3));
    let MetricValue::Available(g3) = s3.gpu else {
        panic!("expected Available");
    };
    assert_eq!(g3.usage_percent, MetricValue::Unsupported);
    assert_eq!(g3.vram_used_bytes, MetricValue::Available(2 * GIB));
}

// ---------------------------------------------------------------------------
// Slice 5: Isolated GPU PDH backoff (1 immediate retry -> 2s -> 5s -> 15s -> 60s),
//          PermissionRestricted mapping, reset_baseline / refresh_devices,
//          dt_valid safety, and cross-channel fault isolation
// ---------------------------------------------------------------------------

#[test]
fn gpu_pdh_retries_once_then_backs_off_2_5_15_60_and_maps_permission_restricted() {
    let (discovery, _) = ScriptedGpuDiscoveryProbe::new(vec![make_gpu(
        "RTX 4090",
        0x300,
        0x10DE,
        24 * GIB,
        r"PCI\DGPU\300",
        Some(1),
    )]);

    let (pdh, pdh_state) = ScriptedGpuPdhProbe::new(
        Err(ProbeError::PermissionRestricted),
        Err(ProbeError::Unavailable("handle broken".into())),
    );
    {
        let mut s = pdh_state.lock().unwrap();
        // Initial open succeeds, baseline collect succeeds, next collect fails.
        s.open_results.push_back(Ok(()));
        s.collect_results.push_back(Err(ProbeError::NeedsBaseline));
        s.collect_results
            .push_back(Err(ProbeError::Unavailable("gpu pdh handle lost".into())));
    }

    let probes = ProbeBundle::default()
        .with_memory(OkMemoryProbe)
        .with_gpu_discovery(discovery)
        .with_gpu_pdh(pdh);
    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();

    // open_calls == 1 (from new())
    assert_eq!(pdh_state.lock().unwrap().open_calls, 1);

    let t0 = Instant::now();
    // Baseline tick
    let _ = sampler.sample(t0);
    assert_eq!(pdh_state.lock().unwrap().open_calls, 1);

    // t_fail: collect fails -> 1 immediate retry (open_calls = 2) -> fails with PermissionRestricted -> 2s backoff.
    let t_fail = t0 + Duration::from_secs(1);
    let snap_fail = sampler.sample(t_fail);
    assert_eq!(pdh_state.lock().unwrap().open_calls, 2);
    assert_eq!(pdh_state.lock().unwrap().close_calls, 1);
    // Memory channel must stay completely unaffected!
    assert!(snap_fail.memory.is_available());
    // GPU stays Available (hardware GPU exists), with PDH sub-fields mapped to PermissionRestricted.
    let MetricValue::Available(g_fail) = snap_fail.gpu else {
        panic!("expected Available GPU metrics during PDH backoff");
    };
    assert_eq!(g_fail.usage_percent, MetricValue::PermissionRestricted);
    assert_eq!(g_fail.vram_used_bytes, MetricValue::PermissionRestricted);
    assert_eq!(g_fail.vram_total_bytes, MetricValue::Available(24 * GIB));

    // +1s (< 2s): still in backoff -> open_calls stays 2.
    let _ = sampler.sample(t_fail + Duration::from_secs(1));
    assert_eq!(pdh_state.lock().unwrap().open_calls, 2);

    // +2s: retry (open_calls = 3) -> fails -> +5s (t_fail + 7s).
    let _ = sampler.sample(t_fail + Duration::from_secs(2));
    assert_eq!(pdh_state.lock().unwrap().open_calls, 3);

    // +6s (< 7s): still in 5s backoff.
    let _ = sampler.sample(t_fail + Duration::from_secs(6));
    assert_eq!(pdh_state.lock().unwrap().open_calls, 3);

    // +7s: retry (open_calls = 4) -> fails -> +15s (t_fail + 22s).
    let _ = sampler.sample(t_fail + Duration::from_secs(7));
    assert_eq!(pdh_state.lock().unwrap().open_calls, 4);

    // +21s (< 22s): still in 15s backoff.
    let _ = sampler.sample(t_fail + Duration::from_secs(21));
    assert_eq!(pdh_state.lock().unwrap().open_calls, 4);

    // +22s: retry (open_calls = 5) -> fails -> +60s (t_fail + 82s).
    let _ = sampler.sample(t_fail + Duration::from_secs(22));
    assert_eq!(pdh_state.lock().unwrap().open_calls, 5);

    // +81s (< 82s): still in 60s backoff.
    let _ = sampler.sample(t_fail + Duration::from_secs(81));
    assert_eq!(pdh_state.lock().unwrap().open_calls, 5);

    // +82s: retry (open_calls = 6) -> fails -> capped at +60s (t_fail + 142s).
    let _ = sampler.sample(t_fail + Duration::from_secs(82));
    assert_eq!(pdh_state.lock().unwrap().open_calls, 6);

    // +141s (< 142s): still capped at 60s.
    let _ = sampler.sample(t_fail + Duration::from_secs(141));
    assert_eq!(pdh_state.lock().unwrap().open_calls, 6);

    // refresh_devices() clears backoff immediately.
    sampler.refresh_devices();
    let _ = sampler.sample(t_fail + Duration::from_secs(141) + Duration::from_millis(100));
    assert_eq!(pdh_state.lock().unwrap().open_calls, 7);

    // reset_baseline() also clears backoff immediately.
    sampler.reset_baseline();
    let _ = sampler.sample(t_fail + Duration::from_secs(141) + Duration::from_millis(200));
    assert_eq!(pdh_state.lock().unwrap().open_calls, 8);
}

#[test]
fn reset_baseline_and_zero_dt_suppress_differential_gpu_usage() {
    let luid = GpuLuid {
        high: 0,
        low: 0x400,
    };
    let (discovery, _) = ScriptedGpuDiscoveryProbe::new(vec![make_gpu(
        "RX 7900 XT",
        0x400,
        0x1002,
        20 * GIB,
        r"PCI\DGPU\400",
        Some(2),
    )]);
    let (pdh, _) = ScriptedGpuPdhProbe::new(
        Ok(()),
        Ok(GpuPdhSample {
            engine_entries: vec![GpuEngineEntry {
                luid,
                engine_type: "3D".into(),
                utilization_percent: 48.0,
            }],
            memory_entries: vec![GpuMemoryEntry {
                luid,
                dedicated_used_bytes: 5 * GIB,
            }],
            ..Default::default()
        }),
    );

    let probes = ProbeBundle::default()
        .with_gpu_discovery(discovery)
        .with_gpu_pdh(pdh);
    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();

    let t0 = Instant::now();
    // Baseline tick -> usage Unsupported.
    let MetricValue::Available(g0) = sampler.sample(t0).gpu else {
        panic!("expected Available");
    };
    assert_eq!(g0.usage_percent, MetricValue::Unsupported);

    // Forward tick -> usage Available.
    let t1 = t0 + Duration::from_secs(1);
    let MetricValue::Available(g1) = sampler.sample(t1).gpu else {
        panic!("expected Available");
    };
    assert_eq!(g1.usage_percent, MetricValue::Available(48.0));
    assert_eq!(g1.vram_used_bytes, MetricValue::Available(5 * GIB));

    // Zero dt -> differential usage suppressed, instantaneous VRAM still available.
    let MetricValue::Available(g_zero) = sampler.sample(t1).gpu else {
        panic!("expected Available");
    };
    assert_eq!(g_zero.usage_percent, MetricValue::Unsupported);
    assert_eq!(g_zero.vram_used_bytes, MetricValue::Available(5 * GIB));

    // reset_baseline() -> next sample re-establishes baseline (Unsupported), then resumes.
    sampler.reset_baseline();
    let t2 = t1 + Duration::from_secs(1);
    let MetricValue::Available(g2) = sampler.sample(t2).gpu else {
        panic!("expected Available");
    };
    assert_eq!(g2.usage_percent, MetricValue::Unsupported);

    let t3 = t2 + Duration::from_secs(1);
    let MetricValue::Available(g3) = sampler.sample(t3).gpu else {
        panic!("expected Available");
    };
    assert_eq!(g3.usage_percent, MetricValue::Available(48.0));
}

#[test]
fn gpu_discovery_permission_restricted_propagates_and_refresh_clears_stale_gpus() {
    // 1. Initial discovery returns PermissionRestricted -> MetricValue::PermissionRestricted
    //    and empty available_gpus (not collapsed to Unsupported).
    let (disc_denied, disc_denied_state) = ScriptedGpuDiscoveryProbe::new(vec![]);
    *disc_denied_state.lock().unwrap() = Err(ProbeError::PermissionRestricted);
    let (pdh_denied, _) = ScriptedGpuPdhProbe::new(Ok(()), Ok(GpuPdhSample::default()));

    let probes = ProbeBundle::default()
        .with_memory(OkMemoryProbe)
        .with_gpu_discovery(disc_denied)
        .with_gpu_pdh(pdh_denied);
    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes)
        .expect("memory channel alone should allow sampler setup");

    let t0 = Instant::now();
    let s0 = sampler.sample(t0);
    assert!(s0.available_gpus.is_empty());
    assert_eq!(s0.gpu, MetricValue::PermissionRestricted);

    // 2. Recovery via refresh_devices() populates GPU and clears PermissionRestricted.
    let dgpu = GpuAdapterInfo {
        name: "NVIDIA RTX 4070".into(),
        luid: GpuLuid { high: 0, low: 0xAA },
        vendor_id: 0x10DE,
        device_id: 0x2704,
        subsys_id: 0,
        revision: 1,
        dedicated_vram_bytes: 12 * GIB,
        is_software: false,
        pnp_instance_id: Some(r"PCI\VEN_10DE&DEV_2704\1".into()),
        pci_bus: Some(1),
        pci_bdf: Some("0000:01:00.0".into()),
    };
    *disc_denied_state.lock().unwrap() = Ok(vec![dgpu.clone()]);
    sampler.refresh_devices();

    let s1 = sampler.sample(t0 + Duration::from_secs(1));
    assert_eq!(s1.available_gpus.len(), 1);
    assert!(s1.gpu.is_available());

    // 3. refresh_devices() encountering Unavailable clears stale GPU entries instead of keeping them.
    *disc_denied_state.lock().unwrap() = Err(ProbeError::Unavailable("DXGI device lost".into()));
    sampler.refresh_devices();

    let s2 = sampler.sample(t0 + Duration::from_secs(2));
    assert!(s2.available_gpus.is_empty());
    assert_eq!(s2.gpu, MetricValue::Unsupported);

    // 4. Restore GPU, then refresh_devices() encountering PermissionRestricted clears stale GPUs
    //    and reports PermissionRestricted.
    *disc_denied_state.lock().unwrap() = Ok(vec![dgpu]);
    sampler.refresh_devices();
    assert!(
        sampler
            .sample(t0 + Duration::from_secs(3))
            .gpu
            .is_available()
    );

    *disc_denied_state.lock().unwrap() = Err(ProbeError::PermissionRestricted);
    sampler.refresh_devices();

    let s4 = sampler.sample(t0 + Duration::from_secs(4));
    assert!(s4.available_gpus.is_empty());
    assert_eq!(s4.gpu, MetricValue::PermissionRestricted);
}
