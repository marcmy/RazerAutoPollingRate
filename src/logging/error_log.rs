use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use jiff::ZonedDateTime;

pub const ERROR_LOG_MAX_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ErrorLogger {
    path: PathBuf,
    max_bytes: u64,
}

impl ErrorLogger {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            max_bytes: ERROR_LOG_MAX_BYTES,
        }
    }

    pub fn with_max_bytes(path: impl Into<PathBuf>, max_bytes: u64) -> Self {
        Self {
            path: path.into(),
            max_bytes,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn log(&self, message: &str, is_error: bool) {
        if let Some(parent) = self.path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(meta) = fs::metadata(&self.path) {
            if meta.len() >= self.max_bytes {
                let mut backup = self.path.as_os_str().to_os_string();
                backup.push(".old");
                let backup_path = PathBuf::from(backup);
                let _ = fs::remove_file(&backup_path);
                let _ = fs::rename(&self.path, &backup_path);
            }
        }
        let now = ZonedDateTime::now();
        let time_str = now.strftime("%H:%M");
        let level = if is_error { "ERROR: " } else { "LOG: " };
        let line = format!("[ {time_str} ] {level}{message}\n");
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let _ = file.write_all(line.as_bytes());
        }
    }
}
