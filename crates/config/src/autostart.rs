use contracts::AutostartStatus;

use crate::ConfigError;
use crate::env::ConfigEnv;

pub(crate) fn query_autostart(_env: &dyn ConfigEnv) -> Result<AutostartStatus, ConfigError> {
    todo!("C-03@v1: query_autostart")
}

pub(crate) fn sync_autostart(
    _env: &dyn ConfigEnv,
    _enabled: bool,
) -> Result<AutostartStatus, ConfigError> {
    todo!("C-03@v1: sync_autostart")
}

pub(crate) fn reconcile_autostart_on_startup(
    _env: &dyn ConfigEnv,
) -> Result<AutostartStatus, ConfigError> {
    todo!("C-03@v1: reconcile_autostart_on_startup")
}
