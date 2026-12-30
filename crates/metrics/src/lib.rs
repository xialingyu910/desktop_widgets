mod cpu;
mod disk;
mod gpu;
mod gpu_thermal;
mod memory;
mod network;
mod pdh;
mod probes;

use std::fmt;
use std::time::Instant;

use contracts::{MetricSnapshot, MetricsSelection};

use crate::cpu::CpuChannel;
use crate::disk::DiskChannel;
use crate::gpu::GpuChannel;
use crate::memory::MemoryChannel;
use crate::network::NetworkChannel;
use crate::probes::ProbeBundle;

/// Opt-in test seam exposing OS probe traits and [`ProbeBundle`] for black-box
/// integration testing of [`MetricsSampler`].
#[cfg(feature = "test-support")]
pub mod test_support {
    pub use crate::probes::{
        CpuFallbackProbe, CpuPdhProbe, CpuPdhSample, DiskPdhProbe, DiskPdhSample, GpuAdapterInfo,
        GpuDiscoveryProbe, GpuEngineEntry, GpuLuid, GpuMemoryEntry, GpuPdhProbe, GpuPdhSample,
        GpuPowerState, GpuPowerStateProbe, GpuThermalProbe, GpuThermalTarget, MemoryProbe,
        MemoryRawSample, NetworkProbe, NvmlBackend, NvmlLoadError, ProbeBundle, ProbeError,
        RawNetworkInterface, SystemTimesSample,
    };
}

/// Synchronous live **Metric Snapshot** sampler (`C-01@v1`).
pub struct MetricsSampler {
    cpu: CpuChannel,
    memory: MemoryChannel,
    gpu: GpuChannel,
    disk: DiskChannel,
    network: NetworkChannel,
    last_sample_at: Option<Instant>,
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
    pub fn new(selection: MetricsSelection) -> Result<Self, MetricsInitError> {
        Self::from_probes(selection, ProbeBundle::native())
    }

    #[cfg(feature = "test-support")]
    pub fn with_probes(
        selection: MetricsSelection,
        probes: ProbeBundle,
    ) -> Result<Self, MetricsInitError> {
        Self::from_probes(selection, probes)
    }

    fn from_probes(
        selection: MetricsSelection,
        probes: ProbeBundle,
    ) -> Result<Self, MetricsInitError> {
        let memory = MemoryChannel::new(probes.memory);
        let cpu = CpuChannel::new(probes.cpu_pdh, probes.cpu_fallback);
        let disk = DiskChannel::new(probes.disk_pdh);
        let network = NetworkChannel::new(selection.nic_id, probes.network);
        let gpu = GpuChannel::new(
            selection.gpu_id,
            probes.gpu_discovery,
            probes.gpu_pdh,
            probes.gpu_power_state,
            probes.gpu_thermal,
        );

        let any_ok = memory.is_setup_ok()
            || cpu.is_setup_ok()
            || disk.is_setup_ok()
            || network.is_setup_ok()
            || gpu.is_setup_ok();

        if !any_ok {
            return Err(MetricsInitError::ChannelSetupFailed(
                "all 5 metric channels failed fundamental setup".into(),
            ));
        }

        Ok(Self {
            cpu,
            memory,
            gpu,
            disk,
            network,
            last_sample_at: None,
        })
    }

    pub fn sample(&mut self, now: Instant) -> MetricSnapshot {
        let dt_valid = match self.last_sample_at {
            None => false,
            Some(prev) => now
                .checked_duration_since(prev)
                .is_some_and(|dt| !dt.is_zero()),
        };

        // Advance `last_sample_at` only on the first sample or strictly forward time.
        if self.last_sample_at.is_none() || dt_valid {
            self.last_sample_at = Some(now);
        }

        let memory = self.memory.sample();
        let cpu = self.cpu.sample(now, dt_valid);
        let (gpu, available_gpus) = self.gpu.sample(now, dt_valid);
        let disk = self.disk.sample(now, dt_valid);
        let (network, available_nics) = self.network.sample(now, dt_valid);

        MetricSnapshot {
            cpu,
            memory,
            gpu,
            disk,
            network,
            available_gpus,
            available_nics,
        }
    }

    pub fn reset_baseline(&mut self) {
        self.last_sample_at = None;
        self.cpu.reset_baseline();
        self.gpu.reset_baseline();
        self.disk.reset_baseline();
        self.network.reset_baseline();
    }

    pub fn update_selection(&mut self, selection: MetricsSelection) {
        self.gpu.update_selection(selection.gpu_id);
        self.network.update_selection(selection.nic_id);
    }

    pub fn refresh_devices(&mut self) {
        self.cpu.refresh_devices();
        self.gpu.refresh_devices();
        self.disk.refresh_devices();
        self.network.refresh_devices();
    }
}
