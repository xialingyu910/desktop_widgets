use std::sync::atomic::{AtomicUsize, Ordering};

use app::slot::OverwriteSlot;
use contracts::{CpuMetrics, MetricSnapshot, MetricValue};
use desktop_ui::StateReadSlot;

fn snapshot_with_cpu(usage_percent: f32) -> MetricSnapshot {
    MetricSnapshot {
        cpu: MetricValue::Available(CpuMetrics {
            usage_percent,
            frequency_ghz: MetricValue::Unsupported,
        }),
        memory: MetricValue::Unsupported,
        gpu: MetricValue::Unsupported,
        disk: MetricValue::Unsupported,
        network: MetricValue::Unsupported,
        available_gpus: Vec::new(),
        available_nics: Vec::new(),
    }
}

#[test]
fn consecutive_unread_writes_keep_only_latest_value_and_coalesce_notifications() {
    let slot = OverwriteSlot::new(None::<MetricSnapshot>);
    let notifications = AtomicUsize::new(0);

    assert_eq!(slot.read_latest(), None);

    // Three consecutive writes while UI has not read: only the first emits a notification.
    slot.publish(Some(snapshot_with_cpu(10.0)), || {
        notifications.fetch_add(1, Ordering::SeqCst);
    });
    slot.publish(Some(snapshot_with_cpu(42.5)), || {
        notifications.fetch_add(1, Ordering::SeqCst);
    });
    slot.publish(Some(snapshot_with_cpu(88.0)), || {
        notifications.fetch_add(1, Ordering::SeqCst);
    });

    assert_eq!(
        notifications.load(Ordering::SeqCst),
        1,
        "unread consecutive writes must coalesce into a single wakeup notification"
    );

    // UI reads once: receives only the latest overwritten value.
    let latest = slot.read_latest().expect("snapshot must be present");
    assert_eq!(
        latest.cpu,
        MetricValue::Available(CpuMetrics {
            usage_percent: 88.0,
            frequency_ghz: MetricValue::Unsupported,
        })
    );

    // After UI reads, the next write emits a fresh notification, and a subsequent unread write coalesces again.
    slot.publish(Some(snapshot_with_cpu(15.0)), || {
        notifications.fetch_add(1, Ordering::SeqCst);
    });
    slot.publish(Some(snapshot_with_cpu(25.0)), || {
        notifications.fetch_add(1, Ordering::SeqCst);
    });

    assert_eq!(notifications.load(Ordering::SeqCst), 2);
    let after = slot
        .read_latest()
        .expect("updated snapshot must be present");
    assert_eq!(
        after.cpu,
        MetricValue::Available(CpuMetrics {
            usage_percent: 25.0,
            frequency_ghz: MetricValue::Unsupported,
        })
    );
}
