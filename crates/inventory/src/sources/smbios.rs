use contracts::{CpuInventory, MemoryModuleInfo, MotherboardBiosInventory};
use smbioslib::{
    BoardType, MemoryDeviceType, MemoryDeviceTypeData, MemoryIndicatedSize, MemorySize,
    MemorySizeExtended, MemorySpeed, MemorySpeedExtended, ProcessorSpeed, ProcessorType,
    SMBiosBaseboardInformation, SMBiosData as RawSmbiosTable, SMBiosInformation,
    SMBiosMemoryDevice, SMBiosProcessorInformation, SMBiosString, table_load_from_device,
};

use super::SmbiosData;
use crate::sanitize::clean_text;

/// Collects BIOS (Type 0), motherboard (Type 2), CPU supplement (Type 4),
/// and physical memory module (Type 17) data via SMBIOS firmware tables.
pub(crate) fn collect_smbios() -> Result<SmbiosData, String> {
    let table =
        table_load_from_device().map_err(|err| format!("failed to load SMBIOS table: {err}"))?;
    parse_smbios_data(&table)
}

#[cfg(test)]
pub(crate) fn parse_smbios_raw(raw: Vec<u8>) -> Result<SmbiosData, String> {
    let table = RawSmbiosTable::from_vec_and_version(raw, None);
    parse_smbios_data(&table)
}

fn parse_smbios_data(table: &RawSmbiosTable) -> Result<SmbiosData, String> {
    if table.iter().next().is_none() {
        return Err("SMBIOS table is empty or malformed".into());
    }

    let motherboard_bios = parse_motherboard_bios(table);
    let cpu = parse_cpu_supplement(table);
    let memory_modules = parse_memory_modules(table);

    Ok(SmbiosData {
        cpu,
        memory_modules,
        motherboard_bios,
    })
}

fn clean_smbios_string(field: SMBiosString) -> Option<String> {
    field.to_utf8_lossy().and_then(|s| clean_text(&s))
}

fn parse_motherboard_bios(table: &RawSmbiosTable) -> MotherboardBiosInventory {
    let mut mb = MotherboardBiosInventory::default();

    for bios in table.defined_struct_iter::<SMBiosInformation<'_>>() {
        if mb.bios_vendor.is_none() {
            mb.bios_vendor = clean_smbios_string(bios.vendor());
        }
        if mb.bios_version.is_none() {
            mb.bios_version = clean_smbios_string(bios.version());
        }
        if mb.bios_release_date.is_none() {
            mb.bios_release_date = clean_smbios_string(bios.release_date());
        }
    }

    // Prefer entries explicitly typed as Motherboard before falling back to other Type 2 entries.
    // Never access serial_number or asset_tag.
    let boards: Vec<SMBiosBaseboardInformation<'_>> =
        table.collect::<SMBiosBaseboardInformation<'_>>();
    let ordered_boards = boards
        .iter()
        .filter(|b| {
            b.board_type()
                .is_some_and(|bt| *bt == BoardType::Motherboard)
        })
        .chain(boards.iter().filter(|b| {
            !b.board_type()
                .is_some_and(|bt| *bt == BoardType::Motherboard)
        }));

    for board in ordered_boards {
        if mb.board_manufacturer.is_none() {
            mb.board_manufacturer = clean_smbios_string(board.manufacturer());
        }
        if mb.board_product.is_none() {
            mb.board_product = clean_smbios_string(board.product());
        }
        if mb.board_version.is_none() {
            mb.board_version = clean_smbios_string(board.version());
        }
    }

    mb
}

fn valid_processor_speed(speed: Option<ProcessorSpeed>) -> Option<u32> {
    match speed {
        Some(ProcessorSpeed::MHz(mhz)) if mhz > 0 && mhz != u16::MAX => Some(u32::from(mhz)),
        _ => None,
    }
}

fn parse_cpu_supplement(table: &RawSmbiosTable) -> CpuInventory {
    let mut cpu = CpuInventory::default();

    // Filter out explicitly unpopulated sockets and non-central processors.
    // Prefer CentralProcessor entries first, then Unknown/missing processor_type as fallback.
    // Never access serial_number, asset_tag, part_number, or processor_id.
    let eligible: Vec<SMBiosProcessorInformation<'_>> = table
        .defined_struct_iter::<SMBiosProcessorInformation<'_>>()
        .filter(|proc| proc.status().is_none_or(|st| st.socket_populated()))
        .filter(|proc| {
            proc.processor_type().is_none_or(|pt| {
                matches!(
                    *pt,
                    ProcessorType::CentralProcessor | ProcessorType::Unknown
                )
            })
        })
        .collect();

    let ordered = eligible
        .iter()
        .filter(|proc| {
            proc.processor_type()
                .is_some_and(|pt| *pt == ProcessorType::CentralProcessor)
        })
        .chain(eligible.iter().filter(|proc| {
            !proc
                .processor_type()
                .is_some_and(|pt| *pt == ProcessorType::CentralProcessor)
        }));

    for proc in ordered {
        if cpu.name.is_none() {
            cpu.name = clean_smbios_string(proc.processor_version());
        }
        if cpu.manufacturer.is_none() {
            cpu.manufacturer = clean_smbios_string(proc.processor_manufacturer());
        }
        if cpu.base_clock_mhz.is_none() {
            cpu.base_clock_mhz = valid_processor_speed(proc.current_speed())
                .or_else(|| valid_processor_speed(proc.max_speed()));
        }
    }

    cpu
}

fn resolve_speed_field(
    primary: Option<MemorySpeed>,
    extended: Option<MemorySpeedExtended>,
) -> Option<u32> {
    match primary {
        Some(MemorySpeed::MTs(v)) => Some(u32::from(v)),
        Some(MemorySpeed::SeeExtendedSpeed) => match extended {
            Some(MemorySpeedExtended::MTs(ext)) if ext >= u32::from(u16::MAX) => Some(ext),
            _ => None,
        },
        _ => None,
    }
}

fn resolve_memory_speed(dev: &SMBiosMemoryDevice<'_>) -> Option<u32> {
    resolve_speed_field(
        dev.configured_memory_speed(),
        dev.extended_configured_memory_speed(),
    )
    .or_else(|| resolve_speed_field(dev.speed(), dev.extended_speed()))
}

fn format_memory_type(ty: Option<MemoryDeviceTypeData>) -> Option<String> {
    let label = match ty?.value {
        MemoryDeviceType::Other | MemoryDeviceType::Unknown | MemoryDeviceType::None => {
            return None;
        }
        MemoryDeviceType::Dram => "DRAM",
        MemoryDeviceType::Edram => "EDRAM",
        MemoryDeviceType::Vram => "VRAM",
        MemoryDeviceType::Sram => "SRAM",
        MemoryDeviceType::Ram => "RAM",
        MemoryDeviceType::Rom => "ROM",
        MemoryDeviceType::Flash => "Flash",
        MemoryDeviceType::Eeprom => "EEPROM",
        MemoryDeviceType::Feprom => "FEPROM",
        MemoryDeviceType::Eprom => "EPROM",
        MemoryDeviceType::Cdram => "CDRAM",
        MemoryDeviceType::ThreeDram => "3DRAM",
        MemoryDeviceType::Sdram => "SDRAM",
        MemoryDeviceType::Sgram => "SGRAM",
        MemoryDeviceType::Rdram => "RDRAM",
        MemoryDeviceType::Ddr => "DDR",
        MemoryDeviceType::Ddr2 => "DDR2",
        MemoryDeviceType::Ddr2Fbdimm => "DDR2 FB-DIMM",
        MemoryDeviceType::Ddr3 => "DDR3",
        MemoryDeviceType::Fbd2 => "FBD2",
        MemoryDeviceType::Ddr4 => "DDR4",
        MemoryDeviceType::Lpddr => "LPDDR",
        MemoryDeviceType::Lpddr2 => "LPDDR2",
        MemoryDeviceType::Lpddr3 => "LPDDR3",
        MemoryDeviceType::Lpddr4 => "LPDDR4",
        MemoryDeviceType::LogicalNonVolatileDevice => "NVDIMM",
        MemoryDeviceType::Hbm => "HBM",
        MemoryDeviceType::Hbm2 => "HBM2",
        MemoryDeviceType::Ddr5 => "DDR5",
        MemoryDeviceType::Lpddr5 => "LPDDR5",
        MemoryDeviceType::Hbm3 => "HBM3",
        MemoryDeviceType::Mrdimm => "MRDIMM",
    };
    Some(label.to_string())
}

fn parse_memory_modules(table: &RawSmbiosTable) -> Vec<MemoryModuleInfo> {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;

    table
        .defined_struct_iter::<SMBiosMemoryDevice<'_>>()
        .filter_map(|dev| {
            // Filter out empty slots (size == 0 / NotInstalled) and truncated records while preserving slot order.
            let (capacity_bytes, unknown_size) = match dev.size()? {
                MemorySize::NotInstalled => return None,
                MemorySize::Kilobytes(kb) if kb > 0 => (Some(u64::from(kb) * KIB), false),
                MemorySize::Megabytes(mb) if mb > 0 => (Some(u64::from(mb) * MIB), false),
                MemorySize::SeeExtendedSize => {
                    let ext_bytes = match dev.extended_size() {
                        Some(MemorySizeExtended::Megabytes(mb)) if mb > 0 => {
                            Some(u64::from(mb) * MIB)
                        }
                        _ => match dev.volatile_size() {
                            Some(MemoryIndicatedSize::Bytes(b)) if b > 0 => Some(b),
                            _ => None,
                        },
                    };
                    (Some(ext_bytes?), false)
                }
                MemorySize::Unknown => (None, true),
                _ => return None,
            };

            // Never access serial_number or asset_tag.
            let slot = clean_smbios_string(dev.device_locator())
                .or_else(|| clean_smbios_string(dev.bank_locator()));
            let manufacturer = clean_smbios_string(dev.manufacturer());
            let part_number = clean_smbios_string(dev.part_number());
            let speed_mhz = resolve_memory_speed(&dev);
            let memory_type = format_memory_type(dev.memory_type());

            // Drop phantom unknown-size empty slots that carry no real hardware specs.
            if unknown_size
                && manufacturer.is_none()
                && part_number.is_none()
                && speed_mhz.is_none()
                && memory_type.is_none()
            {
                return None;
            }

            Some(MemoryModuleInfo {
                slot,
                manufacturer,
                part_number,
                capacity_bytes,
                speed_mhz,
                memory_type,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Allocates a 1-based SMBIOS string index, or `0` for empty strings per DSP0134 §6.1.3
    /// (SMBIOS string-sets cannot contain empty strings because `\0\0` terminates the structure).
    fn add_smbios_string<'a>(strings: &mut Vec<&'a str>, value: &'a str) -> u8 {
        if value.is_empty() {
            0
        } else {
            strings.push(value);
            u8::try_from(strings.len()).expect("string count fits in u8")
        }
    }

    /// Appends a single raw SMBIOS structure (formatted section + string-set + `\0\0` terminator).
    fn push_smbios_struct(out: &mut Vec<u8>, formatted: &[u8], strings: &[&str]) {
        out.extend_from_slice(formatted);
        if strings.is_empty() {
            out.extend_from_slice(&[0x00, 0x00]);
        } else {
            for s in strings {
                debug_assert!(!s.is_empty(), "SMBIOS string-set entries must be non-empty");
                out.extend_from_slice(s.as_bytes());
                out.push(0x00);
            }
            out.push(0x00);
        }
    }

    fn build_type0_bios(handle: u16, vendor: &str, version: &str, release_date: &str) -> Vec<u8> {
        // Type 0 formatted section: length 0x12 (18 bytes) is valid for SMBIOS 2.0+.
        let mut formatted = vec![0u8; 0x12];
        formatted[0] = 0x00; // Type 0
        formatted[1] = 0x12; // Length
        formatted[2..4].copy_from_slice(&handle.to_le_bytes());
        formatted[4] = 1; // vendor string index
        formatted[5] = 2; // version string index
        formatted[8] = 3; // release date string index

        let mut out = Vec::new();
        push_smbios_struct(&mut out, &formatted, &[vendor, version, release_date]);
        out
    }

    fn build_type1_system_with_uuid_and_serial(
        handle: u16,
        uuid: [u8; 16],
        serial: &str,
    ) -> Vec<u8> {
        // Type 1 System Information (length 0x1B = 27 bytes): contains UUID at 0x08..0x18 and serial at 0x07.
        let mut formatted = vec![0u8; 0x1B];
        formatted[0] = 0x01; // Type 1
        formatted[1] = 0x1B;
        formatted[2..4].copy_from_slice(&handle.to_le_bytes());
        formatted[4] = 1; // manufacturer
        formatted[5] = 2; // product
        formatted[6] = 3; // version
        formatted[7] = 4; // serial number
        formatted[8..24].copy_from_slice(&uuid);

        let mut out = Vec::new();
        push_smbios_struct(
            &mut out,
            &formatted,
            &["SystemVendor", "SystemProduct", "1.0", serial],
        );
        out
    }

    fn build_type2_baseboard(
        handle: u16,
        manufacturer: &str,
        product: &str,
        version: &str,
        serial: &str,
        board_type: u8,
    ) -> Vec<u8> {
        let mut formatted = vec![0u8; 0x0F];
        formatted[0] = 0x02; // Type 2
        formatted[1] = 0x0F;
        formatted[2..4].copy_from_slice(&handle.to_le_bytes());
        formatted[4] = 1; // manufacturer
        formatted[5] = 2; // product
        formatted[6] = 3; // version
        formatted[7] = 4; // serial_number (must NEVER be collected)
        formatted[8] = 5; // asset_tag (must NEVER be collected)
        formatted[0x0D] = board_type;

        let mut out = Vec::new();
        push_smbios_struct(
            &mut out,
            &formatted,
            &[manufacturer, product, version, serial, "ASSET-9999"],
        );
        out
    }

    #[test]
    fn parses_type0_bios_and_type2_motherboard_without_serial_or_uuid() {
        let mut raw = Vec::new();
        raw.extend_from_slice(&build_type0_bios(
            0x0000,
            "American Megatrends Inc.",
            "2007",
            "04/12/2024",
        ));
        raw.extend_from_slice(&build_type1_system_with_uuid_and_serial(
            0x0001,
            [
                0x55, 0x0e, 0x84, 0x00, 0xe2, 0x9b, 0x41, 0xd4, 0xa7, 0x16, 0x44, 0x66, 0x55, 0x44,
                0x00, 0x00,
            ],
            "SYS-SECRET-SERIAL-1234",
        ));
        raw.extend_from_slice(&build_type2_baseboard(
            0x0002,
            "ASUSTeK COMPUTER INC.",
            "ROG STRIX X670E-E GAMING WIFI",
            "Rev 1.xx",
            "MB-SECRET-SERIAL-5678",
            0x0A, // Motherboard
        ));

        let parsed = parse_smbios_raw(raw).expect("valid SMBIOS Type 0 + Type 2 should parse");
        assert_eq!(
            parsed.motherboard_bios.bios_vendor.as_deref(),
            Some("American Megatrends Inc.")
        );
        assert_eq!(
            parsed.motherboard_bios.bios_version.as_deref(),
            Some("2007")
        );
        assert_eq!(
            parsed.motherboard_bios.bios_release_date.as_deref(),
            Some("04/12/2024")
        );
        assert_eq!(
            parsed.motherboard_bios.board_manufacturer.as_deref(),
            Some("ASUSTeK COMPUTER INC.")
        );
        assert_eq!(
            parsed.motherboard_bios.board_product.as_deref(),
            Some("ROG STRIX X670E-E GAMING WIFI")
        );
        assert_eq!(
            parsed.motherboard_bios.board_version.as_deref(),
            Some("Rev 1.xx")
        );

        let debug_dump = format!("{parsed:?}");
        assert!(!debug_dump.contains("SYS-SECRET-SERIAL-1234"));
        assert!(!debug_dump.contains("MB-SECRET-SERIAL-5678"));
        assert!(!debug_dump.contains("ASSET-9999"));
        assert!(!debug_dump.contains("550e8400"));
    }

    #[test]
    fn rejects_empty_and_corrupt_truncated_raw_tables_without_panicking() {
        assert!(parse_smbios_raw(Vec::new()).is_err());
        assert!(parse_smbios_raw(vec![0x00, 0x01, 0x02]).is_err());
        // Header claims length 0x02 (< 4 bytes minimum)
        assert!(parse_smbios_raw(vec![0x00, 0x02, 0x00, 0x00, 0x00, 0x00]).is_err());
        // Valid header length 0x12, but truncated before formatted section ends
        assert!(parse_smbios_raw(vec![0x00, 0x12, 0x00, 0x00, 0x01, 0x02]).is_err());
    }

    #[allow(clippy::too_many_arguments)]
    fn build_type4_processor(
        handle: u16,
        processor_type: u8,
        manufacturer: &str,
        version: &str,
        max_speed_mhz: u16,
        current_speed_mhz: u16,
        status: u8,
        serial: &str,
    ) -> Vec<u8> {
        let mut formatted = vec![0u8; 0x2A];
        formatted[0] = 0x04; // Type 4
        formatted[1] = 0x2A;
        formatted[2..4].copy_from_slice(&handle.to_le_bytes());
        formatted[4] = 1; // socket_designation
        formatted[5] = processor_type; // 0x03 = CentralProcessor
        formatted[7] = 2; // processor_manufacturer
        formatted[0x10] = 3; // processor_version
        formatted[0x14..0x16].copy_from_slice(&max_speed_mhz.to_le_bytes());
        formatted[0x16..0x18].copy_from_slice(&current_speed_mhz.to_le_bytes());
        formatted[0x18] = status; // bit 6 = socket populated, bits 2:0 = 1 enabled
        formatted[0x20] = 4; // serial_number (must NEVER be collected)
        formatted[0x23] = 16; // core_count (must NOT override Win32)
        formatted[0x25] = 32; // thread_count (must NOT override Win32)

        let mut out = Vec::new();
        push_smbios_struct(
            &mut out,
            &formatted,
            &["AM5", manufacturer, version, serial],
        );
        out
    }

    #[test]
    fn parses_type4_cpu_supplement_skipping_unpopulated_and_non_central_sockets() {
        let mut raw = Vec::new();
        // Unpopulated socket must be ignored
        raw.extend_from_slice(&build_type4_processor(
            0x0010,
            0x03, // CentralProcessor
            "GhostVendor",
            "Ghost CPU",
            5000,
            4000,
            0x00, // socket_populated = false
            "CPU-UNPOP-SERIAL",
        ));
        // Non-central processor must be ignored
        raw.extend_from_slice(&build_type4_processor(
            0x0011,
            0x06, // VideoProcessor
            "VideoVendor",
            "Video Co-Processor",
            2000,
            1800,
            0x41, // populated + enabled
            "CPU-VIDEO-SERIAL",
        ));
        // Populated CentralProcessor
        raw.extend_from_slice(&build_type4_processor(
            0x0012,
            0x03, // CentralProcessor
            "Advanced Micro Devices, Inc.",
            "AMD Ryzen 9 7950X 16-Core Processor",
            5700,
            4500,
            0x41, // populated + enabled
            "CPU-SECRET-SERIAL-9999",
        ));

        let parsed = parse_smbios_raw(raw).expect("Type 4 should parse");
        assert_eq!(
            parsed.cpu.name.as_deref(),
            Some("AMD Ryzen 9 7950X 16-Core Processor")
        );
        assert_eq!(
            parsed.cpu.manufacturer.as_deref(),
            Some("Advanced Micro Devices, Inc.")
        );
        assert_eq!(parsed.cpu.base_clock_mhz, Some(4500));
        // Cores, threads, and architecture remain None so win32_core stays authoritative.
        assert_eq!(parsed.cpu.physical_cores, None);
        assert_eq!(parsed.cpu.logical_processors, None);
        assert_eq!(parsed.cpu.architecture, None);
        assert!(!format!("{parsed:?}").contains("CPU-SECRET-SERIAL-9999"));
    }

    #[test]
    fn type4_falls_back_to_max_speed_and_cleans_oem_placeholders() {
        let raw = build_type4_processor(
            0x0013,
            0x03,
            "To Be Filled By O.E.M.",
            "Default string",
            3800,
            0, // current_speed unknown -> fallback to max_speed
            0x41,
            "CPU-SERIAL",
        );

        let parsed = parse_smbios_raw(raw).expect("Type 4 with placeholders should parse");
        assert_eq!(parsed.cpu.name, None);
        assert_eq!(parsed.cpu.manufacturer, None);
        assert_eq!(parsed.cpu.base_clock_mhz, Some(3800));
    }

    struct Type17Spec<'a> {
        handle: u16,
        size_raw: u16,
        extended_size_mb: u32,
        device_locator: &'a str,
        bank_locator: &'a str,
        memory_type_raw: u8,
        speed_raw: u16,
        configured_speed_raw: u16,
        manufacturer: &'a str,
        serial: &'a str,
        part_number: &'a str,
    }

    fn build_type17_memory_device(spec: &Type17Spec<'_>) -> Vec<u8> {
        // SMBIOS 2.8 Type 17 length = 0x28 (40 bytes)
        let mut formatted = vec![0u8; 0x28];
        let mut strings = Vec::new();
        formatted[0] = 0x11; // Type 17
        formatted[1] = 0x28;
        formatted[2..4].copy_from_slice(&spec.handle.to_le_bytes());
        formatted[0x0C..0x0E].copy_from_slice(&spec.size_raw.to_le_bytes());
        formatted[0x0E] = 0x09; // DIMM
        formatted[0x10] = add_smbios_string(&mut strings, spec.device_locator);
        formatted[0x11] = add_smbios_string(&mut strings, spec.bank_locator);
        formatted[0x12] = spec.memory_type_raw;
        formatted[0x15..0x17].copy_from_slice(&spec.speed_raw.to_le_bytes());
        formatted[0x17] = add_smbios_string(&mut strings, spec.manufacturer);
        formatted[0x18] = add_smbios_string(&mut strings, spec.serial); // must NEVER be collected
        formatted[0x19] = add_smbios_string(&mut strings, "DIMM-ASSET"); // must NEVER be collected
        formatted[0x1A] = add_smbios_string(&mut strings, spec.part_number);
        formatted[0x1C..0x20].copy_from_slice(&spec.extended_size_mb.to_le_bytes());
        formatted[0x20..0x22].copy_from_slice(&spec.configured_speed_raw.to_le_bytes());

        let mut out = Vec::new();
        push_smbios_struct(&mut out, &formatted, &strings);
        out
    }

    #[test]
    fn parses_type17_dimms_filtering_empty_slots_preserving_order_and_handling_extended_size() {
        const MIB: u64 = 1024 * 1024;
        const GIB: u64 = 1024 * MIB;

        let mut raw = Vec::new();
        // Slot 1: empty (0 bytes) -> must be filtered out
        raw.extend_from_slice(&build_type17_memory_device(&Type17Spec {
            handle: 0x0020,
            size_raw: 0x0000,
            extended_size_mb: 0,
            device_locator: "DIMM_A1",
            bank_locator: "BANK 0",
            memory_type_raw: 0x02,
            speed_raw: 0,
            configured_speed_raw: 0,
            manufacturer: "NO DIMM",
            serial: "EMPTY-SER-1",
            part_number: "NO DIMM",
        }));
        // Slot 2: 16 GiB DDR4, configured_memory_speed (3600) overrides nominal speed (3200)
        raw.extend_from_slice(&build_type17_memory_device(&Type17Spec {
            handle: 0x0021,
            size_raw: 16384, // 16 GiB in MiB
            extended_size_mb: 0,
            device_locator: "DIMM_A2",
            bank_locator: "BANK 1",
            memory_type_raw: 0x1A, // DDR4
            speed_raw: 3200,
            configured_speed_raw: 3600,
            manufacturer: "Corsair",
            serial: "DIMM-SECRET-SERIAL-A2",
            part_number: "CMK32GX4M2D3600C18    ",
        }));
        // Slot 3: empty (0 bytes) -> must be filtered out
        raw.extend_from_slice(&build_type17_memory_device(&Type17Spec {
            handle: 0x0022,
            size_raw: 0x0000,
            extended_size_mb: 0,
            device_locator: "DIMM_B1",
            bank_locator: "BANK 2",
            memory_type_raw: 0x02,
            speed_raw: 0,
            configured_speed_raw: 0,
            manufacturer: "Unknown",
            serial: "EMPTY-SER-2",
            part_number: "Unknown",
        }));
        // Slot 4: 32 GiB DDR5 via ExtendedSize (size=0x7FFF, extended_size=32768),
        // configured_memory_speed = 0xFFFF -> must fall back to nominal speed (6000)
        raw.extend_from_slice(&build_type17_memory_device(&Type17Spec {
            handle: 0x0023,
            size_raw: 0x7FFF,
            extended_size_mb: 32768, // 32 GiB in MiB
            device_locator: "DIMM_B2",
            bank_locator: "BANK 3",
            memory_type_raw: 0x22, // DDR5
            speed_raw: 6000,
            configured_speed_raw: 0xFFFF,
            manufacturer: "G.Skill",
            serial: "DIMM-SECRET-SERIAL-B2",
            part_number: "F5-6000J3038F32G",
        }));

        let parsed = parse_smbios_raw(raw).expect("Type 17 entries should parse");
        assert_eq!(parsed.memory_modules.len(), 2);

        let m0 = &parsed.memory_modules[0];
        assert_eq!(m0.slot.as_deref(), Some("DIMM_A2"));
        assert_eq!(m0.manufacturer.as_deref(), Some("Corsair"));
        assert_eq!(m0.part_number.as_deref(), Some("CMK32GX4M2D3600C18"));
        assert_eq!(m0.capacity_bytes, Some(16 * GIB));
        assert_eq!(m0.speed_mhz, Some(3600));
        assert_eq!(m0.memory_type.as_deref(), Some("DDR4"));

        let m1 = &parsed.memory_modules[1];
        assert_eq!(m1.slot.as_deref(), Some("DIMM_B2"));
        assert_eq!(m1.manufacturer.as_deref(), Some("G.Skill"));
        assert_eq!(m1.part_number.as_deref(), Some("F5-6000J3038F32G"));
        assert_eq!(m1.capacity_bytes, Some(32 * GIB));
        assert_eq!(m1.speed_mhz, Some(6000));
        assert_eq!(m1.memory_type.as_deref(), Some("DDR5"));

        let debug_dump = format!("{parsed:?}");
        assert!(!debug_dump.contains("DIMM-SECRET-SERIAL-A2"));
        assert!(!debug_dump.contains("DIMM-SECRET-SERIAL-B2"));
        assert!(!debug_dump.contains("DIMM-ASSET"));
    }

    #[test]
    fn type17_handles_speed_fallback_bank_locator_kb_size_and_short_legacy_struct() {
        let mut raw = Vec::new();
        // Configured speed = 0 -> fallback to nominal speed; device_locator placeholder -> fallback to bank_locator;
        // KB-granularity size (0x8100 => 256 KB); LPDDR5 type (0x23)
        raw.extend_from_slice(&build_type17_memory_device(&Type17Spec {
            handle: 0x0030,
            size_raw: 0x8100, // bit 15 = KB granularity -> 256 KiB
            extended_size_mb: 0,
            device_locator: "To Be Filled By O.E.M.",
            bank_locator: "BANK 0",
            memory_type_raw: 0x23, // LPDDR5
            speed_raw: 6400,
            configured_speed_raw: 0,
            manufacturer: "Default string",
            serial: "SER-KB",
            part_number: "Unknown",
        }));

        // Legacy SMBIOS 2.3 Type 17 (length 0x1B, ends before extended_size and configured_memory_speed)
        let mut legacy = vec![0u8; 0x1B];
        legacy[0] = 0x11;
        legacy[1] = 0x1B;
        legacy[2..4].copy_from_slice(&0x0031u16.to_le_bytes());
        legacy[0x0C..0x0E].copy_from_slice(&8192u16.to_le_bytes()); // 8 GiB
        legacy[0x10] = 1; // device_locator
        legacy[0x12] = 0x18; // DDR3
        legacy[0x15..0x17].copy_from_slice(&1600u16.to_le_bytes());
        legacy[0x17] = 2; // manufacturer
        push_smbios_struct(&mut raw, &legacy, &["SLOT_0", "Kingston"]);

        let parsed = parse_smbios_raw(raw).expect("edge-case Type 17 entries should parse");
        assert_eq!(parsed.memory_modules.len(), 2);

        let m0 = &parsed.memory_modules[0];
        assert_eq!(m0.slot.as_deref(), Some("BANK 0"));
        assert_eq!(m0.manufacturer, None);
        assert_eq!(m0.part_number, None);
        assert_eq!(m0.capacity_bytes, Some(256 * 1024));
        assert_eq!(m0.speed_mhz, Some(6400));
        assert_eq!(m0.memory_type.as_deref(), Some("LPDDR5"));

        let m1 = &parsed.memory_modules[1];
        assert_eq!(m1.slot.as_deref(), Some("SLOT_0"));
        assert_eq!(m1.manufacturer.as_deref(), Some("Kingston"));
        assert_eq!(m1.capacity_bytes, Some(8192 * 1024 * 1024));
        assert_eq!(m1.speed_mhz, Some(1600));
        assert_eq!(m1.memory_type.as_deref(), Some("DDR3"));
    }

    #[test]
    fn tolerates_out_of_bounds_string_indices_and_trailing_truncated_garbage() {
        let mut raw = Vec::new();
        // Type 0 where vendor=1 (valid), version=99 (out-of-bounds string index), release_date=0 (none)
        let mut formatted = vec![0u8; 0x12];
        formatted[0] = 0x00;
        formatted[1] = 0x12;
        formatted[4] = 1;
        formatted[5] = 99;
        formatted[8] = 0;
        push_smbios_struct(&mut raw, &formatted, &["ValidBiosVendor"]);
        // Append trailing truncated structure bytes
        raw.extend_from_slice(&[0x11, 0x28, 0x99, 0x00, 0xFF, 0xEE]);

        let parsed =
            parse_smbios_raw(raw).expect("valid prefix should parse despite trailing garbage");
        assert_eq!(
            parsed.motherboard_bios.bios_vendor.as_deref(),
            Some("ValidBiosVendor")
        );
        // Out-of-bounds string index must resolve to None, never leak an error string.
        assert_eq!(parsed.motherboard_bios.bios_version, None);
        assert_eq!(parsed.motherboard_bios.bios_release_date, None);
    }

    struct RawSmbiosWithWin32Adapters {
        raw_smbios: Vec<u8>,
        win32: crate::sources::Win32CoreData,
    }

    impl crate::sources::SourceAdapters for RawSmbiosWithWin32Adapters {
        fn collect_win32_core(&self) -> Result<crate::sources::Win32CoreData, String> {
            Ok(self.win32.clone())
        }

        fn collect_smbios(&self) -> Result<SmbiosData, String> {
            parse_smbios_raw(self.raw_smbios.clone())
        }

        fn collect_dxgi(&self) -> Result<Vec<contracts::GpuInventory>, String> {
            Ok(Vec::new())
        }

        fn collect_wmi_disks(&self) -> Result<Vec<contracts::PhysicalDiskInfo>, String> {
            Ok(Vec::new())
        }

        fn collect_logical_volumes(&self) -> Result<Vec<contracts::LogicalVolumeInfo>, String> {
            Ok(Vec::new())
        }
    }

    fn fallback_win32_data() -> crate::sources::Win32CoreData {
        const GIB: u64 = 1024 * 1024 * 1024;
        crate::sources::Win32CoreData {
            cpu: CpuInventory {
                name: Some("Win32 Registry CPU".into()),
                manufacturer: Some("AuthenticAMD".into()),
                physical_cores: Some(12),
                logical_processors: Some(24),
                base_clock_mhz: Some(3700),
                architecture: Some("x64".into()),
            },
            memory_total_bytes: Some(47 * GIB),
            motherboard_bios: MotherboardBiosInventory {
                board_manufacturer: Some("Win32 Board Mfg".into()),
                board_product: Some("Win32 Board Model".into()),
                board_version: Some("Win32 Rev".into()),
                bios_vendor: Some("Win32 BIOS Vendor".into()),
                bios_version: Some("Win32 BIOS Ver".into()),
                bios_release_date: Some("2023-11-01".into()),
            },
            ..Default::default()
        }
    }

    #[test]
    fn scanner_merges_raw_smbios_over_win32_and_falls_back_on_placeholders_empty_dimms_or_corrupt_data()
     {
        use std::sync::Arc;

        const GIB: u64 = 1024 * 1024 * 1024;

        // Case 1: Full synthetic SMBIOS with OEM placeholders + 16 GiB + 32 GiB DIMMs (sum = 48 GiB > Win32 47 GiB)
        let mut raw = Vec::new();
        raw.extend_from_slice(&build_type0_bios(
            0x0000,
            "AMI",
            "To Be Filled By O.E.M.", // falls back to Win32 BIOS Ver
            "05/20/2024",
        ));
        raw.extend_from_slice(&build_type1_system_with_uuid_and_serial(
            0x0001,
            [0xAA; 16],
            "SYS-SERIAL-DO-NOT-LEAK",
        ));
        raw.extend_from_slice(&build_type2_baseboard(
            0x0002,
            "ASUSTeK COMPUTER INC.",
            "Default string", // falls back to Win32 Board Model
            "Rev 2.0",
            "BOARD-SERIAL-DO-NOT-LEAK",
            0x0A,
        ));
        raw.extend_from_slice(&build_type4_processor(
            0x0004,
            0x03,
            "Unknown", // falls back to AuthenticAMD
            "AMD Ryzen 9 7900X",
            5600,
            4700,
            0x41,
            "CPU-SERIAL-DO-NOT-LEAK",
        ));
        raw.extend_from_slice(&build_type17_memory_device(&Type17Spec {
            handle: 0x0010,
            size_raw: 0, // empty slot filtered out
            extended_size_mb: 0,
            device_locator: "DIMM_A1",
            bank_locator: "BANK 0",
            memory_type_raw: 0x02,
            speed_raw: 0,
            configured_speed_raw: 0,
            manufacturer: "",
            serial: "EMPTY-SER",
            part_number: "",
        }));
        raw.extend_from_slice(&build_type17_memory_device(&Type17Spec {
            handle: 0x0011,
            size_raw: 16384,
            extended_size_mb: 0,
            device_locator: "DIMM_A2",
            bank_locator: "BANK 1",
            memory_type_raw: 0x22, // DDR5
            speed_raw: 4800,
            configured_speed_raw: 6000,
            manufacturer: "G.Skill",
            serial: "DIMM-SERIAL-DO-NOT-LEAK",
            part_number: "F5-6000-16G",
        }));
        raw.extend_from_slice(&build_type17_memory_device(&Type17Spec {
            handle: 0x0012,
            size_raw: 0x7FFF,
            extended_size_mb: 32768,
            device_locator: "DIMM_B2",
            bank_locator: "BANK 3",
            memory_type_raw: 0x22, // DDR5
            speed_raw: 6000,
            configured_speed_raw: 0xFFFF,
            manufacturer: "G.Skill",
            serial: "DIMM-SERIAL-DO-NOT-LEAK-2",
            part_number: "F5-6000-32G",
        }));

        let scanner = crate::InventoryScanner::with_adapters_and_timeouts(
            Arc::new(RawSmbiosWithWin32Adapters {
                raw_smbios: raw,
                win32: fallback_win32_data(),
            }),
            crate::scanner::ScanTimeouts::default(),
        );
        let inv = scanner.scan().expect("merged scan should succeed");
        assert_eq!(inv.partial_degradation_note, None);
        assert_eq!(inv.memory.total_bytes, Some(48 * GIB));
        assert_eq!(inv.memory.modules.len(), 2);
        assert_eq!(inv.memory.modules[0].speed_mhz, Some(6000));
        assert_eq!(inv.memory.modules[1].speed_mhz, Some(6000));
        assert_eq!(inv.cpu.name.as_deref(), Some("AMD Ryzen 9 7900X"));
        assert_eq!(inv.cpu.manufacturer.as_deref(), Some("AuthenticAMD"));
        assert_eq!(inv.cpu.physical_cores, Some(12));
        assert_eq!(inv.cpu.logical_processors, Some(24));
        assert_eq!(inv.cpu.base_clock_mhz, Some(4700));
        assert_eq!(
            inv.motherboard_bios.board_manufacturer.as_deref(),
            Some("ASUSTeK COMPUTER INC.")
        );
        assert_eq!(
            inv.motherboard_bios.board_product.as_deref(),
            Some("Win32 Board Model")
        );
        assert_eq!(inv.motherboard_bios.bios_vendor.as_deref(), Some("AMI"));
        assert_eq!(
            inv.motherboard_bios.bios_version.as_deref(),
            Some("Win32 BIOS Ver")
        );
        assert_eq!(
            inv.motherboard_bios.bios_release_date.as_deref(),
            Some("05/20/2024")
        );

        let summary = crate::InventoryScanner::format_sanitized_summary(&inv);
        assert!(summary.contains("48 GB"), "summary:\n{summary}");
        assert!(!summary.contains("DO-NOT-LEAK"));
        assert!(!summary.contains("To Be Filled"));
        assert!(!summary.contains("Default string"));

        // Case 2: Valid SMBIOS with ONLY empty DIMM slots -> memory.total_bytes falls back to Win32 (47 GiB)
        let mut no_dimms_raw = build_type0_bios(0x0000, "AMI", "2007", "05/20/2024");
        no_dimms_raw.extend_from_slice(&build_type17_memory_device(&Type17Spec {
            handle: 0x0010,
            size_raw: 0,
            extended_size_mb: 0,
            device_locator: "DIMM_A1",
            bank_locator: "BANK 0",
            memory_type_raw: 0x02,
            speed_raw: 0,
            configured_speed_raw: 0,
            manufacturer: "",
            serial: "",
            part_number: "",
        }));
        let no_dimms_scanner = crate::InventoryScanner::with_adapters_and_timeouts(
            Arc::new(RawSmbiosWithWin32Adapters {
                raw_smbios: no_dimms_raw,
                win32: fallback_win32_data(),
            }),
            crate::scanner::ScanTimeouts::default(),
        );
        let inv_no_dimms = no_dimms_scanner
            .scan()
            .expect("scan without valid DIMMs should succeed");
        assert_eq!(inv_no_dimms.memory.total_bytes, Some(47 * GIB));
        assert!(inv_no_dimms.memory.modules.is_empty());

        // Case 3: Corrupt SMBIOS bytes -> scan() degrades gracefully to Win32 without failing
        let corrupt_scanner = crate::InventoryScanner::with_adapters_and_timeouts(
            Arc::new(RawSmbiosWithWin32Adapters {
                raw_smbios: vec![0xDE, 0xAD],
                win32: fallback_win32_data(),
            }),
            crate::scanner::ScanTimeouts::default(),
        );
        let inv_corrupt = corrupt_scanner
            .scan()
            .expect("corrupt SMBIOS must degrade gracefully to Win32");
        assert_eq!(inv_corrupt.memory.total_bytes, Some(47 * GIB));
        assert_eq!(
            inv_corrupt.motherboard_bios.board_product.as_deref(),
            Some("Win32 Board Model")
        );
        assert!(
            inv_corrupt
                .partial_degradation_note
                .as_deref()
                .is_some_and(|n| n.contains("SMBIOS")),
            "expected SMBIOS degradation note, got {:?}",
            inv_corrupt.partial_degradation_note
        );
    }

    #[cfg(windows)]
    #[test]
    fn live_unprivileged_windows_smbios_smoke_test() {
        let data = collect_smbios()
            .expect("unprivileged GetSystemFirmwareTable('RSMB') should succeed on Windows");

        let has_any = data.motherboard_bios.bios_vendor.is_some()
            || data.motherboard_bios.bios_version.is_some()
            || data.motherboard_bios.board_manufacturer.is_some()
            || data.motherboard_bios.board_product.is_some()
            || data.cpu.name.is_some()
            || !data.memory_modules.is_empty();
        assert!(
            has_any,
            "live SMBIOS table should produce at least one hardware field: {data:?}"
        );

        for dimm in &data.memory_modules {
            assert_ne!(
                dimm.capacity_bytes,
                Some(0),
                "empty 0-byte DIMM slot must be filtered out: {dimm:?}"
            );
        }

        let debug_dump = format!("{data:?}");
        assert!(!debug_dump.contains("To Be Filled By O.E.M."));
        assert!(!debug_dump.contains("Default string"));
    }
}
