#![cfg(feature = "test-support")]

use contracts::{AppConfig, AutostartStatus, UiEvent};
use desktop_ui::test_support::{
    MenuCommand, MenuEntry, MenuLocalAction, MenuOutcome, MenuState, apply_menu_command, build_menu,
};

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
    let state = MenuState {
        config: AppConfig::default(),
        autostart: AutostartStatus::Disabled,
        compact_visible: true,
    };

    let entries = build_menu(&state);
    assert_eq!(
        action_ids(&entries),
        vec![
            MenuCommand::ToggleCompactVisibility,
            MenuCommand::OpenDetailView,
            MenuCommand::ToggleLocked,
            MenuCommand::ResetPositionToPrimary,
            MenuCommand::ToggleAutostart,
            MenuCommand::OpenLogsDir,
            MenuCommand::Exit,
        ]
    );

    // Separators divide visibility/detail, placement controls, system actions, and exit.
    let separator_count = entries
        .iter()
        .filter(|e| matches!(e, MenuEntry::Separator))
        .count();
    assert_eq!(separator_count, 3);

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

    let (lock_label, lock_checked, lock_enabled) =
        find_action(&entries, MenuCommand::ToggleLocked);
    assert_eq!(lock_label, "锁定位置");
    assert!(!lock_checked);
    assert!(lock_enabled);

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
    let visible_state = MenuState {
        config: AppConfig::default(),
        autostart: AutostartStatus::Disabled,
        compact_visible: true,
    };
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
    let state = MenuState {
        config: AppConfig::default(),
        autostart: AutostartStatus::Disabled,
        compact_visible: true,
    };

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
    let disabled_state = MenuState {
        config: AppConfig::default(),
        autostart: AutostartStatus::Disabled,
        compact_visible: true,
    };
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
        config: AppConfig::default(),
        autostart: AutostartStatus::Enabled,
        compact_visible: true,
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
