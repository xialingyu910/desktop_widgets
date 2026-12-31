use std::collections::VecDeque;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use app::ports::{SettingsPort, UiNotifier};
use app::settings_worker::{SETTINGS_SHUTDOWN_TIMEOUT, SettingsWorkerHandle};
use config::ConfigError;
use contracts::{AppConfig, AutostartStatus, OpacityPreset};

#[derive(Clone, Default)]
struct RecordingUiNotifier {
    autostart_updates: Arc<Mutex<Vec<AutostartStatus>>>,
    notices: Arc<Mutex<Vec<(String, String)>>>,
    autostart_tx: Arc<Mutex<Option<mpsc::Sender<AutostartStatus>>>>,
}

impl RecordingUiNotifier {
    fn autostart_updates(&self) -> Vec<AutostartStatus> {
        self.autostart_updates.lock().unwrap().clone()
    }

    fn notices(&self) -> Vec<(String, String)> {
        self.notices.lock().unwrap().clone()
    }
}

impl UiNotifier for RecordingUiNotifier {
    fn notify_snapshot(&self) {}
    fn notify_inventory(&self) {}

    fn notify_autostart(&self, status: AutostartStatus) {
        self.autostart_updates.lock().unwrap().push(status);
        if let Some(tx) = self.autostart_tx.lock().unwrap().as_ref() {
            let _ = tx.send(status);
        }
    }

    fn show_tray_notice(&self, title: &str, body: &str) {
        self.notices
            .lock()
            .unwrap()
            .push((title.to_owned(), body.to_owned()));
    }

    fn reveal_compact_view(&self) {}
    fn request_exit(&self) {}
    fn cleanup_tray_best_effort(&self) {}
}

struct BlockingSavePort {
    saved: Arc<Mutex<Vec<AppConfig>>>,
    first_save_entered: Mutex<Option<mpsc::Sender<()>>>,
    first_save_release: Mutex<Option<mpsc::Receiver<()>>>,
}

impl SettingsPort for BlockingSavePort {
    fn save(&self, config: &AppConfig) -> Result<(), ConfigError> {
        if let Some(entered) = self.first_save_entered.lock().unwrap().take() {
            let _ = entered.send(());
        }
        if let Some(release) = self.first_save_release.lock().unwrap().take() {
            let _ = release.recv();
        }
        self.saved.lock().unwrap().push(config.clone());
        Ok(())
    }

    fn sync_autostart(&self, _enabled: bool) -> Result<AutostartStatus, ConfigError> {
        Ok(AutostartStatus::Disabled)
    }

    fn query_autostart(&self) -> Result<AutostartStatus, ConfigError> {
        Ok(AutostartStatus::Disabled)
    }
}

#[test]
fn consecutive_config_saves_coalesce_to_latest_value_only() {
    let saved = Arc::new(Mutex::new(Vec::new()));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let port = BlockingSavePort {
        saved: Arc::clone(&saved),
        first_save_entered: Mutex::new(Some(entered_tx)),
        first_save_release: Mutex::new(Some(release_rx)),
    };
    let ui = RecordingUiNotifier::default();
    let mut worker = SettingsWorkerHandle::spawn(port, AutostartStatus::Disabled, ui.clone());

    let cfg_with_opacity = |opacity| AppConfig {
        opacity,
        ..AppConfig::default()
    };

    // First save starts and blocks inside `save`.
    worker.save_config(cfg_with_opacity(OpacityPreset::Alpha85));
    entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("worker must enter first save");

    // Three consecutive updates while the first save is in flight must coalesce
    // to only the latest pending config (`Alpha30`).
    worker.save_config(cfg_with_opacity(OpacityPreset::Alpha70));
    worker.save_config(cfg_with_opacity(OpacityPreset::Alpha50));
    worker.save_config(cfg_with_opacity(OpacityPreset::Alpha30));

    release_tx.send(()).unwrap();
    assert!(
        worker.shutdown(SETTINGS_SHUTDOWN_TIMEOUT),
        "worker must flush cleanly within shutdown timeout"
    );

    let persisted: Vec<OpacityPreset> = saved
        .lock()
        .unwrap()
        .iter()
        .map(|cfg| cfg.opacity)
        .collect();
    assert_eq!(
        persisted,
        vec![OpacityPreset::Alpha85, OpacityPreset::Alpha30]
    );
    assert!(ui.notices().is_empty());
}

#[test]
fn pending_config_flushes_on_shutdown_and_hung_save_respects_timeout_cap() {
    // Subcase A: normal pending config flushes before shutdown returns.
    let saved = Arc::new(Mutex::new(Vec::new()));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let port_a = BlockingSavePort {
        saved: Arc::clone(&saved),
        first_save_entered: Mutex::new(Some(entered_tx)),
        first_save_release: Mutex::new(Some(release_rx)),
    };
    let mut worker_a = SettingsWorkerHandle::spawn(
        port_a,
        AutostartStatus::Disabled,
        RecordingUiNotifier::default(),
    );

    let target = AppConfig {
        locked: true,
        ..AppConfig::default()
    };
    worker_a.save_config(target.clone());
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(25));
        let _ = release_tx.send(());
    });
    assert!(worker_a.shutdown(SETTINGS_SHUTDOWN_TIMEOUT));
    releaser.join().unwrap();
    assert_eq!(*saved.lock().unwrap(), vec![target]);

    // Subcase B: hung save is capped at the shutdown timeout without hanging caller.
    let (hung_entered_tx, hung_entered_rx) = mpsc::channel();
    let (hung_release_tx, hung_release_rx) = mpsc::channel();
    let port_b = BlockingSavePort {
        saved: Arc::new(Mutex::new(Vec::new())),
        first_save_entered: Mutex::new(Some(hung_entered_tx)),
        first_save_release: Mutex::new(Some(hung_release_rx)),
    };
    let mut worker_b = SettingsWorkerHandle::spawn(
        port_b,
        AutostartStatus::Disabled,
        RecordingUiNotifier::default(),
    );
    worker_b.save_config(AppConfig::default());
    hung_entered_rx
        .recv_timeout(Duration::from_secs(2))
        .unwrap();

    let started = Instant::now();
    let finished = worker_b.shutdown(Duration::from_millis(80));
    let elapsed = started.elapsed();

    // Release the detached thread so the test process exits cleanly.
    let _ = hung_release_tx.send(());
    assert!(!finished, "hung worker must report timeout");
    assert!(
        elapsed < Duration::from_millis(500),
        "shutdown must respect timeout cap, took {elapsed:?}"
    );
}

struct ScriptedSettingsPort {
    save_results: Mutex<VecDeque<Result<(), ConfigError>>>,
    save_calls: Arc<Mutex<usize>>,
    save_done_tx: mpsc::Sender<()>,
    sync_results: Mutex<VecDeque<Result<AutostartStatus, ConfigError>>>,
    sync_calls: Arc<Mutex<Vec<bool>>>,
    query_results: Mutex<VecDeque<Result<AutostartStatus, ConfigError>>>,
}

impl SettingsPort for ScriptedSettingsPort {
    fn save(&self, _config: &AppConfig) -> Result<(), ConfigError> {
        *self.save_calls.lock().unwrap() += 1;
        let res = self
            .save_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Ok(()));
        let _ = self.save_done_tx.send(());
        res
    }

    fn sync_autostart(&self, enabled: bool) -> Result<AutostartStatus, ConfigError> {
        self.sync_calls.lock().unwrap().push(enabled);
        self.sync_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Ok(AutostartStatus::Disabled))
    }

    fn query_autostart(&self) -> Result<AutostartStatus, ConfigError> {
        self.query_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Ok(AutostartStatus::Disabled))
    }
}

#[test]
fn save_failure_notifies_once_per_error_kind_per_session() {
    let (done_tx, done_rx) = mpsc::channel();
    let save_calls = Arc::new(Mutex::new(0usize));
    let port = ScriptedSettingsPort {
        save_results: Mutex::new(VecDeque::from([
            Err(ConfigError::ReadOnlyPortable("p1".into())),
            Err(ConfigError::ReadOnlyPortable("p2".into())),
            Err(ConfigError::Io("io1".into())),
            Err(ConfigError::Io("io2".into())),
            Err(ConfigError::ReadOnlyPortable("p3".into())),
            Err(ConfigError::SchemaTooNew { found_version: 99 }),
            Err(ConfigError::SchemaTooNew { found_version: 100 }),
            Err(ConfigError::Registry("r1".into())),
            Err(ConfigError::Registry("r2".into())),
            Ok(()),
            Err(ConfigError::Io("io3".into())),
        ])),
        save_calls: Arc::clone(&save_calls),
        save_done_tx: done_tx,
        sync_results: Mutex::new(VecDeque::new()),
        sync_calls: Arc::new(Mutex::new(Vec::new())),
        query_results: Mutex::new(VecDeque::new()),
    };

    let ui = RecordingUiNotifier::default();
    let mut worker = SettingsWorkerHandle::spawn(port, AutostartStatus::Disabled, ui.clone());

    for i in 0..11 {
        worker.save_config(AppConfig {
            locked: i % 2 == 0,
            ..AppConfig::default()
        });
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("save must complete");
    }

    assert!(worker.shutdown(SETTINGS_SHUTDOWN_TIMEOUT));
    assert_eq!(*save_calls.lock().unwrap(), 11);
    assert_eq!(
        ui.notices().len(),
        4,
        "each ConfigError kind must trigger at most one tray notice per session: {:?}",
        ui.notices()
    );
}

#[test]
fn autostart_toggle_success_and_failure_fallback_paths() {
    let (done_tx, _done_rx) = mpsc::channel();
    let (auto_tx, auto_rx) = mpsc::channel();
    let sync_calls = Arc::new(Mutex::new(Vec::new()));

    let port = ScriptedSettingsPort {
        save_results: Mutex::new(VecDeque::new()),
        save_calls: Arc::new(Mutex::new(0)),
        save_done_tx: done_tx,
        sync_results: Mutex::new(VecDeque::from([
            // 1. Toggle ON succeeds -> Enabled
            Ok(AutostartStatus::Enabled),
            // 2. Toggle OFF fails -> query succeeds with DisabledBySystem
            Err(ConfigError::Registry("write denied".into())),
            // 3. Toggle ON fails -> query also fails -> falls back to previous (DisabledBySystem)
            Err(ConfigError::Registry("write denied again".into())),
        ])),
        sync_calls: Arc::clone(&sync_calls),
        query_results: Mutex::new(VecDeque::from([
            Ok(AutostartStatus::DisabledBySystem),
            Err(ConfigError::Registry("read denied".into())),
        ])),
    };

    let ui = RecordingUiNotifier {
        autostart_tx: Arc::new(Mutex::new(Some(auto_tx))),
        ..Default::default()
    };
    let mut worker = SettingsWorkerHandle::spawn(port, AutostartStatus::Disabled, ui.clone());

    worker.toggle_autostart(true);
    assert_eq!(
        auto_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        AutostartStatus::Enabled
    );
    assert!(ui.notices().is_empty());

    worker.toggle_autostart(false);
    assert_eq!(
        auto_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        AutostartStatus::DisabledBySystem
    );
    assert_eq!(ui.notices().len(), 1);

    worker.toggle_autostart(true);
    assert_eq!(
        auto_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        AutostartStatus::DisabledBySystem
    );
    assert_eq!(ui.notices().len(), 2);

    assert!(worker.shutdown(SETTINGS_SHUTDOWN_TIMEOUT));
    assert_eq!(*sync_calls.lock().unwrap(), vec![true, false, true]);
    assert_eq!(
        ui.autostart_updates(),
        vec![
            AutostartStatus::Enabled,
            AutostartStatus::DisabledBySystem,
            AutostartStatus::DisabledBySystem,
        ]
    );
}
