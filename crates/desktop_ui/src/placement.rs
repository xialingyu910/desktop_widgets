use contracts::{DisplayAnchor, EdgeAnchor};

use crate::window::{
    DETAIL_WINDOW_HEIGHT_DIP, DETAIL_WINDOW_WIDTH_DIP, PixelRect, WorkAreaRect,
    center_rect_in_work_area, dip_to_px, fallback_placement_rect, px_to_dip,
};

/// Work-area edge snapping distance threshold in logical DIPs.
pub const SNAP_THRESHOLD_DIP: f32 = 14.0;

/// Physical monitor work area, DPI, and stable `DisplayConfig` device path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorDescriptor {
    pub device_path: String,
    pub is_primary: bool,
    pub work_area_px: PixelRect,
    pub dpi: u32,
}

/// Resolved window rectangle and DPI on a specific monitor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedPlacement {
    pub rect_px: PixelRect,
    pub dpi: u32,
    pub is_fallback: bool,
    pub monitor_device_path: String,
}

/// Output of real-time drag snapping against the active monitor's work area.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SnapResult {
    pub rect_px: PixelRect,
    pub anchor: EdgeAnchor,
    pub monitor_index: usize,
}

fn sanitize_offset_dip(offset: f32) -> f32 {
    if offset.is_finite() { offset } else { 0.0 }
}

fn is_right_anchored(anchor: EdgeAnchor) -> bool {
    matches!(
        anchor,
        EdgeAnchor::Right | EdgeAnchor::TopRight | EdgeAnchor::BottomRight
    )
}

fn is_bottom_anchored(anchor: EdgeAnchor) -> bool {
    matches!(
        anchor,
        EdgeAnchor::Bottom | EdgeAnchor::BottomLeft | EdgeAnchor::BottomRight
    )
}

fn select_primary_monitor(monitors: &[MonitorDescriptor]) -> Option<&MonitorDescriptor> {
    monitors
        .iter()
        .find(|m| m.is_primary)
        .or_else(|| monitors.first())
}

fn find_monitor_by_path<'a>(
    monitors: &'a [MonitorDescriptor],
    device_path: &str,
) -> Option<&'a MonitorDescriptor> {
    if device_path.is_empty() {
        return None;
    }
    monitors
        .iter()
        .find(|m| m.device_path.eq_ignore_ascii_case(device_path))
}

fn clamp_rect_to_work_area(rect: PixelRect, work_area: PixelRect) -> PixelRect {
    let width = rect.width.max(1);
    let height = rect.height.max(1);
    let max_x = work_area.right().saturating_sub(width).max(work_area.x);
    let max_y = work_area.bottom().saturating_sub(height).max(work_area.y);
    PixelRect {
        x: rect.x.clamp(work_area.x, max_x),
        y: rect.y.clamp(work_area.y, max_y),
        width,
        height,
    }
}

fn fallback_for_monitors(
    monitors: &[MonitorDescriptor],
    size_dip: (f32, f32),
) -> ResolvedPlacement {
    if let Some(primary) = select_primary_monitor(monitors) {
        let dpi = primary.dpi.max(1);
        let rect_px =
            fallback_placement_rect(primary.work_area_px.to_work_area(), size_dip.0, size_dip.1, dpi);
        ResolvedPlacement {
            rect_px,
            dpi,
            is_fallback: true,
            monitor_device_path: primary.device_path.clone(),
        }
    } else {
        let default_wa = PixelRect::from_ltrb(0, 0, 1920, 1040);
        let dpi = 96;
        let rect_px = fallback_placement_rect(default_wa.to_work_area(), size_dip.0, size_dip.1, dpi);
        ResolvedPlacement {
            rect_px,
            dpi,
            is_fallback: true,
            monitor_device_path: String::new(),
        }
    }
}

/// Resolves a saved **Display Anchor** against the currently connected monitors, scaling DIP
/// offsets by the target monitor's DPI and clamping inside its work area.
///
/// If `saved_anchor` is `None` or its monitor is absent, returns **Fallback Placement**
/// (primary monitor top-right with `16 DIP` inset, `is_fallback = true`) without mutating
/// the saved anchor.
pub fn resolve_placement(
    monitors: &[MonitorDescriptor],
    saved_anchor: Option<&DisplayAnchor>,
    size_dip: (f32, f32),
) -> ResolvedPlacement {
    let Some(anchor) = saved_anchor else {
        return fallback_for_monitors(monitors, size_dip);
    };

    let Some(monitor) = find_monitor_by_path(monitors, &anchor.monitor_device_path) else {
        return fallback_for_monitors(monitors, size_dip);
    };

    let dpi = monitor.dpi.max(1);
    let width = dip_to_px(size_dip.0, dpi).max(1);
    let height = dip_to_px(size_dip.1, dpi).max(1);
    let ox_px = dip_to_px(sanitize_offset_dip(anchor.offset_x_dip), dpi);
    let oy_px = dip_to_px(sanitize_offset_dip(anchor.offset_y_dip), dpi);
    let wa = monitor.work_area_px;

    let raw_x = if is_right_anchored(anchor.anchor) {
        wa.right().saturating_sub(ox_px).saturating_sub(width)
    } else {
        wa.x.saturating_add(ox_px)
    };
    let raw_y = if is_bottom_anchored(anchor.anchor) {
        wa.bottom().saturating_sub(oy_px).saturating_sub(height)
    } else {
        wa.y.saturating_add(oy_px)
    };

    let rect_px = clamp_rect_to_work_area(
        PixelRect {
            x: raw_x,
            y: raw_y,
            width,
            height,
        },
        wa,
    );

    ResolvedPlacement {
        rect_px,
        dpi,
        is_fallback: false,
        monitor_device_path: monitor.device_path.clone(),
    }
}

/// Computes the centered physical pixel rectangle and target DPI for opening the **Detail View**
/// (`600×430 DIP`).
///
/// - When **Compact View** is visible, centers on the monitor work area containing `compact_rect_px`.
/// - When **Compact View** is hidden, centers on the primary monitor's work area.
/// - Position is never persisted; every open recomputes this centered placement from live monitors.
pub fn resolve_detail_placement(
    monitors: &[MonitorDescriptor],
    compact_rect_px: PixelRect,
    compact_visible: bool,
) -> (PixelRect, u32) {
    let target = if compact_visible {
        if monitors.is_empty() {
            None
        } else {
            Some(&monitors[find_monitor_for_rect(monitors, compact_rect_px)])
        }
    } else {
        select_primary_monitor(monitors)
    };

    if let Some(monitor) = target {
        let dpi = monitor.dpi.max(96);
        let rect = center_rect_in_work_area(
            monitor.work_area_px.to_work_area(),
            DETAIL_WINDOW_WIDTH_DIP,
            DETAIL_WINDOW_HEIGHT_DIP,
            dpi,
        );
        (rect, dpi)
    } else {
        let default_wa = WorkAreaRect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let dpi = 96;
        let rect = center_rect_in_work_area(
            default_wa,
            DETAIL_WINDOW_WIDTH_DIP,
            DETAIL_WINDOW_HEIGHT_DIP,
            dpi,
        );
        (rect, dpi)
    }
}

fn find_monitor_for_rect(monitors: &[MonitorDescriptor], rect: PixelRect) -> usize {
    let cx = rect.x as i64 + (rect.width as i64) / 2;
    let cy = rect.y as i64 + (rect.height as i64) / 2;

    if let Some(idx) = monitors.iter().position(|m| {
        let wa = m.work_area_px;
        cx >= wa.x as i64
            && cx < wa.right() as i64
            && cy >= wa.y as i64
            && cy < wa.bottom() as i64
    }) {
        return idx;
    }

    let mut best_idx = 0usize;
    let mut best_dist_sq = i128::MAX;
    let mut best_is_primary = false;

    for (idx, m) in monitors.iter().enumerate() {
        let wa = m.work_area_px;
        let clamped_x = cx.clamp(wa.x as i64, wa.right().max(wa.x) as i64);
        let clamped_y = cy.clamp(wa.y as i64, wa.bottom().max(wa.y) as i64);
        let dx = (cx - clamped_x) as i128;
        let dy = (cy - clamped_y) as i128;
        let dist_sq = dx * dx + dy * dy;

        if dist_sq < best_dist_sq || (dist_sq == best_dist_sq && m.is_primary && !best_is_primary)
        {
            best_dist_sq = dist_sq;
            best_idx = idx;
            best_is_primary = m.is_primary;
        }
    }

    best_idx
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HorizontalSnap {
    None,
    Left,
    Right,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VerticalSnap {
    None,
    Top,
    Bottom,
}

fn combine_edge_anchor(h: HorizontalSnap, v: VerticalSnap) -> EdgeAnchor {
    match (h, v) {
        (HorizontalSnap::None, VerticalSnap::None) => EdgeAnchor::None,
        (HorizontalSnap::Left, VerticalSnap::None) => EdgeAnchor::Left,
        (HorizontalSnap::Right, VerticalSnap::None) => EdgeAnchor::Right,
        (HorizontalSnap::None, VerticalSnap::Top) => EdgeAnchor::Top,
        (HorizontalSnap::None, VerticalSnap::Bottom) => EdgeAnchor::Bottom,
        (HorizontalSnap::Left, VerticalSnap::Top) => EdgeAnchor::TopLeft,
        (HorizontalSnap::Right, VerticalSnap::Top) => EdgeAnchor::TopRight,
        (HorizontalSnap::Left, VerticalSnap::Bottom) => EdgeAnchor::BottomLeft,
        (HorizontalSnap::Right, VerticalSnap::Bottom) => EdgeAnchor::BottomRight,
    }
}

/// Applies real-time `14 DIP` work-area edge/corner snapping on the monitor containing
/// `candidate_rect_px`'s center. When `alt_pressed` is `true`, snapping is skipped.
pub fn snap_drag_rect(
    monitors: &[MonitorDescriptor],
    candidate_rect_px: PixelRect,
    alt_pressed: bool,
) -> SnapResult {
    if monitors.is_empty() {
        return SnapResult {
            rect_px: candidate_rect_px,
            anchor: EdgeAnchor::None,
            monitor_index: 0,
        };
    }

    let monitor_index = find_monitor_for_rect(monitors, candidate_rect_px);
    if alt_pressed {
        return SnapResult {
            rect_px: candidate_rect_px,
            anchor: EdgeAnchor::None,
            monitor_index,
        };
    }

    let monitor = &monitors[monitor_index];
    let wa = monitor.work_area_px;
    let dpi = monitor.dpi.max(1);
    let threshold = dip_to_px(SNAP_THRESHOLD_DIP, dpi).max(0) as u32;

    let dist_left = candidate_rect_px.x.abs_diff(wa.x);
    let dist_right = candidate_rect_px.right().abs_diff(wa.right());
    let (snapped_x, h_snap) = match (dist_left <= threshold, dist_right <= threshold) {
        (true, true) => {
            if dist_left <= dist_right {
                (wa.x, HorizontalSnap::Left)
            } else {
                (
                    wa.right().saturating_sub(candidate_rect_px.width),
                    HorizontalSnap::Right,
                )
            }
        }
        (true, false) => (wa.x, HorizontalSnap::Left),
        (false, true) => (
            wa.right().saturating_sub(candidate_rect_px.width),
            HorizontalSnap::Right,
        ),
        (false, false) => (candidate_rect_px.x, HorizontalSnap::None),
    };

    let dist_top = candidate_rect_px.y.abs_diff(wa.y);
    let dist_bottom = candidate_rect_px.bottom().abs_diff(wa.bottom());
    let (snapped_y, v_snap) = match (dist_top <= threshold, dist_bottom <= threshold) {
        (true, true) => {
            if dist_top <= dist_bottom {
                (wa.y, VerticalSnap::Top)
            } else {
                (
                    wa.bottom().saturating_sub(candidate_rect_px.height),
                    VerticalSnap::Bottom,
                )
            }
        }
        (true, false) => (wa.y, VerticalSnap::Top),
        (false, true) => (
            wa.bottom().saturating_sub(candidate_rect_px.height),
            VerticalSnap::Bottom,
        ),
        (false, false) => (candidate_rect_px.y, VerticalSnap::None),
    };

    SnapResult {
        rect_px: PixelRect {
            x: snapped_x,
            y: snapped_y,
            width: candidate_rect_px.width,
            height: candidate_rect_px.height,
        },
        anchor: combine_edge_anchor(h_snap, v_snap),
        monitor_index,
    }
}

/// Inverse-computes a persisted [`DisplayAnchor`] from a final dragged window rectangle
/// and its active [`EdgeAnchor`] on the monitor containing the window's center.
pub fn anchor_from_rect(
    monitors: &[MonitorDescriptor],
    final_rect_px: PixelRect,
    snapped_anchor: EdgeAnchor,
) -> Option<DisplayAnchor> {
    if monitors.is_empty() {
        return None;
    }

    let monitor_index = find_monitor_for_rect(monitors, final_rect_px);
    let monitor = &monitors[monitor_index];
    let wa = monitor.work_area_px;
    let dpi = monitor.dpi.max(1);

    let ox_px = if is_right_anchored(snapped_anchor) {
        wa.right().saturating_sub(final_rect_px.right())
    } else {
        final_rect_px.x.saturating_sub(wa.x)
    };

    let oy_px = if is_bottom_anchored(snapped_anchor) {
        wa.bottom().saturating_sub(final_rect_px.bottom())
    } else {
        final_rect_px.y.saturating_sub(wa.y)
    };

    Some(DisplayAnchor {
        monitor_device_path: monitor.device_path.clone(),
        is_primary: monitor.is_primary,
        offset_x_dip: px_to_dip(ox_px, dpi),
        offset_y_dip: px_to_dip(oy_px, dpi),
        anchor: snapped_anchor,
    })
}

/// Resizes the **Compact View** to `new_size_dip` while keeping the anchored edge(s) fixed
/// (`Bottom`/`BottomLeft`/`BottomRight` preserve the bottom edge; `None` and top/side anchors
/// preserve the top edge; right anchors preserve the right edge) and clamping inside the target
/// monitor's work area.
///
/// While in **Fallback Placement**, maintains the primary top-right `16 DIP` placement.
pub fn resize_preserving_anchor(
    monitors: &[MonitorDescriptor],
    current_rect_px: PixelRect,
    saved_anchor: Option<&DisplayAnchor>,
    is_fallback: bool,
    new_size_dip: (f32, f32),
) -> ResolvedPlacement {
    if is_fallback {
        return fallback_for_monitors(monitors, new_size_dip);
    }

    if monitors.is_empty() {
        return fallback_for_monitors(monitors, new_size_dip);
    }

    let monitor = match saved_anchor {
        Some(anchor) => match find_monitor_by_path(monitors, &anchor.monitor_device_path) {
            Some(found) => found,
            None => return fallback_for_monitors(monitors, new_size_dip),
        },
        None => &monitors[find_monitor_for_rect(monitors, current_rect_px)],
    };

    let edge = saved_anchor.map(|a| a.anchor).unwrap_or(EdgeAnchor::None);
    let dpi = monitor.dpi.max(1);
    let new_w = dip_to_px(new_size_dip.0, dpi).max(1);
    let new_h = dip_to_px(new_size_dip.1, dpi).max(1);

    let raw_x = if is_right_anchored(edge) {
        current_rect_px.right().saturating_sub(new_w)
    } else {
        current_rect_px.x
    };
    let raw_y = if is_bottom_anchored(edge) {
        current_rect_px.bottom().saturating_sub(new_h)
    } else {
        current_rect_px.y
    };

    let rect_px = clamp_rect_to_work_area(
        PixelRect {
            x: raw_x,
            y: raw_y,
            width: new_w,
            height: new_h,
        },
        monitor.work_area_px,
    );

    ResolvedPlacement {
        rect_px,
        dpi,
        is_fallback: false,
        monitor_device_path: monitor.device_path.clone(),
    }
}

#[cfg(windows)]
pub(crate) mod win32 {
    use std::collections::HashMap;
    use std::mem::size_of;

    use windows::Win32::Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
        DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
        DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME,
        DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
        QueryDisplayConfig,
    };
    use windows::Win32::Foundation::{
        BOOL, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, LPARAM, RECT,
    };
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
    };
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

    use super::MonitorDescriptor;
    use crate::window::PixelRect;

    fn utf16_nul_to_string(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }

    /// Maps lowercase GDI display names (e.g. `\\.\display1`) to stable
    /// `DISPLAYCONFIG_TARGET_DEVICE_NAME.monitorDevicePath` identifiers via `QueryDisplayConfig`.
    fn query_gdi_to_monitor_device_path_map() -> HashMap<String, String> {
        let mut paths = Vec::<DISPLAYCONFIG_PATH_INFO>::new();
        let mut modes = Vec::<DISPLAYCONFIG_MODE_INFO>::new();

        let mut queried = false;
        for _ in 0..4 {
            let mut path_count: u32 = 0;
            let mut mode_count: u32 = 0;
            // SAFETY: Standard Win32 DisplayConfig buffer size query.
            let size_err = unsafe {
                GetDisplayConfigBufferSizes(
                    QDC_ONLY_ACTIVE_PATHS,
                    &mut path_count,
                    &mut mode_count,
                )
            };
            if size_err != ERROR_SUCCESS {
                log::warn!("GetDisplayConfigBufferSizes failed: {size_err:?}");
                return HashMap::new();
            }

            paths.resize(path_count as usize, DISPLAYCONFIG_PATH_INFO::default());
            modes.resize(mode_count as usize, DISPLAYCONFIG_MODE_INFO::default());

            // SAFETY: Buffers are allocated to the exact capacities returned above.
            let query_err = unsafe {
                QueryDisplayConfig(
                    QDC_ONLY_ACTIVE_PATHS,
                    &mut path_count,
                    paths.as_mut_ptr(),
                    &mut mode_count,
                    modes.as_mut_ptr(),
                    None,
                )
            };
            if query_err == ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            if query_err != ERROR_SUCCESS {
                log::warn!("QueryDisplayConfig failed: {query_err:?}");
                return HashMap::new();
            }
            paths.truncate(path_count as usize);
            queried = true;
            break;
        }

        if !queried {
            return HashMap::new();
        }

        let mut map = HashMap::with_capacity(paths.len());
        for path in &paths {
            let mut source_name = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            source_name.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
            source_name.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
            source_name.header.adapterId = path.sourceInfo.adapterId;
            source_name.header.id = path.sourceInfo.id;

            // SAFETY: `source_name` starts with a properly sized `DISPLAYCONFIG_DEVICE_INFO_HEADER`.
            let src_rc = unsafe {
                DisplayConfigGetDeviceInfo(
                    (&mut source_name.header) as *mut DISPLAYCONFIG_DEVICE_INFO_HEADER,
                )
            };
            if src_rc != 0 {
                continue;
            }

            let gdi_name = utf16_nul_to_string(&source_name.viewGdiDeviceName);
            if gdi_name.is_empty() {
                continue;
            }

            let mut target_name = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
            target_name.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
            target_name.header.size = size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
            target_name.header.adapterId = path.targetInfo.adapterId;
            target_name.header.id = path.targetInfo.id;

            // SAFETY: `target_name` starts with a properly sized `DISPLAYCONFIG_DEVICE_INFO_HEADER`.
            let tgt_rc = unsafe {
                DisplayConfigGetDeviceInfo(
                    (&mut target_name.header) as *mut DISPLAYCONFIG_DEVICE_INFO_HEADER,
                )
            };
            if tgt_rc != 0 {
                continue;
            }

            let device_path = utf16_nul_to_string(&target_name.monitorDevicePath);
            if !device_path.is_empty() {
                map.entry(gdi_name.to_ascii_lowercase())
                    .or_insert(device_path);
            }
        }

        map
    }

    struct EnumState {
        gdi_to_device_path: HashMap<String, String>,
        monitors: Vec<MonitorDescriptor>,
    }

    unsafe extern "system" fn enum_monitor_proc(
        hmon: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        if lparam.0 == 0 {
            return BOOL(0);
        }
        // SAFETY: `lparam` points to stack-owned `EnumState` for the synchronous duration of `EnumDisplayMonitors`.
        let state = unsafe { &mut *(lparam.0 as *mut EnumState) };

        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;

        // SAFETY: `MONITORINFOEXW` begins with `MONITORINFO` and has `cbSize` set to `size_of::<MONITORINFOEXW>()`.
        let ok = unsafe {
            GetMonitorInfoW(hmon, (&mut info as *mut MONITORINFOEXW).cast::<MONITORINFO>())
        };
        if !ok.as_bool() {
            return BOOL(1);
        }

        let gdi_name = utf16_nul_to_string(&info.szDevice);
        let device_path = state
            .gdi_to_device_path
            .get(&gdi_name.to_ascii_lowercase())
            .cloned()
            .unwrap_or(gdi_name);

        let is_primary = (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0;
        let rc = info.monitorInfo.rcWork;
        let work_area_px = PixelRect::from_ltrb(rc.left, rc.top, rc.right, rc.bottom);

        let mut dpi_x: u32 = 96;
        let mut dpi_y: u32 = 96;
        // SAFETY: Standard read-only per-monitor effective DPI query.
        let dpi = if unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }
            .is_ok()
            && dpi_x > 0
        {
            dpi_x
        } else {
            96
        };

        state.monitors.push(MonitorDescriptor {
            device_path,
            is_primary,
            work_area_px,
            dpi,
        });

        BOOL(1)
    }

    /// Enumerates all active Windows monitors with their work area, effective DPI, primary flag,
    /// and stable `DISPLAYCONFIG_TARGET_DEVICE_NAME.monitorDevicePath` (falling back to the GDI
    /// display name only if `QueryDisplayConfig` lacks a path for that display).
    pub(crate) fn enumerate_monitors() -> Vec<MonitorDescriptor> {
        let mut state = EnumState {
            gdi_to_device_path: query_gdi_to_monitor_device_path_map(),
            monitors: Vec::new(),
        };

        // SAFETY: `EnumDisplayMonitors` invokes `enum_monitor_proc` synchronously on this thread.
        let _ = unsafe {
            EnumDisplayMonitors(
                HDC::default(),
                None,
                Some(enum_monitor_proc),
                LPARAM((&mut state as *mut EnumState) as isize),
            )
        };

        state.monitors
    }
}
