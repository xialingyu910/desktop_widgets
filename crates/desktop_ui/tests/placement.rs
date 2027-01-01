#![cfg(feature = "test-support")]

use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use contracts::{
    AppConfig, AutostartStatus, CpuMetrics, DisplayAnchor, EdgeAnchor, GpuMetrics, InventoryState,
    MemoryMetrics, MetricSnapshot, MetricValue, UiEvent,
};
use desktop_ui::test_support::{
    COMPACT_CARD_WIDTH_DIP, CompactScene, CompactWindowHitTest, HostBackend, HostController,
    MenuCommand, MenuEntry, MenuLocalAction, MenuOutcome, MenuState, MonitorDescriptor, PixelRect,
    RenderError, SNAP_THRESHOLD_DIP, SPI_SETWORKAREA_WPARAM, SettingChangeKind, WakeupMessage,
    WakeupPoster, WindowInfo, anchor_from_rect, apply_menu_command, build_menu,
    classify_setting_change, dispatch_display_change, dispatch_dpi_changed,
    dispatch_enter_size_move, dispatch_exit_size_move, dispatch_menu_command, dispatch_moving,
    dispatch_tray_left_click, dispatch_wakeup, dispatch_work_area_change, resize_preserving_anchor,
    resolve_placement, run_host_with_backend, snap_drag_rect,
};
use desktop_ui::{StateReadSlot, UiError};

const PRIMARY_PATH: &str = r"\\?\DISPLAY#PRIMARY#1&primary";
const EXTERNAL_PATH: &str = r"\\?\DISPLAY#DELA0E9#5&external";

fn primary_1080p_96dpi() -> MonitorDescriptor {
    MonitorDescriptor {
        device_path: PRIMARY_PATH.into(),
        is_primary: true,
        work_area_px: PixelRect::from_ltrb(0, 0, 1920, 1040),
        dpi: 96,
    }
}

fn external_1440p_144dpi_right() -> MonitorDescriptor {
    MonitorDescriptor {
        device_path: EXTERNAL_PATH.into(),
        is_primary: false,
        work_area_px: PixelRect::from_ltrb(1920, 0, 4480, 1380),
        dpi: 144,
    }
}

#[test]
fn resolve_placement_matches_monitor_device_path_and_scales_across_dpi_for_all_edge_anchors() {
    let monitors = vec![primary_1080p_96dpi(), external_1440p_144dpi_right()];
    // External monitor is 144 DPI (1.5x): 288x160 DIP -> 432x240 px; 20 DIP -> 30 px; 10 DIP -> 15 px.
    let size_dip = (COMPACT_CARD_WIDTH_DIP, 160.0);

    let cases = [
        (EdgeAnchor::None, 1920 + 30, 15),
        (EdgeAnchor::Left, 1920 + 30, 15),
        (EdgeAnchor::Right, 4480 - 30 - 432, 15),
        (EdgeAnchor::Top, 1920 + 30, 15),
        (EdgeAnchor::Bottom, 1920 + 30, 1380 - 15 - 240),
        (EdgeAnchor::TopLeft, 1920 + 30, 15),
        (EdgeAnchor::TopRight, 4480 - 30 - 432, 15),
        (EdgeAnchor::BottomLeft, 1920 + 30, 1380 - 15 - 240),
        (EdgeAnchor::BottomRight, 4480 - 30 - 432, 1380 - 15 - 240),
    ];

    for (edge, expected_x, expected_y) in cases {
        let anchor = DisplayAnchor {
            monitor_device_path: EXTERNAL_PATH.into(),
            is_primary: false,
            offset_x_dip: 20.0,
            offset_y_dip: 10.0,
            anchor: edge,
        };
        let resolved = resolve_placement(&monitors, Some(&anchor), size_dip);
        assert!(!resolved.is_fallback, "edge={edge:?} should match external");
        assert_eq!(resolved.dpi, 144);
        assert_eq!(resolved.monitor_device_path, EXTERNAL_PATH);
        assert_eq!(
            resolved.rect_px,
            PixelRect {
                x: expected_x,
                y: expected_y,
                width: 432,
                height: 240,
            },
            "edge={edge:?} resolved wrong rect"
        );
    }
}

#[test]
fn resolve_placement_clamps_out_of_bounds_offsets_inside_work_area() {
    let monitors = vec![primary_1080p_96dpi()];
    let size_dip = (COMPACT_CARD_WIDTH_DIP, 200.0);

    // Off-screen to bottom-right.
    let far_anchor = DisplayAnchor {
        monitor_device_path: PRIMARY_PATH.into(),
        is_primary: true,
        offset_x_dip: 5000.0,
        offset_y_dip: 5000.0,
        anchor: EdgeAnchor::None,
    };
    let resolved_far = resolve_placement(&monitors, Some(&far_anchor), size_dip);
    assert!(!resolved_far.is_fallback);
    assert_eq!(
        resolved_far.rect_px,
        PixelRect {
            x: 1920 - 288,
            y: 1040 - 200,
            width: 288,
            height: 200,
        }
    );

    // Negative offset off-screen to top-left.
    let neg_anchor = DisplayAnchor {
        monitor_device_path: PRIMARY_PATH.into(),
        is_primary: true,
        offset_x_dip: -500.0,
        offset_y_dip: -300.0,
        anchor: EdgeAnchor::TopLeft,
    };
    let resolved_neg = resolve_placement(&monitors, Some(&neg_anchor), size_dip);
    assert_eq!(
        resolved_neg.rect_px,
        PixelRect {
            x: 0,
            y: 0,
            width: 288,
            height: 200,
        }
    );

    // Right/bottom negative offsets (pushed past right/bottom edges) must also clamp inside.
    let past_br = DisplayAnchor {
        monitor_device_path: PRIMARY_PATH.into(),
        is_primary: true,
        offset_x_dip: -100.0,
        offset_y_dip: -100.0,
        anchor: EdgeAnchor::BottomRight,
    };
    let resolved_br = resolve_placement(&monitors, Some(&past_br), size_dip);
    assert_eq!(
        resolved_br.rect_px,
        PixelRect {
            x: 1920 - 288,
            y: 1040 - 200,
            width: 288,
            height: 200,
        }
    );
}

#[test]
fn resolve_placement_falls_back_to_primary_top_right_16_dip_when_monitor_absent_and_restores_on_reconnect()
 {
    let external_anchor = DisplayAnchor {
        monitor_device_path: EXTERNAL_PATH.into(),
        is_primary: false,
        offset_x_dip: 0.0,
        offset_y_dip: 0.0,
        anchor: EdgeAnchor::BottomRight,
    };
    let size_dip = (COMPACT_CARD_WIDTH_DIP, 180.0);

    // External monitor disconnected -> Fallback Placement on primary top-right 16 DIP.
    let primary_only = vec![primary_1080p_96dpi()];
    let fallback = resolve_placement(&primary_only, Some(&external_anchor), size_dip);
    assert!(fallback.is_fallback);
    assert_eq!(fallback.dpi, 96);
    assert_eq!(fallback.monitor_device_path, PRIMARY_PATH);
    assert_eq!(
        fallback.rect_px,
        PixelRect {
            x: 1920 - 16 - 288,
            y: 16,
            width: 288,
            height: 180,
        }
    );

    // Saved anchor is still untouched; external monitor reconnects -> restores exact external BottomRight.
    let reconnected = vec![primary_1080p_96dpi(), external_1440p_144dpi_right()];
    let restored = resolve_placement(&reconnected, Some(&external_anchor), size_dip);
    assert!(!restored.is_fallback);
    assert_eq!(restored.dpi, 144);
    assert_eq!(restored.monitor_device_path, EXTERNAL_PATH);
    assert_eq!(
        restored.rect_px,
        PixelRect {
            x: 4480 - 432,
            y: 1380 - 270,
            width: 432,
            height: 270,
        }
    );
}

#[test]
fn snap_drag_rect_snaps_within_14_dip_for_edges_and_corners_scaled_by_monitor_dpi() {
    assert!((SNAP_THRESHOLD_DIP - 14.0).abs() < f32::EPSILON);

    let monitors = vec![primary_1080p_96dpi(), external_1440p_144dpi_right()];

    // Primary monitor @ 96 DPI: threshold = 14 px.
    // Right edge at 1920, card width = 288 -> flush x = 1632.
    // Distance 14 px (x = 1618) -> snaps to Right.
    let near_right = PixelRect {
        x: 1618,
        y: 300,
        width: 288,
        height: 180,
    };
    let snap = snap_drag_rect(&monitors, near_right, false);
    assert_eq!(snap.monitor_index, 0);
    assert_eq!(snap.anchor, EdgeAnchor::Right);
    assert_eq!(
        snap.rect_px,
        PixelRect {
            x: 1632,
            y: 300,
            width: 288,
            height: 180,
        }
    );

    // Distance 15 px (x = 1617) -> outside 14 DIP threshold, no snap.
    let outside_right = PixelRect {
        x: 1617,
        y: 300,
        width: 288,
        height: 180,
    };
    let no_snap = snap_drag_rect(&monitors, outside_right, false);
    assert_eq!(no_snap.anchor, EdgeAnchor::None);
    assert_eq!(no_snap.rect_px, outside_right);

    // External monitor @ 144 DPI (1.5x): threshold = 21 px!
    // Work area: [1920, 4480) x [0, 1380), card 432 x 240.
    // Bottom-right flush: x = 4048, y = 1140.
    // Distance 21 px on both axes -> snaps to BottomRight corner!
    let near_br_144 = PixelRect {
        x: 4048 - 21,
        y: 1140 - 21,
        width: 432,
        height: 240,
    };
    let snap_br = snap_drag_rect(&monitors, near_br_144, false);
    assert_eq!(snap_br.monitor_index, 1);
    assert_eq!(snap_br.anchor, EdgeAnchor::BottomRight);
    assert_eq!(
        snap_br.rect_px,
        PixelRect {
            x: 4048,
            y: 1140,
            width: 432,
            height: 240,
        }
    );

    // Top-left corner on a negative-coordinate left monitor (96 DPI).
    let left_monitor = MonitorDescriptor {
        device_path: r"\\?\DISPLAY#LEFT#0".into(),
        is_primary: false,
        work_area_px: PixelRect::from_ltrb(-1920, 0, 0, 1040),
        dpi: 96,
    };
    let multi = vec![left_monitor, primary_1080p_96dpi()];
    let near_tl = PixelRect {
        x: -1920 + 10,
        y: 12,
        width: 288,
        height: 180,
    };
    let snap_tl = snap_drag_rect(&multi, near_tl, false);
    assert_eq!(snap_tl.monitor_index, 0);
    assert_eq!(snap_tl.anchor, EdgeAnchor::TopLeft);
    assert_eq!(snap_tl.rect_px.x, -1920);
    assert_eq!(snap_tl.rect_px.y, 0);
}

#[test]
fn snap_drag_rect_skips_snapping_when_alt_is_pressed() {
    let monitors = vec![primary_1080p_96dpi(), external_1440p_144dpi_right()];
    let near_corner = PixelRect {
        x: 5,
        y: 4,
        width: 288,
        height: 180,
    };

    let snapped = snap_drag_rect(&monitors, near_corner, false);
    assert_eq!(snapped.anchor, EdgeAnchor::TopLeft);
    assert_eq!(snapped.rect_px.x, 0);
    assert_eq!(snapped.rect_px.y, 0);

    let bypassed = snap_drag_rect(&monitors, near_corner, true);
    assert_eq!(bypassed.monitor_index, 0);
    assert_eq!(bypassed.anchor, EdgeAnchor::None);
    assert_eq!(bypassed.rect_px, near_corner);
}

#[test]
fn anchor_from_rect_round_trips_through_resolve_placement_for_all_anchors_and_dpis() {
    let monitors = vec![primary_1080p_96dpi(), external_1440p_144dpi_right()];
    let size_dip = (COMPACT_CARD_WIDTH_DIP, 180.0);

    // 144 DPI external monitor: 288x180 DIP -> 432x270 px.
    let cases = [
        (
            EdgeAnchor::None,
            PixelRect {
                x: 2220,
                y: 150,
                width: 432,
                height: 270,
            },
        ),
        (
            EdgeAnchor::Left,
            PixelRect {
                x: 1920,
                y: 180,
                width: 432,
                height: 270,
            },
        ),
        (
            EdgeAnchor::Right,
            PixelRect {
                x: 4480 - 432,
                y: 180,
                width: 432,
                height: 270,
            },
        ),
        (
            EdgeAnchor::Top,
            PixelRect {
                x: 2400,
                y: 0,
                width: 432,
                height: 270,
            },
        ),
        (
            EdgeAnchor::Bottom,
            PixelRect {
                x: 2400,
                y: 1380 - 270,
                width: 432,
                height: 270,
            },
        ),
        (
            EdgeAnchor::TopLeft,
            PixelRect {
                x: 1920,
                y: 0,
                width: 432,
                height: 270,
            },
        ),
        (
            EdgeAnchor::TopRight,
            PixelRect {
                x: 4480 - 432,
                y: 0,
                width: 432,
                height: 270,
            },
        ),
        (
            EdgeAnchor::BottomLeft,
            PixelRect {
                x: 1920,
                y: 1380 - 270,
                width: 432,
                height: 270,
            },
        ),
        (
            EdgeAnchor::BottomRight,
            PixelRect {
                x: 4480 - 432,
                y: 1380 - 270,
                width: 432,
                height: 270,
            },
        ),
    ];

    for (edge, rect) in cases {
        let anchor = anchor_from_rect(&monitors, rect, edge).expect("anchor should compute");
        assert_eq!(anchor.monitor_device_path, EXTERNAL_PATH);
        assert!(!anchor.is_primary);
        assert_eq!(anchor.anchor, edge);

        let resolved = resolve_placement(&monitors, Some(&anchor), size_dip);
        assert!(!resolved.is_fallback);
        assert_eq!(resolved.dpi, 144);
        assert_eq!(resolved.rect_px, rect, "round-trip mismatch for {edge:?}");
    }
}

#[test]
fn resize_preserving_anchor_keeps_bottom_edge_fixed_for_bottom_anchors_and_top_for_others() {
    let monitors = vec![primary_1080p_96dpi(), external_1440p_144dpi_right()];

    // BottomRight on external 144 DPI monitor: bottom stays pinned at 1380 while height grows 160 -> 240 DIP (240 -> 360 px).
    let br_anchor = DisplayAnchor {
        monitor_device_path: EXTERNAL_PATH.into(),
        is_primary: false,
        offset_x_dip: 0.0,
        offset_y_dip: 0.0,
        anchor: EdgeAnchor::BottomRight,
    };
    let initial_br =
        resolve_placement(&monitors, Some(&br_anchor), (COMPACT_CARD_WIDTH_DIP, 160.0));
    let resized_br = resize_preserving_anchor(
        &monitors,
        initial_br.rect_px,
        Some(&br_anchor),
        false,
        (COMPACT_CARD_WIDTH_DIP, 240.0),
    );
    assert!(!resized_br.is_fallback);
    assert_eq!(resized_br.dpi, 144);
    assert_eq!(resized_br.rect_px.bottom(), initial_br.rect_px.bottom());
    assert_eq!(resized_br.rect_px.right(), initial_br.rect_px.right());
    assert_eq!(resized_br.rect_px.height, 360);
    assert_eq!(resized_br.rect_px.y, 1380 - 360);

    // Bottom and BottomLeft also keep bottom edge fixed.
    for edge in [EdgeAnchor::Bottom, EdgeAnchor::BottomLeft] {
        let anchor = DisplayAnchor {
            monitor_device_path: PRIMARY_PATH.into(),
            is_primary: true,
            offset_x_dip: 24.0,
            offset_y_dip: 10.0,
            anchor: edge,
        };
        let initial = resolve_placement(&monitors, Some(&anchor), (COMPACT_CARD_WIDTH_DIP, 180.0));
        let shrunk = resize_preserving_anchor(
            &monitors,
            initial.rect_px,
            Some(&anchor),
            false,
            (COMPACT_CARD_WIDTH_DIP, 120.0),
        );
        assert_eq!(
            shrunk.rect_px.bottom(),
            initial.rect_px.bottom(),
            "edge={edge:?} must keep bottom edge fixed"
        );
        assert_eq!(shrunk.rect_px.x, initial.rect_px.x);
        assert_eq!(shrunk.rect_px.height, 120);
    }

    // None / Top / TopLeft / TopRight / Left / Right keep top edge fixed.
    for edge in [
        EdgeAnchor::None,
        EdgeAnchor::Top,
        EdgeAnchor::TopLeft,
        EdgeAnchor::TopRight,
        EdgeAnchor::Left,
        EdgeAnchor::Right,
    ] {
        let anchor = DisplayAnchor {
            monitor_device_path: PRIMARY_PATH.into(),
            is_primary: true,
            offset_x_dip: 20.0,
            offset_y_dip: 50.0,
            anchor: edge,
        };
        let initial = resolve_placement(&monitors, Some(&anchor), (COMPACT_CARD_WIDTH_DIP, 160.0));
        let grown = resize_preserving_anchor(
            &monitors,
            initial.rect_px,
            Some(&anchor),
            false,
            (COMPACT_CARD_WIDTH_DIP, 250.0),
        );
        assert_eq!(
            grown.rect_px.y, initial.rect_px.y,
            "edge={edge:?} must keep top edge fixed"
        );
        assert_eq!(grown.rect_px.height, 250);
    }

    // Growing near bottom edge with EdgeAnchor::None clamps inside the work area.
    let near_bottom = DisplayAnchor {
        monitor_device_path: PRIMARY_PATH.into(),
        is_primary: true,
        offset_x_dip: 100.0,
        offset_y_dip: 920.0,
        anchor: EdgeAnchor::None,
    };
    let initial_nb = resolve_placement(
        &monitors,
        Some(&near_bottom),
        (COMPACT_CARD_WIDTH_DIP, 100.0),
    );
    let clamped = resize_preserving_anchor(
        &monitors,
        initial_nb.rect_px,
        Some(&near_bottom),
        false,
        (COMPACT_CARD_WIDTH_DIP, 240.0),
    );
    assert_eq!(clamped.rect_px.bottom(), 1040);
    assert_eq!(clamped.rect_px.y, 1040 - 240);

    // Fallback Placement keeps top-right 16 DIP inset when height changes.
    let fallback_initial = resolve_placement(&monitors, None, (COMPACT_CARD_WIDTH_DIP, 150.0));
    let fallback_resized = resize_preserving_anchor(
        &monitors,
        fallback_initial.rect_px,
        Some(&br_anchor),
        true,
        (COMPACT_CARD_WIDTH_DIP, 260.0),
    );
    assert!(fallback_resized.is_fallback);
    assert_eq!(fallback_resized.rect_px.x, 1920 - 16 - 288);
    assert_eq!(fallback_resized.rect_px.y, 16);
    assert_eq!(fallback_resized.rect_px.height, 260);
}

// ---------------------------------------------------------------------------
// Menu Actions: 锁定位置 & 重置位置到主屏
// ---------------------------------------------------------------------------

#[test]
fn menu_lock_and_reset_position_update_config_and_never_emit_reset_position_event() {
    let external_anchor = DisplayAnchor {
        monitor_device_path: EXTERNAL_PATH.into(),
        is_primary: false,
        offset_x_dip: 10.0,
        offset_y_dip: 20.0,
        anchor: EdgeAnchor::TopRight,
    };
    let state = MenuState {
        config: AppConfig {
            locked: false,
            click_through: true,
            display_anchor: Some(external_anchor.clone()),
            ..AppConfig::default()
        },
        autostart: AutostartStatus::Disabled,
        compact_visible: true,
        available_gpus: &[],
        available_nics: &[],
    };

    // 1. Unlocked state shows unchecked "锁定位置".
    let entries = build_menu(&state);
    let lock_entry = entries.iter().find(|e| {
        matches!(
            e,
            MenuEntry::Action {
                id: MenuCommand::ToggleLocked,
                label,
                checked: false,
                enabled: true
            } if label == "锁定位置"
        )
    });
    assert!(lock_entry.is_some(), "expected unchecked 锁定位置");

    // 2. ToggleLocked flips locked without touching click_through and emits ConfigChanged.
    let lock_outcome = apply_menu_command(&state, MenuCommand::ToggleLocked);
    let mut expected_locked = state.config.clone();
    expected_locked.locked = true;
    assert_eq!(
        lock_outcome,
        MenuOutcome {
            new_config: Some(expected_locked.clone()),
            events: vec![UiEvent::ConfigChanged(expected_locked.clone())],
            local_action: MenuLocalAction::None,
        }
    );

    // Locked state shows checked "锁定位置".
    let locked_state = MenuState {
        config: expected_locked,
        ..state.clone()
    };
    let locked_entries = build_menu(&locked_state);
    assert!(locked_entries.iter().any(|e| matches!(
        e,
        MenuEntry::Action {
            id: MenuCommand::ToggleLocked,
            checked: true,
            ..
        }
    )));

    // 3. ResetPositionToPrimary clears display_anchor, emits ONLY ConfigChanged (NEVER ResetPositionToPrimary),
    //    and triggers local primary repositioning while preserving locked/click_through flags.
    let reset_outcome = apply_menu_command(&locked_state, MenuCommand::ResetPositionToPrimary);
    let mut expected_reset = locked_state.config.clone();
    expected_reset.display_anchor = None;
    assert_eq!(
        reset_outcome,
        MenuOutcome {
            new_config: Some(expected_reset.clone()),
            events: vec![UiEvent::ConfigChanged(expected_reset)],
            local_action: MenuLocalAction::ResetPositionToPrimary,
        }
    );
    assert!(
        !reset_outcome
            .events
            .iter()
            .any(|ev| matches!(ev, UiEvent::ResetPositionToPrimary)),
        "Part 1 must never emit UiEvent::ResetPositionToPrimary"
    );
}

// ---------------------------------------------------------------------------
// Host-level black-box placement tests (no HWND)
// ---------------------------------------------------------------------------

struct StaticSlot<T>(Mutex<T>);

impl<T: Clone> StaticSlot<T> {
    fn new(val: T) -> Arc<Self> {
        Arc::new(Self(Mutex::new(val)))
    }

    fn set(&self, val: T) {
        *self.0.lock().unwrap() = val;
    }
}

impl<T: Clone + Send + Sync> StateReadSlot<T> for StaticSlot<T> {
    fn read_latest(&self) -> T {
        self.0.lock().unwrap().clone()
    }
}

struct TestPoster {
    tx: Mutex<mpsc::Sender<WakeupMessage>>,
}

impl WakeupPoster for TestPoster {
    fn post(&self, msg: WakeupMessage) {
        let _ = self.tx.lock().unwrap().send(msg);
    }

    fn cleanup_tray_best_effort(&self) {}
}

enum PlacementScriptEvent {
    EnterSizeMove(PixelRect),
    Moving {
        rect: PixelRect,
        alt_pressed: bool,
        reply: mpsc::Sender<PixelRect>,
    },
    ExitSizeMove(PixelRect),
    DpiChanged {
        new_dpi: u32,
        suggested: PixelRect,
    },
    DisplayChange,
    WorkAreaChange,
    TrayLeftClick,
    MenuCommand(MenuCommand),
    Inspect(Box<dyn FnOnce(&mut HostController) + Send>),
}

struct PlacementFakeBackend {
    monitors: Arc<Mutex<Vec<MonitorDescriptor>>>,
    applied_placements: Arc<Mutex<Vec<(PixelRect, u32)>>>,
    render_count: Arc<Mutex<usize>>,
    wakeup_rx: mpsc::Receiver<WakeupMessage>,
    event_rx: mpsc::Receiver<PlacementScriptEvent>,
    event_tx: mpsc::Sender<PlacementScriptEvent>,
    poster: Arc<TestPoster>,
}

struct PlacementBackendHandles {
    monitors: Arc<Mutex<Vec<MonitorDescriptor>>>,
    applied_placements: Arc<Mutex<Vec<(PixelRect, u32)>>>,
    render_count: Arc<Mutex<usize>>,
}

impl PlacementFakeBackend {
    fn new(initial_monitors: Vec<MonitorDescriptor>) -> (Self, PlacementBackendHandles) {
        let (wtx, wrx) = mpsc::channel();
        let (etx, erx) = mpsc::channel();
        let monitors = Arc::new(Mutex::new(initial_monitors));
        let applied_placements = Arc::new(Mutex::new(Vec::new()));
        let render_count = Arc::new(Mutex::new(0));
        let poster = Arc::new(TestPoster {
            tx: Mutex::new(wtx),
        });
        (
            Self {
                monitors: Arc::clone(&monitors),
                applied_placements: Arc::clone(&applied_placements),
                render_count: Arc::clone(&render_count),
                wakeup_rx: wrx,
                event_rx: erx,
                event_tx: etx,
                poster,
            },
            PlacementBackendHandles {
                monitors,
                applied_placements,
                render_count,
            },
        )
    }

    fn sender(&self) -> mpsc::Sender<PlacementScriptEvent> {
        self.event_tx.clone()
    }
}

impl HostBackend for PlacementFakeBackend {
    fn init_windows(&mut self, config: &AppConfig) -> Result<WindowInfo, UiError> {
        let monitors = self.monitors.lock().unwrap().clone();
        let resolved = resolve_placement(
            &monitors,
            config.display_anchor.as_ref(),
            (COMPACT_CARD_WIDTH_DIP, 160.0),
        );
        Ok(WindowInfo {
            placement: resolved.rect_px,
            dpi: resolved.dpi,
        })
    }

    fn init_renderer(&mut self, _window: &WindowInfo) -> Result<(), UiError> {
        Ok(())
    }

    fn enumerate_monitors(&mut self) -> Vec<MonitorDescriptor> {
        self.monitors.lock().unwrap().clone()
    }

    fn apply_window_placement(&mut self, rect: PixelRect, dpi: u32) -> Result<(), RenderError> {
        self.applied_placements.lock().unwrap().push((rect, dpi));
        Ok(())
    }

    fn render_frame(&mut self, _scene: &CompactScene) -> Result<(), RenderError> {
        *self.render_count.lock().unwrap() += 1;
        Ok(())
    }

    fn show_compact_no_activate(&mut self) {}

    fn system_is_light_theme(&self) -> bool {
        false
    }

    fn wakeup_poster(&self) -> Arc<dyn WakeupPoster> {
        self.poster.clone()
    }

    fn run_event_loop(&mut self, controller: &mut HostController) {
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if let Ok(msg) = self.wakeup_rx.try_recv() {
                if dispatch_wakeup(self, controller, msg) {
                    break;
                }
                continue;
            }
            if let Ok(ev) = self.event_rx.try_recv() {
                let exit = match ev {
                    PlacementScriptEvent::EnterSizeMove(rect) => {
                        dispatch_enter_size_move(self, controller, rect);
                        false
                    }
                    PlacementScriptEvent::Moving {
                        rect,
                        alt_pressed,
                        reply,
                    } => {
                        let snap = dispatch_moving(self, controller, rect, alt_pressed);
                        let _ = reply.send(snap.rect_px);
                        false
                    }
                    PlacementScriptEvent::ExitSizeMove(rect) => {
                        let _ = dispatch_exit_size_move(self, controller, rect);
                        false
                    }
                    PlacementScriptEvent::DpiChanged { new_dpi, suggested } => {
                        dispatch_dpi_changed(self, controller, new_dpi, suggested)
                    }
                    PlacementScriptEvent::DisplayChange => {
                        dispatch_display_change(self, controller)
                    }
                    PlacementScriptEvent::WorkAreaChange => {
                        dispatch_work_area_change(self, controller)
                    }
                    PlacementScriptEvent::TrayLeftClick => {
                        dispatch_tray_left_click(self, controller)
                    }
                    PlacementScriptEvent::MenuCommand(cmd) => {
                        dispatch_menu_command(self, controller, cmd)
                    }
                    PlacementScriptEvent::Inspect(f) => {
                        f(controller);
                        false
                    }
                };
                if exit {
                    break;
                }
                continue;
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn destroy_renderer(&mut self) {}
    fn destroy_windows(&mut self) {}
}

#[test]
fn host_drag_emits_config_changed_once_on_exit_size_move_and_zero_during_moving() {
    let (backend, _handles) =
        PlacementFakeBackend::new(vec![primary_1080p_96dpi(), external_1440p_144dpi_right()]);
    let tx = backend.sender();
    let snap_slot = StaticSlot::new(None);
    let inv_slot = StaticSlot::new(InventoryState::Loading);
    let events = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
    let events_cb = Arc::clone(&events);
    let events_check = Arc::clone(&events);

    let mut worker: Option<thread::JoinHandle<()>> = None;
    let res = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // Capture starting rect.
                let (start_tx, start_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Inspect(Box::new(move |ctrl| {
                    let _ = start_tx.send(ctrl.current_rect_px());
                })))
                .unwrap();
                let start_rect = start_rx.recv().unwrap();

                // Click-without-moving (EnterSizeMove + ExitSizeMove at same rect) -> 0 ConfigChanged.
                tx.send(PlacementScriptEvent::EnterSizeMove(start_rect))
                    .unwrap();
                tx.send(PlacementScriptEvent::ExitSizeMove(start_rect))
                    .unwrap();
                thread::sleep(Duration::from_millis(15));
                assert!(events_check.lock().unwrap().is_empty());

                // Drag across 3 WM_MOVING ticks, ending snapped to BottomRight on primary (96 DPI).
                tx.send(PlacementScriptEvent::EnterSizeMove(start_rect))
                    .unwrap();
                let mut final_snapped = start_rect;
                for (x, y) in [
                    (1200, 400),
                    (1500, 700),
                    (1920 - start_rect.width - 8, 1040 - start_rect.height - 6),
                ] {
                    let (rtx, rrx) = mpsc::channel();
                    tx.send(PlacementScriptEvent::Moving {
                        rect: PixelRect {
                            x,
                            y,
                            width: start_rect.width,
                            height: start_rect.height,
                        },
                        alt_pressed: false,
                        reply: rtx,
                    })
                    .unwrap();
                    final_snapped = rrx.recv().unwrap();
                }

                // Zero ConfigChanged during WM_MOVING!
                assert!(
                    events_check.lock().unwrap().is_empty(),
                    "must NOT emit ConfigChanged during WM_MOVING"
                );
                // Last tick snapped flush to primary bottom-right!
                assert_eq!(final_snapped.right(), 1920);
                assert_eq!(final_snapped.bottom(), 1040);

                // WM_EXITSIZEMOVE -> emits EXACTLY ONE ConfigChanged with BottomRight anchor!
                tx.send(PlacementScriptEvent::ExitSizeMove(final_snapped))
                    .unwrap();
                thread::sleep(Duration::from_millis(20));

                h.request_exit();
            }));
        },
        move |ev| events_cb.lock().unwrap().push(ev),
    );

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());

    let emitted = events.lock().unwrap();
    assert_eq!(emitted.len(), 1, "expected exactly 1 ConfigChanged");
    match &emitted[0] {
        UiEvent::ConfigChanged(cfg) => {
            let anchor = cfg
                .display_anchor
                .as_ref()
                .expect("display_anchor must be saved");
            assert_eq!(anchor.monitor_device_path, PRIMARY_PATH);
            assert!(anchor.is_primary);
            assert_eq!(anchor.anchor, EdgeAnchor::BottomRight);
            assert!(anchor.offset_x_dip.abs() < 1e-3);
            assert!(anchor.offset_y_dip.abs() < 1e-3);
        }
        other => panic!("expected ConfigChanged, got {other:?}"),
    }
}

#[test]
fn host_fallback_never_overwrites_saved_anchor_until_user_drags_and_reconnect_restores() {
    let external_anchor = DisplayAnchor {
        monitor_device_path: EXTERNAL_PATH.into(),
        is_primary: false,
        offset_x_dip: 0.0,
        offset_y_dip: 0.0,
        anchor: EdgeAnchor::BottomRight,
    };
    let initial_config = AppConfig {
        display_anchor: Some(external_anchor.clone()),
        ..AppConfig::default()
    };

    // Start with ONLY primary connected -> enters Fallback Placement.
    let (backend, handles) = PlacementFakeBackend::new(vec![primary_1080p_96dpi()]);
    let monitors = handles.monitors;
    let tx = backend.sender();
    let snap_slot = StaticSlot::new(None);
    let inv_slot = StaticSlot::new(InventoryState::Loading);
    let events = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
    let events_cb = Arc::clone(&events);

    let mut worker: Option<thread::JoinHandle<()>> = None;
    let res = run_host_with_backend(
        backend,
        initial_config,
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        |handle| {
            let h = handle.clone();
            let expected_saved = external_anchor.clone();
            worker = Some(thread::spawn(move || {
                // 1. Verify startup is in Fallback Placement AND saved external anchor is untouched.
                let (check_tx, check_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Inspect(Box::new(move |ctrl| {
                    let _ = check_tx.send((
                        ctrl.is_fallback_placement(),
                        ctrl.config().display_anchor.clone(),
                        ctrl.current_rect_px(),
                    ));
                })))
                .unwrap();
                let (is_fb, saved, fb_rect) = check_rx.recv().unwrap();
                assert!(
                    is_fb,
                    "missing external monitor must enter Fallback Placement"
                );
                assert_eq!(saved, Some(expected_saved.clone()));
                assert_eq!(fb_rect.x, 1920 - 16 - 288);
                assert_eq!(fb_rect.y, 16);

                // 2. External monitor reconnects -> WM_DISPLAYCHANGE restores external BottomRight!
                *monitors.lock().unwrap() =
                    vec![primary_1080p_96dpi(), external_1440p_144dpi_right()];
                tx.send(PlacementScriptEvent::DisplayChange).unwrap();
                let (r_tx, r_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Inspect(Box::new(move |ctrl| {
                    let _ = r_tx.send((
                        ctrl.is_fallback_placement(),
                        ctrl.current_dpi(),
                        ctrl.current_rect_px(),
                    ));
                })))
                .unwrap();
                let (is_fb2, dpi2, ext_rect) = r_rx.recv().unwrap();
                assert!(!is_fb2, "reconnect must exit Fallback Placement");
                assert_eq!(dpi2, 144);
                assert_eq!(ext_rect.right(), 4480);
                assert_eq!(ext_rect.bottom(), 1380);

                // 3. External disconnects again -> back to Fallback Placement, still 0 ConfigChanged!
                *monitors.lock().unwrap() = vec![primary_1080p_96dpi()];
                tx.send(PlacementScriptEvent::DisplayChange).unwrap();
                let (fb2_tx, fb2_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Inspect(Box::new(move |ctrl| {
                    let _ = fb2_tx.send((ctrl.is_fallback_placement(), ctrl.current_rect_px()));
                })))
                .unwrap();
                let (is_fb3, fb_rect3) = fb2_rx.recv().unwrap();
                assert!(is_fb3);

                // 4. User drags while in Fallback Placement -> expresses new intent & overwrites anchor!
                tx.send(PlacementScriptEvent::EnterSizeMove(fb_rect3))
                    .unwrap();
                let dragged = PixelRect {
                    x: 100,
                    y: 200,
                    width: fb_rect3.width,
                    height: fb_rect3.height,
                };
                let (m_tx, m_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Moving {
                    rect: dragged,
                    alt_pressed: false,
                    reply: m_tx,
                })
                .unwrap();
                let snapped = m_rx.recv().unwrap();
                tx.send(PlacementScriptEvent::ExitSizeMove(snapped))
                    .unwrap();

                // 5. External reconnects now -> stays on primary because user dragged!
                *monitors.lock().unwrap() =
                    vec![primary_1080p_96dpi(), external_1440p_144dpi_right()];
                tx.send(PlacementScriptEvent::DisplayChange).unwrap();
                let (after_tx, after_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Inspect(Box::new(move |ctrl| {
                    let _ = after_tx.send((
                        ctrl.is_fallback_placement(),
                        ctrl.config().display_anchor.clone(),
                        ctrl.current_rect_px(),
                    ));
                })))
                .unwrap();
                let (is_fb4, saved4, rect4) = after_rx.recv().unwrap();
                assert!(!is_fb4);
                assert_eq!(saved4.as_ref().unwrap().monitor_device_path, PRIMARY_PATH);
                assert_eq!(rect4.x, 100);
                assert_eq!(rect4.y, 200);

                h.request_exit();
            }));
        },
        move |ev| events_cb.lock().unwrap().push(ev),
    );

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());

    // Exactly ONE ConfigChanged (from the deliberate drag during fallback; none from disconnects/reconnects).
    let emitted = events.lock().unwrap();
    assert_eq!(emitted.len(), 1);
    assert!(
        matches!(&emitted[0], UiEvent::ConfigChanged(cfg) if cfg.display_anchor.as_ref().unwrap().monitor_device_path == PRIMARY_PATH)
    );
}

#[test]
fn host_lock_hit_test_reset_position_dpi_change_and_dynamic_height_resize() {
    let bottom_anchor = DisplayAnchor {
        monitor_device_path: EXTERNAL_PATH.into(),
        is_primary: false,
        offset_x_dip: 0.0,
        offset_y_dip: 0.0,
        anchor: EdgeAnchor::BottomRight,
    };
    let initial_config = AppConfig {
        display_anchor: Some(bottom_anchor),
        ..AppConfig::default()
    };

    let (backend, handles) =
        PlacementFakeBackend::new(vec![primary_1080p_96dpi(), external_1440p_144dpi_right()]);
    let monitors = handles.monitors;
    let tx = backend.sender();
    let snap_slot = StaticSlot::new(None);
    let snap_bg = Arc::clone(&snap_slot);
    let inv_slot = StaticSlot::new(InventoryState::Loading);
    let events = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
    let events_cb = Arc::clone(&events);

    let mut worker: Option<thread::JoinHandle<()>> = None;
    let res = run_host_with_backend(
        backend,
        initial_config,
        AutostartStatus::Disabled,
        Arc::clone(&snap_slot) as Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // 1. Unlocked hit-test: card body -> Caption, detail button -> Client.
                let (ht_tx, ht_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Inspect(Box::new(move |ctrl| {
                    let btn = ctrl.scene().layout.footer.detail_button.rect;
                    let body_ht = ctrl.compact_hit_test(20.0, 20.0);
                    let btn_ht = ctrl.compact_hit_test(btn.x + 5.0, btn.y + 5.0);
                    let initial_rect = ctrl.current_rect_px();
                    let _ = ht_tx.send((body_ht, btn_ht, initial_rect));
                })))
                .unwrap();
                let (body_ht, btn_ht, initial_rect) = ht_rx.recv().unwrap();
                assert_eq!(body_ht, CompactWindowHitTest::Caption);
                assert_eq!(btn_ht, CompactWindowHitTest::Client);
                assert_eq!(initial_rect.bottom(), 1380);
                assert_eq!(initial_rect.right(), 4480);

                // 2. Dynamic height change (skeleton -> live snapshot with sub-lines) preserves BottomRight edge!
                snap_bg.set(Some(MetricSnapshot {
                    cpu: MetricValue::Available(CpuMetrics {
                        usage_percent: 45.0,
                        frequency_ghz: MetricValue::Available(4.1),
                    }),
                    memory: MetricValue::Available(MemoryMetrics {
                        usage_percent: 50.0,
                        used_bytes: 16 * 1024 * 1024 * 1024,
                        total_bytes: 32 * 1024 * 1024 * 1024,
                    }),
                    gpu: MetricValue::Available(GpuMetrics {
                        active_gpu_id: Some("gpu-0".into()),
                        active_gpu_name: Some("RTX".into()),
                        usage_percent: MetricValue::Available(25.0),
                        vram_used_bytes: MetricValue::Available(4 * 1024 * 1024 * 1024),
                        vram_total_bytes: MetricValue::Available(12 * 1024 * 1024 * 1024),
                        temperature_celsius: MetricValue::Available(60.0),
                    }),
                    disk: MetricValue::Unsupported,
                    network: MetricValue::Unsupported,
                    available_gpus: Vec::new(),
                    available_nics: Vec::new(),
                }));
                h.notify_snapshot();
                thread::sleep(Duration::from_millis(25));

                let (rz_tx, rz_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Inspect(Box::new(move |ctrl| {
                    let _ = rz_tx.send(ctrl.current_rect_px());
                })))
                .unwrap();
                let resized_rect = rz_rx.recv().unwrap();
                assert!(
                    resized_rect.height > initial_rect.height,
                    "live sub-lines should grow card height"
                );
                assert_eq!(
                    resized_rect.bottom(),
                    initial_rect.bottom(),
                    "BottomRight anchor must keep bottom edge fixed on height growth"
                );
                assert_eq!(resized_rect.right(), initial_rect.right());

                // 3. WM_DPICHANGED (external monitor switches 144 -> 192 DPI) re-resolves at 192 DPI!
                monitors.lock().unwrap()[1].dpi = 192;
                tx.send(PlacementScriptEvent::DpiChanged {
                    new_dpi: 192,
                    suggested: resized_rect,
                })
                .unwrap();
                let (dpi_tx, dpi_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Inspect(Box::new(move |ctrl| {
                    let _ = dpi_tx.send((ctrl.current_dpi(), ctrl.current_rect_px()));
                })))
                .unwrap();
                let (dpi_after, rect_192) = dpi_rx.recv().unwrap();
                assert_eq!(dpi_after, 192);
                assert_eq!(rect_192.width, 576); // 288 DIP * 2.0
                assert_eq!(rect_192.right(), 4480);
                assert_eq!(rect_192.bottom(), 1380);

                // 4. ToggleLocked -> both body and detail button return Client, detail click still works!
                tx.send(PlacementScriptEvent::MenuCommand(MenuCommand::ToggleLocked))
                    .unwrap();
                let (lk_tx, lk_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Inspect(Box::new(move |ctrl| {
                    let btn = ctrl.scene().layout.footer.detail_button.rect;
                    let body_ht = ctrl.compact_hit_test(20.0, 20.0);
                    let btn_ht = ctrl.compact_hit_test(btn.x + 5.0, btn.y + 5.0);
                    let detail_clicked = ctrl.handle_compact_click(btn.x + 5.0, btn.y + 5.0);
                    let _ = lk_tx.send((body_ht, btn_ht, detail_clicked, ctrl.config().locked));
                })))
                .unwrap();
                let (locked_body_ht, locked_btn_ht, detail_clicked, is_locked) =
                    lk_rx.recv().unwrap();
                assert!(is_locked);
                assert_eq!(locked_body_ht, CompactWindowHitTest::Client);
                assert_eq!(locked_btn_ht, CompactWindowHitTest::Client);
                assert!(
                    detail_clicked,
                    "detail button must remain clickable when locked"
                );

                // 5. ResetPositionToPrimary -> moves locally to primary top-right 16 DIP & clears anchor!
                tx.send(PlacementScriptEvent::MenuCommand(
                    MenuCommand::ResetPositionToPrimary,
                ))
                .unwrap();
                let (rst_tx, rst_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Inspect(Box::new(move |ctrl| {
                    let _ = rst_tx.send((
                        ctrl.current_dpi(),
                        ctrl.current_rect_px(),
                        ctrl.is_fallback_placement(),
                        ctrl.config().display_anchor.clone(),
                    ));
                })))
                .unwrap();
                let (rst_dpi, rst_rect, rst_fb, rst_anchor) = rst_rx.recv().unwrap();
                assert_eq!(rst_dpi, 96);
                assert!(rst_fb);
                assert!(rst_anchor.is_none());
                assert_eq!(rst_rect.x, 1920 - 16 - 288);
                assert_eq!(rst_rect.y, 16);

                h.request_exit();
            }));
        },
        move |ev| events_cb.lock().unwrap().push(ev),
    );

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());

    let emitted = events.lock().unwrap();
    assert_eq!(emitted.len(), 2);
    assert!(matches!(&emitted[0], UiEvent::ConfigChanged(c) if c.locked));
    assert!(
        matches!(&emitted[1], UiEvent::ConfigChanged(c) if c.locked && c.display_anchor.is_none())
    );
    assert!(
        !emitted
            .iter()
            .any(|ev| matches!(ev, UiEvent::ResetPositionToPrimary)),
        "must never emit UiEvent::ResetPositionToPrimary"
    );
}

#[test]
fn unhiding_compact_view_after_hidden_dpi_or_display_resize_renders_surface() {
    let (backend, handles) = PlacementFakeBackend::new(vec![primary_1080p_96dpi()]);
    let monitors = handles.monitors;
    let render_count = handles.render_count;
    let tx = backend.sender();
    let snap_slot = StaticSlot::new(None);
    let inv_slot = StaticSlot::new(InventoryState::Loading);

    let mut worker: Option<thread::JoinHandle<()>> = None;
    let res = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // Initial frame rendered once.
                assert_eq!(*render_count.lock().unwrap(), 1);

                // 1. Hide Compact View via tray left-click.
                tx.send(PlacementScriptEvent::TrayLeftClick).unwrap();
                let (vis_tx, vis_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Inspect(Box::new(move |ctrl| {
                    let _ = vis_tx.send((ctrl.compact_visible(), ctrl.current_rect_px()));
                })))
                .unwrap();
                let (visible, rect_before) = vis_rx.recv().unwrap();
                assert!(!visible);
                assert_eq!(*render_count.lock().unwrap(), 1);

                // 2. While hidden, DPI changes 96 -> 144 (swap chain resized, CompactScene DIPs identical).
                monitors.lock().unwrap()[0].dpi = 144;
                tx.send(PlacementScriptEvent::DpiChanged {
                    new_dpi: 144,
                    suggested: rect_before,
                })
                .unwrap();
                let (sync_tx, sync_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Inspect(Box::new(move |ctrl| {
                    let _ = sync_tx.send(ctrl.current_dpi());
                })))
                .unwrap();
                assert_eq!(sync_rx.recv().unwrap(), 144);
                assert_eq!(
                    *render_count.lock().unwrap(),
                    1,
                    "hidden DPI resize must not render while hidden"
                );

                // 3. Un-hide via tray left-click: MUST render the newly resized swap chain!
                tx.send(PlacementScriptEvent::TrayLeftClick).unwrap();
                let (show_tx, show_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Inspect(Box::new(move |ctrl| {
                    let _ = show_tx.send(ctrl.compact_visible());
                })))
                .unwrap();
                assert!(show_rx.recv().unwrap());
                assert_eq!(
                    *render_count.lock().unwrap(),
                    2,
                    "un-hiding after hidden DPI swap-chain resize must call render_frame"
                );

                // 4. Repeat with WM_DISPLAYCHANGE while hidden (144 -> 96 DPI).
                tx.send(PlacementScriptEvent::TrayLeftClick).unwrap();
                monitors.lock().unwrap()[0].dpi = 96;
                tx.send(PlacementScriptEvent::DisplayChange).unwrap();
                let (d_tx, d_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Inspect(Box::new(move |ctrl| {
                    let _ = d_tx.send(ctrl.current_dpi());
                })))
                .unwrap();
                assert_eq!(d_rx.recv().unwrap(), 96);
                assert_eq!(*render_count.lock().unwrap(), 2);

                tx.send(PlacementScriptEvent::TrayLeftClick).unwrap();
                let (show2_tx, show2_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Inspect(Box::new(move |ctrl| {
                    let _ = show2_tx.send(ctrl.compact_visible());
                })))
                .unwrap();
                assert!(show2_rx.recv().unwrap());
                assert_eq!(
                    *render_count.lock().unwrap(),
                    3,
                    "un-hiding after hidden WM_DISPLAYCHANGE resize must call render_frame"
                );

                h.request_exit();
            }));
        },
        |_| {},
    );

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());
}

#[test]
fn snapshot_height_change_mid_drag_does_not_teleport_and_resizes_on_exit_size_move() {
    let external_anchor = DisplayAnchor {
        monitor_device_path: EXTERNAL_PATH.into(),
        is_primary: false,
        offset_x_dip: 0.0,
        offset_y_dip: 0.0,
        anchor: EdgeAnchor::BottomRight,
    };
    let initial_config = AppConfig {
        display_anchor: Some(external_anchor),
        ..AppConfig::default()
    };

    // Start in Fallback Placement (external monitor absent).
    let (backend, handles) = PlacementFakeBackend::new(vec![primary_1080p_96dpi()]);
    let monitors = handles.monitors;
    let applied_placements = handles.applied_placements;
    let tx = backend.sender();
    let snap_slot = StaticSlot::new(None);
    let snap_bg = Arc::clone(&snap_slot);
    let inv_slot = StaticSlot::new(InventoryState::Loading);

    let live_snapshot = MetricSnapshot {
        cpu: MetricValue::Available(CpuMetrics {
            usage_percent: 45.0,
            frequency_ghz: MetricValue::Available(4.2),
        }),
        memory: MetricValue::Available(MemoryMetrics {
            usage_percent: 52.0,
            used_bytes: 16 * 1024 * 1024 * 1024,
            total_bytes: 32 * 1024 * 1024 * 1024,
        }),
        gpu: MetricValue::Available(GpuMetrics {
            active_gpu_id: Some("gpu-0".into()),
            active_gpu_name: Some("RTX".into()),
            usage_percent: MetricValue::Available(30.0),
            vram_used_bytes: MetricValue::Available(4 * 1024 * 1024 * 1024),
            vram_total_bytes: MetricValue::Available(12 * 1024 * 1024 * 1024),
            temperature_celsius: MetricValue::Available(61.0),
        }),
        disk: MetricValue::Unsupported,
        network: MetricValue::Unsupported,
        available_gpus: Vec::new(),
        available_nics: Vec::new(),
    };

    let mut worker: Option<thread::JoinHandle<()>> = None;
    let res = run_host_with_backend(
        backend,
        initial_config,
        AutostartStatus::Disabled,
        Arc::clone(&snap_slot) as Arc<dyn StateReadSlot<Option<MetricSnapshot>>>,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // Capture fallback start rect.
                let (s_tx, s_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Inspect(Box::new(move |ctrl| {
                    let _ = s_tx.send((ctrl.is_fallback_placement(), ctrl.current_rect_px()));
                })))
                .unwrap();
                let (is_fb, start_rect) = s_rx.recv().unwrap();
                assert!(is_fb);

                // --- Part A: Drag out of Fallback Placement, receive height-growing snapshot mid-drag ---
                tx.send(PlacementScriptEvent::EnterSizeMove(start_rect))
                    .unwrap();
                let dragged = PixelRect {
                    x: 120,
                    y: 220,
                    width: start_rect.width,
                    height: start_rect.height,
                };
                let (m_tx, m_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Moving {
                    rect: dragged,
                    alt_pressed: false,
                    reply: m_tx,
                })
                .unwrap();
                let snapped = m_rx.recv().unwrap();
                assert_eq!(snapped, dragged);

                let placements_before_snap = applied_placements.lock().unwrap().len();
                snap_bg.set(Some(live_snapshot));
                h.notify_snapshot();
                thread::sleep(Duration::from_millis(25));

                // Must NOT teleport back to top-right fallback or call apply_window_placement mid-drag!
                let (mid_tx, mid_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Inspect(Box::new(move |ctrl| {
                    let _ = mid_tx.send(ctrl.current_rect_px());
                })))
                .unwrap();
                let mid_rect = mid_rx.recv().unwrap();
                assert_eq!(
                    mid_rect, dragged,
                    "height-changing snapshot mid-drag must not teleport Compact View"
                );
                assert_eq!(
                    applied_placements.lock().unwrap().len(),
                    placements_before_snap,
                    "must not call apply_window_placement during active drag"
                );

                // Drop at (120, 220) -> WM_EXITSIZEMOVE saves new anchor and resizes cleanly in place!
                tx.send(PlacementScriptEvent::ExitSizeMove(dragged))
                    .unwrap();
                let (after_a_tx, after_a_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Inspect(Box::new(move |ctrl| {
                    let _ = after_a_tx.send((ctrl.is_fallback_placement(), ctrl.current_rect_px()));
                })))
                .unwrap();
                let (is_fb_after_a, rect_after_a) = after_a_rx.recv().unwrap();
                assert!(!is_fb_after_a);
                assert_eq!(rect_after_a.x, 120);
                assert_eq!(rect_after_a.y, 220);
                assert!(
                    rect_after_a.height > start_rect.height,
                    "WM_EXITSIZEMOVE must apply deferred height growth cleanly at dragged position"
                );

                // --- Part B: Drag from Monitor A (primary) onto Monitor B (external 144 DPI), height shrinks mid-drag ---
                *monitors.lock().unwrap() =
                    vec![primary_1080p_96dpi(), external_1440p_144dpi_right()];
                tx.send(PlacementScriptEvent::EnterSizeMove(rect_after_a))
                    .unwrap();
                let on_monitor_b = PixelRect {
                    x: 4480 - rect_after_a.width - 4,
                    y: 1380 - rect_after_a.height - 4,
                    width: rect_after_a.width,
                    height: rect_after_a.height,
                };
                let (m2_tx, m2_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Moving {
                    rect: on_monitor_b,
                    alt_pressed: false,
                    reply: m2_tx,
                })
                .unwrap();
                let snapped_b = m2_rx.recv().unwrap();
                assert_eq!(snapped_b.right(), 4480);
                assert_eq!(snapped_b.bottom(), 1380);

                let placements_before_b = applied_placements.lock().unwrap().len();
                snap_bg.set(None); // Shrink back to skeleton height mid-drag!
                h.notify_snapshot();
                thread::sleep(Duration::from_millis(25));

                let (mid_b_tx, mid_b_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Inspect(Box::new(move |ctrl| {
                    let _ = mid_b_tx.send(ctrl.current_rect_px());
                })))
                .unwrap();
                assert_eq!(
                    mid_b_rx.recv().unwrap(),
                    snapped_b,
                    "snapshot mid-drag onto Monitor B must not teleport back to Monitor A"
                );
                assert_eq!(
                    applied_placements.lock().unwrap().len(),
                    placements_before_b
                );

                // Drop on Monitor B -> resizes cleanly on Monitor B at 144 DPI, BottomRight pinned!
                tx.send(PlacementScriptEvent::ExitSizeMove(snapped_b))
                    .unwrap();
                let (after_b_tx, after_b_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Inspect(Box::new(move |ctrl| {
                    let _ = after_b_tx.send((
                        ctrl.current_dpi(),
                        ctrl.current_rect_px(),
                        ctrl.config().display_anchor.clone(),
                    ));
                })))
                .unwrap();
                let (dpi_b, rect_b, anchor_b) = after_b_rx.recv().unwrap();
                assert_eq!(dpi_b, 144);
                assert_eq!(
                    anchor_b.as_ref().unwrap().monitor_device_path,
                    EXTERNAL_PATH
                );
                assert_eq!(rect_b.right(), 4480);
                assert_eq!(rect_b.bottom(), 1380);
                assert_eq!(rect_b.width, 432); // 288 DIP @ 144 DPI

                h.request_exit();
            }));
        },
        |_| {},
    );

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());
}

#[test]
fn work_area_setting_change_classification_and_anchor_re_resolution() {
    // SPI_SETWORKAREA routes to WorkArea; wParam == 0 (ImmersiveColorSet) and other actions route to ThemeOrOther.
    assert_eq!(
        classify_setting_change(SPI_SETWORKAREA_WPARAM),
        SettingChangeKind::WorkArea
    );
    assert_eq!(classify_setting_change(0), SettingChangeKind::ThemeOrOther);
    assert_eq!(
        classify_setting_change(0x0014),
        SettingChangeKind::ThemeOrOther
    );

    // BottomRight-anchored Compact View tracks taskbar auto-hide / resize on SPI_SETWORKAREA.
    let bottom_right_anchor = DisplayAnchor {
        monitor_device_path: PRIMARY_PATH.into(),
        is_primary: true,
        offset_x_dip: 0.0,
        offset_y_dip: 0.0,
        anchor: EdgeAnchor::BottomRight,
    };
    let (backend, handles) = PlacementFakeBackend::new(vec![primary_1080p_96dpi()]);
    let monitors = handles.monitors;
    let tx = backend.sender();
    let snap_slot = StaticSlot::new(None);
    let inv_slot = StaticSlot::new(InventoryState::Loading);

    let mut worker: Option<thread::JoinHandle<()>> = None;
    let res = run_host_with_backend(
        backend,
        AppConfig {
            display_anchor: Some(bottom_right_anchor),
            ..AppConfig::default()
        },
        AutostartStatus::Disabled,
        snap_slot,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // Initially flush with 1920x1040 work area (40px bottom taskbar).
                let (init_tx, init_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Inspect(Box::new(move |ctrl| {
                    let _ = init_tx.send(ctrl.current_rect_px());
                })))
                .unwrap();
                let init_rect = init_rx.recv().unwrap();
                assert_eq!(init_rect.right(), 1920);
                assert_eq!(init_rect.bottom(), 1040);

                // Taskbar auto-hides (work area expands to 1920x1080) -> SPI_SETWORKAREA moves card down!
                monitors.lock().unwrap()[0].work_area_px = PixelRect::from_ltrb(0, 0, 1920, 1080);
                tx.send(PlacementScriptEvent::WorkAreaChange).unwrap();
                let (exp_tx, exp_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Inspect(Box::new(move |ctrl| {
                    let _ = exp_tx.send(ctrl.current_rect_px());
                })))
                .unwrap();
                let expanded_rect = exp_rx.recv().unwrap();
                assert_eq!(expanded_rect.right(), 1920);
                assert_eq!(expanded_rect.bottom(), 1080);

                // Taskbar docked on right edge (work area shrinks right to 1840) -> moves left!
                monitors.lock().unwrap()[0].work_area_px = PixelRect::from_ltrb(0, 0, 1840, 1080);
                tx.send(PlacementScriptEvent::WorkAreaChange).unwrap();
                let (right_tx, right_rx) = mpsc::channel();
                tx.send(PlacementScriptEvent::Inspect(Box::new(move |ctrl| {
                    let _ = right_tx.send(ctrl.current_rect_px());
                })))
                .unwrap();
                let right_rect = right_rx.recv().unwrap();
                assert_eq!(right_rect.right(), 1840);
                assert_eq!(right_rect.bottom(), 1080);

                h.request_exit();
            }));
        },
        |_| {},
    );

    if let Some(w) = worker {
        w.join().unwrap();
    }
    assert!(res.is_ok());
}
