#![cfg(feature = "test-support")]

use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use contracts::{
    AppConfig, AutostartStatus, CpuInventory, HardwareInventory, InventoryState, UiEvent,
};
use desktop_ui::test_support::{
    CompactScene, DETAIL_COPY_BUTTON_LABEL, DETAIL_ERROR_TITLE, DETAIL_FOOTER_HEIGHT_DIP,
    DETAIL_HEADER_HEIGHT_DIP, DETAIL_LOADING_PLACEHOLDER, DETAIL_PRIVACY_FOOTER_TEXT,
    DETAIL_REFRESH_BUTTON_LABEL, DETAIL_STATUS_CACHED, DETAIL_STATUS_FAILED,
    DETAIL_STATUS_FAILED_CACHED, DETAIL_STATUS_LOADING, DETAIL_STATUS_REFRESHING,
    DETAIL_WINDOW_HEIGHT_DIP, DETAIL_WINDOW_WIDTH_DIP, DetailBannerTone, DetailBodyState,
    DetailCategory, DetailHitZone, DetailLayoutItem, DetailScene, DetailStatePlaceholderKind,
    DetailStatusTone, DetailViewModel, DetailWindowHitTest, DipRect, HostBackend, HostController,
    MenuCommand, MonitorDescriptor, PixelRect, RenderError, VK_ESCAPE_CODE, WakeupMessage,
    WakeupPoster, WindowInfo, compute_detail_layout, detail_copy_button_rect, detail_hit_test,
    detail_refresh_button_rect, detail_window_hit_test, dispatch_detail_key_down,
    dispatch_detail_left_click, dispatch_menu_command, dispatch_session_lock, dispatch_wakeup,
    next_displayed_inventory, run_host_with_backend,
};
use desktop_ui::{StateReadSlot, UiError};

fn sample_inventory(cpu_name: &str, degradation_note: Option<&str>) -> HardwareInventory {
    HardwareInventory {
        cpu: CpuInventory {
            name: Some(cpu_name.into()),
            physical_cores: Some(8),
            logical_processors: Some(16),
            ..CpuInventory::default()
        },
        partial_degradation_note: degradation_note.map(str::to_owned),
        ..HardwareInventory::default()
    }
}

fn assert_no_timestamp(label: &str) {
    assert!(
        !label.chars().any(|c| c.is_ascii_digit()),
        "status badge must not contain digits/timestamps: {label:?}"
    );
    assert!(
        !label.contains(':') && !label.contains("更新") && !label.contains("前"),
        "status badge must not contain timestamp markers: {label:?}"
    );
}

#[test]
fn all_five_inventory_states_map_to_exact_badges_banners_body_and_button_availability() {
    let inv = sample_inventory("AMD Ryzen 7 7800X3D", None);

    // 1. Initial Loading (no Displayed Inventory)
    let m_init_loading = DetailViewModel::from_state(&InventoryState::Loading, None);
    assert_eq!(m_init_loading.status_badge.label, "加载中…");
    assert_eq!(m_init_loading.status_badge.label, DETAIL_STATUS_LOADING);
    assert_eq!(m_init_loading.status_badge.tone, DetailStatusTone::Accent);
    assert_no_timestamp(m_init_loading.status_badge.label);
    assert_eq!(
        m_init_loading.body_state,
        DetailBodyState::Loading {
            message: DETAIL_LOADING_PLACEHOLDER
        }
    );
    assert_eq!(m_init_loading.error_banner, None);
    assert_eq!(m_init_loading.degradation_banner, None);
    assert!(m_init_loading.banners().is_empty());
    assert!(!m_init_loading.can_copy);
    assert!(!m_init_loading.can_refresh);

    // 2. Ready(inv)
    let m_ready = DetailViewModel::from_state(&InventoryState::Ready(inv.clone()), None);
    assert_eq!(m_ready.status_badge.label, "已缓存");
    assert_eq!(m_ready.status_badge.label, DETAIL_STATUS_CACHED);
    assert_eq!(m_ready.status_badge.tone, DetailStatusTone::Neutral);
    assert_no_timestamp(m_ready.status_badge.label);
    assert_eq!(m_ready.body_state, DetailBodyState::Categories);
    assert_eq!(m_ready.error_banner, None);
    assert_eq!(m_ready.degradation_banner, None);
    assert!(m_ready.banners().is_empty());
    assert!(m_ready.can_copy);
    assert!(m_ready.can_refresh);
    assert!(!m_ready.category(DetailCategory::Cpu).is_empty());

    // 3. Loading with previous Displayed Inventory -> retains previous data, badge "刷新中…"
    let m_refreshing = DetailViewModel::from_state(&InventoryState::Loading, Some(&inv));
    assert_eq!(m_refreshing.status_badge.label, "刷新中…");
    assert_eq!(m_refreshing.status_badge.label, DETAIL_STATUS_REFRESHING);
    assert_eq!(m_refreshing.status_badge.tone, DetailStatusTone::Accent);
    assert_no_timestamp(m_refreshing.status_badge.label);
    assert_eq!(m_refreshing.body_state, DetailBodyState::Categories);
    assert_eq!(m_refreshing.error_banner, None);
    assert!(m_refreshing.can_copy);
    assert!(!m_refreshing.can_refresh);
    assert!(!m_refreshing.category(DetailCategory::Cpu).is_empty());

    // 4. Failed { cached: Some(inv), reason } -> displays cached + error banner + badge "刷新失败 · 显示缓存"
    let m_failed_cached = DetailViewModel::from_state(
        &InventoryState::Failed {
            cached: Some(inv.clone()),
            reason: "WMI 查询超时".into(),
        },
        Some(&inv),
    );
    assert_eq!(m_failed_cached.status_badge.label, "刷新失败 · 显示缓存");
    assert_eq!(
        m_failed_cached.status_badge.label,
        DETAIL_STATUS_FAILED_CACHED
    );
    assert_eq!(m_failed_cached.status_badge.tone, DetailStatusTone::Warning);
    assert_no_timestamp(m_failed_cached.status_badge.label);
    assert_eq!(m_failed_cached.body_state, DetailBodyState::Categories);
    assert_eq!(
        m_failed_cached.error_banner.as_deref(),
        Some("WMI 查询超时")
    );
    assert_eq!(m_failed_cached.banners().len(), 1);
    assert_eq!(m_failed_cached.banners()[0].tone, DetailBannerTone::Danger);
    assert_eq!(m_failed_cached.banners()[0].text, "WMI 查询超时");
    assert!(m_failed_cached.can_copy);
    assert!(m_failed_cached.can_refresh);
    assert!(!m_failed_cached.category(DetailCategory::Cpu).is_empty());

    // 5. Failed { cached: None, reason } -> whole-page error with reason, badge "加载失败"
    let m_failed_none = DetailViewModel::from_state(
        &InventoryState::Failed {
            cached: None,
            reason: "权限不足，无法读取硬件信息".into(),
        },
        None,
    );
    assert_eq!(m_failed_none.status_badge.label, "加载失败");
    assert_eq!(m_failed_none.status_badge.label, DETAIL_STATUS_FAILED);
    assert_eq!(m_failed_none.status_badge.tone, DetailStatusTone::Danger);
    assert_no_timestamp(m_failed_none.status_badge.label);
    assert_eq!(
        m_failed_none.body_state,
        DetailBodyState::Error {
            title: DETAIL_ERROR_TITLE,
            reason: "权限不足，无法读取硬件信息".into(),
        }
    );
    assert_eq!(m_failed_none.error_banner, None);
    assert!(m_failed_none.banners().is_empty());
    assert!(!m_failed_none.can_copy);
    assert!(m_failed_none.can_refresh);

    // Privacy footer explicitly states redaction boundary across all states.
    for model in [
        &m_init_loading,
        &m_ready,
        &m_refreshing,
        &m_failed_cached,
        &m_failed_none,
    ] {
        assert_eq!(model.privacy_footer, DETAIL_PRIVACY_FOOTER_TEXT);
        assert!(model.privacy_footer.contains("序列号"));
        assert!(model.privacy_footer.contains("主板 UUID"));
        assert!(model.privacy_footer.contains("MAC 地址"));
    }

    assert_eq!(DETAIL_COPY_BUTTON_LABEL, "复制配置摘要");
    assert_eq!(DETAIL_REFRESH_BUTTON_LABEL, "刷新");
}

#[test]
fn partial_degradation_note_surfaces_amber_banner_and_coexists_with_error_banner() {
    let inv_degraded = sample_inventory("Intel Core i9", Some("部分 WMI 类不可用，已降级采集"));

    // Ready with note -> 1 amber Warning banner
    let m_ready = DetailViewModel::from_state(&InventoryState::Ready(inv_degraded.clone()), None);
    assert_eq!(
        m_ready.degradation_banner.as_deref(),
        Some("部分 WMI 类不可用，已降级采集")
    );
    assert_eq!(m_ready.banners().len(), 1);
    assert_eq!(m_ready.banners()[0].tone, DetailBannerTone::Warning);

    // Loading retaining degraded Displayed Inventory -> retains amber Warning banner
    let m_refresh = DetailViewModel::from_state(&InventoryState::Loading, Some(&inv_degraded));
    assert_eq!(m_refresh.banners().len(), 1);
    assert_eq!(m_refresh.banners()[0].tone, DetailBannerTone::Warning);

    // Failed { cached: Some(degraded), reason } -> both Danger error banner AND Warning degradation banner
    let m_both = DetailViewModel::from_state(
        &InventoryState::Failed {
            cached: Some(inv_degraded),
            reason: "刷新超时".into(),
        },
        None,
    );
    assert_eq!(m_both.banners().len(), 2);
    assert_eq!(m_both.banners()[0].tone, DetailBannerTone::Danger);
    assert_eq!(m_both.banners()[0].text, "刷新超时");
    assert_eq!(m_both.banners()[1].tone, DetailBannerTone::Warning);
    assert_eq!(m_both.banners()[1].text, "部分 WMI 类不可用，已降级采集");

    // Whitespace-only note is treated as absent.
    let inv_blank_note = sample_inventory("Intel Core i9", Some("   "));
    let m_blank = DetailViewModel::from_state(&InventoryState::Ready(inv_blank_note), None);
    assert_eq!(m_blank.degradation_banner, None);
    assert!(m_blank.banners().is_empty());
}

#[test]
fn next_displayed_inventory_tracks_retention_and_clear_semantics() {
    let inv_a = sample_inventory("CPU-A", None);
    let inv_b = sample_inventory("CPU-B", None);

    let d0 = next_displayed_inventory(None, &InventoryState::Loading);
    assert_eq!(d0, None);

    let d1 = next_displayed_inventory(d0, &InventoryState::Ready(inv_a.clone()));
    assert_eq!(d1.as_ref(), Some(&inv_a));

    // Loading preserves previous Displayed Inventory.
    let d2 = next_displayed_inventory(d1, &InventoryState::Loading);
    assert_eq!(d2.as_ref(), Some(&inv_a));

    // Failed { cached: Some(inv_b) } updates Displayed Inventory to inv_b.
    let d3 = next_displayed_inventory(
        d2,
        &InventoryState::Failed {
            cached: Some(inv_b.clone()),
            reason: "err".into(),
        },
    );
    assert_eq!(d3.as_ref(), Some(&inv_b));

    // Failed { cached: None } clears Displayed Inventory.
    let d4 = next_displayed_inventory(
        d3,
        &InventoryState::Failed {
            cached: None,
            reason: "fatal".into(),
        },
    );
    assert_eq!(d4, None);
}

fn rects_overlap(a: DipRect, b: DipRect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}

#[test]
fn header_controls_fit_without_overlap_and_hit_test_returns_client_for_buttons_caption_for_drag() {
    let inv = sample_inventory("AMD Ryzen 9", None);
    // Use the widest status badge ("刷新失败 · 显示缓存") to stress-test header fit.
    let model = DetailViewModel::from_state(
        &InventoryState::Failed {
            cached: Some(inv),
            reason: "刷新超时".into(),
        },
        None,
    );
    let layout = compute_detail_layout(&model, DetailCategory::Cpu);

    assert_eq!(layout.status_badge.label, "刷新失败 · 显示缓存");
    assert_eq!(layout.copy_button.label, "复制配置摘要");
    assert_eq!(layout.refresh_button.label, "刷新");
    assert_eq!(layout.copy_button.rect, detail_copy_button_rect());
    assert_eq!(layout.refresh_button.rect, detail_refresh_button_rect());

    // All header elements stay strictly inside 600x44 DIP header and never overlap each other.
    let header_rects = [
        layout.header_title_rect,
        layout.status_badge.rect,
        layout.copy_button.rect,
        layout.refresh_button.rect,
        layout.close_button_rect,
    ];
    for r in header_rects {
        assert!(r.x >= 0.0 && r.right() <= DETAIL_WINDOW_WIDTH_DIP);
        assert!(r.y >= 0.0 && r.bottom() <= DETAIL_HEADER_HEIGHT_DIP);
        assert!(r.width > 0.0 && r.height > 0.0);
    }
    for i in 0..header_rects.len() {
        for j in (i + 1)..header_rects.len() {
            assert!(
                !rects_overlap(header_rects[i], header_rects[j]),
                "header rects {i} and {j} must not overlap: {:?} vs {:?}",
                header_rects[i],
                header_rects[j]
            );
        }
    }

    // Copy button -> CopySummaryButton / Client.
    let copy_cx = layout.copy_button.rect.x + layout.copy_button.rect.width * 0.5;
    let copy_cy = layout.copy_button.rect.y + layout.copy_button.rect.height * 0.5;
    assert_eq!(
        layout.hit_test(copy_cx, copy_cy),
        DetailHitZone::CopySummaryButton
    );
    assert_eq!(
        detail_hit_test(copy_cx, copy_cy),
        DetailHitZone::CopySummaryButton
    );
    assert_eq!(
        detail_window_hit_test(copy_cx, copy_cy),
        DetailWindowHitTest::Client
    );

    // Refresh button -> RefreshButton / Client.
    let ref_cx = layout.refresh_button.rect.x + layout.refresh_button.rect.width * 0.5;
    let ref_cy = layout.refresh_button.rect.y + layout.refresh_button.rect.height * 0.5;
    assert_eq!(
        layout.hit_test(ref_cx, ref_cy),
        DetailHitZone::RefreshButton
    );
    assert_eq!(
        detail_hit_test(ref_cx, ref_cy),
        DetailHitZone::RefreshButton
    );
    assert_eq!(
        detail_window_hit_test(ref_cx, ref_cy),
        DetailWindowHitTest::Client
    );

    // Close button -> CloseButton / Client.
    let close_cx = layout.close_button_rect.x + layout.close_button_rect.width * 0.5;
    let close_cy = layout.close_button_rect.y + layout.close_button_rect.height * 0.5;
    assert_eq!(
        layout.hit_test(close_cx, close_cy),
        DetailHitZone::CloseButton
    );
    assert_eq!(
        detail_window_hit_test(close_cx, close_cy),
        DetailWindowHitTest::Client
    );

    // Remaining header space (between status badge and Copy button, and over badge/title) -> HeaderDrag / Caption.
    let drag_x = (layout.status_badge.rect.right() + layout.copy_button.rect.x) * 0.5;
    let drag_y = DETAIL_HEADER_HEIGHT_DIP * 0.5;
    assert_eq!(layout.hit_test(drag_x, drag_y), DetailHitZone::HeaderDrag);
    assert_eq!(
        detail_window_hit_test(drag_x, drag_y),
        DetailWindowHitTest::Caption
    );

    let badge_cx = layout.status_badge.rect.x + layout.status_badge.rect.width * 0.5;
    let badge_cy = layout.status_badge.rect.y + layout.status_badge.rect.height * 0.5;
    assert_eq!(
        layout.hit_test(badge_cx, badge_cy),
        DetailHitZone::HeaderDrag
    );
    assert_eq!(
        detail_window_hit_test(badge_cx, badge_cy),
        DetailWindowHitTest::Caption
    );
}

#[test]
fn degradation_and_error_banners_appear_across_all_categories_and_bound_viewport_above_footer() {
    let inv = sample_inventory("AMD Ryzen 7", Some("SMB / WMI 部分降级"));
    let model_degraded = DetailViewModel::from_state(&InventoryState::Ready(inv.clone()), None);

    // Amber partial_degradation_note banner must appear across all 7 categories.
    for cat in DetailCategory::ALL {
        let layout = compute_detail_layout(&model_degraded, cat);
        assert_eq!(layout.banners.len(), 1, "missing banner on {cat:?}");
        assert_eq!(layout.banners[0].tone, DetailBannerTone::Warning);
        assert_eq!(layout.banners[0].text, "SMB / WMI 部分降级");
        assert!((layout.banners[0].rect.y - DETAIL_HEADER_HEIGHT_DIP).abs() < 1e-3);
        assert!((layout.content_viewport_rect.y - layout.banners[0].rect.bottom()).abs() < 1e-3);
        assert!((layout.content_viewport_rect.bottom() - layout.footer.rect.y).abs() < 1e-3);
        assert!((layout.footer.rect.bottom() - DETAIL_WINDOW_HEIGHT_DIP).abs() < 1e-3);
        assert!((layout.footer.rect.height - DETAIL_FOOTER_HEIGHT_DIP).abs() < 1e-3);
        assert!(!rects_overlap(
            layout.content_viewport_rect,
            layout.footer.rect
        ));
        assert!(!rects_overlap(
            layout.content_viewport_rect,
            layout.banners[0].rect
        ));
    }

    // Both error banner + degradation banner stack cleanly and keep all 7 nav items inside nav_rail_rect.
    let model_both = DetailViewModel::from_state(
        &InventoryState::Failed {
            cached: Some(inv),
            reason: "后台刷新失败".into(),
        },
        None,
    );
    let layout_both = compute_detail_layout(&model_both, DetailCategory::Storage);
    assert_eq!(layout_both.banners.len(), 2);
    assert_eq!(layout_both.banners[0].tone, DetailBannerTone::Danger);
    assert_eq!(layout_both.banners[1].tone, DetailBannerTone::Warning);
    assert!((layout_both.banners[0].rect.y - DETAIL_HEADER_HEIGHT_DIP).abs() < 1e-3);
    assert!(layout_both.banners[1].rect.y >= layout_both.banners[0].rect.bottom());
    assert!(
        (layout_both.content_viewport_rect.y - layout_both.banners[1].rect.bottom()).abs() < 1e-3
    );
    assert!((layout_both.nav_rail_rect.y - layout_both.banners[1].rect.bottom()).abs() < 1e-3);
    assert!((layout_both.nav_rail_rect.bottom() - layout_both.footer.rect.y).abs() < 1e-3);

    for nav in &layout_both.nav_items {
        assert!(nav.rect.y >= layout_both.nav_rail_rect.y);
        assert!(nav.rect.bottom() <= layout_both.nav_rail_rect.bottom());
        let cx = nav.rect.x + nav.rect.width * 0.5;
        let cy = nav.rect.y + nav.rect.height * 0.5;
        assert_eq!(
            layout_both.hit_test(cx, cy),
            DetailHitZone::NavItem(nav.category)
        );
    }

    // No note & Ready -> zero banners, viewport starts directly below header.
    let inv_clean = sample_inventory("AMD Ryzen 7", None);
    let model_clean = DetailViewModel::from_state(&InventoryState::Ready(inv_clean), None);
    let layout_clean = compute_detail_layout(&model_clean, DetailCategory::Cpu);
    assert!(layout_clean.banners.is_empty());
    assert!((layout_clean.content_viewport_rect.y - DETAIL_HEADER_HEIGHT_DIP).abs() < 1e-3);
    assert!(
        (layout_clean.content_viewport_rect.bottom() - layout_clean.footer.rect.y).abs() < 1e-3
    );
}

#[test]
fn whole_page_loading_and_error_placeholders_render_inside_viewport_without_not_detected() {
    // 1. Initial Loading (no Displayed Inventory) -> whole-page loading placeholder.
    let m_load = DetailViewModel::from_state(&InventoryState::Loading, None);
    let l_load = compute_detail_layout(&m_load, DetailCategory::Cpu);
    assert!(l_load.items.is_empty());
    assert_eq!(l_load.empty_placeholder, None);
    let ph = l_load
        .state_placeholder
        .as_ref()
        .expect("initial Loading must produce state_placeholder");
    assert_eq!(ph.kind, DetailStatePlaceholderKind::Loading);
    assert_eq!(ph.title, DETAIL_LOADING_PLACEHOLDER);
    assert_eq!(ph.detail, None);
    assert!(ph.title_rect.y >= l_load.content_viewport_rect.y);
    assert!(ph.title_rect.bottom() <= l_load.content_viewport_rect.bottom());

    // 2. Refreshing with previous Displayed Inventory -> normal content, no state_placeholder.
    let inv = sample_inventory("AMD Ryzen 7", None);
    let m_refresh = DetailViewModel::from_state(&InventoryState::Loading, Some(&inv));
    let l_refresh = compute_detail_layout(&m_refresh, DetailCategory::Cpu);
    assert_eq!(l_refresh.state_placeholder, None);
    assert!(!l_refresh.items.is_empty());

    // 3. Failed { cached: None, reason } -> whole-page error placeholder with reason.
    let m_err = DetailViewModel::from_state(
        &InventoryState::Failed {
            cached: None,
            reason: "无法初始化 WMI 服务".into(),
        },
        None,
    );
    let l_err = compute_detail_layout(&m_err, DetailCategory::Cpu);
    assert!(l_err.items.is_empty());
    assert_eq!(l_err.empty_placeholder, None);
    assert!(l_err.banners.is_empty());
    let ph_err = l_err
        .state_placeholder
        .as_ref()
        .expect("Failed { cached: None } must produce state_placeholder");
    assert_eq!(ph_err.kind, DetailStatePlaceholderKind::Error);
    assert_eq!(ph_err.title, DETAIL_ERROR_TITLE);
    assert_eq!(ph_err.detail.as_deref(), Some("无法初始化 WMI 服务"));
    let detail_rect = ph_err
        .detail_rect
        .expect("error placeholder must have detail_rect");
    assert!(ph_err.title_rect.y >= l_err.content_viewport_rect.y);
    assert!(detail_rect.y >= ph_err.title_rect.bottom());
    assert!(detail_rect.bottom() <= l_err.content_viewport_rect.bottom());
}

// ---------------------------------------------------------------------------
// Slice 3: HostController Displayed Inventory lifecycle & Copy/Refresh clicks
// ---------------------------------------------------------------------------

struct MutableSlot<T>(Mutex<T>);

impl<T: Clone + Send + Sync + 'static> MutableSlot<T> {
    fn new(initial: T) -> Arc<Self> {
        Arc::new(Self(Mutex::new(initial)))
    }

    fn set(&self, value: T) {
        *self.0.lock().unwrap() = value;
    }
}

impl<T: Clone + Send + Sync> StateReadSlot<T> for MutableSlot<T> {
    fn read_latest(&self) -> T {
        self.0.lock().unwrap().clone()
    }
}

enum ActionCmd {
    Wakeup(WakeupMessage),
    Menu(MenuCommand),
    DetailLeftClick { x_dip: f32, y_dip: f32 },
    DetailKeyDown { vkey: u16 },
    SessionLock(bool),
    Inspect(Box<dyn FnOnce(&HostController) + Send>),
}

struct ActionPoster {
    tx: Mutex<mpsc::Sender<ActionCmd>>,
}

impl WakeupPoster for ActionPoster {
    fn post(&self, msg: WakeupMessage) {
        let _ = self.tx.lock().unwrap().send(ActionCmd::Wakeup(msg));
    }

    fn cleanup_tray_best_effort(&self) {}
}

struct ActionFakeBackend {
    rx: mpsc::Receiver<ActionCmd>,
    tx: mpsc::Sender<ActionCmd>,
    poster: Arc<ActionPoster>,
    rendered_detail: Arc<Mutex<Vec<DetailScene>>>,
}

impl ActionFakeBackend {
    fn new() -> (Self, Arc<Mutex<Vec<DetailScene>>>) {
        let (tx, rx) = mpsc::channel();
        let poster = Arc::new(ActionPoster {
            tx: Mutex::new(tx.clone()),
        });
        let rendered_detail = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                rx,
                tx,
                poster,
                rendered_detail: Arc::clone(&rendered_detail),
            },
            rendered_detail,
        )
    }

    fn sender(&self) -> mpsc::Sender<ActionCmd> {
        self.tx.clone()
    }
}

impl HostBackend for ActionFakeBackend {
    fn init_windows(&mut self, _config: &AppConfig) -> Result<WindowInfo, UiError> {
        Ok(WindowInfo {
            placement: PixelRect {
                x: 1616,
                y: 16,
                width: 288,
                height: 160,
            },
            dpi: 96,
        })
    }

    fn init_renderer(&mut self, _window: &WindowInfo) -> Result<(), UiError> {
        Ok(())
    }

    fn enumerate_monitors(&mut self) -> Vec<MonitorDescriptor> {
        vec![MonitorDescriptor {
            device_path: r"\\?\DISPLAY#PRIMARY".into(),
            is_primary: true,
            work_area_px: PixelRect::from_ltrb(0, 0, 1920, 1040),
            dpi: 96,
        }]
    }

    fn render_frame(&mut self, _scene: &CompactScene) -> Result<(), RenderError> {
        Ok(())
    }

    fn show_compact_no_activate(&mut self) {}

    fn render_detail(&mut self, scene: &DetailScene) -> Result<(), RenderError> {
        self.rendered_detail.lock().unwrap().push(scene.clone());
        Ok(())
    }

    fn system_is_light_theme(&self) -> bool {
        false
    }

    fn wakeup_poster(&self) -> Arc<dyn WakeupPoster> {
        self.poster.clone()
    }

    fn run_event_loop(&mut self, controller: &mut HostController) {
        while let Ok(cmd) = self.rx.recv_timeout(Duration::from_secs(3)) {
            let exit = match cmd {
                ActionCmd::Wakeup(msg) => dispatch_wakeup(self, controller, msg),
                ActionCmd::Menu(command) => dispatch_menu_command(self, controller, command),
                ActionCmd::DetailLeftClick { x_dip, y_dip } => {
                    dispatch_detail_left_click(self, controller, x_dip, y_dip)
                }
                ActionCmd::DetailKeyDown { vkey } => {
                    dispatch_detail_key_down(self, controller, vkey)
                }
                ActionCmd::SessionLock(locked) => dispatch_session_lock(self, controller, locked),
                ActionCmd::Inspect(f) => {
                    f(controller);
                    false
                }
            };
            if exit {
                break;
            }
        }
    }

    fn destroy_renderer(&mut self) {}

    fn destroy_windows(&mut self) {}
}

fn inspect_ctrl<T: Send + 'static>(
    tx: &mpsc::Sender<ActionCmd>,
    f: impl FnOnce(&HostController) -> T + Send + 'static,
) -> T {
    let (res_tx, res_rx) = mpsc::channel();
    tx.send(ActionCmd::Inspect(Box::new(move |ctrl| {
        let _ = res_tx.send(f(ctrl));
    })))
    .unwrap();
    res_rx.recv_timeout(Duration::from_secs(2)).unwrap()
}

fn click_rect_center(tx: &mpsc::Sender<ActionCmd>, rect: DipRect) {
    tx.send(ActionCmd::DetailLeftClick {
        x_dip: rect.x + rect.width * 0.5,
        y_dip: rect.y + rect.height * 0.5,
    })
    .unwrap();
}

fn cpu_name_in_scene(scene: &DetailScene) -> Option<String> {
    scene.layout.items.iter().find_map(|item| match item {
        DetailLayoutItem::KeyValue(r) if r.key == "型号" => Some(r.value.clone()),
        _ => None,
    })
}

fn assert_scene_has_no_local_copied_notice(scene: &DetailScene) {
    let debug = format!("{scene:?}");
    assert!(
        !debug.contains("已复制"),
        "Detail View must never render local '已复制' feedback (owned by app via show_tray_notice)"
    );
}

#[test]
fn host_sequence_loading_ready_loading_failed_cached_failed_none_and_button_actions() {
    let (backend, rendered) = ActionFakeBackend::new();
    let tx = backend.sender();
    let snapshot_slot = MutableSlot::new(None);
    let inv_slot = MutableSlot::new(InventoryState::Loading);
    let inv_writer = Arc::clone(&inv_slot);
    let events = Arc::new(Mutex::new(Vec::<UiEvent>::new()));
    let events_cb = Arc::clone(&events);
    let events_bg = Arc::clone(&events);
    let rendered_bg = Arc::clone(&rendered);

    let copy_rect = detail_copy_button_rect();
    let refresh_rect = detail_refresh_button_rect();

    let mut worker = None;
    let res = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        snapshot_slot,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                // 1. Open in initial Loading (no Displayed Inventory).
                tx.send(ActionCmd::Menu(MenuCommand::OpenDetailView))
                    .unwrap();
                let s1 = inspect_ctrl(&tx, |c| c.detail_scene().unwrap().clone());
                assert_eq!(s1.layout.status_badge.label, "加载中…");
                assert!(!s1.layout.copy_button.enabled);
                assert!(!s1.layout.refresh_button.enabled);
                assert!(matches!(
                    s1.layout.state_placeholder.as_ref().map(|p| p.kind),
                    Some(DetailStatePlaceholderKind::Loading)
                ));
                assert_eq!(events_bg.lock().unwrap().len(), 1); // RequestVolumeRefresh

                // Clicking disabled Copy and Refresh must emit NOTHING.
                click_rect_center(&tx, copy_rect);
                click_rect_center(&tx, refresh_rect);
                inspect_ctrl(&tx, |_| ());
                assert_eq!(events_bg.lock().unwrap().len(), 1);

                // 2. Transition -> Ready(inv_v1 with partial_degradation_note).
                let inv_v1 = sample_inventory("AMD Ryzen 7 7800X3D", Some("SMBIOS 部分降级"));
                inv_writer.set(InventoryState::Ready(inv_v1.clone()));
                h.notify_inventory();

                let s2 = inspect_ctrl(&tx, |c| c.detail_scene().unwrap().clone());
                assert_eq!(s2.layout.status_badge.label, "已缓存");
                assert!(s2.layout.copy_button.enabled);
                assert!(s2.layout.refresh_button.enabled);
                assert_eq!(s2.layout.state_placeholder, None);
                assert_eq!(s2.layout.banners.len(), 1);
                assert_eq!(s2.layout.banners[0].tone, DetailBannerTone::Warning);
                assert_eq!(
                    cpu_name_in_scene(&s2).as_deref(),
                    Some("AMD Ryzen 7 7800X3D")
                );

                // Click Copy -> emits CopyInventorySummary, zero extra Detail renders, zero local "已复制".
                let renders_before_copy = rendered_bg.lock().unwrap().len();
                click_rect_center(&tx, copy_rect);
                let s2_after_copy = inspect_ctrl(&tx, |c| c.detail_scene().unwrap().clone());
                assert_eq!(rendered_bg.lock().unwrap().len(), renders_before_copy);
                assert_scene_has_no_local_copied_notice(&s2_after_copy);
                assert_eq!(
                    events_bg.lock().unwrap().last(),
                    Some(&UiEvent::CopyInventorySummary)
                );

                // Click Refresh -> emits RequestInventoryRefresh.
                click_rect_center(&tx, refresh_rect);
                inspect_ctrl(&tx, |_| ());
                assert_eq!(
                    events_bg.lock().unwrap().last(),
                    Some(&UiEvent::RequestInventoryRefresh)
                );

                // 3. Transition -> Loading while retaining Displayed Inventory (inv_v1).
                inv_writer.set(InventoryState::Loading);
                h.notify_inventory();

                let s3 = inspect_ctrl(&tx, |c| c.detail_scene().unwrap().clone());
                assert_eq!(s3.layout.status_badge.label, "刷新中…");
                assert!(s3.layout.copy_button.enabled);
                assert!(!s3.layout.refresh_button.enabled);
                assert_eq!(s3.layout.state_placeholder, None);
                assert_eq!(
                    cpu_name_in_scene(&s3).as_deref(),
                    Some("AMD Ryzen 7 7800X3D")
                );
                assert_eq!(s3.layout.banners.len(), 1);
                assert_eq!(s3.layout.banners[0].tone, DetailBannerTone::Warning);

                // Copy still works while refreshing; Refresh is suppressed!
                let ev_count_before = events_bg.lock().unwrap().len();
                click_rect_center(&tx, copy_rect);
                click_rect_center(&tx, refresh_rect);
                inspect_ctrl(&tx, |_| ());
                {
                    let evs = events_bg.lock().unwrap();
                    assert_eq!(evs.len(), ev_count_before + 1);
                    assert_eq!(evs[ev_count_before], UiEvent::CopyInventorySummary);
                }

                // Close & reopen while still Loading -> Displayed Inventory MUST survive reopen!
                tx.send(ActionCmd::DetailKeyDown {
                    vkey: VK_ESCAPE_CODE,
                })
                .unwrap();
                assert!(!inspect_ctrl(&tx, |c| c.is_detail_open()));
                tx.send(ActionCmd::Menu(MenuCommand::OpenDetailView))
                    .unwrap();
                let s3_reopen = inspect_ctrl(&tx, |c| c.detail_scene().unwrap().clone());
                assert_eq!(s3_reopen.layout.status_badge.label, "刷新中…");
                assert_eq!(
                    cpu_name_in_scene(&s3_reopen).as_deref(),
                    Some("AMD Ryzen 7 7800X3D")
                );
                assert!(s3_reopen.layout.copy_button.enabled);
                assert!(!s3_reopen.layout.refresh_button.enabled);

                // 4. Transition -> Failed { cached: Some(inv_v1), reason }.
                inv_writer.set(InventoryState::Failed {
                    cached: Some(inv_v1),
                    reason: "WMI 响应超时".into(),
                });
                h.notify_inventory();

                let s4 = inspect_ctrl(&tx, |c| c.detail_scene().unwrap().clone());
                assert_eq!(s4.layout.status_badge.label, "刷新失败 · 显示缓存");
                assert!(s4.layout.copy_button.enabled);
                assert!(s4.layout.refresh_button.enabled);
                assert_eq!(s4.layout.state_placeholder, None);
                assert_eq!(s4.layout.banners.len(), 2);
                assert_eq!(s4.layout.banners[0].tone, DetailBannerTone::Danger);
                assert_eq!(s4.layout.banners[0].text, "WMI 响应超时");
                assert_eq!(s4.layout.banners[1].tone, DetailBannerTone::Warning);
                assert_eq!(
                    cpu_name_in_scene(&s4).as_deref(),
                    Some("AMD Ryzen 7 7800X3D")
                );

                // Both Copy and Refresh emit events in Failed { cached: Some }.
                let ev_count_s4 = events_bg.lock().unwrap().len();
                click_rect_center(&tx, copy_rect);
                click_rect_center(&tx, refresh_rect);
                inspect_ctrl(&tx, |_| ());
                {
                    let evs = events_bg.lock().unwrap();
                    assert_eq!(
                        &evs[ev_count_s4..],
                        &[
                            UiEvent::CopyInventorySummary,
                            UiEvent::RequestInventoryRefresh
                        ]
                    );
                }

                // 5. Transition -> Failed { cached: None, reason }.
                inv_writer.set(InventoryState::Failed {
                    cached: None,
                    reason: "访问被拒绝".into(),
                });
                h.notify_inventory();

                let s5 = inspect_ctrl(&tx, |c| c.detail_scene().unwrap().clone());
                assert_eq!(s5.layout.status_badge.label, "加载失败");
                assert!(!s5.layout.copy_button.enabled);
                assert!(s5.layout.refresh_button.enabled);
                assert!(s5.layout.banners.is_empty());
                let ph = s5
                    .layout
                    .state_placeholder
                    .as_ref()
                    .expect("Failed { cached: None } must show error page");
                assert_eq!(ph.kind, DetailStatePlaceholderKind::Error);
                assert_eq!(ph.detail.as_deref(), Some("访问被拒绝"));

                // Copy is suppressed; Refresh still emits RequestInventoryRefresh!
                let ev_count_s5 = events_bg.lock().unwrap().len();
                click_rect_center(&tx, copy_rect);
                click_rect_center(&tx, refresh_rect);
                inspect_ctrl(&tx, |_| ());
                {
                    let evs = events_bg.lock().unwrap();
                    assert_eq!(&evs[ev_count_s5..], &[UiEvent::RequestInventoryRefresh]);
                }

                h.request_exit();
            }));
        },
        move |ev| events_cb.lock().unwrap().push(ev),
    );
    worker.unwrap().join().unwrap();
    assert!(res.is_ok());
}

#[test]
fn render_pause_resume_preserves_displayed_inventory_when_slot_transitions_to_loading() {
    let (backend, _rendered) = ActionFakeBackend::new();
    let tx = backend.sender();
    let snapshot_slot = MutableSlot::new(None);
    let inv_v1 = sample_inventory("Intel Core i7-14700K", None);
    let inv_slot = MutableSlot::new(InventoryState::Ready(inv_v1));
    let inv_writer = Arc::clone(&inv_slot);

    let mut worker = None;
    let res = run_host_with_backend(
        backend,
        AppConfig::default(),
        AutostartStatus::Disabled,
        snapshot_slot,
        inv_slot,
        |handle| {
            let h = handle.clone();
            worker = Some(thread::spawn(move || {
                tx.send(ActionCmd::Menu(MenuCommand::OpenDetailView))
                    .unwrap();
                let open_scene = inspect_ctrl(&tx, |c| c.detail_scene().unwrap().clone());
                assert_eq!(open_scene.layout.status_badge.label, "已缓存");
                assert_eq!(
                    cpu_name_in_scene(&open_scene).as_deref(),
                    Some("Intel Core i7-14700K")
                );

                // Enter Render Pause, flip slot to Loading without wakeup, then resume.
                tx.send(ActionCmd::SessionLock(true)).unwrap();
                inv_writer.set(InventoryState::Loading);
                tx.send(ActionCmd::SessionLock(false)).unwrap();

                let resumed_scene = inspect_ctrl(&tx, |c| c.detail_scene().unwrap().clone());
                assert_eq!(resumed_scene.layout.status_badge.label, "刷新中…");
                assert_eq!(resumed_scene.layout.state_placeholder, None);
                assert_eq!(
                    cpu_name_in_scene(&resumed_scene).as_deref(),
                    Some("Intel Core i7-14700K")
                );
                assert!(resumed_scene.layout.copy_button.enabled);
                assert!(!resumed_scene.layout.refresh_button.enabled);

                h.request_exit();
            }));
        },
        |_| {},
    );
    worker.unwrap().join().unwrap();
    assert!(res.is_ok());
}
