use contracts::{
    AppConfig, AutostartStatus, GpuDescriptor, MetricVisibility, NicDescriptor, OpacityPreset,
    RefreshInterval, ThemeMode, UiEvent, WindowLayer,
};

/// One of the 5 toggleable live metric categories in **Compact View**.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MetricCategory {
    Cpu,
    Memory,
    Gpu,
    Disk,
    Network,
}

/// Snapshot of UI state needed to materialize the shared context menu.
#[derive(Clone, Debug, PartialEq)]
pub struct MenuState<'a> {
    pub config: AppConfig,
    pub autostart: AutostartStatus,
    pub compact_visible: bool,
    pub available_gpus: &'a [GpuDescriptor],
    pub available_nics: &'a [NicDescriptor],
}

/// Pure command emitted when a menu action item is invoked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuCommand {
    ToggleCompactVisibility,
    OpenDetailView,
    ToggleMetric(MetricCategory),
    SetRefreshInterval(RefreshInterval),
    SelectGpu(Option<String>),
    SelectNic(Option<String>),
    SetTheme(ThemeMode),
    SetOpacity(OpacityPreset),
    ToggleAlwaysOnTop,
    ToggleLocked,
    ToggleClickThrough,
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

impl MenuOutcome {
    fn noop() -> Self {
        Self {
            new_config: None,
            events: Vec::new(),
            local_action: MenuLocalAction::None,
        }
    }

    fn config_changed(next: AppConfig) -> Self {
        Self {
            new_config: Some(next.clone()),
            events: vec![UiEvent::ConfigChanged(next)],
            local_action: MenuLocalAction::None,
        }
    }
}

fn count_visible_categories(vis: &MetricVisibility) -> usize {
    [vis.cpu, vis.memory, vis.gpu, vis.disk, vis.network]
        .into_iter()
        .filter(|&visible| visible)
        .count()
}

fn metric_is_visible(vis: &MetricVisibility, category: MetricCategory) -> bool {
    match category {
        MetricCategory::Cpu => vis.cpu,
        MetricCategory::Memory => vis.memory,
        MetricCategory::Gpu => vis.gpu,
        MetricCategory::Disk => vis.disk,
        MetricCategory::Network => vis.network,
    }
}

fn set_metric_visible(vis: &mut MetricVisibility, category: MetricCategory, visible: bool) {
    match category {
        MetricCategory::Cpu => vis.cpu = visible,
        MetricCategory::Memory => vis.memory = visible,
        MetricCategory::Gpu => vis.gpu = visible,
        MetricCategory::Disk => vis.disk = visible,
        MetricCategory::Network => vis.network = visible,
    }
}

fn build_metrics_submenu(vis: &MetricVisibility) -> MenuEntry {
    let visible_count = count_visible_categories(vis);
    let items = [
        (MetricCategory::Cpu, "CPU"),
        (MetricCategory::Memory, "内存"),
        (MetricCategory::Gpu, "GPU"),
        (MetricCategory::Disk, "磁盘"),
        (MetricCategory::Network, "网络"),
    ];
    let children = items
        .into_iter()
        .map(|(cat, label)| {
            let checked = metric_is_visible(vis, cat);
            // Never allow the user to hide the last remaining visible category.
            let enabled = !(checked && visible_count <= 1);
            MenuEntry::Action {
                id: MenuCommand::ToggleMetric(cat),
                label: label.to_owned(),
                checked,
                enabled,
            }
        })
        .collect();
    MenuEntry::Submenu {
        label: "指标".to_owned(),
        children,
    }
}

fn build_refresh_submenu(current: RefreshInterval) -> MenuEntry {
    let options = [
        (RefreshInterval::OneSec, "1 秒"),
        (RefreshInterval::TwoSec, "2 秒"),
        (RefreshInterval::FiveSec, "5 秒"),
    ];
    let children = options
        .into_iter()
        .map(|(interval, label)| MenuEntry::Action {
            id: MenuCommand::SetRefreshInterval(interval),
            label: label.to_owned(),
            checked: current == interval,
            enabled: true,
        })
        .collect();
    MenuEntry::Submenu {
        label: "刷新间隔".to_owned(),
        children,
    }
}

fn build_gpu_submenu(selected: Option<&str>, available_gpus: &[GpuDescriptor]) -> MenuEntry {
    let mut children = Vec::with_capacity(1 + available_gpus.len());
    children.push(MenuEntry::Action {
        id: MenuCommand::SelectGpu(None),
        label: "自动".to_owned(),
        checked: selected.is_none(),
        enabled: true,
    });
    for gpu in available_gpus {
        let label = if gpu.name.is_empty() {
            gpu.id.clone()
        } else {
            gpu.name.clone()
        };
        children.push(MenuEntry::Action {
            id: MenuCommand::SelectGpu(Some(gpu.id.clone())),
            label,
            checked: selected == Some(gpu.id.as_str()),
            enabled: true,
        });
    }
    MenuEntry::Submenu {
        label: "GPU".to_owned(),
        children,
    }
}

fn build_nic_submenu(selected: Option<&str>, available_nics: &[NicDescriptor]) -> MenuEntry {
    let mut children = Vec::with_capacity(1 + available_nics.len());
    children.push(MenuEntry::Action {
        id: MenuCommand::SelectNic(None),
        label: "自动聚合".to_owned(),
        checked: selected.is_none(),
        enabled: true,
    });
    for nic in available_nics {
        let label = if nic.name.is_empty() {
            nic.id.clone()
        } else {
            nic.name.clone()
        };
        children.push(MenuEntry::Action {
            id: MenuCommand::SelectNic(Some(nic.id.clone())),
            label,
            checked: selected == Some(nic.id.as_str()),
            enabled: true,
        });
    }
    MenuEntry::Submenu {
        label: "网卡".to_owned(),
        children,
    }
}

fn build_theme_submenu(current: ThemeMode) -> MenuEntry {
    let options = [
        (ThemeMode::System, "跟随系统"),
        (ThemeMode::Dark, "深色"),
        (ThemeMode::Light, "浅色"),
    ];
    let children = options
        .into_iter()
        .map(|(mode, label)| MenuEntry::Action {
            id: MenuCommand::SetTheme(mode),
            label: label.to_owned(),
            checked: current == mode,
            enabled: true,
        })
        .collect();
    MenuEntry::Submenu {
        label: "主题".to_owned(),
        children,
    }
}

fn build_opacity_submenu(current: OpacityPreset) -> MenuEntry {
    let options = [
        (OpacityPreset::Opaque100, "100%"),
        (OpacityPreset::Alpha85, "85%"),
        (OpacityPreset::Alpha70, "70%"),
        (OpacityPreset::Alpha50, "50%"),
        (OpacityPreset::Alpha30, "30%"),
    ];
    let children = options
        .into_iter()
        .map(|(preset, label)| MenuEntry::Action {
            id: MenuCommand::SetOpacity(preset),
            label: label.to_owned(),
            checked: current == preset,
            enabled: true,
        })
        .collect();
    MenuEntry::Submenu {
        label: "背景不透明度".to_owned(),
        children,
    }
}

/// Builds the shared context menu tree for the current [`MenuState`].
pub fn build_menu(state: &MenuState<'_>) -> Vec<MenuEntry> {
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
        build_metrics_submenu(&state.config.visible_metrics),
        build_refresh_submenu(state.config.refresh_interval),
        build_gpu_submenu(
            state.config.selection.gpu_id.as_deref(),
            state.available_gpus,
        ),
        build_nic_submenu(
            state.config.selection.nic_id.as_deref(),
            state.available_nics,
        ),
        build_theme_submenu(state.config.theme),
        build_opacity_submenu(state.config.opacity),
        MenuEntry::Separator,
        MenuEntry::Action {
            id: MenuCommand::ToggleAlwaysOnTop,
            label: "始终置顶".to_owned(),
            checked: state.config.window_layer == WindowLayer::AlwaysOnTop,
            enabled: true,
        },
        MenuEntry::Action {
            id: MenuCommand::ToggleLocked,
            label: "锁定位置".to_owned(),
            checked: state.config.locked,
            enabled: true,
        },
        MenuEntry::Action {
            id: MenuCommand::ToggleClickThrough,
            label: "点击穿透（仅 Compact）".to_owned(),
            checked: state.config.click_through,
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
pub fn apply_menu_command(state: &MenuState<'_>, command: MenuCommand) -> MenuOutcome {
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
        MenuCommand::ToggleMetric(category) => {
            let currently_visible = metric_is_visible(&state.config.visible_metrics, category);
            if currently_visible && count_visible_categories(&state.config.visible_metrics) <= 1 {
                return MenuOutcome::noop();
            }
            let mut next = state.config.clone();
            set_metric_visible(&mut next.visible_metrics, category, !currently_visible);
            MenuOutcome::config_changed(next)
        }
        MenuCommand::SetRefreshInterval(interval) => {
            if state.config.refresh_interval == interval {
                return MenuOutcome::noop();
            }
            let mut next = state.config.clone();
            next.refresh_interval = interval;
            MenuOutcome::config_changed(next)
        }
        MenuCommand::SelectGpu(gpu_id) => {
            if state.config.selection.gpu_id == gpu_id {
                return MenuOutcome::noop();
            }
            let mut next = state.config.clone();
            next.selection.gpu_id = gpu_id;
            MenuOutcome::config_changed(next)
        }
        MenuCommand::SelectNic(nic_id) => {
            if state.config.selection.nic_id == nic_id {
                return MenuOutcome::noop();
            }
            let mut next = state.config.clone();
            next.selection.nic_id = nic_id;
            MenuOutcome::config_changed(next)
        }
        MenuCommand::SetTheme(theme) => {
            if state.config.theme == theme {
                return MenuOutcome::noop();
            }
            let mut next = state.config.clone();
            next.theme = theme;
            MenuOutcome::config_changed(next)
        }
        MenuCommand::SetOpacity(opacity) => {
            if state.config.opacity == opacity {
                return MenuOutcome::noop();
            }
            let mut next = state.config.clone();
            next.opacity = opacity;
            MenuOutcome::config_changed(next)
        }
        MenuCommand::ToggleAlwaysOnTop => {
            let mut next = state.config.clone();
            next.window_layer = match next.window_layer {
                WindowLayer::Desktop => WindowLayer::AlwaysOnTop,
                WindowLayer::AlwaysOnTop => WindowLayer::Desktop,
            };
            MenuOutcome::config_changed(next)
        }
        MenuCommand::ToggleLocked => {
            let mut next = state.config.clone();
            next.locked = !next.locked;
            MenuOutcome::config_changed(next)
        }
        MenuCommand::ToggleClickThrough => {
            let mut next = state.config.clone();
            next.click_through = !next.click_through;
            MenuOutcome::config_changed(next)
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
