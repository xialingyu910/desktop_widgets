use std::fs;
use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/app should live two levels below workspace root")
        .to_path_buf()
}

#[test]
fn cargo_config_enables_static_crt_only_for_x86_64_pc_windows_msvc() {
    let path = workspace_root().join(".cargo").join("config.toml");
    let raw = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    let doc: toml::Value = raw
        .parse()
        .unwrap_or_else(|e| panic!("failed to parse {} as TOML: {e}", path.display()));

    let targets = doc
        .get("target")
        .and_then(toml::Value::as_table)
        .expect(".cargo/config.toml must define [target.*] table");

    assert_eq!(
        targets.len(),
        1,
        ".cargo/config.toml must scope +crt-static strictly to x86_64-pc-windows-msvc"
    );

    let msvc = targets
        .get("x86_64-pc-windows-msvc")
        .and_then(toml::Value::as_table)
        .expect("missing [target.x86_64-pc-windows-msvc]");

    let rustflags = msvc
        .get("rustflags")
        .and_then(toml::Value::as_array)
        .expect("missing rustflags array under [target.x86_64-pc-windows-msvc]");
    let flags: Vec<&str> = rustflags
        .iter()
        .map(|v| v.as_str().expect("rustflags entry must be a string"))
        .collect();

    assert_eq!(
        flags,
        vec!["-C", "target-feature=+crt-static"],
        "unexpected rustflags for x86_64-pc-windows-msvc"
    );
}

#[test]
fn root_cargo_toml_defines_required_release_profile() {
    let path = workspace_root().join("Cargo.toml");
    let raw = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    let doc: toml::Value = raw
        .parse()
        .unwrap_or_else(|e| panic!("failed to parse {} as TOML: {e}", path.display()));

    let release = doc
        .get("profile")
        .and_then(|p| p.get("release"))
        .and_then(toml::Value::as_table)
        .expect("root Cargo.toml must define [profile.release]");

    assert_eq!(
        release.get("lto").and_then(toml::Value::as_str),
        Some("fat")
    );
    assert_eq!(
        release
            .get("codegen-units")
            .and_then(toml::Value::as_integer),
        Some(1)
    );
    assert_eq!(
        release.get("strip").and_then(toml::Value::as_str),
        Some("symbols")
    );
    assert_eq!(
        release.get("opt-level").and_then(toml::Value::as_integer),
        Some(3)
    );
    assert_eq!(
        release.get("panic").and_then(toml::Value::as_str),
        Some("unwind")
    );
}

fn app_res_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("res")
}

#[test]
fn app_manifest_declares_per_monitor_v2_win10_11_and_as_invoker() {
    let path = app_res_dir().join("app.manifest");
    let xml = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));

    assert!(
        xml.contains("http://schemas.microsoft.com/SMI/2016/WindowsSettings")
            && xml.contains(">PerMonitorV2</dpiAwareness>"),
        "app.manifest must declare PerMonitorV2 DPI awareness"
    );
    assert!(
        xml.contains("http://schemas.microsoft.com/SMI/2005/WindowsSettings")
            && xml.contains(">true/pm</dpiAware>"),
        "app.manifest must include true/pm dpiAware fallback"
    );
    assert!(
        xml.contains("{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"),
        "app.manifest must declare Windows 10/11 supportedOS GUID"
    );
    assert!(
        xml.contains("level=\"asInvoker\"") && xml.contains("uiAccess=\"false\""),
        "app.manifest must request asInvoker with uiAccess=false"
    );
}

#[test]
fn app_ico_contains_all_seven_required_sizes_with_valid_frames() {
    let path = app_res_dir().join("app.ico");
    let bytes =
        fs::read(&path).unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));

    assert!(bytes.len() >= 6, "ICO file too short for ICONDIR header");
    let reserved = u16::from_le_bytes([bytes[0], bytes[1]]);
    let image_type = u16::from_le_bytes([bytes[2], bytes[3]]);
    let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;

    assert_eq!(reserved, 0, "ICONDIR.idReserved must be 0");
    assert_eq!(image_type, 1, "ICONDIR.idType must be 1 (ICO)");
    assert_eq!(
        count, 7,
        "app.ico must contain exactly 7 icon frames (16/20/24/32/48/64/256)"
    );

    let dir_end = 6 + count * 16;
    assert!(
        bytes.len() >= dir_end,
        "ICO file truncated inside ICONDIRENTRY table"
    );

    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    let mut sizes = Vec::with_capacity(count);

    for i in 0..count {
        let entry = &bytes[6 + i * 16..6 + (i + 1) * 16];
        let width = if entry[0] == 0 {
            256u32
        } else {
            u32::from(entry[0])
        };
        let height = if entry[1] == 0 {
            256u32
        } else {
            u32::from(entry[1])
        };
        let size_bytes = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
        let offset = u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;

        assert_eq!(
            width, height,
            "icon frame {i} must be square, got {width}x{height}"
        );
        assert!(
            offset >= dir_end
                && offset
                    .checked_add(size_bytes)
                    .is_some_and(|end| end <= bytes.len()),
            "icon frame {i} ({width}x{height}) payload out of bounds"
        );

        let payload = &bytes[offset..offset + size_bytes];
        if payload.starts_with(PNG_SIG) {
            assert!(
                payload.len() >= 24,
                "PNG frame {width}x{height} too short for IHDR"
            );
            assert_eq!(&payload[12..16], b"IHDR", "PNG frame must begin with IHDR");
            let png_w = u32::from_be_bytes([payload[16], payload[17], payload[18], payload[19]]);
            let png_h = u32::from_be_bytes([payload[20], payload[21], payload[22], payload[23]]);
            assert_eq!((png_w, png_h), (width, height));
        } else {
            assert!(
                payload.len() >= 40,
                "DIB frame {width}x{height} too short for BITMAPINFOHEADER"
            );
            let bi_size = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
            let bi_width = i32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
            let bi_height = i32::from_le_bytes([payload[8], payload[9], payload[10], payload[11]]);
            let bi_bit_count = u16::from_le_bytes([payload[14], payload[15]]);
            let bi_compression =
                u32::from_le_bytes([payload[16], payload[17], payload[18], payload[19]]);
            assert_eq!(bi_size, 40, "expected BITMAPINFOHEADER (40 bytes)");
            assert_eq!(bi_width, width as i32);
            assert_eq!(bi_height, (height * 2) as i32);
            assert_eq!(bi_bit_count, 32);
            assert_eq!(bi_compression, 0);
        }

        sizes.push(width);
    }

    sizes.sort_unstable();
    assert_eq!(
        sizes,
        vec![16, 20, 24, 32, 48, 64, 256],
        "app.ico must provide all 7 required icon dimensions"
    );
}

#[test]
fn app_rc_references_icon_manifest_and_matching_version_info() {
    let path = app_res_dir().join("app.rc");
    let rc = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));

    let pkg_version = env!("CARGO_PKG_VERSION");
    let parts: Vec<&str> = pkg_version.split('.').collect();
    assert_eq!(parts.len(), 3, "expected semver major.minor.patch");
    let expected_comma = format!("{},{},{},0", parts[0], parts[1], parts[2]);
    let expected_dotted = format!("{pkg_version}.0");

    assert!(
        rc.contains("1 ICON \"app.ico\""),
        "app.rc must embed app.ico as icon resource ID 1"
    );
    assert!(
        rc.contains("1 24 \"app.manifest\""),
        "app.rc must embed app.manifest as CREATEPROCESS_MANIFEST_RESOURCE_ID (1) / RT_MANIFEST (24)"
    );
    assert!(
        rc.contains("1 VERSIONINFO") || rc.contains("VS_VERSION_INFO VERSIONINFO"),
        "app.rc must declare VERSIONINFO resource"
    );
    assert!(
        rc.contains(&format!("FILEVERSION {expected_comma}"))
            && rc.contains(&format!("PRODUCTVERSION {expected_comma}")),
        "app.rc numeric version must match workspace version {expected_comma}"
    );
    assert!(
        rc.contains(&format!("VALUE \"FileVersion\", \"{expected_dotted}\""))
            && rc.contains(&format!("VALUE \"ProductVersion\", \"{expected_dotted}\"")),
        "app.rc string version must match workspace version {expected_dotted}"
    );
    assert!(
        rc.contains("VALUE \"OriginalFilename\", \"desktop_widgets.exe\"")
            && rc.contains("VALUE \"InternalName\", \"desktop_widgets\""),
        "app.rc must set OriginalFilename and InternalName"
    );
    assert!(
        rc.contains("VALUE \"FileDescription\",") && rc.contains("VALUE \"ProductName\","),
        "app.rc must set FileDescription and ProductName"
    );
}

#[test]
fn release_script_builds_static_msvc_binary_and_writes_sha256sums() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("scripts")
        .join("release.ps1");
    let script = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));

    assert!(
        script.contains("x86_64-pc-windows-msvc"),
        "release.ps1 must target x86_64-pc-windows-msvc"
    );
    assert!(
        script.contains("--release") && script.contains("desktop_widgets"),
        "release.ps1 must build the release desktop_widgets binary"
    );
    assert!(
        script.contains("SHA256SUMS.txt") && script.contains("SHA256"),
        "release.ps1 must generate SHA256SUMS.txt"
    );
    assert!(
        !script.contains("&&") && !script.contains("||"),
        "release.ps1 must stay compatible with Windows PowerShell 5.1 (no && or ||)"
    );
    assert!(
        script.contains("[System.IO.Path]::IsPathRooted"),
        "release.ps1 must resolve relative CARGO_TARGET_DIR against $RepoRoot"
    );
    assert!(
        script.contains("$ErrorActionPreference = \"Continue\""),
        "release.ps1 must temporarily relax ErrorActionPreference around cargo build for PS 5.1 stderr"
    );
}

#[cfg(windows)]
#[test]
fn release_script_handles_cargo_stderr_and_relative_target_dir_from_non_root_cwd() {
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDirGuard(PathBuf);
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "dw_release_ps1_test_{}_{}",
        std::process::id(),
        unique
    ));
    let _guard = TempDirGuard(root.clone());

    let script_dst = root
        .join("crates")
        .join("app")
        .join("scripts")
        .join("release.ps1");
    let non_root_cwd = root.join("caller_subdir");
    let fake_bin = root.join("fake_bin");
    let out_dir = root.join("dist_out");
    fs::create_dir_all(script_dst.parent().unwrap()).unwrap();
    fs::create_dir_all(&non_root_cwd).unwrap();
    fs::create_dir_all(&fake_bin).unwrap();

    let script_src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("scripts")
        .join("release.ps1");
    fs::copy(&script_src, &script_dst).unwrap();

    // Fake cargo.cmd emits progress lines on stderr (matching real cargo) and writes a
    // deterministic payload into the relative CARGO_TARGET_DIR under the repo root.
    let fake_cargo = fake_bin.join("cargo.cmd");
    fs::write(
        &fake_cargo,
        "@echo off\r\n\
         echo    Compiling desktop_widgets v0.1.0 1>&2\r\n\
         echo     Finished `release` profile [optimized] target(s) in 0.10s 1>&2\r\n\
         if not exist \"%CARGO_TARGET_DIR%\\x86_64-pc-windows-msvc\\release\" mkdir \"%CARGO_TARGET_DIR%\\x86_64-pc-windows-msvc\\release\"\r\n\
         <nul set /p =fake-release-binary> \"%CARGO_TARGET_DIR%\\x86_64-pc-windows-msvc\\release\\desktop_widgets.exe\"\r\n\
         exit /b 0\r\n",
    )
    .unwrap();

    let existing_path = std::env::var_os("PATH").unwrap_or_default();
    let mut path_entries = vec![fake_bin.clone()];
    path_entries.extend(std::env::split_paths(&existing_path));
    let combined_path = std::env::join_paths(path_entries).unwrap();

    let ps_cmd = format!(
        "$ErrorActionPreference = 'Stop'; $output = & '{}' -OutDir '{}' 2>&1; $output | Out-String | Write-Output",
        script_dst.display(),
        out_dir.display()
    );
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &ps_cmd,
        ])
        .current_dir(&non_root_cwd)
        .env("PATH", &combined_path)
        .env("CARGO_TARGET_DIR", "rel-target")
        .env_remove("PSModulePath")
        .output()
        .expect("failed to execute powershell.exe");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "release.ps1 failed under PS 5.1 with stderr + 2>&1 + relative CARGO_TARGET_DIR:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    let packaged_exe = out_dir.join("desktop_widgets.exe");
    assert_eq!(
        fs::read(&packaged_exe).expect("packaged desktop_widgets.exe missing"),
        b"fake-release-binary"
    );

    // Exact SHA-256 of b"fake-release-binary"
    let shasums_bytes = fs::read(out_dir.join("SHA256SUMS.txt")).expect("SHA256SUMS.txt missing");
    assert!(
        !shasums_bytes.starts_with(&[0xEF, 0xBB, 0xBF]),
        "SHA256SUMS.txt must be UTF-8 without BOM"
    );
    let shasums = String::from_utf8(shasums_bytes).unwrap();
    assert_eq!(
        shasums,
        "c05b02831ff0eac877bb8396673ceec2bb91139349fb15e56fbfaba1d6cb0f11  desktop_widgets.exe\n"
    );

    // Also verify non-zero cargo exit code still fails the script cleanly.
    fs::write(
        &fake_cargo,
        "@echo off\r\n\
         echo error: simulated compile failure 1>&2\r\n\
         exit /b 101\r\n",
    )
    .unwrap();
    let fail_output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &ps_cmd,
        ])
        .current_dir(&non_root_cwd)
        .env("PATH", &combined_path)
        .env("CARGO_TARGET_DIR", "rel-target")
        .env_remove("PSModulePath")
        .output()
        .expect("failed to execute powershell.exe");
    assert!(
        !fail_output.status.success(),
        "release.ps1 must fail when cargo build returns a non-zero exit code"
    );
}

#[cfg(windows)]
#[test]
fn built_desktop_widgets_exe_embeds_manifest_seven_icons_and_version_info() {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
    use windows_sys::Win32::System::LibraryLoader::{
        FindResourceW, LOAD_LIBRARY_AS_DATAFILE, LoadLibraryExW, LoadResource, LockResource,
        SizeofResource,
    };

    const RT_ICON: usize = 3;
    const RT_GROUP_ICON: usize = 14;
    const RT_VERSION: usize = 16;
    const RT_MANIFEST: usize = 24;

    let exe_path = Path::new(env!("CARGO_BIN_EXE_desktop_widgets"));
    let wide_path: Vec<u16> = OsStr::new(exe_path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let hmod = unsafe {
        LoadLibraryExW(
            wide_path.as_ptr(),
            ptr::null_mut(),
            LOAD_LIBRARY_AS_DATAFILE,
        )
    };
    assert!(
        !hmod.is_null(),
        "LoadLibraryExW(LOAD_LIBRARY_AS_DATAFILE) failed for {}",
        exe_path.display()
    );

    struct ModuleGuard(HMODULE);
    impl Drop for ModuleGuard {
        fn drop(&mut self) {
            unsafe {
                FreeLibrary(self.0);
            }
        }
    }
    let _guard = ModuleGuard(hmod);

    let read_resource = |res_type: usize, res_id: usize| -> Option<Vec<u8>> {
        let hrsrc = unsafe { FindResourceW(hmod, res_id as *const u16, res_type as *const u16) };
        if hrsrc.is_null() {
            return None;
        }
        let size = unsafe { SizeofResource(hmod, hrsrc) } as usize;
        let hglob = unsafe { LoadResource(hmod, hrsrc) };
        if hglob.is_null() || size == 0 {
            return None;
        }
        let data_ptr = unsafe { LockResource(hglob) } as *const u8;
        if data_ptr.is_null() {
            return None;
        }
        Some(unsafe { std::slice::from_raw_parts(data_ptr, size) }.to_vec())
    };

    // 1. Embedded manifest (RT_MANIFEST = 24, ID = 1)
    let manifest_bytes =
        read_resource(RT_MANIFEST, 1).expect("desktop_widgets.exe must embed RT_MANIFEST (24/1)");
    let manifest_xml =
        String::from_utf8(manifest_bytes).expect("embedded manifest must be valid UTF-8");
    assert!(manifest_xml.contains(">PerMonitorV2</dpiAwareness>"));
    assert!(manifest_xml.contains("{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"));
    assert!(manifest_xml.contains("level=\"asInvoker\""));

    // 2. Embedded icon group (RT_GROUP_ICON = 14, ID = 1) + all 7 RT_ICON frames
    let grp_icon = read_resource(RT_GROUP_ICON, 1)
        .expect("desktop_widgets.exe must embed RT_GROUP_ICON (14/1)");
    assert!(grp_icon.len() >= 6);
    let count = u16::from_le_bytes([grp_icon[4], grp_icon[5]]) as usize;
    assert_eq!(count, 7, "embedded RT_GROUP_ICON must contain 7 frames");
    let mut embedded_sizes = Vec::with_capacity(count);
    for i in 0..count {
        let entry = &grp_icon[6 + i * 14..6 + (i + 1) * 14];
        let w = if entry[0] == 0 {
            256u32
        } else {
            u32::from(entry[0])
        };
        let h = if entry[1] == 0 {
            256u32
        } else {
            u32::from(entry[1])
        };
        let icon_id = usize::from(u16::from_le_bytes([entry[12], entry[13]]));
        assert_eq!(w, h);
        assert!(
            read_resource(RT_ICON, icon_id).is_some(),
            "missing RT_ICON resource ID {icon_id} for {w}x{h}"
        );
        embedded_sizes.push(w);
    }
    embedded_sizes.sort_unstable();
    assert_eq!(embedded_sizes, vec![16, 20, 24, 32, 48, 64, 256]);

    // 3. Embedded version info (RT_VERSION = 16, ID = 1)
    let version_bytes =
        read_resource(RT_VERSION, 1).expect("desktop_widgets.exe must embed RT_VERSION (16/1)");
    assert!(
        version_bytes.len() > 64,
        "embedded RT_VERSION payload unexpectedly small"
    );
}
