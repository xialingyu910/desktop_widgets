use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use config::ConfigError;
use contracts::{AppConfig, AutostartStatus};

use crate::ports::{SettingsPort, UiNotifier};

/// Maximum time shutdown waits for pending config saves / autostart syncs to flush.
pub const SETTINGS_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(1);

const CONFIG_SAVE_FAILED_TITLE: &str = "配置保存失败";
const AUTOSTART_SYNC_FAILED_TITLE: &str = "开机自启设置失败";
const AUTOSTART_SYNC_FAILED_BODY: &str =
    "无法更新开机自启设置，已恢复为当前实际状态，详情请查看日志。";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SaveErrorKind {
    ReadOnlyPortable,
    Io,
    SchemaTooNew,
    Registry,
}

impl SaveErrorKind {
    fn from_error(err: &ConfigError) -> Self {
        match err {
            ConfigError::ReadOnlyPortable(_) => Self::ReadOnlyPortable,
            ConfigError::Io(_) => Self::Io,
            ConfigError::SchemaTooNew { .. } => Self::SchemaTooNew,
            ConfigError::Registry(_) => Self::Registry,
        }
    }

    fn notice_body(self) -> &'static str {
        match self {
            Self::ReadOnlyPortable => {
                "便携目录为只读，无法保存当前设置，更改仅在本次运行期间生效。"
            }
            Self::Io => "写入配置文件失败，当前设置已生效但未保存到磁盘，详情请查看日志。",
            Self::SchemaTooNew => "磁盘上的配置文件版本高于当前程序，未能保存当前设置。",
            Self::Registry => "保存配置时发生错误，详情请查看日志。",
        }
    }
}

struct SettingsMailbox {
    pending_config: Option<AppConfig>,
    pending_autostart: VecDeque<bool>,
    shutdown: bool,
    finished: bool,
}

struct SharedMailbox {
    state: Mutex<SettingsMailbox>,
    work_cvar: Condvar,
    done_cvar: Condvar,
}

impl SharedMailbox {
    fn new() -> Self {
        Self {
            state: Mutex::new(SettingsMailbox {
                pending_config: None,
                pending_autostart: VecDeque::new(),
                shutdown: false,
                finished: false,
            }),
            work_cvar: Condvar::new(),
            done_cvar: Condvar::new(),
        }
    }
}

enum SettingsWork {
    SaveConfig(AppConfig),
    ToggleAutostart(bool),
    Exit,
}

struct FinishGuard {
    shared: Arc<SharedMailbox>,
}

impl Drop for FinishGuard {
    fn drop(&mut self) {
        let mut guard = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        guard.finished = true;
        self.shared.done_cvar.notify_all();
    }
}

struct SettingsWorkerState {
    current_autostart: AutostartStatus,
    notified_save_errors: HashSet<SaveErrorKind>,
}

impl SettingsWorkerState {
    fn new(initial_autostart: AutostartStatus) -> Self {
        Self {
            current_autostart: initial_autostart,
            notified_save_errors: HashSet::new(),
        }
    }

    fn handle_save<P: SettingsPort, U: UiNotifier>(&mut self, cfg: &AppConfig, port: &P, ui: &U) {
        if let Err(err) = port.save(cfg) {
            let kind = SaveErrorKind::from_error(&err);
            match kind {
                SaveErrorKind::ReadOnlyPortable | SaveErrorKind::SchemaTooNew => {
                    log::warn!("failed to save config: {err}");
                }
                SaveErrorKind::Io | SaveErrorKind::Registry => {
                    log::error!("failed to save config: {err}");
                }
            }
            if self.notified_save_errors.insert(kind) {
                ui.show_tray_notice(CONFIG_SAVE_FAILED_TITLE, kind.notice_body());
            }
        }
    }

    fn handle_toggle_autostart<P: SettingsPort, U: UiNotifier>(
        &mut self,
        enabled: bool,
        port: &P,
        ui: &U,
    ) {
        match port.sync_autostart(enabled) {
            Ok(status) => {
                self.current_autostart = status;
                ui.notify_autostart(status);
            }
            Err(sync_err) => {
                log::error!("failed to toggle autostart (enabled={enabled}): {sync_err}");
                ui.show_tray_notice(AUTOSTART_SYNC_FAILED_TITLE, AUTOSTART_SYNC_FAILED_BODY);

                let fallback = match port.query_autostart() {
                    Ok(status) => {
                        self.current_autostart = status;
                        status
                    }
                    Err(query_err) => {
                        log::warn!(
                            "failed to query autostart after sync failure ({query_err}); reverting to {:?}",
                            self.current_autostart
                        );
                        self.current_autostart
                    }
                };
                ui.notify_autostart(fallback);
            }
        }
    }
}

fn next_work(shared: &SharedMailbox) -> SettingsWork {
    let mut guard = shared.state.lock().unwrap_or_else(|err| err.into_inner());
    loop {
        if let Some(cfg) = guard.pending_config.take() {
            return SettingsWork::SaveConfig(cfg);
        }
        if let Some(enabled) = guard.pending_autostart.pop_front() {
            return SettingsWork::ToggleAutostart(enabled);
        }
        if guard.shutdown {
            return SettingsWork::Exit;
        }
        guard = shared
            .work_cvar
            .wait(guard)
            .unwrap_or_else(|err| err.into_inner());
    }
}

fn run_settings_worker<P: SettingsPort, U: UiNotifier>(
    shared: Arc<SharedMailbox>,
    port: P,
    initial_autostart: AutostartStatus,
    ui: U,
) {
    let _finish_guard = FinishGuard {
        shared: Arc::clone(&shared),
    };
    let mut state = SettingsWorkerState::new(initial_autostart);

    loop {
        match next_work(&shared) {
            SettingsWork::SaveConfig(cfg) => state.handle_save(&cfg, &port, &ui),
            SettingsWork::ToggleAutostart(enabled) => {
                state.handle_toggle_autostart(enabled, &port, &ui);
            }
            SettingsWork::Exit => break,
        }
    }
}

/// Owns the dedicated settings persistence and autostart worker thread.
///
/// Pending configuration writes are stored in a single overwrite slot so bursts
/// of consecutive [`UiEvent::ConfigChanged`](contracts::UiEvent::ConfigChanged)
/// updates only persist the latest configuration.
pub struct SettingsWorkerHandle {
    shared: Arc<SharedMailbox>,
    join_handle: Option<JoinHandle<()>>,
}

impl SettingsWorkerHandle {
    pub fn spawn<P, U>(port: P, initial_autostart: AutostartStatus, ui: U) -> Self
    where
        P: SettingsPort,
        U: UiNotifier,
    {
        let shared = Arc::new(SharedMailbox::new());
        let worker_shared = Arc::clone(&shared);
        let join_handle = thread::Builder::new()
            .name("settings-worker".to_owned())
            .spawn(move || run_settings_worker(worker_shared, port, initial_autostart, ui))
            .expect("failed to spawn settings-worker thread");

        Self {
            shared,
            join_handle: Some(join_handle),
        }
    }

    /// Enqueues the latest configuration into the overwrite slot for off-UI-thread saving.
    pub fn save_config(&self, config: AppConfig) {
        let mut guard = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if guard.shutdown {
            return;
        }
        guard.pending_config = Some(config);
        self.shared.work_cvar.notify_one();
    }

    /// Enqueues an autostart toggle request to run on the settings worker thread.
    pub fn toggle_autostart(&self, enabled: bool) {
        let mut guard = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if guard.shutdown {
            return;
        }
        guard.pending_autostart.push_back(enabled);
        self.shared.work_cvar.notify_one();
    }

    /// Signals shutdown and waits up to `timeout` for pending saves and autostart
    /// operations to flush. Returns `true` if the worker finished cleanly within
    /// `timeout`, or `false` if it was detached after timing out. Idempotent.
    pub fn shutdown(&mut self, timeout: Duration) -> bool {
        let Some(handle) = self.join_handle.take() else {
            return true;
        };

        let mut guard = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        guard.shutdown = true;
        self.shared.work_cvar.notify_one();

        let deadline = Instant::now() + timeout;
        while !guard.finished {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (next_guard, wait_res) = self
                .shared
                .done_cvar
                .wait_timeout(guard, remaining)
                .unwrap_or_else(|err| err.into_inner());
            guard = next_guard;
            if wait_res.timed_out() && !guard.finished {
                break;
            }
        }
        let finished = guard.finished;
        drop(guard);

        if finished {
            let _ = handle.join();
            true
        } else {
            log::warn!(
                "settings worker did not finish flushing within {timeout:?}; detaching to avoid blocking shutdown"
            );
            false
        }
    }
}

impl Drop for SettingsWorkerHandle {
    fn drop(&mut self) {
        let _ = self.shutdown(SETTINGS_SHUTDOWN_TIMEOUT);
    }
}
