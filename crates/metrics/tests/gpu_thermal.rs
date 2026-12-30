#![cfg(feature = "test-support")]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use contracts::{MetricValue, MetricsSelection};
use metrics::MetricsSampler;
use metrics::test_support::{
    GpuAdapterInfo, GpuDiscoveryProbe, GpuEngineEntry, GpuLuid, GpuMemoryEntry, GpuPdhProbe,
    GpuPdhSample, GpuPowerState, GpuPowerStateProbe, GpuThermalProbe, GpuThermalTarget,
    MemoryProbe, MemoryRawSample, NvmlBackend, NvmlLoadError, ProbeBundle, ProbeError,
};

const GIB: u64 = 1024 * 1024 * 1024;
const MIB: u64 = 1024 * 1024;

#[derive(Clone)]
struct StaticGpuDiscoveryProbe {
    adapters: Vec<GpuAdapterInfo>,
}

impl GpuDiscoveryProbe for StaticGpuDiscoveryProbe {
    fn enumerate_adapters(&mut self) -> Result<Vec<GpuAdapterInfo>, ProbeError> {
        Ok(self.adapters.clone())
    }
}

struct StaticGpuPdhProbe {
    sample: GpuPdhSample,
}

impl GpuPdhProbe for StaticGpuPdhProbe {
    fn open(&mut self) -> Result<(), ProbeError> {
        Ok(())
    }

    fn close(&mut self) {}

    fn collect(&mut self) -> Result<GpuPdhSample, ProbeError> {
        Ok(self.sample.clone())
    }
}

#[derive(Default)]
struct PowerStateScript {
    states: HashMap<String, Result<GpuPowerState, ProbeError>>,
    queried_ids: Vec<String>,
}

#[derive(Clone)]
struct ScriptedPowerStateProbe {
    state: Arc<Mutex<PowerStateScript>>,
}

impl ScriptedPowerStateProbe {
    fn new(
        states: impl IntoIterator<Item = (&'static str, Result<GpuPowerState, ProbeError>)>,
    ) -> (Self, Arc<Mutex<PowerStateScript>>) {
        let map = states
            .into_iter()
            .map(|(k, v)| (k.to_ascii_uppercase(), v))
            .collect();
        let state = Arc::new(Mutex::new(PowerStateScript {
            states: map,
            queried_ids: Vec::new(),
        }));
        (
            Self {
                state: Arc::clone(&state),
            },
            state,
        )
    }
}

impl GpuPowerStateProbe for ScriptedPowerStateProbe {
    fn query_power_state(&mut self, pnp_instance_id: &str) -> Result<GpuPowerState, ProbeError> {
        let mut s = self.state.lock().unwrap();
        let key = pnp_instance_id.to_ascii_uppercase();
        s.queried_ids.push(key.clone());
        s.states
            .get(&key)
            .cloned()
            .unwrap_or_else(|| Err(ProbeError::Unavailable("devnode not found".into())))
    }
}

#[derive(Default)]
struct NvmlScript {
    load_calls: usize,
    load_result: Option<Result<(), NvmlLoadError>>,
    temps_by_bdf: HashMap<String, Result<f32, ProbeError>>,
    queried_bdfs: Vec<String>,
}

#[derive(Clone)]
struct ScriptedNvmlBackend {
    state: Arc<Mutex<NvmlScript>>,
}

impl ScriptedNvmlBackend {
    fn new(
        load_result: Result<(), NvmlLoadError>,
        temps: impl IntoIterator<Item = (&'static str, Result<f32, ProbeError>)>,
    ) -> (Self, Arc<Mutex<NvmlScript>>) {
        let map = temps
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let state = Arc::new(Mutex::new(NvmlScript {
            load_calls: 0,
            load_result: Some(load_result),
            temps_by_bdf: map,
            queried_bdfs: Vec::new(),
        }));
        (
            Self {
                state: Arc::clone(&state),
            },
            state,
        )
    }
}

impl NvmlBackend for ScriptedNvmlBackend {
    fn load_and_init(&mut self) -> Result<(), NvmlLoadError> {
        let mut s = self.state.lock().unwrap();
        s.load_calls += 1;
        s.load_result
            .clone()
            .unwrap_or(Err(NvmlLoadError::LibraryMissing("nvml.dll".into())))
    }

    fn read_temperature_by_pci_bdf(&mut self, pci_bdf: &str) -> Result<f32, ProbeError> {
        let mut s = self.state.lock().unwrap();
        s.queried_bdfs.push(pci_bdf.to_string());
        s.temps_by_bdf
            .get(pci_bdf)
            .cloned()
            .unwrap_or_else(|| Err(ProbeError::Unavailable(format!("unknown bdf {pci_bdf}"))))
    }
}

fn make_gpu(
    name: &str,
    low_luid: u32,
    vendor_id: u32,
    vram_bytes: u64,
    pnp_id: Option<&str>,
    pci_bus: Option<u32>,
    pci_bdf: Option<&str>,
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
        pnp_instance_id: pnp_id.map(str::to_string),
        pci_bus,
        pci_bdf: pci_bdf.map(str::to_string),
    }
}

#[test]
fn polls_nvidia_temperature_by_pci_bdf_when_d0_confirmed_across_multi_gpu() {
    let igpu = make_gpu(
        "Intel UHD 770",
        1,
        0x8086,
        512 * MIB,
        Some(r"PCI\VEN_8086&DEV_0001\0"),
        Some(0),
        Some("0000:00:02.0"),
    );
    let rtx_primary = make_gpu(
        "NVIDIA GeForce RTX 4090",
        2,
        0x10DE,
        24 * GIB,
        Some(r"PCI\VEN_10DE&DEV_2684\1"),
        Some(1),
        Some("0000:01:00.0"),
    );
    let rtx_secondary = make_gpu(
        "NVIDIA GeForce RTX 4070",
        3,
        0x10DE,
        12 * GIB,
        Some(r"PCI\VEN_10DE&DEV_2786\2"),
        Some(4),
        Some("0000:04:00.0"),
    );

    let (power, _) = ScriptedPowerStateProbe::new([
        (r"PCI\VEN_8086&DEV_0001\0", Ok(GpuPowerState::D0)),
        (r"PCI\VEN_10DE&DEV_2684\1", Ok(GpuPowerState::D0)),
        (r"PCI\VEN_10DE&DEV_2786\2", Ok(GpuPowerState::D0)),
    ]);
    let (nvml, nvml_state) = ScriptedNvmlBackend::new(
        Ok(()),
        [
            ("0000:01:00.0", Ok(64.0)),
            ("0000:04:00.0", Ok(51.0)),
        ],
    );

    let probes = ProbeBundle::default()
        .with_gpu_discovery(StaticGpuDiscoveryProbe {
            adapters: vec![igpu, rtx_primary, rtx_secondary],
        })
        .with_gpu_power_state(power)
        .with_nvml_backend(nvml);

    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();

    // Auto-selects RTX 4090 (24 GiB) -> polls 0000:01:00.0 -> 64.0 C
    let t0 = Instant::now();
    let MetricValue::Available(g0) = sampler.sample(t0).gpu else {
        panic!("expected Available GPU metrics");
    };
    assert_eq!(g0.active_gpu_id.as_deref(), Some(r"PCI\VEN_10DE&DEV_2684\1"));
    assert_eq!(g0.temperature_celsius, MetricValue::Available(64.0));

    // Switch to secondary NVIDIA GPU -> polls 0000:04:00.0 -> 51.0 C, still only 1 NVML init
    sampler.update_selection(MetricsSelection {
        gpu_id: Some(r"PCI\VEN_10DE&DEV_2786\2".into()),
        nic_id: None,
    });
    let MetricValue::Available(g1) = sampler.sample(t0 + Duration::from_secs(1)).gpu else {
        panic!("expected Available GPU metrics");
    };
    assert_eq!(g1.temperature_celsius, MetricValue::Available(51.0));

    // Switch to Intel iGPU -> Unsupported, NVML not queried for Intel BDF
    sampler.update_selection(MetricsSelection {
        gpu_id: Some(r"PCI\VEN_8086&DEV_0001\0".into()),
        nic_id: None,
    });
    let MetricValue::Available(g2) = sampler.sample(t0 + Duration::from_secs(2)).gpu else {
        panic!("expected Available GPU metrics");
    };
    assert_eq!(g2.temperature_celsius, MetricValue::Unsupported);

    let nvml_guard = nvml_state.lock().unwrap();
    assert_eq!(nvml_guard.load_calls, 1);
    assert_eq!(
        nvml_guard.queried_bdfs,
        vec!["0000:01:00.0".to_string(), "0000:04:00.0".to_string()]
    );
}

#[test]
fn skips_nvml_when_power_state_is_not_d0_or_query_fails_or_pnp_id_missing() {
    let luid = GpuLuid { high: 0, low: 10 };
    let rtx_sleeping = make_gpu(
        "NVIDIA GeForce RTX 4080",
        10,
        0x10DE,
        16 * GIB,
        Some(r"PCI\VEN_10DE&DEV_2704\1"),
        Some(1),
        Some("0000:01:00.0"),
    );
    let rtx_no_pnp = make_gpu(
        "NVIDIA GeForce RTX 4060",
        11,
        0x10DE,
        8 * GIB,
        None,
        Some(2),
        Some("0000:02:00.0"),
    );

    let (power, power_state) = ScriptedPowerStateProbe::new([(
        r"PCI\VEN_10DE&DEV_2704\1",
        Ok(GpuPowerState::LowPower),
    )]);
    let (nvml, nvml_state) = ScriptedNvmlBackend::new(
        Ok(()),
        [
            ("0000:01:00.0", Ok(58.0)),
            ("0000:02:00.0", Ok(49.0)),
        ],
    );

    let probes = ProbeBundle::default()
        .with_gpu_discovery(StaticGpuDiscoveryProbe {
            adapters: vec![rtx_sleeping, rtx_no_pnp],
        })
        .with_gpu_pdh(StaticGpuPdhProbe {
            sample: GpuPdhSample {
                engine_entries: vec![GpuEngineEntry {
                    luid,
                    engine_type: "3D".into(),
                    utilization_percent: 33.0,
                }],
                memory_entries: vec![GpuMemoryEntry {
                    luid,
                    dedicated_used_bytes: 3 * GIB,
                }],
                ..Default::default()
            },
        })
        .with_gpu_power_state(power)
        .with_nvml_backend(nvml);

    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();

    let t0 = Instant::now();
    // 1. Device in LowPower (D3) -> NVML must NOT be loaded or called; usage/VRAM unaffected.
    let _ = sampler.sample(t0);
    let MetricValue::Available(g1) = sampler.sample(t0 + Duration::from_secs(1)).gpu else {
        panic!("expected Available GPU metrics");
    };
    assert_eq!(g1.temperature_celsius, MetricValue::Unsupported);
    assert_eq!(g1.usage_percent, MetricValue::Available(33.0));
    assert_eq!(g1.vram_used_bytes, MetricValue::Available(3 * GIB));
    assert_eq!(nvml_state.lock().unwrap().load_calls, 0);
    assert!(nvml_state.lock().unwrap().queried_bdfs.is_empty());

    // 2. CfgMgr32 power-state query fails -> conservatively skip NVML.
    power_state
        .lock()
        .unwrap()
        .states
        .insert(
            r"PCI\VEN_10DE&DEV_2704\1".into(),
            Err(ProbeError::Unavailable("CM_Get_DevNode_PropertyW failed".into())),
        );
    let MetricValue::Available(g2) = sampler.sample(t0 + Duration::from_secs(2)).gpu else {
        panic!("expected Available GPU metrics");
    };
    assert_eq!(g2.temperature_celsius, MetricValue::Unsupported);
    assert_eq!(nvml_state.lock().unwrap().load_calls, 0);
    assert!(nvml_state.lock().unwrap().queried_bdfs.is_empty());

    // 3. Active GPU has no PnP Instance ID -> cannot confirm D0 -> conservatively skip NVML.
    sampler.update_selection(MetricsSelection {
        gpu_id: Some("ven_10de_dev_000b_subsys_00000000_rev_01_1".into()),
        nic_id: None,
    });
    let MetricValue::Available(g3) = sampler.sample(t0 + Duration::from_secs(3)).gpu else {
        panic!("expected Available GPU metrics");
    };
    assert_eq!(g3.temperature_celsius, MetricValue::Unsupported);
    assert_eq!(nvml_state.lock().unwrap().load_calls, 0);
    assert!(nvml_state.lock().unwrap().queried_bdfs.is_empty());
}

// ---------------------------------------------------------------------------
// Slice 2: One-shot NVML session probing (missing nvml.dll / symbol mismatch)
// ---------------------------------------------------------------------------

#[test]
fn missing_nvml_dll_is_probed_at_most_once_across_samples_selection_and_refresh() {
    let rtx_a = make_gpu(
        "NVIDIA GeForce RTX 4090",
        20,
        0x10DE,
        24 * GIB,
        Some(r"PCI\VEN_10DE&DEV_2684\A"),
        Some(1),
        Some("0000:01:00.0"),
    );
    let rtx_b = make_gpu(
        "NVIDIA GeForce RTX 4070",
        21,
        0x10DE,
        12 * GIB,
        Some(r"PCI\VEN_10DE&DEV_2786\B"),
        Some(2),
        Some("0000:02:00.0"),
    );

    let (power, _) = ScriptedPowerStateProbe::new([
        (r"PCI\VEN_10DE&DEV_2684\A", Ok(GpuPowerState::D0)),
        (r"PCI\VEN_10DE&DEV_2786\B", Ok(GpuPowerState::D0)),
    ]);
    let (nvml, nvml_state) = ScriptedNvmlBackend::new(
        Err(NvmlLoadError::LibraryMissing("nvml.dll not found".into())),
        [],
    );

    let probes = ProbeBundle::default()
        .with_gpu_discovery(StaticGpuDiscoveryProbe {
            adapters: vec![rtx_a, rtx_b],
        })
        .with_gpu_power_state(power)
        .with_nvml_backend(nvml);

    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();

    let t0 = Instant::now();
    // Sample 1 triggers the single LoadLibraryW attempt and marks NVML permanently unavailable.
    let MetricValue::Available(g0) = sampler.sample(t0).gpu else {
        panic!("expected Available GPU metrics");
    };
    assert_eq!(g0.temperature_celsius, MetricValue::Unsupported);
    assert_eq!(nvml_state.lock().unwrap().load_calls, 1);

    // Subsequent sample() must NOT retry LoadLibraryW.
    let MetricValue::Available(g1) = sampler.sample(t0 + Duration::from_secs(1)).gpu else {
        panic!("expected Available GPU metrics");
    };
    assert_eq!(g1.temperature_celsius, MetricValue::Unsupported);

    // update_selection() to another NVIDIA GPU must NOT retry LoadLibraryW.
    sampler.update_selection(MetricsSelection {
        gpu_id: Some(r"PCI\VEN_10DE&DEV_2786\B".into()),
        nic_id: None,
    });
    let MetricValue::Available(g2) = sampler.sample(t0 + Duration::from_secs(2)).gpu else {
        panic!("expected Available GPU metrics");
    };
    assert_eq!(g2.temperature_celsius, MetricValue::Unsupported);

    // refresh_devices() and reset_baseline() must NOT retry LoadLibraryW.
    sampler.refresh_devices();
    sampler.reset_baseline();
    let MetricValue::Available(g3) = sampler.sample(t0 + Duration::from_secs(3)).gpu else {
        panic!("expected Available GPU metrics");
    };
    assert_eq!(g3.temperature_celsius, MetricValue::Unsupported);

    let nvml_guard = nvml_state.lock().unwrap();
    assert_eq!(nvml_guard.load_calls, 1);
    assert!(nvml_guard.queried_bdfs.is_empty());
}

#[test]
fn mismatched_nvml_symbols_are_probed_at_most_once_per_session() {
    let rtx = make_gpu(
        "NVIDIA GeForce RTX 4080",
        30,
        0x10DE,
        16 * GIB,
        Some(r"PCI\VEN_10DE&DEV_2704\1"),
        Some(1),
        Some("0000:01:00.0"),
    );

    let (power, _) = ScriptedPowerStateProbe::new([(
        r"PCI\VEN_10DE&DEV_2704\1",
        Ok(GpuPowerState::D0),
    )]);
    let (nvml, nvml_state) = ScriptedNvmlBackend::new(
        Err(NvmlLoadError::SymbolMissing(
            "nvmlDeviceGetHandleByPciBusId_v2".into(),
        )),
        [],
    );

    let probes = ProbeBundle::default()
        .with_gpu_discovery(StaticGpuDiscoveryProbe {
            adapters: vec![rtx],
        })
        .with_gpu_power_state(power)
        .with_nvml_backend(nvml);

    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();
    let t0 = Instant::now();

    for step in 0..4 {
        if step == 2 {
            sampler.refresh_devices();
        }
        let MetricValue::Available(g) = sampler.sample(t0 + Duration::from_secs(step)).gpu else {
            panic!("expected Available GPU metrics");
        };
        assert_eq!(g.temperature_celsius, MetricValue::Unsupported);
    }

    let nvml_guard = nvml_state.lock().unwrap();
    assert_eq!(nvml_guard.load_calls, 1);
    assert!(nvml_guard.queried_bdfs.is_empty());
}

// ---------------------------------------------------------------------------
// Slice 3: PermissionRestricted mapping, non-finite sanitization, and
//          channel fault isolation
// ---------------------------------------------------------------------------

struct OkMemoryProbe;

impl MemoryProbe for OkMemoryProbe {
    fn read_memory(&mut self) -> Result<MemoryRawSample, ProbeError> {
        Ok(MemoryRawSample {
            total_bytes: 32 * GIB,
            avail_bytes: 16 * GIB,
        })
    }
}

#[test]
fn maps_nvml_permission_denied_sanitizes_non_finite_and_isolates_failures() {
    let luid = GpuLuid { high: 0, low: 40 };
    let rtx = make_gpu(
        "NVIDIA GeForce RTX 4090",
        40,
        0x10DE,
        24 * GIB,
        Some(r"PCI\VEN_10DE&DEV_2684\1"),
        Some(1),
        Some("0000:01:00.0"),
    );

    let (power, _) = ScriptedPowerStateProbe::new([(
        r"PCI\VEN_10DE&DEV_2684\1",
        Ok(GpuPowerState::D0),
    )]);
    let (nvml, nvml_state) = ScriptedNvmlBackend::new(
        Ok(()),
        [("0000:01:00.0", Err(ProbeError::PermissionRestricted))],
    );

    let probes = ProbeBundle::default()
        .with_memory(OkMemoryProbe)
        .with_gpu_discovery(StaticGpuDiscoveryProbe {
            adapters: vec![rtx],
        })
        .with_gpu_pdh(StaticGpuPdhProbe {
            sample: GpuPdhSample {
                engine_entries: vec![GpuEngineEntry {
                    luid,
                    engine_type: "3D".into(),
                    utilization_percent: 61.5,
                }],
                memory_entries: vec![GpuMemoryEntry {
                    luid,
                    dedicated_used_bytes: 6 * GIB,
                }],
                ..Default::default()
            },
        })
        .with_gpu_power_state(power)
        .with_nvml_backend(nvml);

    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();

    let t0 = Instant::now();
    let _ = sampler.sample(t0);

    // 1. NVML_ERROR_NO_PERMISSION -> PermissionRestricted; GPU usage/VRAM & memory unaffected.
    let s1 = sampler.sample(t0 + Duration::from_secs(1));
    assert!(s1.memory.is_available());
    let MetricValue::Available(g1) = s1.gpu else {
        panic!("expected Available GPU metrics");
    };
    assert_eq!(g1.temperature_celsius, MetricValue::PermissionRestricted);
    assert_eq!(g1.usage_percent, MetricValue::Available(61.5));
    assert_eq!(g1.vram_used_bytes, MetricValue::Available(6 * GIB));
    assert_eq!(g1.vram_total_bytes, MetricValue::Available(24 * GIB));

    // 2. Non-finite readings (NaN, +Inf, -Inf) are sanitized to Unsupported.
    for (idx, bad_val) in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY]
        .into_iter()
        .enumerate()
    {
        nvml_state
            .lock()
            .unwrap()
            .temps_by_bdf
            .insert("0000:01:00.0".into(), Ok(bad_val));
        let snap = sampler.sample(t0 + Duration::from_secs(2 + idx as u64));
        let MetricValue::Available(g) = snap.gpu else {
            panic!("expected Available GPU metrics");
        };
        assert_eq!(g.temperature_celsius, MetricValue::Unsupported);
        assert_eq!(g.usage_percent, MetricValue::Available(61.5));
        assert!(snap.memory.is_available());
    }

    // 3. Recovery to finite temperature works on the next tick.
    nvml_state
        .lock()
        .unwrap()
        .temps_by_bdf
        .insert("0000:01:00.0".into(), Ok(72.0));
    let MetricValue::Available(g_ok) = sampler.sample(t0 + Duration::from_secs(6)).gpu else {
        panic!("expected Available GPU metrics");
    };
    assert_eq!(g_ok.temperature_celsius, MetricValue::Available(72.0));
}

#[test]
fn nvml_init_permission_denied_maps_to_permission_restricted_without_retrying_load() {
    let rtx = make_gpu(
        "NVIDIA GeForce RTX 4070",
        41,
        0x10DE,
        12 * GIB,
        Some(r"PCI\VEN_10DE&DEV_2786\1"),
        Some(1),
        Some("0000:01:00.0"),
    );

    let (power, _) = ScriptedPowerStateProbe::new([(
        r"PCI\VEN_10DE&DEV_2786\1",
        Ok(GpuPowerState::D0),
    )]);
    // NVML_ERROR_NO_PERMISSION == 4
    let (nvml, nvml_state) =
        ScriptedNvmlBackend::new(Err(NvmlLoadError::InitFailed(4)), []);

    let probes = ProbeBundle::default()
        .with_gpu_discovery(StaticGpuDiscoveryProbe {
            adapters: vec![rtx],
        })
        .with_gpu_power_state(power)
        .with_nvml_backend(nvml);

    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();
    let t0 = Instant::now();

    let MetricValue::Available(g0) = sampler.sample(t0).gpu else {
        panic!("expected Available GPU metrics");
    };
    assert_eq!(g0.temperature_celsius, MetricValue::PermissionRestricted);

    sampler.refresh_devices();
    let MetricValue::Available(g1) = sampler.sample(t0 + Duration::from_secs(1)).gpu else {
        panic!("expected Available GPU metrics");
    };
    assert_eq!(g1.temperature_celsius, MetricValue::PermissionRestricted);
    assert_eq!(nvml_state.lock().unwrap().load_calls, 1);
}

// ---------------------------------------------------------------------------
// Slice 4: Vendor-extensible GpuThermalProbe seam (future AMD/Intel adapters)
// ---------------------------------------------------------------------------

struct MockAmdThermalProbe {
    calls: Arc<Mutex<usize>>,
    temp_c: f32,
}

impl GpuThermalProbe for MockAmdThermalProbe {
    fn supports(&self, target: &GpuThermalTarget) -> bool {
        target.vendor_id == 0x1002
    }

    fn read_temperature_celsius(&mut self, _target: &GpuThermalTarget) -> Result<f32, ProbeError> {
        *self.calls.lock().unwrap() += 1;
        Ok(self.temp_c)
    }
}

#[test]
fn supports_extensible_vendor_thermal_probe_behind_same_d0_gate() {
    let amd_dgpu = make_gpu(
        "AMD Radeon RX 7900 XTX",
        50,
        0x1002,
        24 * GIB,
        Some(r"PCI\VEN_1002&DEV_744C\1"),
        Some(3),
        Some("0000:03:00.0"),
    );

    let (power, power_state) = ScriptedPowerStateProbe::new([(
        r"PCI\VEN_1002&DEV_744C\1",
        Ok(GpuPowerState::D0),
    )]);
    let (nvml, nvml_state) = ScriptedNvmlBackend::new(Ok(()), []);
    let amd_calls = Arc::new(Mutex::new(0usize));

    let probes = ProbeBundle::default()
        .with_gpu_discovery(StaticGpuDiscoveryProbe {
            adapters: vec![amd_dgpu],
        })
        .with_gpu_power_state(power)
        .with_nvml_backend(nvml)
        .with_gpu_thermal(MockAmdThermalProbe {
            calls: Arc::clone(&amd_calls),
            temp_c: 59.5,
        });

    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();
    let t0 = Instant::now();

    // In D0 -> AMD thermal probe runs; NVIDIA NVML is never loaded.
    let MetricValue::Available(g0) = sampler.sample(t0).gpu else {
        panic!("expected Available GPU metrics");
    };
    assert_eq!(g0.temperature_celsius, MetricValue::Available(59.5));
    assert_eq!(*amd_calls.lock().unwrap(), 1);
    assert_eq!(nvml_state.lock().unwrap().load_calls, 0);

    // In LowPower -> D0 gate blocks AMD thermal probe too.
    power_state
        .lock()
        .unwrap()
        .states
        .insert(r"PCI\VEN_1002&DEV_744C\1".into(), Ok(GpuPowerState::LowPower));
    let MetricValue::Available(g1) = sampler.sample(t0 + Duration::from_secs(1)).gpu else {
        panic!("expected Available GPU metrics");
    };
    assert_eq!(g1.temperature_celsius, MetricValue::Unsupported);
    assert_eq!(*amd_calls.lock().unwrap(), 1);
}
