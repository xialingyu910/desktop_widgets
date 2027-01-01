#![cfg(feature = "test-support")]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use contracts::{MemoryMetrics, MetricValue, MetricsSelection, NetworkMetrics, NicDescriptor};
use metrics::MetricsSampler;
use metrics::test_support::{
    MemoryProbe, MemoryRawSample, NetworkProbe, ProbeBundle, ProbeError, RawNetworkInterface,
};

// ---------------------------------------------------------------------------
// Deterministic network probe double
// ---------------------------------------------------------------------------

#[derive(Default)]
struct NetworkScriptState {
    setup: Option<Result<(), ProbeError>>,
    snapshots: VecDeque<Result<Vec<RawNetworkInterface>, ProbeError>>,
    default_snapshot: Option<Result<Vec<RawNetworkInterface>, ProbeError>>,
}

#[derive(Clone)]
struct ScriptedNetworkProbe {
    state: Arc<Mutex<NetworkScriptState>>,
}

impl ScriptedNetworkProbe {
    fn new(setup: Result<(), ProbeError>) -> (Self, Arc<Mutex<NetworkScriptState>>) {
        let state = Arc::new(Mutex::new(NetworkScriptState {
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

impl NetworkProbe for ScriptedNetworkProbe {
    fn check_setup(&mut self) -> Result<(), ProbeError> {
        self.state.lock().unwrap().setup.clone().unwrap_or(Ok(()))
    }

    fn read_interfaces(&mut self) -> Result<Vec<RawNetworkInterface>, ProbeError> {
        let mut s = self.state.lock().unwrap();
        if let Some(next) = s.snapshots.pop_front() {
            next
        } else {
            s.default_snapshot
                .clone()
                .unwrap_or(Err(ProbeError::Unavailable("no network snapshot".into())))
        }
    }
}

fn physical_nic(
    guid: &str,
    name: &str,
    is_oper_up: bool,
    in_octets: u64,
    out_octets: u64,
) -> RawNetworkInterface {
    RawNetworkInterface {
        interface_guid: guid.to_string(),
        name: name.to_string(),
        is_loopback: false,
        is_hardware: true,
        is_filter: false,
        is_oper_up,
        in_octets,
        out_octets,
    }
}

// ---------------------------------------------------------------------------
// 1. Physical NIC filtering & default aggregation
// ---------------------------------------------------------------------------

#[test]
fn excludes_loopback_virtual_and_filter_interfaces_and_aggregates_active_physical_nics() {
    let (net, state) = ScriptedNetworkProbe::new(Ok(()));
    {
        let mut s = state.lock().unwrap();
        // Sample 0 (baseline): 3 physical NICs (2 active, 1 down) + loopback + virtual VPN + NDIS filter.
        s.snapshots.push_back(Ok(vec![
            RawNetworkInterface {
                interface_guid: "00000000-0000-0000-0000-000000000001".into(),
                name: "Loopback Pseudo-Interface 1".into(),
                is_loopback: true,
                is_hardware: true,
                is_filter: false,
                is_oper_up: true,
                in_octets: 1_000,
                out_octets: 1_000,
            },
            RawNetworkInterface {
                interface_guid: "00000000-0000-0000-0000-000000000002".into(),
                name: "WireGuard Tunnel".into(),
                is_loopback: false,
                is_hardware: false,
                is_filter: false,
                is_oper_up: true,
                in_octets: 5_000,
                out_octets: 5_000,
            },
            RawNetworkInterface {
                interface_guid: "00000000-0000-0000-0000-000000000003".into(),
                name: "Ethernet-WFP Native MAC Layer LightWeight Filter".into(),
                is_loopback: false,
                is_hardware: true,
                is_filter: true,
                is_oper_up: true,
                in_octets: 10_000,
                out_octets: 2_000,
            },
            physical_nic(
                "11111111-1111-1111-1111-111111111111",
                "Ethernet",
                true,
                10_000,
                2_000,
            ),
            physical_nic(
                "22222222-2222-2222-2222-222222222222",
                "Wi-Fi",
                true,
                50_000,
                20_000,
            ),
            physical_nic(
                "33333333-3333-3333-3333-333333333333",
                "USB LAN",
                false,
                7_000,
                3_000,
            ),
        ]));

        // Sample 1 (+2s):
        // - Loopback, virtual, filter all jump wildly -> must be excluded
        // - Ethernet (up): +4_000 in, +2_000 out -> 2_000 B/s down, 1_000 B/s up
        // - Wi-Fi (up):    +6_000 in, +1_000 out -> 3_000 B/s down,   500 B/s up
        // - USB LAN (down): +9_000 in, +9_000 out -> excluded from active aggregation
        // Expected aggregate: 5_000 B/s down, 1_500 B/s up.
        s.snapshots.push_back(Ok(vec![
            RawNetworkInterface {
                interface_guid: "00000000-0000-0000-0000-000000000001".into(),
                name: "Loopback Pseudo-Interface 1".into(),
                is_loopback: true,
                is_hardware: true,
                is_filter: false,
                is_oper_up: true,
                in_octets: 999_000,
                out_octets: 999_000,
            },
            RawNetworkInterface {
                interface_guid: "00000000-0000-0000-0000-000000000002".into(),
                name: "WireGuard Tunnel".into(),
                is_loopback: false,
                is_hardware: false,
                is_filter: false,
                is_oper_up: true,
                in_octets: 888_000,
                out_octets: 888_000,
            },
            RawNetworkInterface {
                interface_guid: "00000000-0000-0000-0000-000000000003".into(),
                name: "Ethernet-WFP Native MAC Layer LightWeight Filter".into(),
                is_loopback: false,
                is_hardware: true,
                is_filter: true,
                is_oper_up: true,
                in_octets: 777_000,
                out_octets: 777_000,
            },
            physical_nic(
                "11111111-1111-1111-1111-111111111111",
                "Ethernet",
                true,
                14_000,
                4_000,
            ),
            physical_nic(
                "22222222-2222-2222-2222-222222222222",
                "Wi-Fi",
                true,
                56_000,
                21_000,
            ),
            physical_nic(
                "33333333-3333-3333-3333-333333333333",
                "USB LAN",
                false,
                16_000,
                12_000,
            ),
        ]));
    }

    let probes = ProbeBundle::default().with_network(net);
    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes)
        .expect("network probe setup ok");

    let expected_nics = vec![
        NicDescriptor {
            id: "11111111-1111-1111-1111-111111111111".into(),
            name: "Ethernet".into(),
            is_active: true,
        },
        NicDescriptor {
            id: "22222222-2222-2222-2222-222222222222".into(),
            name: "Wi-Fi".into(),
            is_active: true,
        },
        NicDescriptor {
            id: "33333333-3333-3333-3333-333333333333".into(),
            name: "USB LAN".into(),
            is_active: false,
        },
    ];

    let t0 = Instant::now();
    let s0 = sampler.sample(t0);
    assert_eq!(s0.network, MetricValue::Unsupported);
    assert_eq!(s0.available_nics, expected_nics);

    let s1 = sampler.sample(t0 + Duration::from_secs(2));
    assert_eq!(s1.available_nics, expected_nics);
    assert_eq!(
        s1.network,
        MetricValue::Available(NetworkMetrics {
            download_bytes_per_sec: 5_000,
            upload_bytes_per_sec: 1_500,
        })
    );
}

// ---------------------------------------------------------------------------
// 2. Locked single-NIC mode, down NIC -> 0 B/s, absent NIC -> Unsupported
// ---------------------------------------------------------------------------

#[test]
fn locked_mode_reports_single_nic_zero_when_down_and_unsupported_when_absent() {
    let eth_id = "11111111-1111-1111-1111-111111111111";
    let wifi_id = "22222222-2222-2222-2222-222222222222";

    let (net, state) = ScriptedNetworkProbe::new(Ok(()));
    {
        let mut s = state.lock().unwrap();
        // t0: both NICs up (baseline)
        s.snapshots.push_back(Ok(vec![
            physical_nic(eth_id, "Ethernet", true, 10_000, 5_000),
            physical_nic(wifi_id, "Wi-Fi", true, 20_000, 10_000),
        ]));
        // t1 (+1s): Ethernet +3_000/+1_000, Wi-Fi +9_000/+4_000 -> locked to Ethernet only
        s.snapshots.push_back(Ok(vec![
            physical_nic(eth_id, "Ethernet", true, 13_000, 6_000),
            physical_nic(wifi_id, "Wi-Fi", true, 29_000, 14_000),
        ]));
        // t2 (+2s): Ethernet goes DOWN (even with residual counter movement), Wi-Fi still busy -> Available(0, 0)
        s.snapshots.push_back(Ok(vec![
            physical_nic(eth_id, "Ethernet", false, 13_500, 6_500),
            physical_nic(wifi_id, "Wi-Fi", true, 39_000, 24_000),
        ]));
        // t3 (+3s): Ethernet disappears completely while Wi-Fi is still active -> Unsupported (no fallback to Wi-Fi)
        s.snapshots.push_back(Ok(vec![physical_nic(
            wifi_id, "Wi-Fi", true, 49_000, 34_000,
        )]));
    }

    let selection = MetricsSelection {
        gpu_id: None,
        nic_id: Some(eth_id.into()),
    };
    let probes = ProbeBundle::default().with_network(net);
    let mut sampler = MetricsSampler::with_probes(selection, probes).unwrap();

    let t0 = Instant::now();
    assert_eq!(sampler.sample(t0).network, MetricValue::Unsupported);

    // Locked to Ethernet while up: ignores Wi-Fi's +9_000/+4_000
    let s1 = sampler.sample(t0 + Duration::from_secs(1));
    assert_eq!(
        s1.network,
        MetricValue::Available(NetworkMetrics {
            download_bytes_per_sec: 3_000,
            upload_bytes_per_sec: 1_000,
        })
    );

    // Locked to Ethernet while down: reports Available(0, 0) and is_active == false
    let s2 = sampler.sample(t0 + Duration::from_secs(2));
    assert_eq!(
        s2.network,
        MetricValue::Available(NetworkMetrics {
            download_bytes_per_sec: 0,
            upload_bytes_per_sec: 0,
        })
    );
    assert_eq!(s2.available_nics[0].id, eth_id);
    assert!(!s2.available_nics[0].is_active);

    // Locked to Ethernet when absent: Unsupported (must NOT silently aggregate Wi-Fi)
    let s3 = sampler.sample(t0 + Duration::from_secs(3));
    assert_eq!(s3.network, MetricValue::Unsupported);
    assert_eq!(
        s3.available_nics,
        vec![NicDescriptor {
            id: wifi_id.into(),
            name: "Wi-Fi".into(),
            is_active: true,
        }]
    );
}

#[test]
fn update_selection_and_refresh_devices_take_effect_on_next_sample() {
    let eth_id = "11111111-1111-1111-1111-111111111111";
    let wifi_id = "22222222-2222-2222-2222-222222222222";
    let usb_id = "33333333-3333-3333-3333-333333333333";

    let (net, state) = ScriptedNetworkProbe::new(Ok(()));
    {
        let mut s = state.lock().unwrap();
        // t0: baseline with Ethernet + Wi-Fi
        s.snapshots.push_back(Ok(vec![
            physical_nic(eth_id, "Ethernet", true, 1_000, 1_000),
            physical_nic(wifi_id, "Wi-Fi", true, 2_000, 2_000),
        ]));
        // t1 (+1s): after update_selection(Some(wifi_id)) -> only Wi-Fi (+400/+200)
        s.snapshots.push_back(Ok(vec![
            physical_nic(eth_id, "Ethernet", true, 2_000, 1_500),
            physical_nic(wifi_id, "Wi-Fi", true, 2_400, 2_200),
        ]));
        // t2 (+2s): after update_selection(None) + refresh_devices() with newly plugged USB NIC
        s.snapshots.push_back(Ok(vec![
            physical_nic(eth_id, "Ethernet", true, 3_000, 2_000),
            physical_nic(wifi_id, "Wi-Fi", true, 2_900, 2_500),
            physical_nic(usb_id, "USB Ethernet", true, 500_000, 250_000),
        ]));
    }

    let probes = ProbeBundle::default().with_network(net);
    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();

    let t0 = Instant::now();
    let _ = sampler.sample(t0);

    // Switch to locked Wi-Fi -> immediately takes effect on t1 without extra warmup.
    sampler.update_selection(MetricsSelection {
        gpu_id: None,
        nic_id: Some(wifi_id.into()),
    });
    let s1 = sampler.sample(t0 + Duration::from_secs(1));
    assert_eq!(
        s1.network,
        MetricValue::Available(NetworkMetrics {
            download_bytes_per_sec: 400,
            upload_bytes_per_sec: 200,
        })
    );

    // Switch back to aggregate and call refresh_devices -> picks up USB NIC in available_nics
    // and aggregates Ethernet (+1_000/+500) + Wi-Fi (+500/+300) without spiking on USB NIC.
    sampler.update_selection(MetricsSelection {
        gpu_id: None,
        nic_id: None,
    });
    sampler.refresh_devices();
    let s2 = sampler.sample(t0 + Duration::from_secs(2));
    assert_eq!(s2.available_nics.len(), 3);
    assert_eq!(s2.available_nics[2].id, usb_id);
    assert_eq!(
        s2.network,
        MetricValue::Available(NetworkMetrics {
            download_bytes_per_sec: 1_500,
            upload_bytes_per_sec: 800,
        })
    );
}

// ---------------------------------------------------------------------------
// 3. Hotplug baseline, counter reset/wrap clamping, reset_baseline & dt == 0
// ---------------------------------------------------------------------------

#[test]
fn newly_appearing_and_replugged_nic_establishes_baseline_without_hotplug_spike() {
    let eth_id = "11111111-1111-1111-1111-111111111111";
    let usb_id = "33333333-3333-3333-3333-333333333333";

    let (net, state) = ScriptedNetworkProbe::new(Ok(()));
    {
        let mut s = state.lock().unwrap();
        // t0: only Ethernet present
        s.snapshots.push_back(Ok(vec![physical_nic(
            eth_id, "Ethernet", true, 10_000, 5_000,
        )]));
        // t1 (+1s): USB NIC appears with huge cumulative counters -> must NOT spike!
        s.snapshots.push_back(Ok(vec![
            physical_nic(eth_id, "Ethernet", true, 11_000, 5_500),
            physical_nic(usb_id, "USB LAN", true, 9_000_000_000, 4_000_000_000),
        ]));
        // t2 (+2s): USB NIC now has a baseline -> +2_000/+1_000 included alongside Ethernet +1_000/+500
        s.snapshots.push_back(Ok(vec![
            physical_nic(eth_id, "Ethernet", true, 12_000, 6_000),
            physical_nic(usb_id, "USB LAN", true, 9_000_002_000, 4_000_001_000),
        ]));
        // t3 (+3s): USB NIC unplugged
        s.snapshots.push_back(Ok(vec![physical_nic(
            eth_id, "Ethernet", true, 13_000, 6_500,
        )]));
        // t4 (+4s): USB NIC replugged with higher counters -> stale baseline was pruned, so no spike!
        s.snapshots.push_back(Ok(vec![
            physical_nic(eth_id, "Ethernet", true, 14_000, 7_000),
            physical_nic(usb_id, "USB LAN", true, 15_000_000_000, 8_000_000_000),
        ]));
    }

    let probes = ProbeBundle::default().with_network(net);
    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();

    let t0 = Instant::now();
    assert_eq!(sampler.sample(t0).network, MetricValue::Unsupported);

    // t1: only Ethernet delta (+1_000 / +500), no USB hotplug spike
    assert_eq!(
        sampler.sample(t0 + Duration::from_secs(1)).network,
        MetricValue::Available(NetworkMetrics {
            download_bytes_per_sec: 1_000,
            upload_bytes_per_sec: 500,
        })
    );

    // t2: Ethernet (+1_000 / +500) + USB (+2_000 / +1_000)
    assert_eq!(
        sampler.sample(t0 + Duration::from_secs(2)).network,
        MetricValue::Available(NetworkMetrics {
            download_bytes_per_sec: 3_000,
            upload_bytes_per_sec: 1_500,
        })
    );

    // t3: USB unplugged -> Ethernet only
    assert_eq!(
        sampler.sample(t0 + Duration::from_secs(3)).network,
        MetricValue::Available(NetworkMetrics {
            download_bytes_per_sec: 1_000,
            upload_bytes_per_sec: 500,
        })
    );

    // t4: USB replugged -> no spike from stale pre-unplug baseline
    assert_eq!(
        sampler.sample(t0 + Duration::from_secs(4)).network,
        MetricValue::Available(NetworkMetrics {
            download_bytes_per_sec: 1_000,
            upload_bytes_per_sec: 500,
        })
    );
}

#[test]
fn counter_reset_or_wrap_clamps_nic_delta_to_zero_without_poisoning_other_nics() {
    let eth_id = "11111111-1111-1111-1111-111111111111";
    let wifi_id = "22222222-2222-2222-2222-222222222222";

    let (net, state) = ScriptedNetworkProbe::new(Ok(()));
    {
        let mut s = state.lock().unwrap();
        // t0: baseline
        s.snapshots.push_back(Ok(vec![
            physical_nic(eth_id, "Ethernet", true, 50_000, 40_000),
            physical_nic(wifi_id, "Wi-Fi", true, 10_000, 20_000),
        ]));
        // t1 (+1s): Ethernet counters reset/wrap (curr < prev) -> clamped to 0;
        //           Wi-Fi increases normally (+2_500 / +1_500) -> unaffected!
        s.snapshots.push_back(Ok(vec![
            physical_nic(eth_id, "Ethernet", true, 1_000, 500),
            physical_nic(wifi_id, "Wi-Fi", true, 12_500, 21_500),
        ]));
        // t2 (+2s): Ethernet resumes from new post-reset baseline (+600 / +300), Wi-Fi (+400 / +200)
        s.snapshots.push_back(Ok(vec![
            physical_nic(eth_id, "Ethernet", true, 1_600, 800),
            physical_nic(wifi_id, "Wi-Fi", true, 12_900, 21_700),
        ]));
    }

    let probes = ProbeBundle::default().with_network(net);
    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();

    let t0 = Instant::now();
    assert_eq!(sampler.sample(t0).network, MetricValue::Unsupported);

    assert_eq!(
        sampler.sample(t0 + Duration::from_secs(1)).network,
        MetricValue::Available(NetworkMetrics {
            download_bytes_per_sec: 2_500,
            upload_bytes_per_sec: 1_500,
        })
    );

    assert_eq!(
        sampler.sample(t0 + Duration::from_secs(2)).network,
        MetricValue::Available(NetworkMetrics {
            download_bytes_per_sec: 1_000,
            upload_bytes_per_sec: 500,
        })
    );
}

#[test]
fn reset_baseline_and_non_forward_dt_suppress_network_rate_without_spikes() {
    let eth_id = "11111111-1111-1111-1111-111111111111";

    let (net, state) = ScriptedNetworkProbe::new(Ok(()));
    {
        let mut s = state.lock().unwrap();
        // t0: baseline
        s.snapshots.push_back(Ok(vec![physical_nic(
            eth_id, "Ethernet", true, 1_000, 1_000,
        )]));
        // t1 (+1s): normal (+1_000 / +500)
        s.snapshots.push_back(Ok(vec![physical_nic(
            eth_id, "Ethernet", true, 2_000, 1_500,
        )]));
        // t1 again (dt == 0): must return Unsupported
        s.snapshots.push_back(Ok(vec![physical_nic(
            eth_id, "Ethernet", true, 9_000, 9_000,
        )]));
        // t0 (backwards dt): must return Unsupported
        s.snapshots.push_back(Ok(vec![physical_nic(
            eth_id, "Ethernet", true, 9_500, 9_500,
        )]));
        // After reset_baseline() at t2: establishes new baseline at 100_000 / 50_000 -> Unsupported
        s.snapshots.push_back(Ok(vec![physical_nic(
            eth_id, "Ethernet", true, 100_000, 50_000,
        )]));
        // t3 (+1s after t2): clean delta (+800 / +400), no spike from pre-reset baseline
        s.snapshots.push_back(Ok(vec![physical_nic(
            eth_id, "Ethernet", true, 100_800, 50_400,
        )]));
    }

    let probes = ProbeBundle::default().with_network(net);
    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes).unwrap();

    let t0 = Instant::now();
    let t1 = t0 + Duration::from_secs(1);
    let t2 = t1 + Duration::from_secs(1);
    let t3 = t2 + Duration::from_secs(1);

    assert_eq!(sampler.sample(t0).network, MetricValue::Unsupported);
    assert_eq!(
        sampler.sample(t1).network,
        MetricValue::Available(NetworkMetrics {
            download_bytes_per_sec: 1_000,
            upload_bytes_per_sec: 500,
        })
    );

    // dt == 0 -> Unsupported, available_nics still populated
    let s_zero = sampler.sample(t1);
    assert_eq!(s_zero.network, MetricValue::Unsupported);
    assert_eq!(s_zero.available_nics.len(), 1);

    // backwards timestamp -> Unsupported
    let s_back = sampler.sample(t0);
    assert_eq!(s_back.network, MetricValue::Unsupported);
    assert_eq!(s_back.available_nics.len(), 1);

    // reset_baseline() -> first sample after reset is Unsupported, next sample is clean delta
    sampler.reset_baseline();
    let s_reset = sampler.sample(t2);
    assert_eq!(s_reset.network, MetricValue::Unsupported);
    assert_eq!(s_reset.available_nics.len(), 1);

    let s_after = sampler.sample(t3);
    assert_eq!(
        s_after.network,
        MetricValue::Available(NetworkMetrics {
            download_bytes_per_sec: 800,
            upload_bytes_per_sec: 400,
        })
    );
}

// ---------------------------------------------------------------------------
// 4. OS failure & access-denied isolation
// ---------------------------------------------------------------------------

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

#[test]
fn os_errors_and_access_denied_degrade_only_network_channel() {
    let eth_id = "11111111-1111-1111-1111-111111111111";

    let (net, state) = ScriptedNetworkProbe::new(Err(ProbeError::PermissionRestricted));
    {
        let mut s = state.lock().unwrap();
        s.snapshots.push_back(Err(ProbeError::PermissionRestricted));
        s.snapshots
            .push_back(Err(ProbeError::Unavailable("GetIfTable2 failed".into())));
        // Recovery: first valid read after failures establishes baseline without spike.
        s.snapshots.push_back(Ok(vec![physical_nic(
            eth_id, "Ethernet", true, 50_000, 10_000,
        )]));
        s.snapshots.push_back(Ok(vec![physical_nic(
            eth_id, "Ethernet", true, 52_000, 11_000,
        )]));
    }

    let probes = ProbeBundle::default()
        .with_memory(FixedMemoryProbe {
            total_bytes: 16_000,
            avail_bytes: 8_000,
        })
        .with_network(net);
    let mut sampler = MetricsSampler::with_probes(MetricsSelection::default(), probes)
        .expect("memory ok so sampler initializes even when network probe fails setup");

    let expected_mem = MetricValue::Available(MemoryMetrics {
        usage_percent: 50.0,
        used_bytes: 8_000,
        total_bytes: 16_000,
    });

    let t0 = Instant::now();
    let s0 = sampler.sample(t0);
    assert_eq!(s0.network, MetricValue::PermissionRestricted);
    assert!(s0.available_nics.is_empty());
    assert_eq!(s0.memory, expected_mem);

    let s1 = sampler.sample(t0 + Duration::from_secs(1));
    assert_eq!(s1.network, MetricValue::Unsupported);
    assert!(s1.available_nics.is_empty());
    assert_eq!(s1.memory, expected_mem);

    // First successful read establishes baseline -> Unsupported, available_nics populated
    let s2 = sampler.sample(t0 + Duration::from_secs(2));
    assert_eq!(s2.network, MetricValue::Unsupported);
    assert_eq!(s2.available_nics.len(), 1);
    assert_eq!(s2.memory, expected_mem);

    // Next read produces valid throughput
    let s3 = sampler.sample(t0 + Duration::from_secs(3));
    assert_eq!(
        s3.network,
        MetricValue::Available(NetworkMetrics {
            download_bytes_per_sec: 2_000,
            upload_bytes_per_sec: 1_000,
        })
    );
    assert_eq!(s3.memory, expected_mem);
}

// ---------------------------------------------------------------------------
// 5. Native Windows GetIfTable2 smoke test
// ---------------------------------------------------------------------------

#[cfg(windows)]
#[test]
fn native_get_if_table2_probe_collects_valid_network_snapshot() {
    let mut sampler =
        MetricsSampler::new(MetricsSelection::default()).expect("native sampler should initialize");

    let t0 = Instant::now();
    let first = sampler.sample(t0);
    assert_eq!(first.network, MetricValue::Unsupported);

    for nic in &first.available_nics {
        assert_eq!(
            nic.id.len(),
            36,
            "InterfaceGuid should be formatted as canonical 36-char UUID, got {:?}",
            nic.id
        );
        assert!(
            !nic.name.is_empty(),
            "NIC descriptor name should not be empty for {}",
            nic.id
        );
    }

    std::thread::sleep(Duration::from_millis(50));
    let second = sampler.sample(Instant::now());
    assert!(
        second.network.is_available(),
        "expected live native network metrics after warmup, got {:?}",
        second.network
    );
}
