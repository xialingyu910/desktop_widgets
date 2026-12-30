use contracts::{
    CpuInventory, GpuInventory, HardwareInventory, LogicalVolumeInfo, MemoryInventory,
    MemoryModuleInfo, MotherboardBiosInventory, NetworkAdapterInventory, OsInventory,
    PhysicalDiskInfo, StorageInventory,
};

pub(crate) const FALLBACK_GPU_NAME: &str = "未知 GPU";
pub(crate) const FALLBACK_DISK_NAME: &str = "未知磁盘";
pub(crate) const FALLBACK_NETWORK_NAME: &str = "未知网卡";

const OEM_PLACEHOLDERS: &[&str] = &[
    "to be filled by o.e.m",
    "to be filled by oem",
    "default string",
    "default",
    "system manufacturer",
    "system product name",
    "system version",
    "system serial number",
    "base board product name",
    "base board manufacturer",
    "base board version",
    "baseboard product",
    "chassis manufacturer",
    "chassis version",
    "not specified",
    "not available",
    "not applicable",
    "not present",
    "unknown",
    "none",
    "null",
    "n/a",
    "na",
    "empty",
    "undefined",
    "unspecified",
    "no asset tag",
    "asset tag",
    "invalid",
    "tbd",
    "o.e.m",
    "oem",
    "x.x",
    "x.xx",
];

pub(crate) fn clean_text(raw: &str) -> Option<String> {
    let without_ctrl: String = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();

    let (scrubbed, did_scrub) = scrub_identifiers(&without_ctrl);
    let normalized = if did_scrub {
        collapse_whitespace(&strip_empty_brackets(&scrubbed))
    } else {
        collapse_whitespace(&scrubbed)
    };

    if normalized.is_empty() || is_oem_placeholder(&normalized) {
        None
    } else {
        Some(normalized)
    }
}

pub(crate) fn clean_optional_text(raw: Option<String>) -> Option<String> {
    raw.and_then(|value| clean_text(&value))
}

fn non_zero_u32(val: Option<u32>) -> Option<u32> {
    val.filter(|&v| v > 0)
}

fn non_zero_u64(val: Option<u64>) -> Option<u64> {
    val.filter(|&v| v > 0)
}

pub(crate) fn sanitize_cpu(cpu: CpuInventory) -> CpuInventory {
    CpuInventory {
        name: clean_optional_text(cpu.name),
        manufacturer: clean_optional_text(cpu.manufacturer),
        physical_cores: non_zero_u32(cpu.physical_cores),
        logical_processors: non_zero_u32(cpu.logical_processors),
        base_clock_mhz: non_zero_u32(cpu.base_clock_mhz),
        architecture: clean_optional_text(cpu.architecture),
    }
}

pub(crate) fn sanitize_memory_modules(modules: Vec<MemoryModuleInfo>) -> Vec<MemoryModuleInfo> {
    modules
        .into_iter()
        .filter_map(|module| {
            // Explicitly filter out empty DIMM slots reporting 0 capacity.
            if module.capacity_bytes == Some(0) {
                return None;
            }
            let cleaned = MemoryModuleInfo {
                slot: clean_optional_text(module.slot),
                manufacturer: clean_optional_text(module.manufacturer),
                part_number: clean_optional_text(module.part_number),
                capacity_bytes: non_zero_u64(module.capacity_bytes),
                speed_mhz: non_zero_u32(module.speed_mhz),
                memory_type: clean_optional_text(module.memory_type),
            };
            let has_any = cleaned.slot.is_some()
                || cleaned.manufacturer.is_some()
                || cleaned.part_number.is_some()
                || cleaned.capacity_bytes.is_some()
                || cleaned.speed_mhz.is_some()
                || cleaned.memory_type.is_some();
            has_any.then_some(cleaned)
        })
        .collect()
}

pub(crate) fn sanitize_memory(memory: MemoryInventory) -> MemoryInventory {
    let modules = sanitize_memory_modules(memory.modules);
    let total_bytes = non_zero_u64(memory.total_bytes);
    MemoryInventory {
        total_bytes,
        modules,
    }
}

pub(crate) fn sanitize_gpus(gpus: Vec<GpuInventory>) -> Vec<GpuInventory> {
    let mut cleaned: Vec<GpuInventory> = gpus
        .into_iter()
        .filter_map(|gpu| {
            let name = clean_text(&gpu.name);
            let vendor = clean_optional_text(gpu.vendor);
            let dedicated_vram_bytes = non_zero_u64(gpu.dedicated_vram_bytes);
            let driver_version = clean_optional_text(gpu.driver_version);
            let has_specs =
                vendor.is_some() || dedicated_vram_bytes.is_some() || driver_version.is_some();

            let final_name = match name {
                Some(n) => n,
                None if has_specs => FALLBACK_GPU_NAME.to_string(),
                None => return None,
            };

            Some(GpuInventory {
                name: final_name,
                vendor,
                dedicated_vram_bytes,
                driver_version,
                is_discrete: gpu.is_discrete,
            })
        })
        .collect();

    // Stable sort: discrete GPUs first, preserving original order within each group.
    cleaned.sort_by_key(|gpu| !gpu.is_discrete);
    cleaned
}

pub(crate) fn sanitize_motherboard_bios(mb: MotherboardBiosInventory) -> MotherboardBiosInventory {
    MotherboardBiosInventory {
        board_manufacturer: clean_optional_text(mb.board_manufacturer),
        board_product: clean_optional_text(mb.board_product),
        board_version: clean_optional_text(mb.board_version),
        bios_vendor: clean_optional_text(mb.bios_vendor),
        bios_version: clean_optional_text(mb.bios_version),
        bios_release_date: clean_optional_text(mb.bios_release_date),
    }
}

pub(crate) fn sanitize_disks(disks: Vec<PhysicalDiskInfo>) -> Vec<PhysicalDiskInfo> {
    disks
        .into_iter()
        .filter_map(|disk| {
            let model = clean_text(&disk.model);
            let interface_type = clean_optional_text(disk.interface_type);
            let media_type = clean_optional_text(disk.media_type);
            let size_bytes = non_zero_u64(disk.size_bytes);
            let has_specs =
                interface_type.is_some() || media_type.is_some() || size_bytes.is_some();

            let final_model = match model {
                Some(m) => m,
                None if has_specs => FALLBACK_DISK_NAME.to_string(),
                None => return None,
            };

            Some(PhysicalDiskInfo {
                model: final_model,
                interface_type,
                media_type,
                size_bytes,
            })
        })
        .collect()
}

pub(crate) fn sanitize_volumes(volumes: Vec<LogicalVolumeInfo>) -> Vec<LogicalVolumeInfo> {
    let mut cleaned: Vec<LogicalVolumeInfo> = volumes
        .into_iter()
        .filter_map(|vol| {
            let mount_point = clean_text(&vol.mount_point)?;
            if vol.total_bytes == 0 {
                return None;
            }
            let free_bytes = vol.free_bytes.min(vol.total_bytes);
            Some(LogicalVolumeInfo {
                mount_point,
                label: clean_optional_text(vol.label),
                file_system: clean_optional_text(vol.file_system),
                total_bytes: vol.total_bytes,
                free_bytes,
            })
        })
        .collect();

    cleaned.sort_by(|a, b| {
        a.mount_point
            .to_ascii_uppercase()
            .cmp(&b.mount_point.to_ascii_uppercase())
            .then_with(|| a.mount_point.cmp(&b.mount_point))
    });
    cleaned
}

pub(crate) fn sanitize_networks(
    networks: Vec<NetworkAdapterInventory>,
) -> Vec<NetworkAdapterInventory> {
    let mut cleaned: Vec<NetworkAdapterInventory> = networks
        .into_iter()
        .filter_map(|nic| {
            let name = clean_text(&nic.name);
            let description = clean_optional_text(nic.description);
            let link_speed_mbps = non_zero_u64(nic.link_speed_mbps);
            let has_specs = description.is_some() || link_speed_mbps.is_some();

            let final_name = match name {
                Some(n) => n,
                None if has_specs => FALLBACK_NETWORK_NAME.to_string(),
                None => return None,
            };

            Some(NetworkAdapterInventory {
                name: final_name,
                description,
                link_speed_mbps,
                is_connected: nic.is_connected,
            })
        })
        .collect();

    cleaned.sort_by(|a, b| {
        b.link_speed_mbps
            .cmp(&a.link_speed_mbps)
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.description.cmp(&b.description))
    });
    cleaned
}

pub(crate) fn sanitize_os(os: OsInventory) -> OsInventory {
    OsInventory {
        product_name: clean_optional_text(os.product_name),
        display_version: clean_optional_text(os.display_version),
        build_number: clean_optional_text(os.build_number),
        architecture: clean_optional_text(os.architecture),
    }
}

pub(crate) fn sanitize_inventory(inventory: HardwareInventory) -> HardwareInventory {
    HardwareInventory {
        cpu: sanitize_cpu(inventory.cpu),
        memory: sanitize_memory(inventory.memory),
        gpus: sanitize_gpus(inventory.gpus),
        motherboard_bios: sanitize_motherboard_bios(inventory.motherboard_bios),
        storage: StorageInventory {
            disks: sanitize_disks(inventory.storage.disks),
            volumes: sanitize_volumes(inventory.storage.volumes),
        },
        networks: sanitize_networks(inventory.networks),
        os: sanitize_os(inventory.os),
        partial_degradation_note: clean_optional_text(inventory.partial_degradation_note),
    }
}

fn collapse_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for (idx, word) in input.split_whitespace().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

fn strip_empty_brackets(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < chars.len() {
        let open = chars[i];
        let close = match open {
            '(' => Some(')'),
            '[' => Some(']'),
            '{' => Some('}'),
            _ => None,
        };
        if let Some(expected_close) = close {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && chars[j] == expected_close {
                out.push(' ');
                i = j + 1;
                continue;
            }
        }
        out.push(open);
        i += 1;
    }
    out
}

fn scrub_identifiers(input: &str) -> (String, bool) {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut last_copied = 0usize;
    let mut i = 0usize;
    let mut did_scrub = false;

    while i < bytes.len() {
        if let Some(match_len) = match_uuid_at(bytes, i).or_else(|| match_mac_at(bytes, i)) {
            out.push_str(&input[last_copied..i]);
            out.push(' ');
            i += match_len;
            last_copied = i;
            did_scrub = true;
        } else {
            i += 1;
        }
    }

    if did_scrub {
        out.push_str(&input[last_copied..]);
        (out, true)
    } else {
        (input.to_string(), false)
    }
}

fn match_uuid_at(bytes: &[u8], idx: usize) -> Option<usize> {
    if bytes[idx] == b'{'
        && idx + 38 <= bytes.len()
        && bytes[idx + 37] == b'}'
        && is_uuid_36(&bytes[idx + 1..idx + 37])
    {
        return Some(38);
    }

    if idx + 36 <= bytes.len()
        && (idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric())
        && (idx + 36 == bytes.len() || !bytes[idx + 36].is_ascii_alphanumeric())
        && is_uuid_36(&bytes[idx..idx + 36])
    {
        return Some(36);
    }

    None
}

fn is_uuid_36(slice: &[u8]) -> bool {
    if slice.len() != 36 {
        return false;
    }
    for (pos, &b) in slice.iter().enumerate() {
        if matches!(pos, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

fn match_mac_at(bytes: &[u8], idx: usize) -> Option<usize> {
    if idx + 17 > bytes.len() {
        return None;
    }
    if idx > 0 && bytes[idx - 1].is_ascii_alphanumeric() {
        return None;
    }
    if idx + 17 < bytes.len() && bytes[idx + 17].is_ascii_alphanumeric() {
        return None;
    }

    let sep = bytes[idx + 2];
    if sep != b':' && sep != b'-' {
        return None;
    }

    for group in 0..6 {
        let base = idx + group * 3;
        if !bytes[base].is_ascii_hexdigit() || !bytes[base + 1].is_ascii_hexdigit() {
            return None;
        }
        if group < 5 && bytes[base + 2] != sep {
            return None;
        }
    }

    Some(17)
}

fn is_oem_placeholder(normalized: &str) -> bool {
    if !normalized.chars().any(char::is_alphanumeric) {
        return true;
    }

    let lower = normalized.to_ascii_lowercase();
    let trimmed_dot = lower.trim_end_matches('.');
    if OEM_PLACEHOLDERS.contains(&trimmed_dot) {
        return true;
    }

    is_all_zero_or_all_f(&lower)
}

fn is_all_zero_or_all_f(lower: &str) -> bool {
    let body = lower.strip_prefix("0x").unwrap_or(lower);
    let mut zero_count = 0usize;
    let mut f_count = 0usize;

    for ch in body.chars() {
        match ch {
            '0' => zero_count += 1,
            'f' => f_count += 1,
            '-' | ':' | '_' | '.' | ' ' | '/' => {}
            _ => return false,
        }
    }

    (zero_count > 0 && f_count == 0) || (f_count >= 2 && zero_count == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_text_strips_common_oem_placeholders_case_insensitively() {
        let placeholders = [
            "",
            "   \t\r\n  ",
            "To Be Filled By O.E.M.",
            "  to be filled by o.e.m.  ",
            "TO BE FILLED BY OEM",
            "Default string",
            "default   string",
            "System Product Name",
            "System Manufacturer",
            "System Version",
            "Base Board Product Name",
            "Not Specified",
            "Not Available",
            "Unknown",
            "N/A",
            "n/a",
            "None",
            "NULL",
            "00000000",
            "0000-0000",
            "0x0000",
            "FFFFFFFF",
            "FF:FF:FF:FF",
            "0xFFFF",
            "---",
            "***",
            "...",
            "O.E.M.",
            "OEM",
        ];

        for placeholder in placeholders {
            assert_eq!(
                clean_text(placeholder),
                None,
                "expected placeholder {placeholder:?} to clean to None"
            );
        }
    }

    #[test]
    fn clean_text_preserves_valid_hardware_strings_and_trims() {
        assert_eq!(
            clean_text("  AMD Ryzen 9 7950X 16-Core Processor\0 "),
            Some("AMD Ryzen 9 7950X 16-Core Processor".into())
        );
        assert_eq!(clean_text("Rev 1.0"), Some("Rev 1.0".into()));
        assert_eq!(clean_text("2024-05-15"), Some("2024-05-15".into()));
        assert_eq!(
            clean_text("ASUS ROG STRIX Z790-E"),
            Some("ASUS ROG STRIX Z790-E".into())
        );
        assert_eq!(
            clean_text("F5-6000J3038F16G"),
            Some("F5-6000J3038F16G".into())
        );
    }

    #[test]
    fn clean_text_scrubs_mac_addresses_and_uuids_from_free_text() {
        assert_eq!(
            clean_text("00:1A:2B:3C:4D:5E"),
            None,
            "pure MAC string must be scrubbed to None"
        );
        assert_eq!(
            clean_text("aa-bb-cc-dd-ee-ff"),
            None,
            "dash-separated MAC string must be scrubbed to None"
        );
        assert_eq!(
            clean_text("550e8400-e29b-41d4-a716-446655440000"),
            None,
            "pure UUID string must be scrubbed to None"
        );
        assert_eq!(
            clean_text("{550E8400-E29B-41D4-A716-446655440000}"),
            None,
            "braced UUID string must be scrubbed to None"
        );
        assert_eq!(
            clean_text("Intel Wi-Fi 6E (00:1A:2B:3C:4D:5E)"),
            Some("Intel Wi-Fi 6E".into())
        );
        assert_eq!(
            clean_text("Board {550e8400-e29b-41d4-a716-446655440000} Rev 2"),
            Some("Board Rev 2".into())
        );
    }

    #[test]
    fn non_option_names_fallback_when_specs_exist_and_drop_when_completely_empty() {
        let gpus = sanitize_gpus(vec![
            GpuInventory {
                name: "To Be Filled By O.E.M.".into(),
                vendor: Some("NVIDIA".into()),
                dedicated_vram_bytes: Some(8 * 1024 * 1024 * 1024),
                driver_version: None,
                is_discrete: true,
            },
            GpuInventory {
                name: "Default string".into(),
                vendor: Some("N/A".into()),
                dedicated_vram_bytes: None,
                driver_version: Some("Unknown".into()),
                is_discrete: false,
            },
        ]);
        assert_eq!(gpus.len(), 1);
        assert_eq!(gpus[0].name, FALLBACK_GPU_NAME);

        let disks = sanitize_disks(vec![
            PhysicalDiskInfo {
                model: "   ".into(),
                interface_type: Some("NVMe".into()),
                media_type: Some("SSD".into()),
                size_bytes: Some(1024 * 1024 * 1024 * 512),
            },
            PhysicalDiskInfo {
                model: "Unknown".into(),
                interface_type: Some("N/A".into()),
                media_type: None,
                size_bytes: Some(0),
            },
        ]);
        assert_eq!(disks.len(), 1);
        assert_eq!(disks[0].model, FALLBACK_DISK_NAME);

        let nics = sanitize_networks(vec![
            NetworkAdapterInventory {
                name: "00:11:22:33:44:55".into(),
                description: Some("Intel I225-V".into()),
                link_speed_mbps: Some(2500),
                is_connected: true,
            },
            NetworkAdapterInventory {
                name: "Default string".into(),
                description: Some("To Be Filled By O.E.M.".into()),
                link_speed_mbps: None,
                is_connected: true,
            },
        ]);
        assert_eq!(nics.len(), 1);
        assert_eq!(nics[0].name, FALLBACK_NETWORK_NAME);
    }

    #[test]
    fn collections_are_deterministically_sorted() {
        let gpus = sanitize_gpus(vec![
            GpuInventory {
                name: "Intel UHD 770".into(),
                is_discrete: false,
                ..Default::default()
            },
            GpuInventory {
                name: "RTX 4090".into(),
                is_discrete: true,
                ..Default::default()
            },
            GpuInventory {
                name: "AMD Radeon iGPU".into(),
                is_discrete: false,
                ..Default::default()
            },
            GpuInventory {
                name: "RX 7900 XTX".into(),
                is_discrete: true,
                ..Default::default()
            },
        ]);
        let gpu_names: Vec<&str> = gpus.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(
            gpu_names,
            vec![
                "RTX 4090",
                "RX 7900 XTX",
                "Intel UHD 770",
                "AMD Radeon iGPU"
            ]
        );

        let volumes = sanitize_volumes(vec![
            LogicalVolumeInfo {
                mount_point: "E:\\".into(),
                total_bytes: 1000,
                free_bytes: 500,
                ..Default::default()
            },
            LogicalVolumeInfo {
                mount_point: "C:\\".into(),
                total_bytes: 2000,
                free_bytes: 1000,
                ..Default::default()
            },
            LogicalVolumeInfo {
                mount_point: "D:\\".into(),
                total_bytes: 0,
                free_bytes: 0,
                ..Default::default()
            },
            LogicalVolumeInfo {
                mount_point: "d:\\".into(),
                total_bytes: 3000,
                free_bytes: 4000, // clamped to total_bytes
                ..Default::default()
            },
        ]);
        let mounts: Vec<&str> = volumes.iter().map(|v| v.mount_point.as_str()).collect();
        assert_eq!(mounts, vec!["C:\\", "d:\\", "E:\\"]);
        assert_eq!(volumes[1].free_bytes, 3000);

        let nics = sanitize_networks(vec![
            NetworkAdapterInventory {
                name: "Wi-Fi".into(),
                link_speed_mbps: Some(1000),
                is_connected: true,
                ..Default::default()
            },
            NetworkAdapterInventory {
                name: "Ethernet 2".into(),
                link_speed_mbps: Some(2500),
                is_connected: true,
                ..Default::default()
            },
            NetworkAdapterInventory {
                name: "Alpha NIC".into(),
                link_speed_mbps: Some(1000),
                is_connected: true,
                ..Default::default()
            },
            NetworkAdapterInventory {
                name: "Fallback NIC".into(),
                link_speed_mbps: None,
                is_connected: true,
                ..Default::default()
            },
        ]);
        let nic_names: Vec<&str> = nics.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(
            nic_names,
            vec!["Ethernet 2", "Alpha NIC", "Wi-Fi", "Fallback NIC"]
        );
    }

    #[test]
    fn sanitize_volumes_scrubs_mount_point_identifiers_control_chars_and_placeholders() {
        let volumes = sanitize_volumes(vec![
            LogicalVolumeInfo {
                mount_point: "  C:\\\0  ".into(),
                label: Some("System".into()),
                file_system: Some("NTFS".into()),
                total_bytes: 500,
                free_bytes: 200,
            },
            LogicalVolumeInfo {
                mount_point: "\\\\?\\Volume{550e8400-e29b-41d4-a716-446655440000}\\".into(),
                label: Some("Recovery".into()),
                file_system: Some("NTFS".into()),
                total_bytes: 500,
                free_bytes: 200,
            },
            LogicalVolumeInfo {
                mount_point: "D:\\\r\nInjected\0Line".into(),
                label: None,
                file_system: None,
                total_bytes: 500,
                free_bytes: 200,
            },
            LogicalVolumeInfo {
                mount_point: "{550e8400-e29b-41d4-a716-446655440000}".into(),
                total_bytes: 500,
                free_bytes: 200,
                ..Default::default()
            },
            LogicalVolumeInfo {
                mount_point: "00:1A:2B:3C:4D:5E".into(),
                total_bytes: 500,
                free_bytes: 200,
                ..Default::default()
            },
            LogicalVolumeInfo {
                mount_point: "N/A".into(),
                total_bytes: 500,
                free_bytes: 200,
                ..Default::default()
            },
            LogicalVolumeInfo {
                mount_point: "Unknown".into(),
                total_bytes: 500,
                free_bytes: 200,
                ..Default::default()
            },
            LogicalVolumeInfo {
                mount_point: "\0   \0".into(),
                total_bytes: 500,
                free_bytes: 200,
                ..Default::default()
            },
        ]);

        // Pure UUID, MAC, "N/A", "Unknown", and NUL-wrapped whitespace must be rejected.
        assert_eq!(volumes.len(), 3, "unexpected volumes: {volumes:?}");

        let mounts: Vec<&str> = volumes.iter().map(|v| v.mount_point.as_str()).collect();
        assert!(
            mounts.contains(&"C:\\"),
            "valid drive root must be kept: {mounts:?}"
        );
        for vol in &volumes {
            assert!(
                !vol.mount_point
                    .contains("550e8400-e29b-41d4-a716-446655440000"),
                "UUID must be scrubbed from mount_point: {:?}",
                vol.mount_point
            );
            assert!(
                !vol.mount_point.chars().any(char::is_control),
                "control chars must be scrubbed from mount_point: {:?}",
                vol.mount_point
            );
        }
    }
}
