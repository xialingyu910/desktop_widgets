//! Physical NIC throughput channel stub (to be implemented in ticket #22).

use std::time::Instant;

use contracts::{MetricValue, NetworkMetrics, NicDescriptor};

pub(crate) struct NetworkChannel {
    selected_nic_id: Option<String>,
}

impl NetworkChannel {
    pub(crate) fn new(selected_nic_id: Option<String>) -> Self {
        Self { selected_nic_id }
    }

    pub(crate) const fn is_setup_ok(&self) -> bool {
        false
    }

    pub(crate) fn sample(
        &mut self,
        _now: Instant,
        _dt_valid: bool,
    ) -> (MetricValue<NetworkMetrics>, Vec<NicDescriptor>) {
        let _ = &self.selected_nic_id;
        (MetricValue::Unsupported, Vec::new())
    }

    pub(crate) fn reset_baseline(&mut self) {}

    pub(crate) fn update_selection(&mut self, selected_nic_id: Option<String>) {
        self.selected_nic_id = selected_nic_id;
    }

    pub(crate) fn refresh_devices(&mut self) {}
}
