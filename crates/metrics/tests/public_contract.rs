//! Black-box contract test compiled WITHOUT `test-support` to verify that the
//! default build exposes the exact `C-01@v1` public surface and collects live
//! Memory and CPU readings on Windows.

use std::thread;
use std::time::{Duration, Instant};

use contracts::{MetricValue, MetricsSelection};
use metrics::{MetricsInitError, MetricsSampler};

#[test]
fn c01_v1_public_surface_and_live_memory_cpu_smoke() {
    let selection = MetricsSelection::default();
    let result: Result<MetricsSampler, MetricsInitError> = MetricsSampler::new(selection.clone());
    let mut sampler = result.expect("native MetricsSampler::new should succeed on Windows");

    let t0 = Instant::now();
    let first = sampler.sample(t0);

    // Memory is available immediately on the first sample.
    match first.memory {
        MetricValue::Available(mem) => {
            assert!(mem.total_bytes > 0);
            assert!(mem.used_bytes <= mem.total_bytes);
            assert!(mem.usage_percent.is_finite());
            assert!((0.0..=100.0).contains(&mem.usage_percent));
        }
        other => panic!("expected live Memory metrics on first sample, got {other:?}"),
    }

    // First sample is baseline for differential CPU.
    assert_eq!(first.cpu, MetricValue::Unsupported);
    // GPU returns Available when at least one hardware GPU is present (with
    // differential usage Unsupported on the baseline tick), or Unsupported
    // when no hardware GPU exists.
    if first.available_gpus.is_empty() {
        assert_eq!(first.gpu, MetricValue::Unsupported);
    } else {
        match &first.gpu {
            MetricValue::Available(gpu) => {
                assert!(gpu.active_gpu_id.is_some());
                assert!(gpu.active_gpu_name.is_some());
                assert_eq!(gpu.usage_percent, MetricValue::Unsupported);
                if let MetricValue::Available(temp) = gpu.temperature_celsius {
                    assert!(temp.is_finite());
                }
            }
            other => {
                panic!("expected Available GPU metrics when hardware GPU exists, got {other:?}")
            }
        }
    }
    // Differential channels (`disk`, `network`) return Unsupported on the first
    // baseline-establishing sample.
    assert_eq!(first.disk, MetricValue::Unsupported);
    assert_eq!(first.network, MetricValue::Unsupported);

    // Brief sleep to allow a real OS differential interval.
    thread::sleep(Duration::from_millis(60));
    let second = sampler.sample(Instant::now());
    match second.cpu {
        MetricValue::Available(cpu) => {
            assert!(cpu.usage_percent.is_finite());
            assert!((0.0..=100.0).contains(&cpu.usage_percent));
            if let MetricValue::Available(freq) = cpu.frequency_ghz {
                assert!(freq.is_finite() && freq > 0.0);
            }
        }
        other => panic!("expected live CPU metrics after warmup, got {other:?}"),
    }

    if !second.available_gpus.is_empty() {
        match &second.gpu {
            MetricValue::Available(gpu) => {
                if let MetricValue::Available(pct) = gpu.usage_percent {
                    assert!(pct.is_finite());
                    assert!((0.0..=100.0).contains(&pct));
                }
                if let MetricValue::Available(temp) = gpu.temperature_celsius {
                    assert!(temp.is_finite());
                }
            }
            other => panic!("expected Available GPU metrics after warmup, got {other:?}"),
        }
    }

    // Verify remaining C-01@v1 methods are callable and reset_baseline works.
    sampler.update_selection(selection);
    sampler.refresh_devices();
    sampler.reset_baseline();

    let after_reset = sampler.sample(Instant::now());
    assert!(after_reset.memory.is_available());
    assert_eq!(after_reset.cpu, MetricValue::Unsupported);
}
