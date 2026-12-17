use std::fs;
use std::path::{Path, PathBuf};

use serde::{de::DeserializeOwned, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("Failed to read persisted store at {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("Failed to parse persisted store at {path}: {source}")]
    Parse {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error("Persisted store root at {path} is not a JSON object")]
    InvalidRoot { path: PathBuf },
    #[error("Failed to write persisted store at {path}: {source}")]
    Write {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// Compatible reader/writer for Electron's `electron-store` `config.json`.
/// Preserves all unknown keys so downgrading or upgrading never destroys user data.
#[derive(Debug, Clone)]
pub struct PersistentStore {
    path: PathBuf,
    data: Map<String, Value>,
}

impl PersistentStore {
    /// Load `config.json`. If the file does not exist, initializes an empty object.
    /// If the file exists but is unreadable or corrupt JSON, returns an error rather than
    /// silently resetting persisted settings (matching `legacyStore.js` safety invariant).
    pub fn load(path: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let path = path.into();
        if !path.exists() {
            return Ok(Self {
                path,
                data: Map::new(),
            });
        }
        let raw = fs::read_to_string(&path).map_err(|source| StoreError::Read {
            path: path.clone(),
            source,
        })?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(Self {
                path,
                data: Map::new(),
            });
        }
        let parsed: Value = serde_json::from_str(trimmed).map_err(|source| StoreError::Parse {
            path: path.clone(),
            source,
        })?;
        match parsed {
            Value::Object(map) => Ok(Self { path, data: map }),
            _ => Err(StoreError::InvalidRoot { path }),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn has(&self, dotted_key: &str) -> bool {
        self.get_value(dotted_key).is_some()
    }

    pub fn get_value(&self, dotted_key: &str) -> Option<&Value> {
        let mut segments = dotted_key.split('.');
        let first = segments.next()?;
        let mut current = self.data.get(first)?;
        for seg in segments {
            current = current.as_object()?.get(seg)?;
        }
        Some(current)
    }

    pub fn get<T: DeserializeOwned>(&self, dotted_key: &str) -> Option<T> {
        let val = self.get_value(dotted_key)?;
        serde_json::from_value(val.clone()).ok()
    }

    pub fn set<T: Serialize>(&mut self, dotted_key: &str, value: &T) -> Result<(), StoreError> {
        let json_val = serde_json::to_value(value).map_err(|source| StoreError::Parse {
            path: self.path.clone(),
            source,
        })?;
        self.set_value(dotted_key, json_val)
    }

    pub fn set_value(&mut self, dotted_key: &str, value: Value) -> Result<(), StoreError> {
        let segments: Vec<&str> = dotted_key.split('.').collect();
        if segments.is_empty() {
            return Ok(());
        }
        let mut current = &mut self.data;
        for &seg in &segments[..segments.len() - 1] {
            let entry = current
                .entry(seg.to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            if !entry.is_object() {
                *entry = Value::Object(Map::new());
            }
            current = entry.as_object_mut().expect("ensured object");
        }
        if let Some(&last) = segments.last() {
            current.insert(last.to_string(), value);
        }
        self.save()
    }

    pub fn delete(&mut self, dotted_key: &str) -> Result<(), StoreError> {
        let segments: Vec<&str> = dotted_key.split('.').collect();
        if segments.is_empty() {
            return Ok(());
        }
        let mut current = &mut self.data;
        for &seg in &segments[..segments.len() - 1] {
            let Some(Value::Object(next)) = current.get_mut(seg) else {
                return Ok(());
            };
            current = next;
        }
        if let Some(&last) = segments.last() {
            current.remove(last);
        }
        self.save()
    }

    pub fn save(&self) -> Result<(), StoreError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|source| StoreError::Write {
                path: self.path.clone(),
                source,
            })?;
        }
        let mut json =
            serde_json::to_string_pretty(&Value::Object(self.data.clone())).map_err(|source| {
                StoreError::Parse {
                    path: self.path.clone(),
                    source,
                }
            })?;
        json.push('\n');
        let tmp_path = self.path.with_extension("json.tmp");
        fs::write(&tmp_path, json.as_bytes()).map_err(|source| StoreError::Write {
            path: self.path.clone(),
            source,
        })?;
        if let Err(err) = fs::rename(&tmp_path, &self.path) {
            if self.path.exists() {
                let _ = fs::remove_file(&self.path);
                fs::rename(&tmp_path, &self.path).map_err(|source| StoreError::Write {
                    path: self.path.clone(),
                    source,
                })?;
            } else {
                let _ = fs::remove_file(&tmp_path);
                return Err(StoreError::Write {
                    path: self.path.clone(),
                    source: err,
                });
            }
        }
        Ok(())
    }
}
