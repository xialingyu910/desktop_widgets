//! GPU utilization, VRAM, and thermal channel stub (to be implemented in tickets #23 and #24).

use std::time::Instant;

use contracts::{GpuDescriptor, GpuMetrics, MetricValue};

pub(crate) struct GpuChannel {
    selected_gpu_id: Option<String>,
}

impl GpuChannel {
    pub(crate) fn new(selected_gpu_id: Option<String>) -> Self {
        Self { selected_gpu_id }
    }

    pub(crate) const fn is_setup_ok(&self) -> bool {
        false
    }

    pub(crate) fn sample(
        &mut self,
        _now: Instant,
        _dt_valid: bool,
    ) -> (MetricValue<GpuMetrics>, Vec<GpuDescriptor>) {
        let _ = &self.selected_gpu_id;
        (MetricValue::Unsupported, Vec::new())
    }

    pub(crate) fn reset_baseline(&mut self) {}

    pub(crate) fn update_selection(&mut self, selected_gpu_id: Option<String>) {
        self.selected_gpu_id = selected_gpu_id;
    }

    pub(crate) fn refresh_devices(&mut self) {}
}
