use std::fs;
use std::path::{Path, PathBuf};

use crate::config::app_config::{config_exists, write_app_config, AppSettings, DetectionMode};
use crate::config::rates::parse_polling_rate;
use crate::config::rules::parse_process_config;
use crate::config::store::PersistentStore;

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub user_data_dir: PathBuf,
    pub cfg_dir: PathBuf,
    pub config_ini: PathBuf,
    pub legacy_processlist: PathBuf,
    pub store_json: PathBuf,
    pub error_log: PathBuf,
    pub diagnostic_logs_dir: PathBuf,
}

impl AppPaths {
    pub fn from_user_data_dir(user_data_dir: impl Into<PathBuf>) -> Self {
        let user_data_dir = user_data_dir.into();
        let cfg_dir = user_data_dir.join("cfg");
        Self {
            config_ini: cfg_dir.join("config.ini"),
            legacy_processlist: cfg_dir.join("processlist.cfg"),
            store_json: user_data_dir.join("config.json"),
            error_log: user_data_dir.join("error.log"),
            diagnostic_logs_dir: user_data_dir.join("diagnostic-logs"),
            cfg_dir,
            user_data_dir,
        }
    }

    pub fn resolve_default() -> Self {
        if let Ok(override_dir) = std::env::var("RAPR_USER_DATA_DIR") {
            if !override_dir.trim().is_empty() {
                return Self::from_user_data_dir(PathBuf::from(override_dir));
            }
        }
        let appdata = std::env::var("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir());
        // On Windows NTFS, `razerautopollingrate` and `RazerAutoPollingRate` refer to the same
        // directory; prefer an existing lowercase Electron directory if present.
        let lower = appdata.join("razerautopollingrate");
        let canonical = appdata.join("RazerAutoPollingRate");
        let chosen = if lower.exists() { lower } else { canonical };
        Self::from_user_data_dir(chosen)
    }
}

/// Ensures `cfg/config.ini` exists, performing the exact one-time migration from
/// `config.json` (`autostart`, `detection_mode`, `lower_rate`) and `cfg/processlist.cfg`.
pub fn ensure_config_file(
    paths: &AppPaths,
    legacy_store: &PersistentStore,
    warn: &mut dyn FnMut(&str),
) -> std::io::Result<()> {
    fs::create_dir_all(&paths.cfg_dir)?;
    if config_exists(&paths.config_ini) {
        return Ok(());
    }

    let mut settings = AppSettings::default();
    if let Some(autostart) = legacy_store.get::<bool>("autostart") {
        settings.autostart = autostart;
    }
    if legacy_store.get::<String>("detection_mode").as_deref() == Some("running") {
        settings.detection_mode = DetectionMode::Running;
    }
    if let Some(val) = legacy_store.get_value("lower_rate") {
        let rate_str = match val {
            serde_json::Value::Number(n) => Some(n.to_string()),
            serde_json::Value::String(s) => Some(s.clone()),
            _ => None,
        };
        if let Some(rate) = rate_str.as_deref().and_then(parse_polling_rate) {
            if rate <= 1000 {
                settings.inactive_polling_rate = rate;
            }
        }
    }

    let entries = if Path::new(&paths.legacy_processlist).is_file() {
        let raw = fs::read_to_string(&paths.legacy_processlist).unwrap_or_default();
        let parsed = parse_process_config(&raw);
        for warning in &parsed.warnings {
            warn(warning);
        }
        parsed.entries
    } else {
        Vec::new()
    };

    write_app_config(&paths.config_ini, &settings, &entries, &[], &[])
}
