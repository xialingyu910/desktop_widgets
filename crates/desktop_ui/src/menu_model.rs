use contracts::{AppConfig, AutostartStatus, UiEvent};

/// Snapshot of UI state needed to materialize the shared context menu.
#[derive(Clone, Debug, PartialEq)]
pub struct MenuState {
    pub config: AppConfig,
    pub autostart: AutostartStatus,
    pub compact_visible: bool,
}

/// Pure command emitted when a menu action item is invoked.
///
/// Designed to be extended by downstream slices (#44 display settings, #45 layer toggle,
/// #46 lock/reset placement, #47 click-through) without modifying Win32 menu plumbing.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum MenuCommand {
    ToggleCompactVisibility,
    OpenDetailView,
    ToggleLocked,
    ResetPositionToPrimary,
    ToggleAutostart,
    OpenLogsDir,
    Exit,
}

/// Declarative context menu tree materialized identically for tray and **Compact View** right-clicks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuEntry {
    Action {
        id: MenuCommand,
        label: String,
        checked: bool,
        enabled: bool,
    },
    #[allow(dead_code)]
    Submenu {
        label: String,
        children: Vec<MenuEntry>,
    },
    Separator,
}

/// UI-local side effect resulting from a menu command that does not emit a [`UiEvent`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuLocalAction {
    None,
    SetCompactVisible(bool),
    OpenDetailView,
    ResetPositionToPrimary,
}

/// Pure transition output returned by [`apply_menu_command`].
#[derive(Clone, Debug, PartialEq)]
pub struct MenuOutcome {
    pub new_config: Option<AppConfig>,
    pub events: Vec<UiEvent>,
    pub local_action: MenuLocalAction,
}

/// Builds the shared context menu tree for the current [`MenuState`].
pub fn build_menu(state: &MenuState) -> Vec<MenuEntry> {
    let visibility_label = if state.compact_visible {
        "隐藏 Compact View"
    } else {
        "显示 Compact View"
    };

    let (autostart_label, autostart_checked) = match state.autostart {
        AutostartStatus::Enabled => ("开机自启", true),
        AutostartStatus::Disabled => ("开机自启", false),
        AutostartStatus::DisabledBySystem => ("开机自启（已在系统设置中禁用）", false),
    };

    vec![
        MenuEntry::Action {
            id: MenuCommand::ToggleCompactVisibility,
            label: visibility_label.to_owned(),
            checked: false,
            enabled: true,
        },
        MenuEntry::Action {
            id: MenuCommand::OpenDetailView,
            label: "详细信息…".to_owned(),
            checked: false,
            enabled: true,
        },
        MenuEntry::Separator,
        MenuEntry::Action {
            id: MenuCommand::ToggleLocked,
            label: "锁定位置".to_owned(),
            checked: state.config.locked,
            enabled: true,
        },
        MenuEntry::Action {
            id: MenuCommand::ResetPositionToPrimary,
            label: "重置位置到主屏".to_owned(),
            checked: false,
            enabled: true,
        },
        MenuEntry::Separator,
        MenuEntry::Action {
            id: MenuCommand::ToggleAutostart,
            label: autostart_label.to_owned(),
            checked: autostart_checked,
            enabled: true,
        },
        MenuEntry::Action {
            id: MenuCommand::OpenLogsDir,
            label: "打开日志目录".to_owned(),
            checked: false,
            enabled: true,
        },
        MenuEntry::Separator,
        MenuEntry::Action {
            id: MenuCommand::Exit,
            label: "退出".to_owned(),
            checked: false,
            enabled: true,
        },
    ]
}

/// Reduces a [`MenuCommand`] against the current [`MenuState`] into config updates, outgoing
/// [`UiEvent`]s, and UI-local actions.
pub fn apply_menu_command(state: &MenuState, command: MenuCommand) -> MenuOutcome {
    match command {
        MenuCommand::ToggleCompactVisibility => MenuOutcome {
            new_config: None,
            events: Vec::new(),
            local_action: MenuLocalAction::SetCompactVisible(!state.compact_visible),
        },
        MenuCommand::OpenDetailView => MenuOutcome {
            new_config: None,
            events: Vec::new(),
            local_action: MenuLocalAction::OpenDetailView,
        },
        MenuCommand::ToggleLocked => {
            let mut next = state.config.clone();
            next.locked = !next.locked;
            MenuOutcome {
                new_config: Some(next.clone()),
                events: vec![UiEvent::ConfigChanged(next)],
                local_action: MenuLocalAction::None,
            }
        }
        MenuCommand::ResetPositionToPrimary => {
            // Part 1 handles reset locally (primary top-right 16 DIP) and clears saved anchor via
            // ConfigChanged; never emits UiEvent::ResetPositionToPrimary.
            let mut next = state.config.clone();
            next.display_anchor = None;
            MenuOutcome {
                new_config: Some(next.clone()),
                events: vec![UiEvent::ConfigChanged(next)],
                local_action: MenuLocalAction::ResetPositionToPrimary,
            }
        }
        MenuCommand::ToggleAutostart => {
            // Never optimistically flip autostart state; only request the desired target state.
            let target_enabled = !matches!(state.autostart, AutostartStatus::Enabled);
            MenuOutcome {
                new_config: None,
                events: vec![UiEvent::ToggleAutostart(target_enabled)],
                local_action: MenuLocalAction::None,
            }
        }
        MenuCommand::OpenLogsDir => MenuOutcome {
            new_config: None,
            events: vec![UiEvent::OpenLogsDir],
            local_action: MenuLocalAction::None,
        },
        MenuCommand::Exit => MenuOutcome {
            // Only signal ExitRequested; UI never tears down until `request_exit()` arrives.
            new_config: None,
            events: vec![UiEvent::ExitRequested],
            local_action: MenuLocalAction::None,
        },
    }
}
