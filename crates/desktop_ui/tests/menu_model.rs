#![cfg(feature = "test-support")]

use contracts::{
    AppConfig, AutostartStatus, GpuDescriptor, MetricVisibility, MetricsSelection, NicDescriptor,
    OpacityPreset, RefreshInterval, ThemeMode, UiEvent,
};
use desktop_ui::test_support::{
    MenuCommand, MenuEntry, MenuLocalAction, MenuOutcome, MenuState, MetricCategory,
    apply_menu_command, build_menu,
};

fn default_menu_state<'a>() -> MenuState<'a> {
    MenuState {
        config: AppConfig::default(),
        autostart: AutostartStatus::Disabled,
        compact_visible: true,
        available_gpus: &[],
        available_nics: &[],
    }
}

fn find_submenu<'a>(entries: &'a [MenuEntry], target_label: &str) -> &'a [MenuEntry] {
    for entry in entries {
        if let MenuEntry::Submenu { label, children } = entry
            && label == target_label
        {
            return children.as_slice();
        }
    }
    panic!("submenu {target_label:?} not found in {entries:?}");
}

fn submenu_labels(entries: &[MenuEntry]) -> Vec<&str> {
    entries
        .iter()
        .filter_map(|e| match e {
            MenuEntry::Submenu { label, .. } => Some(label.as_str()),
            MenuEntry::Action { .. } | MenuEntry::Separator => None,
        })
        .collect()
}

fn find_action(entries: &[MenuEntry], target: MenuCommand) -> (&str, bool, bool) {
    for entry in entries {
        if let MenuEntry::Action {
            id,
            label,
            checked,
            enabled,
        } = entry
            && *id == target
        {
            return (label.as_str(), *checked, *enabled);
        }
    }
    panic!("menu entry for {target:?} not found in {entries:?}");
}

fn action_ids(entries: &[MenuEntry]) -> Vec<MenuCommand> {
    entries
        .iter()
        .filter_map(|e| match e {
            MenuEntry::Action { id, .. } => Some(id.clone()),
            MenuEntry::Submenu { .. } | MenuEntry::Separator => None,
        })
        .collect()
}

#[test]
fn menu_contains_shared_items_in_expected_order() {
    let state = default_menu_state();

    let entries = build_menu(&state);
    assert_eq!(
        action_ids(&entries),
        vec![
            MenuCommand::ToggleCompactVisibility,
            MenuCommand::OpenDetailView,
            MenuCommand::ToggleAlwaysOnTop,
            MenuCommand::ToggleLocked,
            MenuCommand::ToggleClickThrough,
            MenuCommand::ResetPositionToPrimary,
            MenuCommand::ToggleAutostart,
            MenuCommand::OpenLogsDir,
            MenuCommand::Exit,
        ]
    );
    assert_eq!(
        submenu_labels(&entries),
        vec!["指标", "刷新间隔", "GPU", "网卡", "主题", "背景不透明度"]
    );

    // Separators divide visibility/detail, display settings, placement controls, system actions, and exit.
    let separator_count = entries
        .iter()
        .filter(|e| matches!(e, MenuEntry::Separator))
        .count();
    assert_eq!(separator_count, 4);

    let (vis_label, vis_checked, vis_enabled) =
        find_action(&entries, MenuCommand::ToggleCompactVisibility);
    assert_eq!(vis_label, "隐藏 Compact View");
    assert!(!vis_checked);
    assert!(vis_enabled);

    let (detail_label, detail_checked, detail_enabled) =
        find_action(&entries, MenuCommand::OpenDetailView);
    assert_eq!(detail_label, "详细信息…");
    assert!(!detail_checked);
    assert!(detail_enabled);

    let (top_label, top_checked, top_enabled) =
        find_action(&entries, MenuCommand::ToggleAlwaysOnTop);
    assert_eq!(top_label, "始终置顶");
    assert!(!top_checked);
    assert!(top_enabled);

    let (lock_label, lock_checked, lock_enabled) = find_action(&entries, MenuCommand::ToggleLocked);
    assert_eq!(lock_label, "锁定位置");
    assert!(!lock_checked);
    assert!(lock_enabled);

    let (ct_label, ct_checked, ct_enabled) = find_action(&entries, MenuCommand::ToggleClickThrough);
    assert_eq!(ct_label, "点击穿透（仅 Compact）");
    assert!(!ct_checked);
    assert!(ct_enabled);

    let (reset_label, reset_checked, reset_enabled) =
        find_action(&entries, MenuCommand::ResetPositionToPrimary);
    assert_eq!(reset_label, "重置位置到主屏");
    assert!(!reset_checked);
    assert!(reset_enabled);

    let (logs_label, logs_checked, logs_enabled) = find_action(&entries, MenuCommand::OpenLogsDir);
    assert_eq!(logs_label, "打开日志目录");
    assert!(!logs_checked);
    assert!(logs_enabled);

    let (exit_label, exit_checked, exit_enabled) = find_action(&entries, MenuCommand::Exit);
    assert_eq!(exit_label, "退出");
    assert!(!exit_checked);
    assert!(exit_enabled);
}

#[test]
fn compact_visibility_menu_item_toggles_label_and_does_not_persist_config() {
    let visible_state = default_menu_state();
    let hidden_state = MenuState {
        compact_visible: false,
        ..visible_state.clone()
    };

    let visible_entries = build_menu(&visible_state);
    assert_eq!(
        find_action(&visible_entries, MenuCommand::ToggleCompactVisibility).0,
        "隐藏 Compact View"
    );

    let hidden_entries = build_menu(&hidden_state);
    assert_eq!(
        find_action(&hidden_entries, MenuCommand::ToggleCompactVisibility).0,
        "显示 Compact View"
    );

    let hide_outcome = apply_menu_command(&visible_state, MenuCommand::ToggleCompactVisibility);
    assert_eq!(
        hide_outcome,
        MenuOutcome {
            new_config: None,
            events: Vec::new(),
            local_action: MenuLocalAction::SetCompactVisible(false),
        }
    );

    let show_outcome = apply_menu_command(&hidden_state, MenuCommand::ToggleCompactVisibility);
    assert_eq!(
        show_outcome,
        MenuOutcome {
            new_config: None,
            events: Vec::new(),
            local_action: MenuLocalAction::SetCompactVisible(true),
        }
    );
}

#[test]
fn detail_view_item_is_a_part1_local_hook_with_no_events_or_config_changes() {
    let state = default_menu_state();

    let outcome = apply_menu_command(&state, MenuCommand::OpenDetailView);
    assert_eq!(
        outcome,
        MenuOutcome {
            new_config: None,
            events: Vec::new(),
            local_action: MenuLocalAction::OpenDetailView,
        }
    );
}

#[test]
fn autostart_reflects_exact_status_and_emits_toggle_without_optimistic_flip() {
    // 1. Disabled -> unchecked "开机自启", click emits ToggleAutostart(true).
    let disabled_state = default_menu_state();
    let entries = build_menu(&disabled_state);
    assert_eq!(
        find_action(&entries, MenuCommand::ToggleAutostart),
        ("开机自启", false, true)
    );
    assert_eq!(
        apply_menu_command(&disabled_state, MenuCommand::ToggleAutostart),
        MenuOutcome {
            new_config: None,
            events: vec![UiEvent::ToggleAutostart(true)],
            local_action: MenuLocalAction::None,
        }
    );
    // Rebuilding menu from unchanged state stays unchecked (no optimistic mutation).
    assert!(!find_action(&build_menu(&disabled_state), MenuCommand::ToggleAutostart).1);

    // 2. Enabled -> checked "开机自启", click emits ToggleAutostart(false).
    let enabled_state = MenuState {
        autostart: AutostartStatus::Enabled,
        ..disabled_state.clone()
    };
    let entries = build_menu(&enabled_state);
    assert_eq!(
        find_action(&entries, MenuCommand::ToggleAutostart),
        ("开机自启", true, true)
    );
    assert_eq!(
        apply_menu_command(&enabled_state, MenuCommand::ToggleAutostart),
        MenuOutcome {
            new_config: None,
            events: vec![UiEvent::ToggleAutostart(false)],
            local_action: MenuLocalAction::None,
        }
    );

    // 3. DisabledBySystem -> unchecked with explicit system-disabled label, still clickable -> ToggleAutostart(true).
    let sys_disabled_state = MenuState {
        autostart: AutostartStatus::DisabledBySystem,
        ..disabled_state
    };
    let entries = build_menu(&sys_disabled_state);
    assert_eq!(
        find_action(&entries, MenuCommand::ToggleAutostart),
        ("开机自启（已在系统设置中禁用）", false, true)
    );
    assert_eq!(
        apply_menu_command(&sys_disabled_state, MenuCommand::ToggleAutostart),
        MenuOutcome {
            new_config: None,
            events: vec![UiEvent::ToggleAutostart(true)],
            local_action: MenuLocalAction::None,
        }
    );
}

#[test]
fn open_logs_dir_and_exit_emit_only_declared_events_without_local_teardown() {
    let state = MenuState {
        autostart: AutostartStatus::Enabled,
        ..default_menu_state()
    };

    assert_eq!(
        apply_menu_command(&state, MenuCommand::OpenLogsDir),
        MenuOutcome {
            new_config: None,
            events: vec![UiEvent::OpenLogsDir],
            local_action: MenuLocalAction::None,
        }
    );

    // Clicking "退出" ONLY emits ExitRequested; UI does NOT self-destroy until request_exit().
    assert_eq!(
        apply_menu_command(&state, MenuCommand::Exit),
        MenuOutcome {
            new_config: None,
            events: vec![UiEvent::ExitRequested],
            local_action: MenuLocalAction::None,
        }
    );
}

#[test]
fn menu_entry_supports_nested_submenus_for_downstream_slices() {
    let submenu = MenuEntry::Submenu {
        label: "外观".into(),
        children: vec![
            MenuEntry::Action {
                id: MenuCommand::OpenDetailView,
                label: "示例".into(),
                checked: true,
                enabled: true,
            },
            MenuEntry::Separator,
        ],
    };

    match submenu {
        MenuEntry::Submenu { label, children } => {
            assert_eq!(label, "外观");
            assert_eq!(children.len(), 2);
        }
        other => panic!("expected Submenu, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// #44 Display Settings Submenus & Reducer Invariants
// ---------------------------------------------------------------------------

#[test]
fn metrics_submenu_disables_last_visible_category_and_rejects_disabling_it() {
    // All 5 visible -> every category is checked and enabled.
    let all_visible = default_menu_state();
    let entries = build_menu(&all_visible);
    let metrics = find_submenu(&entries, "指标");
    assert_eq!(
        action_ids(metrics),
        vec![
            MenuCommand::ToggleMetric(MetricCategory::Cpu),
            MenuCommand::ToggleMetric(MetricCategory::Memory),
            MenuCommand::ToggleMetric(MetricCategory::Gpu),
            MenuCommand::ToggleMetric(MetricCategory::Disk),
            MenuCommand::ToggleMetric(MetricCategory::Network),
        ]
    );
    assert_eq!(
        find_action(metrics, MenuCommand::ToggleMetric(MetricCategory::Cpu)),
        ("CPU", true, true)
    );
    assert_eq!(
        find_action(metrics, MenuCommand::ToggleMetric(MetricCategory::Memory)),
        ("内存", true, true)
    );
    assert_eq!(
        find_action(metrics, MenuCommand::ToggleMetric(MetricCategory::Gpu)),
        ("GPU", true, true)
    );
    assert_eq!(
        find_action(metrics, MenuCommand::ToggleMetric(MetricCategory::Disk)),
        ("磁盘", true, true)
    );
    assert_eq!(
        find_action(metrics, MenuCommand::ToggleMetric(MetricCategory::Network)),
        ("网络", true, true)
    );

    // Toggling off GPU updates visible_metrics.gpu and emits exactly one full ConfigChanged.
    let toggle_gpu =
        apply_menu_command(&all_visible, MenuCommand::ToggleMetric(MetricCategory::Gpu));
    let mut expected_no_gpu = all_visible.config.clone();
    expected_no_gpu.visible_metrics.gpu = false;
    assert_eq!(
        toggle_gpu,
        MenuOutcome {
            new_config: Some(expected_no_gpu.clone()),
            events: vec![UiEvent::ConfigChanged(expected_no_gpu)],
            local_action: MenuLocalAction::None,
        }
    );

    // For EVERY single category when it is the sole remaining visible category:
    // - Its menu item is checked=true and enabled=false.
    // - The other 4 categories are checked=false and enabled=true.
    // - Defensively invoking ToggleMetric(last) is a pure no-op (0 events, no config mutation).
    // - Enabling another category succeeds and emits 1 ConfigChanged.
    let single_cases = [
        (
            MetricCategory::Cpu,
            MetricVisibility {
                cpu: true,
                memory: false,
                gpu: false,
                disk: false,
                network: false,
            },
        ),
        (
            MetricCategory::Memory,
            MetricVisibility {
                cpu: false,
                memory: true,
                gpu: false,
                disk: false,
                network: false,
            },
        ),
        (
            MetricCategory::Gpu,
            MetricVisibility {
                cpu: false,
                memory: false,
                gpu: true,
                disk: false,
                network: false,
            },
        ),
        (
            MetricCategory::Disk,
            MetricVisibility {
                cpu: false,
                memory: false,
                gpu: false,
                disk: true,
                network: false,
            },
        ),
        (
            MetricCategory::Network,
            MetricVisibility {
                cpu: false,
                memory: false,
                gpu: false,
                disk: false,
                network: true,
            },
        ),
    ];

    for (sole_cat, vis) in single_cases {
        let state = MenuState {
            config: AppConfig {
                visible_metrics: vis,
                ..AppConfig::default()
            },
            ..default_menu_state()
        };
        let entries = build_menu(&state);
        let metrics = find_submenu(&entries, "指标");

        for cat in [
            MetricCategory::Cpu,
            MetricCategory::Memory,
            MetricCategory::Gpu,
            MetricCategory::Disk,
            MetricCategory::Network,
        ] {
            let (_, checked, enabled) = find_action(metrics, MenuCommand::ToggleMetric(cat));
            if cat == sole_cat {
                assert!(checked, "{cat:?} should be checked");
                assert!(!enabled, "last visible category {cat:?} must be disabled");
            } else {
                assert!(!checked, "{cat:?} should be unchecked");
                assert!(enabled, "hidden category {cat:?} must remain enabled");
            }
        }

        // Defensively rejecting turning off the sole remaining visible category.
        assert_eq!(
            apply_menu_command(&state, MenuCommand::ToggleMetric(sole_cat)),
            MenuOutcome {
                new_config: None,
                events: Vec::new(),
                local_action: MenuLocalAction::None,
            }
        );

        // Turning another category back on works and emits 1 ConfigChanged.
        let other = if sole_cat == MetricCategory::Cpu {
            MetricCategory::Memory
        } else {
            MetricCategory::Cpu
        };
        let reenable = apply_menu_command(&state, MenuCommand::ToggleMetric(other));
        assert_eq!(reenable.events.len(), 1);
        assert!(reenable.new_config.is_some());
    }
}

#[test]
fn refresh_interval_submenu_switches_and_treats_same_selection_as_noop() {
    let state = default_menu_state();
    let entries = build_menu(&state);
    let refresh = find_submenu(&entries, "刷新间隔");

    assert_eq!(
        action_ids(refresh),
        vec![
            MenuCommand::SetRefreshInterval(RefreshInterval::OneSec),
            MenuCommand::SetRefreshInterval(RefreshInterval::TwoSec),
            MenuCommand::SetRefreshInterval(RefreshInterval::FiveSec),
        ]
    );
    assert_eq!(
        find_action(
            refresh,
            MenuCommand::SetRefreshInterval(RefreshInterval::OneSec)
        ),
        ("1 秒", true, true)
    );
    assert_eq!(
        find_action(
            refresh,
            MenuCommand::SetRefreshInterval(RefreshInterval::TwoSec)
        ),
        ("2 秒", false, true)
    );
    assert_eq!(
        find_action(
            refresh,
            MenuCommand::SetRefreshInterval(RefreshInterval::FiveSec)
        ),
        ("5 秒", false, true)
    );

    // Same interval -> no-op.
    assert_eq!(
        apply_menu_command(
            &state,
            MenuCommand::SetRefreshInterval(RefreshInterval::OneSec)
        ),
        MenuOutcome {
            new_config: None,
            events: Vec::new(),
            local_action: MenuLocalAction::None,
        }
    );

    // Changing to 5s -> updates config and emits exactly 1 ConfigChanged.
    let outcome = apply_menu_command(
        &state,
        MenuCommand::SetRefreshInterval(RefreshInterval::FiveSec),
    );
    let mut expected = state.config.clone();
    expected.refresh_interval = RefreshInterval::FiveSec;
    assert_eq!(
        outcome,
        MenuOutcome {
            new_config: Some(expected.clone()),
            events: vec![UiEvent::ConfigChanged(expected)],
            local_action: MenuLocalAction::None,
        }
    );
}

#[test]
fn gpu_and_nic_submenus_show_only_auto_before_first_snapshot_and_list_devices_after() {
    // 1. Before first snapshot (empty slices): only "自动" / "自动聚合" shown and checked.
    let empty_state = default_menu_state();
    let entries = build_menu(&empty_state);
    let gpu_menu = find_submenu(&entries, "GPU");
    let nic_menu = find_submenu(&entries, "网卡");

    assert_eq!(gpu_menu.len(), 1);
    assert_eq!(
        find_action(gpu_menu, MenuCommand::SelectGpu(None)),
        ("自动", true, true)
    );
    assert_eq!(nic_menu.len(), 1);
    assert_eq!(
        find_action(nic_menu, MenuCommand::SelectNic(None)),
        ("自动聚合", true, true)
    );

    // Clicking Auto when already None is a no-op.
    assert_eq!(
        apply_menu_command(&empty_state, MenuCommand::SelectGpu(None)),
        MenuOutcome {
            new_config: None,
            events: Vec::new(),
            local_action: MenuLocalAction::None,
        }
    );
    assert_eq!(
        apply_menu_command(&empty_state, MenuCommand::SelectNic(None)),
        MenuOutcome {
            new_config: None,
            events: Vec::new(),
            local_action: MenuLocalAction::None,
        }
    );

    // 2. Populated GPU/NIC lists from latest snapshot.
    let gpus = vec![
        GpuDescriptor {
            id: "gpu-rtx".into(),
            name: "NVIDIA GeForce RTX 4070".into(),
            is_discrete: true,
        },
        GpuDescriptor {
            id: "gpu-igpu".into(),
            name: "Intel UHD Graphics".into(),
            is_discrete: false,
        },
    ];
    let nics = vec![
        NicDescriptor {
            id: "nic-eth".into(),
            name: "Realtek Gaming 2.5GbE".into(),
            is_active: true,
        },
        NicDescriptor {
            id: "nic-wifi".into(),
            name: "Intel Wi-Fi 6E AX211".into(),
            is_active: true,
        },
    ];

    let populated_state = MenuState {
        available_gpus: &gpus,
        available_nics: &nics,
        ..default_menu_state()
    };
    let entries = build_menu(&populated_state);
    let gpu_menu = find_submenu(&entries, "GPU");
    let nic_menu = find_submenu(&entries, "网卡");

    assert_eq!(
        action_ids(gpu_menu),
        vec![
            MenuCommand::SelectGpu(None),
            MenuCommand::SelectGpu(Some("gpu-rtx".into())),
            MenuCommand::SelectGpu(Some("gpu-igpu".into())),
        ]
    );
    assert_eq!(
        find_action(gpu_menu, MenuCommand::SelectGpu(Some("gpu-rtx".into()))),
        ("NVIDIA GeForce RTX 4070", false, true)
    );
    assert_eq!(
        action_ids(nic_menu),
        vec![
            MenuCommand::SelectNic(None),
            MenuCommand::SelectNic(Some("nic-eth".into())),
            MenuCommand::SelectNic(Some("nic-wifi".into())),
        ]
    );
    assert_eq!(
        find_action(nic_menu, MenuCommand::SelectNic(Some("nic-wifi".into()))),
        ("Intel Wi-Fi 6E AX211", false, true)
    );

    // Selecting specific GPU writes selection.gpu_id and emits 1 ConfigChanged.
    let pick_gpu = apply_menu_command(
        &populated_state,
        MenuCommand::SelectGpu(Some("gpu-rtx".into())),
    );
    let mut expected_gpu = populated_state.config.clone();
    expected_gpu.selection.gpu_id = Some("gpu-rtx".into());
    assert_eq!(
        pick_gpu,
        MenuOutcome {
            new_config: Some(expected_gpu.clone()),
            events: vec![UiEvent::ConfigChanged(expected_gpu.clone())],
            local_action: MenuLocalAction::None,
        }
    );

    // Selecting specific NIC writes selection.nic_id and emits 1 ConfigChanged.
    let with_gpu_state = MenuState {
        config: expected_gpu,
        available_gpus: &gpus,
        available_nics: &nics,
        ..default_menu_state()
    };
    let pick_nic = apply_menu_command(
        &with_gpu_state,
        MenuCommand::SelectNic(Some("nic-wifi".into())),
    );
    let mut expected_both = with_gpu_state.config.clone();
    expected_both.selection.nic_id = Some("nic-wifi".into());
    assert_eq!(
        pick_nic,
        MenuOutcome {
            new_config: Some(expected_both.clone()),
            events: vec![UiEvent::ConfigChanged(expected_both.clone())],
            local_action: MenuLocalAction::None,
        }
    );

    // Rebuilding menu marks the selected GPU & NIC checked and Auto unchecked.
    let selected_state = MenuState {
        config: expected_both,
        available_gpus: &gpus,
        available_nics: &nics,
        ..default_menu_state()
    };
    let entries = build_menu(&selected_state);
    let gpu_menu = find_submenu(&entries, "GPU");
    let nic_menu = find_submenu(&entries, "网卡");
    assert!(!find_action(gpu_menu, MenuCommand::SelectGpu(None)).1);
    assert!(find_action(gpu_menu, MenuCommand::SelectGpu(Some("gpu-rtx".into()))).1);
    assert!(!find_action(nic_menu, MenuCommand::SelectNic(None)).1);
    assert!(find_action(nic_menu, MenuCommand::SelectNic(Some("nic-wifi".into()))).1);

    // Re-selecting already-active GPU or NIC is a no-op.
    assert_eq!(
        apply_menu_command(
            &selected_state,
            MenuCommand::SelectGpu(Some("gpu-rtx".into()))
        ),
        MenuOutcome {
            new_config: None,
            events: Vec::new(),
            local_action: MenuLocalAction::None,
        }
    );
    assert_eq!(
        apply_menu_command(
            &selected_state,
            MenuCommand::SelectNic(Some("nic-wifi".into()))
        ),
        MenuOutcome {
            new_config: None,
            events: Vec::new(),
            local_action: MenuLocalAction::None,
        }
    );

    // Selecting "自动" / "自动聚合" writes None back to selection.gpu_id / nic_id.
    let reset_gpu = apply_menu_command(&selected_state, MenuCommand::SelectGpu(None));
    assert_eq!(
        reset_gpu.new_config.as_ref().unwrap().selection,
        MetricsSelection {
            gpu_id: None,
            nic_id: Some("nic-wifi".into()),
        }
    );
    assert_eq!(reset_gpu.events.len(), 1);

    let reset_nic = apply_menu_command(&selected_state, MenuCommand::SelectNic(None));
    assert_eq!(
        reset_nic.new_config.as_ref().unwrap().selection,
        MetricsSelection {
            gpu_id: Some("gpu-rtx".into()),
            nic_id: None,
        }
    );
    assert_eq!(reset_nic.events.len(), 1);
}

#[test]
fn theme_and_opacity_submenus_cover_all_presets_and_deduplicate_noop_clicks() {
    let state = default_menu_state();
    let entries = build_menu(&state);

    let theme_menu = find_submenu(&entries, "主题");
    assert_eq!(
        action_ids(theme_menu),
        vec![
            MenuCommand::SetTheme(ThemeMode::System),
            MenuCommand::SetTheme(ThemeMode::Dark),
            MenuCommand::SetTheme(ThemeMode::Light),
        ]
    );
    assert_eq!(
        find_action(theme_menu, MenuCommand::SetTheme(ThemeMode::System)),
        ("跟随系统", true, true)
    );
    assert_eq!(
        find_action(theme_menu, MenuCommand::SetTheme(ThemeMode::Dark)),
        ("深色", false, true)
    );
    assert_eq!(
        find_action(theme_menu, MenuCommand::SetTheme(ThemeMode::Light)),
        ("浅色", false, true)
    );

    let opacity_menu = find_submenu(&entries, "背景不透明度");
    assert_eq!(
        action_ids(opacity_menu),
        vec![
            MenuCommand::SetOpacity(OpacityPreset::Opaque100),
            MenuCommand::SetOpacity(OpacityPreset::Alpha85),
            MenuCommand::SetOpacity(OpacityPreset::Alpha70),
            MenuCommand::SetOpacity(OpacityPreset::Alpha50),
            MenuCommand::SetOpacity(OpacityPreset::Alpha30),
        ]
    );
    assert_eq!(
        find_action(
            opacity_menu,
            MenuCommand::SetOpacity(OpacityPreset::Opaque100)
        ),
        ("100%", false, true)
    );
    assert_eq!(
        find_action(
            opacity_menu,
            MenuCommand::SetOpacity(OpacityPreset::Alpha85)
        ),
        ("85%", true, true)
    );
    assert_eq!(
        find_action(
            opacity_menu,
            MenuCommand::SetOpacity(OpacityPreset::Alpha70)
        ),
        ("70%", false, true)
    );
    assert_eq!(
        find_action(
            opacity_menu,
            MenuCommand::SetOpacity(OpacityPreset::Alpha50)
        ),
        ("50%", false, true)
    );
    assert_eq!(
        find_action(
            opacity_menu,
            MenuCommand::SetOpacity(OpacityPreset::Alpha30)
        ),
        ("30%", false, true)
    );

    // Same theme / opacity -> no-op (0 events).
    assert_eq!(
        apply_menu_command(&state, MenuCommand::SetTheme(ThemeMode::System)),
        MenuOutcome {
            new_config: None,
            events: Vec::new(),
            local_action: MenuLocalAction::None,
        }
    );
    assert_eq!(
        apply_menu_command(&state, MenuCommand::SetOpacity(OpacityPreset::Alpha85)),
        MenuOutcome {
            new_config: None,
            events: Vec::new(),
            local_action: MenuLocalAction::None,
        }
    );

    // Switching theme -> 1 ConfigChanged with complete config.
    let light_outcome = apply_menu_command(&state, MenuCommand::SetTheme(ThemeMode::Light));
    let mut expected_light = state.config.clone();
    expected_light.theme = ThemeMode::Light;
    assert_eq!(
        light_outcome,
        MenuOutcome {
            new_config: Some(expected_light.clone()),
            events: vec![UiEvent::ConfigChanged(expected_light)],
            local_action: MenuLocalAction::None,
        }
    );

    // Switching opacity to 30% -> 1 ConfigChanged with complete config.
    let alpha30_outcome =
        apply_menu_command(&state, MenuCommand::SetOpacity(OpacityPreset::Alpha30));
    let mut expected_alpha30 = state.config.clone();
    expected_alpha30.opacity = OpacityPreset::Alpha30;
    assert_eq!(
        alpha30_outcome,
        MenuOutcome {
            new_config: Some(expected_alpha30.clone()),
            events: vec![UiEvent::ConfigChanged(expected_alpha30)],
            local_action: MenuLocalAction::None,
        }
    );
}

// ---------------------------------------------------------------------------
// #47 Click-Through Menu Item & Independence from Position Lock / Window Layer
// ---------------------------------------------------------------------------

#[test]
fn click_through_menu_item_toggles_only_click_through_and_is_independent_of_locked() {
    use contracts::WindowLayer;

    // Verify all 4 (locked, click_through) combinations and both window layers:
    // toggling click_through never mutates locked or window_layer,
    // and toggling locked never mutates click_through or window_layer.
    for window_layer in [WindowLayer::Desktop, WindowLayer::AlwaysOnTop] {
        for (locked, click_through) in [(false, false), (false, true), (true, false), (true, true)]
        {
            let state = MenuState {
                config: AppConfig {
                    locked,
                    click_through,
                    window_layer,
                    ..AppConfig::default()
                },
                ..default_menu_state()
            };

            let entries = build_menu(&state);
            assert_eq!(
                find_action(&entries, MenuCommand::ToggleClickThrough),
                ("点击穿透（仅 Compact）", click_through, true)
            );
            assert_eq!(
                find_action(&entries, MenuCommand::ToggleLocked),
                ("锁定位置", locked, true)
            );

            // ToggleClickThrough flips click_through ONLY and emits exactly 1 ConfigChanged.
            let ct_outcome = apply_menu_command(&state, MenuCommand::ToggleClickThrough);
            let mut expected_ct = state.config.clone();
            expected_ct.click_through = !click_through;
            assert_eq!(
                ct_outcome,
                MenuOutcome {
                    new_config: Some(expected_ct.clone()),
                    events: vec![UiEvent::ConfigChanged(expected_ct.clone())],
                    local_action: MenuLocalAction::None,
                }
            );
            assert_eq!(expected_ct.locked, locked);
            assert_eq!(expected_ct.window_layer, window_layer);

            // ToggleLocked flips locked ONLY and leaves click_through untouched.
            let lock_outcome = apply_menu_command(&state, MenuCommand::ToggleLocked);
            let mut expected_lock = state.config.clone();
            expected_lock.locked = !locked;
            assert_eq!(
                lock_outcome,
                MenuOutcome {
                    new_config: Some(expected_lock.clone()),
                    events: vec![UiEvent::ConfigChanged(expected_lock.clone())],
                    local_action: MenuLocalAction::None,
                }
            );
            assert_eq!(expected_lock.click_through, click_through);
            assert_eq!(expected_lock.window_layer, window_layer);
        }
    }
}
