use std::fmt::Write;

use contracts::{
    CpuInventory, GpuInventory, HardwareInventory, MemoryInventory, MotherboardBiosInventory,
    NetworkAdapterInventory, OsInventory, StorageInventory,
};

use crate::sanitize::sanitize_inventory;

const GIB_F64: f64 = 1024.0 * 1024.0 * 1024.0;
const TIB_F64: f64 = GIB_F64 * 1024.0;
const UNKNOWN_LABEL: &str = "未知";

pub(crate) fn format_capacity_bytes(bytes: u64) -> String {
    let gb_tenths = ((bytes as f64 / GIB_F64) * 10.0).round() as u64;
    if gb_tenths >= 10_240 {
        let tb_tenths = ((bytes as f64 / TIB_F64) * 10.0).round() as u64;
        format_tenths(tb_tenths, "TB")
    } else {
        format_tenths(gb_tenths, "GB")
    }
}

fn format_tenths(tenths: u64, unit: &str) -> String {
    let whole = tenths / 10;
    let frac = tenths % 10;
    if frac == 0 {
        format!("{whole} {unit}")
    } else {
        format!("{whole}.{frac} {unit}")
    }
}

pub(crate) fn format_sanitized_summary(inventory: &HardwareInventory) -> String {
    let clean = sanitize_inventory(inventory.clone());
    let mut sections: Vec<String> = Vec::with_capacity(8);

    sections.push(format_section("CPU", format_cpu(&clean.cpu)));
    sections.push(format_section("内存", format_memory(&clean.memory)));
    sections.push(format_section("显卡", format_gpus(&clean.gpus)));
    sections.push(format_section(
        "主板与 BIOS",
        format_motherboard_bios(&clean.motherboard_bios),
    ));
    sections.push(format_section("存储", format_storage(&clean.storage)));
    sections.push(format_section("网络", format_networks(&clean.networks)));
    sections.push(format_section("操作系统", format_os(&clean.os)));

    if let Some(note) = clean.partial_degradation_note {
        sections.push(format!("说明: {note}"));
    }

    sections.join("\n\n")
}

fn format_section(title: &str, lines: Vec<String>) -> String {
    let mut out = format!("[{title}]");
    if lines.is_empty() {
        let _ = write!(out, "\n{UNKNOWN_LABEL}");
    } else {
        for line in lines {
            let _ = write!(out, "\n{line}");
        }
    }
    out
}

fn format_cpu(cpu: &CpuInventory) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(name) = &cpu.name {
        lines.push(format!("型号: {name}"));
    }

    let mut specs = Vec::new();
    if let Some(manufacturer) = &cpu.manufacturer {
        specs.push(manufacturer.clone());
    }
    match (cpu.physical_cores, cpu.logical_processors) {
        (Some(p), Some(l)) => specs.push(format!("{p} 核 {l} 线程")),
        (Some(p), None) => specs.push(format!("{p} 核")),
        (None, Some(l)) => specs.push(format!("{l} 线程")),
        (None, None) => {}
    }
    if let Some(clock) = cpu.base_clock_mhz {
        specs.push(format!("{clock} MHz"));
    }
    if let Some(arch) = &cpu.architecture {
        specs.push(arch.clone());
    }

    if !specs.is_empty() {
        lines.push(format!("规格: {}", specs.join(" / ")));
    }
    lines
}

fn format_memory(memory: &MemoryInventory) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(total) = memory.total_bytes {
        lines.push(format!("总容量: {}", format_capacity_bytes(total)));
    }

    for module in &memory.modules {
        let mut primary = Vec::new();
        if let Some(cap) = module.capacity_bytes {
            primary.push(format_capacity_bytes(cap));
        }
        if let Some(mem_type) = &module.memory_type {
            primary.push(mem_type.clone());
        }
        if let Some(speed) = module.speed_mhz {
            primary.push(format!("{speed} MHz"));
        }

        let mut detail = Vec::new();
        if let Some(mfg) = &module.manufacturer {
            detail.push(mfg.clone());
        }
        if let Some(part) = &module.part_number {
            detail.push(part.clone());
        }

        let mut body = primary.join(" ");
        if !detail.is_empty() {
            if body.is_empty() {
                body = detail.join(" / ");
            } else {
                let _ = write!(body, " ({})", detail.join(" / "));
            }
        }

        match (&module.slot, body.is_empty()) {
            (Some(slot), false) => lines.push(format!("- {slot}: {body}")),
            (Some(slot), true) => lines.push(format!("- {slot}")),
            (None, false) => lines.push(format!("- {body}")),
            (None, true) => {}
        }
    }

    lines
}

fn format_gpus(gpus: &[GpuInventory]) -> Vec<String> {
    gpus.iter()
        .map(|gpu| {
            let mut details = vec![if gpu.is_discrete { "独显" } else { "核显" }.to_string()];
            if let Some(vendor) = &gpu.vendor {
                details.push(vendor.clone());
            }
            if let Some(vram) = gpu.dedicated_vram_bytes {
                details.push(format!("显存 {}", format_capacity_bytes(vram)));
            }
            if let Some(driver) = &gpu.driver_version {
                details.push(format!("驱动 {driver}"));
            }
            format!("- {} ({})", gpu.name, details.join(" / "))
        })
        .collect()
}

fn format_motherboard_bios(mb: &MotherboardBiosInventory) -> Vec<String> {
    let mut lines = Vec::new();

    let mut board_main = Vec::new();
    if let Some(mfg) = &mb.board_manufacturer {
        board_main.push(mfg.as_str());
    }
    if let Some(product) = &mb.board_product {
        board_main.push(product.as_str());
    }
    match (board_main.is_empty(), &mb.board_version) {
        (false, Some(ver)) => lines.push(format!("主板: {} (版本 {ver})", board_main.join(" "))),
        (false, None) => lines.push(format!("主板: {}", board_main.join(" "))),
        (true, Some(ver)) => lines.push(format!("主板: 版本 {ver}")),
        (true, None) => {}
    }

    let mut bios_main = Vec::new();
    if let Some(vendor) = &mb.bios_vendor {
        bios_main.push(vendor.as_str());
    }
    if let Some(ver) = &mb.bios_version {
        bios_main.push(ver.as_str());
    }
    match (bios_main.is_empty(), &mb.bios_release_date) {
        (false, Some(date)) => lines.push(format!("BIOS: {} ({date})", bios_main.join(" "))),
        (false, None) => lines.push(format!("BIOS: {}", bios_main.join(" "))),
        (true, Some(date)) => lines.push(format!("BIOS: {date}")),
        (true, None) => {}
    }

    lines
}

fn format_storage(storage: &StorageInventory) -> Vec<String> {
    let mut lines = Vec::new();

    if !storage.disks.is_empty() {
        lines.push("物理磁盘:".to_string());
        for disk in &storage.disks {
            let mut details = Vec::new();
            if let Some(iface) = &disk.interface_type {
                details.push(iface.clone());
            }
            if let Some(media) = &disk.media_type {
                details.push(media.clone());
            }
            if let Some(size) = disk.size_bytes {
                details.push(format_capacity_bytes(size));
            }
            if details.is_empty() {
                lines.push(format!("- {}", disk.model));
            } else {
                lines.push(format!("- {} ({})", disk.model, details.join(" / ")));
            }
        }
    }

    if !storage.volumes.is_empty() {
        lines.push("逻辑卷:".to_string());
        for vol in &storage.volumes {
            let mut meta = Vec::new();
            if let Some(label) = &vol.label {
                meta.push(label.as_str());
            }
            if let Some(fs) = &vol.file_system {
                meta.push(fs.as_str());
            }
            let header = if meta.is_empty() {
                vol.mount_point.clone()
            } else {
                format!("{} ({})", vol.mount_point, meta.join(" / "))
            };
            lines.push(format!(
                "- {header}: 已用 {} / 共 {} (可用 {})",
                format_capacity_bytes(vol.used_bytes()),
                format_capacity_bytes(vol.total_bytes),
                format_capacity_bytes(vol.free_bytes),
            ));
        }
    }

    lines
}

fn format_networks(networks: &[NetworkAdapterInventory]) -> Vec<String> {
    networks
        .iter()
        .map(|nic| {
            let mut details = Vec::new();
            if let Some(desc) = &nic.description {
                details.push(desc.clone());
            }
            if let Some(speed) = nic.link_speed_mbps {
                details.push(format!("{speed} Mbps"));
            }
            details.push(
                if nic.is_connected {
                    "已连接"
                } else {
                    "未连接"
                }
                .to_string(),
            );
            format!("- {} ({})", nic.name, details.join(" / "))
        })
        .collect()
}

fn format_os(os: &OsInventory) -> Vec<String> {
    let mut title = Vec::new();
    if let Some(product) = &os.product_name {
        title.push(product.as_str());
    }
    if let Some(display) = &os.display_version {
        title.push(display.as_str());
    }

    let mut meta = Vec::new();
    if let Some(build) = &os.build_number {
        meta.push(format!("内部版本 {build}"));
    }
    if let Some(arch) = &os.architecture {
        meta.push(arch.clone());
    }

    match (title.is_empty(), meta.is_empty()) {
        (false, false) => vec![format!("{} ({})", title.join(" "), meta.join(" / "))],
        (false, true) => vec![title.join(" ")],
        (true, false) => vec![meta.join(" / ")],
        (true, true) => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::format_capacity_bytes;

    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;
    const TIB: u64 = 1024 * GIB;

    #[test]
    fn capacity_formatting_uses_1024_base_omits_dot_zero_and_promotes_to_tb() {
        assert_eq!(format_capacity_bytes(0), "0 GB");
        assert_eq!(format_capacity_bytes(512 * MIB), "0.5 GB");
        assert_eq!(format_capacity_bytes(GIB), "1 GB");
        assert_eq!(format_capacity_bytes(16 * GIB), "16 GB");
        assert_eq!(format_capacity_bytes(1024 * GIB - 10 * MIB), "1 TB");
        assert_eq!(format_capacity_bytes(TIB), "1 TB");
        assert_eq!(format_capacity_bytes(1536 * GIB), "1.5 TB");
        assert_eq!(format_capacity_bytes(2 * TIB), "2 TB");
    }
}
