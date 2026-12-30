//! Physical NIC throughput channel backed by `GetIfTable2`.

use std::collections::HashMap;
use std::time::Instant;

use contracts::{MetricValue, NetworkMetrics, NicDescriptor};

use crate::probes::{NetworkProbe, ProbeError, RawNetworkInterface};

#[derive(Clone, Copy, Debug)]
struct NicBaseline {
    in_octets: u64,
    out_octets: u64,
    sampled_at: Instant,
}

pub(crate) struct NetworkChannel {
    probe: Box<dyn NetworkProbe>,
    selected_nic_id: Option<String>,
    baselines: HashMap<String, NicBaseline>,
    baseline_established: bool,
    setup_ok: bool,
}

impl NetworkChannel {
    pub(crate) fn new(selected_nic_id: Option<String>, mut probe: Box<dyn NetworkProbe>) -> Self {
        let setup_ok = probe.check_setup().is_ok();
        Self {
            probe,
            selected_nic_id,
            baselines: HashMap::new(),
            baseline_established: false,
            setup_ok,
        }
    }

    pub(crate) const fn is_setup_ok(&self) -> bool {
        self.setup_ok
    }

    pub(crate) fn sample(
        &mut self,
        now: Instant,
        dt_valid: bool,
    ) -> (MetricValue<NetworkMetrics>, Vec<NicDescriptor>) {
        let raw_interfaces = match self.probe.read_interfaces() {
            Ok(list) => list,
            Err(ProbeError::PermissionRestricted) => {
                return (MetricValue::PermissionRestricted, Vec::new());
            }
            Err(ProbeError::Unavailable(_) | ProbeError::NeedsBaseline) => {
                return (MetricValue::Unsupported, Vec::new());
            }
        };

        let physical: Vec<RawNetworkInterface> = raw_interfaces
            .into_iter()
            .filter(is_physical_nic)
            .collect();

        let available_nics: Vec<NicDescriptor> = physical
            .iter()
            .map(|iface| NicDescriptor {
                id: iface.interface_guid.clone(),
                name: iface.name.clone(),
                is_active: iface.is_oper_up,
            })
            .collect();

        if !self.baseline_established {
            self.record_baselines(&physical, now);
            self.baseline_established = true;
            return (MetricValue::Unsupported, available_nics);
        }

        if !dt_valid {
            return (MetricValue::Unsupported, available_nics);
        }

        let mut prev_baselines = std::mem::take(&mut self.baselines);
        let mut agg_down_bps = 0u64;
        let mut agg_up_bps = 0u64;
        let mut locked_reading: Option<NetworkMetrics> = None;

        for iface in &physical {
            let prev = prev_baselines.remove(&iface.interface_guid);
            self.baselines.insert(
                iface.interface_guid.clone(),
                NicBaseline {
                    in_octets: iface.in_octets,
                    out_octets: iface.out_octets,
                    sampled_at: now,
                },
            );

            let (nic_down, nic_up) = if iface.is_oper_up {
                prev.map_or((0, 0), |p| compute_nic_rates(p, iface, now))
            } else {
                (0, 0)
            };

            if iface.is_oper_up {
                agg_down_bps = agg_down_bps.saturating_add(nic_down);
                agg_up_bps = agg_up_bps.saturating_add(nic_up);
            }

            if self.selected_nic_id.as_deref() == Some(iface.interface_guid.as_str()) {
                locked_reading = Some(NetworkMetrics {
                    download_bytes_per_sec: nic_down,
                    upload_bytes_per_sec: nic_up,
                });
            }
        }

        let reading = match &self.selected_nic_id {
            None => MetricValue::Available(NetworkMetrics {
                download_bytes_per_sec: agg_down_bps,
                upload_bytes_per_sec: agg_up_bps,
            }),
            Some(_) => match locked_reading {
                Some(metrics) => MetricValue::Available(metrics),
                None => MetricValue::Unsupported,
            },
        };

        (reading, available_nics)
    }

    fn record_baselines(&mut self, physical: &[RawNetworkInterface], now: Instant) {
        self.baselines.clear();
        for iface in physical {
            self.baselines.insert(
                iface.interface_guid.clone(),
                NicBaseline {
                    in_octets: iface.in_octets,
                    out_octets: iface.out_octets,
                    sampled_at: now,
                },
            );
        }
    }

    pub(crate) fn reset_baseline(&mut self) {
        self.baselines.clear();
        self.baseline_established = false;
    }

    pub(crate) fn update_selection(&mut self, selected_nic_id: Option<String>) {
        self.selected_nic_id = selected_nic_id;
    }

    pub(crate) fn refresh_devices(&mut self) {}
}

fn is_physical_nic(iface: &RawNetworkInterface) -> bool {
    !iface.is_loopback && iface.is_hardware && !iface.is_filter
}

fn compute_nic_rates(prev: NicBaseline, curr: &RawNetworkInterface, now: Instant) -> (u64, u64) {
    let Some(dt) = now.checked_duration_since(prev.sampled_at) else {
        return (0, 0);
    };
    let dt_secs = dt.as_secs_f64();
    if !dt_secs.is_finite() || dt_secs <= 0.0 {
        return (0, 0);
    }

    let delta_in = curr.in_octets.saturating_sub(prev.in_octets);
    let delta_out = curr.out_octets.saturating_sub(prev.out_octets);

    (
        bytes_per_sec(delta_in, dt_secs),
        bytes_per_sec(delta_out, dt_secs),
    )
}

fn bytes_per_sec(delta_bytes: u64, dt_secs: f64) -> u64 {
    if delta_bytes == 0 || !dt_secs.is_finite() || dt_secs <= 0.0 {
        return 0;
    }
    let rate = (delta_bytes as f64) / dt_secs;
    if !rate.is_finite() || rate <= 0.0 {
        return 0;
    }
    if rate >= u64::MAX as f64 {
        return u64::MAX;
    }
    rate.round() as u64
}

#[cfg(windows)]
pub(crate) fn native_network_probe() -> Box<dyn NetworkProbe> {
    Box::new(Win32NetworkProbe)
}

#[cfg(not(windows))]
pub(crate) fn native_network_probe() -> Box<dyn NetworkProbe> {
    Box::new(UnsupportedNetworkProbe)
}

#[cfg(not(windows))]
struct UnsupportedNetworkProbe;

#[cfg(not(windows))]
impl NetworkProbe for UnsupportedNetworkProbe {
    fn check_setup(&mut self) -> Result<(), ProbeError> {
        Err(ProbeError::Unavailable("non-windows host".into()))
    }

    fn read_interfaces(&mut self) -> Result<Vec<RawNetworkInterface>, ProbeError> {
        Err(ProbeError::Unavailable("non-windows host".into()))
    }
}

#[cfg(windows)]
struct Win32NetworkProbe;

#[cfg(windows)]
struct MibIfTable2Guard(*mut windows_sys::Win32::NetworkManagement::IpHelper::MIB_IF_TABLE2);

#[cfg(windows)]
impl Drop for MibIfTable2Guard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was allocated by `GetIfTable2` and has not been freed yet.
            unsafe {
                windows_sys::Win32::NetworkManagement::IpHelper::FreeMibTable(
                    self.0 as *const std::ffi::c_void,
                );
            }
        }
    }
}

#[cfg(windows)]
fn format_guid(g: windows_sys::core::GUID) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7],
    )
}

#[cfg(windows)]
fn decode_utf16_z(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len]).trim().to_string()
}

#[cfg(windows)]
impl NetworkProbe for Win32NetworkProbe {
    fn check_setup(&mut self) -> Result<(), ProbeError> {
        self.read_interfaces().map(|_| ())
    }

    fn read_interfaces(&mut self) -> Result<Vec<RawNetworkInterface>, ProbeError> {
        use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, NO_ERROR};
        use windows_sys::Win32::NetworkManagement::IpHelper::{
            GetIfTable2, IF_TYPE_SOFTWARE_LOOPBACK, MIB_IF_TABLE2,
        };
        use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;

        // `MIB_IF_ROW2.InterfaceAndOperStatusFlags` bit positions per Windows SDK `netioapi.h`:
        // bit 0 = HardwareInterface, bit 1 = FilterInterface.
        const HARDWARE_INTERFACE_BIT: u8 = 1 << 0;
        const FILTER_INTERFACE_BIT: u8 = 1 << 1;

        let mut table_ptr: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        // SAFETY: `table_ptr` is a valid out-pointer; on `NO_ERROR`, `GetIfTable2`
        // allocates a table freed by `MibIfTable2Guard::drop` via `FreeMibTable`.
        let status = unsafe { GetIfTable2(&mut table_ptr) };
        if status == ERROR_ACCESS_DENIED {
            return Err(ProbeError::PermissionRestricted);
        }
        if status != NO_ERROR {
            return Err(ProbeError::Unavailable(format!(
                "GetIfTable2 failed with Win32 error {status}"
            )));
        }
        if table_ptr.is_null() {
            return Err(ProbeError::Unavailable(
                "GetIfTable2 returned null table pointer".into(),
            ));
        }

        let _guard = MibIfTable2Guard(table_ptr);

        // SAFETY: `table_ptr` is non-null and valid for `NumEntries` contiguous `MIB_IF_ROW2` items
        // starting at `Table`.
        let rows = unsafe {
            let num_entries = (*table_ptr).NumEntries as usize;
            let first_row = std::ptr::addr_of!((*table_ptr).Table)
                as *const windows_sys::Win32::NetworkManagement::IpHelper::MIB_IF_ROW2;
            std::slice::from_raw_parts(first_row, num_entries)
        };

        let mut interfaces = Vec::with_capacity(rows.len());
        for row in rows {
            let interface_guid = format_guid(row.InterfaceGuid);
            let alias = decode_utf16_z(&row.Alias);
            let name = if !alias.is_empty() {
                alias
            } else {
                let desc = decode_utf16_z(&row.Description);
                if !desc.is_empty() {
                    desc
                } else {
                    interface_guid.clone()
                }
            };

            let flags = row.InterfaceAndOperStatusFlags._bitfield;
            interfaces.push(RawNetworkInterface {
                interface_guid,
                name,
                is_loopback: row.Type == IF_TYPE_SOFTWARE_LOOPBACK,
                is_hardware: (flags & HARDWARE_INTERFACE_BIT) != 0,
                is_filter: (flags & FILTER_INTERFACE_BIT) != 0,
                is_oper_up: row.OperStatus == IfOperStatusUp,
                in_octets: row.InOctets,
                out_octets: row.OutOctets,
            });
        }

        Ok(interfaces)
    }
}
