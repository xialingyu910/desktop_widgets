use contracts::MetricValue;

/// Placeholder glyph displayed when a primary metric is unavailable or awaiting initial sampling.
pub const UNAVAILABLE_DASH: &str = "—";

const KIB_U64: u64 = 1024;
const MIB_U64: u64 = 1024 * 1024;
const KIB_F64: f64 = 1024.0;
const MIB_F64: f64 = 1024.0 * 1024.0;
const GIB_F64: f64 = 1024.0 * 1024.0 * 1024.0;

/// Returns the localized reason sub-label for an unavailable primary metric, or `None` when available.
pub const fn unavailable_reason<T>(value: &MetricValue<T>) -> Option<&'static str> {
    match value {
        MetricValue::Available(_) => None,
        MetricValue::Unsupported => Some("不支持"),
        MetricValue::PermissionRestricted => Some("无权限"),
    }
}

fn sanitize_percent(percent: f32) -> f32 {
    if percent.is_finite() {
        percent.clamp(0.0, 100.0)
    } else {
        0.0
    }
}

/// Converts a percentage (`0.0..=100.0`) into a sanitized ring sweep fraction (`0.0..=1.0`).
pub fn sanitize_percent_fraction(percent: f32) -> f32 {
    sanitize_percent(percent) / 100.0
}

/// Formats a utilization percentage as an integer (`0%`..=`100%`), sanitizing non-finite values.
pub fn format_percent(percent: f32) -> String {
    format!("{}%", sanitize_percent(percent).round() as u32)
}

/// Formats binary 1024-based byte throughput as `B/s`, `KB/s`, or `MB/s` (capped at `MB/s`).
///
/// Values `< 10` in `KB/s` or `MB/s` retain 1 decimal place; values `>= 10` round to an integer.
/// `B/s` is always formatted as an integer.
pub fn format_throughput_bytes_per_sec(bytes_per_sec: u64) -> String {
    if bytes_per_sec < KIB_U64 {
        return format!("{bytes_per_sec} B/s");
    }

    if bytes_per_sec < MIB_U64 {
        let kb = bytes_per_sec as f64 / KIB_F64;
        if kb.round() >= KIB_F64 {
            return "1.0 MB/s".to_owned();
        }
        return format_scaled_rate(kb, "KB/s");
    }

    let mb = bytes_per_sec as f64 / MIB_F64;
    format_scaled_rate(mb, "MB/s")
}

fn format_scaled_rate(value: f64, unit: &str) -> String {
    let tenths = (value * 10.0).round() as u64;
    if tenths < 100 {
        format!("{:.1} {unit}", tenths as f64 / 10.0)
    } else {
        format!("{} {unit}", value.round() as u64)
    }
}

/// Formats byte capacity usage as `x.x / y GB` using binary GiB (`1024^3`).
///
/// Whole-GB totals omit `.0` (e.g. `14.2 / 32 GB`); fractional totals retain 1 decimal
/// (e.g. `14.2 / 15.8 GB`).
pub fn format_memory_gb(used_bytes: u64, total_bytes: u64) -> String {
    let used_gb = used_bytes as f64 / GIB_F64;
    let total_gb = total_bytes as f64 / GIB_F64;
    let total_tenths = (total_gb * 10.0).round() as u64;

    if total_tenths.is_multiple_of(10) {
        format!("{used_gb:.1} / {} GB", total_tenths / 10)
    } else {
        format!("{used_gb:.1} / {:.1} GB", total_tenths as f64 / 10.0)
    }
}

/// Formats optional CPU frequency (`x.x GHz`); silently returns `None` when unavailable or invalid.
pub fn format_frequency_ghz(freq: &MetricValue<f32>) -> Option<String> {
    match freq {
        MetricValue::Available(ghz) if ghz.is_finite() && *ghz >= 0.0 => {
            Some(format!("{ghz:.1} GHz"))
        }
        _ => None,
    }
}

/// Formats optional GPU temperature (`NN°C`); silently returns `None` when unavailable or invalid.
pub fn format_temperature_celsius(temp: &MetricValue<f32>) -> Option<String> {
    match temp {
        MetricValue::Available(celsius) if celsius.is_finite() => {
            Some(format!("{}°C", celsius.round() as i32))
        }
        _ => None,
    }
}

/// Formats optional dedicated GPU VRAM (`x.x / y GB`); silently returns `None` if either side
/// is unavailable or total is zero.
pub fn format_vram_gb(
    used_bytes: &MetricValue<u64>,
    total_bytes: &MetricValue<u64>,
) -> Option<String> {
    match (used_bytes, total_bytes) {
        (MetricValue::Available(used), MetricValue::Available(total)) if *total > 0 => {
            Some(format_memory_gb(*used, *total))
        }
        _ => None,
    }
}
