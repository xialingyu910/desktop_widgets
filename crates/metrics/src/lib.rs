use std::fmt;
use std::time::Instant;

use contracts::{MetricSnapshot, MetricsSelection};

/// Synchronous live **Metric Snapshot** sampler (`C-01@v1`).
pub struct MetricsSampler {
    _private: (),
}

/// Initialization error for [`MetricsSampler`].
#[derive(Debug)]
pub enum MetricsInitError {
    ChannelSetupFailed(String),
}

impl fmt::Display for MetricsInitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ChannelSetupFailed(msg) => write!(f, "metrics channel setup failed: {msg}"),
        }
    }
}

impl std::error::Error for MetricsInitError {}

impl MetricsSampler {
    pub fn new(_selection: MetricsSelection) -> Result<Self, MetricsInitError> {
        todo!("C-01@v1: MetricsSampler::new")
    }

    pub fn sample(&mut self, _now: Instant) -> MetricSnapshot {
        todo!("C-01@v1: MetricsSampler::sample")
    }

    pub fn reset_baseline(&mut self) {
        todo!("C-01@v1: MetricsSampler::reset_baseline")
    }

    pub fn update_selection(&mut self, _selection: MetricsSelection) {
        todo!("C-01@v1: MetricsSampler::update_selection")
    }

    pub fn refresh_devices(&mut self) {
        todo!("C-01@v1: MetricsSampler::refresh_devices")
    }
}
