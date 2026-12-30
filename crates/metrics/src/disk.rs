//! Physical disk throughput channel stub (to be implemented in ticket #21).

use std::time::Instant;

use contracts::{DiskMetrics, MetricValue};

pub(crate) struct DiskChannel;

impl DiskChannel {
    pub(crate) fn new() -> Self {
        Self
    }

    pub(crate) const fn is_setup_ok(&self) -> bool {
        false
    }

    pub(crate) fn sample(&mut self, _now: Instant, _dt_valid: bool) -> MetricValue<DiskMetrics> {
        MetricValue::Unsupported
    }

    pub(crate) fn reset_baseline(&mut self) {}

    pub(crate) fn refresh_devices(&mut self) {}
}
