use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local, Utc};
use serde_json::{Map, Value};

pub const DEFAULT_MAX_LOG_FILES: usize = 10;

pub fn format_log_date(timestamp: DateTime<Local>) -> String {
    timestamp.format("%m-%d-%Y").to_string()
}

pub fn format_log_date_utc(timestamp: DateTime<Utc>) -> String {
    timestamp.format("%m-%d-%Y").to_string()
}

pub fn sanitize_log_name(program: &str) -> String {
    let stripped = program.trim().trim_matches('"');
    let mut replaced = String::with_capacity(stripped.len());
    for ch in stripped.chars() {
        let code = ch as u32;
        if matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || code <= 0x1F {
            replaced.push('_');
        } else {
            replaced.push(ch);
        }
    }
    let collapsed = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim();
    if trimmed.is_empty() {
        "unknown".to_string()
    } else if trimmed.chars().count() > 80 {
        trimmed.chars().take(80).collect()
    } else {
        trimmed.to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticSessionTarget {
    pub matched_process: Option<String>,
    pub target_rate: u32,
}

#[derive(Debug)]
pub struct DiagnosticLogger {
    log_directory: PathBuf,
    max_log_files: usize,
    active_file_path: Option<PathBuf>,
    active_program: Option<String>,
    verbose: bool,
    last_keys: HashMap<String, String>,
}

impl DiagnosticLogger {
    pub fn new(log_directory: impl Into<PathBuf>, max_log_files: usize) -> Self {
        Self {
            log_directory: log_directory.into(),
            max_log_files: max_log_files.max(1),
            active_file_path: None,
            active_program: None,
            verbose: false,
            last_keys: HashMap::new(),
        }
    }

    pub fn active_file_path(&self) -> Option<&Path> {
        self.active_file_path.as_deref()
    }

    pub fn is_active(&self) -> bool {
        self.active_file_path.is_some()
    }

    pub fn update_session(
        &mut self,
        enabled: bool,
        verbose: bool,
        running_selection: Option<&DiagnosticSessionTarget>,
        now: DateTime<Utc>,
    ) {
        self.verbose = enabled && verbose;
        if !enabled {
            self.stop(now, "logging disabled");
            return;
        }

        let matched = running_selection
            .and_then(|s| s.matched_process.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let Some(program) = matched else {
            self.stop(now, "configured process no longer running");
            return;
        };

        if self.active_program.as_deref() == Some(program) {
            return;
        }

        if self.active_file_path.is_some() {
            self.stop(now, &format!("switching to {program}"));
        }

        self.start(program, running_selection.map(|s| s.target_rate), now);
    }

    fn start(&mut self, program: &str, target_rate: Option<u32>, now: DateTime<Utc>) {
        let _ = fs::create_dir_all(&self.log_directory);
        let date_prefix = format_log_date(now.with_timezone(&Local));
        let safe_name = sanitize_log_name(program);
        let file_name = format!("{date_prefix}-{safe_name}.txt");
        let file_path = self.log_directory.join(file_name);

        self.active_file_path = Some(file_path);
        self.active_program = Some(program.to_string());
        self.last_keys.clear();

        let mut details = Map::new();
        details.insert("program".to_string(), Value::String(program.to_string()));
        if let Some(rate) = target_rate {
            details.insert("targetRate".to_string(), Value::from(rate));
        }
        details.insert("verbose".to_string(), Value::Bool(self.verbose));
        self.write_line(now, "session_start", &details);
        self.prune_logs();
    }

    pub fn stop(&mut self, now: DateTime<Utc>, reason: &str) {
        if self.active_file_path.is_some() {
            let mut details = Map::new();
            details.insert("reason".to_string(), Value::String(reason.to_string()));
            self.write_line(now, "session_end", &details);
        }
        self.active_file_path = None;
        self.active_program = None;
        self.last_keys.clear();
    }

    pub fn record(
        &mut self,
        event_name: &str,
        details: &Map<String, Value>,
        verbose: bool,
        dedup_key: Option<&str>,
        now: DateTime<Utc>,
    ) {
        if self.active_file_path.is_none() {
            return;
        }
        if verbose && !self.verbose {
            return;
        }
        if let Some(key) = dedup_key {
            if self.last_keys.get(event_name).map(String::as_str) == Some(key) {
                return;
            }
            self.last_keys
                .insert(event_name.to_string(), key.to_string());
        }
        self.write_line(now, event_name, details);
    }

    fn write_line(&self, now: DateTime<Utc>, event_name: &str, details: &Map<String, Value>) {
        let Some(file_path) = &self.active_file_path else {
            return;
        };
        let ts = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let mut line = format!("[{ts}] {event_name}");
        for (k, v) in details {
            if v.is_null() {
                continue;
            }
            if let Value::String(s) = v {
                if s.is_empty() {
                    continue;
                }
            }
            if let Ok(serialized) = serde_json::to_string(v) {
                line.push(' ');
                line.push_str(k);
                line.push('=');
                line.push_str(&serialized);
            }
        }
        line.push('\n');
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(file_path) {
            let _ = file.write_all(line.as_bytes());
        }
    }

    pub fn prune_logs(&self) {
        let Ok(read_dir) = fs::read_dir(&self.log_directory) else {
            return;
        };
        let mut txt_files: Vec<(std::time::SystemTime, PathBuf)> = read_dir
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                if !path.is_file() {
                    return None;
                }
                let ext = path.extension()?.to_str()?;
                if !ext.eq_ignore_ascii_case("txt") {
                    return None;
                }
                let mtime = entry
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                Some((mtime, path))
            })
            .collect();

        if txt_files.len() <= self.max_log_files {
            return;
        }
        txt_files.sort_by_key(|(mtime, _)| *mtime);
        let remove_count = txt_files.len() - self.max_log_files;
        for (_, path) in txt_files.into_iter().take(remove_count) {
            let _ = fs::remove_file(path);
        }
    }
}
