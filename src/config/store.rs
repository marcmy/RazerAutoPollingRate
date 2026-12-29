use std::fs;
use std::path::{Path, PathBuf};

use serde::{de::DeserializeOwned, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;

use super::persistence::{read_with_backup, seed_backup, write_with_backup};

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
    recovered_from_backup: bool,
}

impl PersistentStore {
    /// Load a valid JSON object, using a validated backup if the primary is
    /// missing or corrupt. Only a genuinely new store starts with empty data.
    pub fn load(path: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let path = path.into();
        let (data, recovered_from_backup) = read_with_backup(&path, Self::read_object)?;
        Ok(Self {
            path,
            data: data.unwrap_or_default(),
            recovered_from_backup,
        })
    }

    fn read_object(path: &Path) -> Result<Option<Map<String, Value>>, StoreError> {
        let raw = match fs::read(path) {
            Ok(raw) => raw,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(source) => {
                return Err(StoreError::Read {
                    path: path.to_path_buf(),
                    source,
                })
            }
        };
        let parsed: Value = serde_json::from_slice(&raw).map_err(|source| StoreError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
        match parsed {
            Value::Object(map) => Ok(Some(map)),
            _ => Err(StoreError::InvalidRoot {
                path: path.to_path_buf(),
            }),
        }
    }

    pub fn ensure_backup(&self) -> Result<(), StoreError> {
        seed_backup(&self.path, Self::valid_object).map_err(|source| StoreError::Write {
            path: self.path.clone(),
            source,
        })
    }

    fn valid_object(data: &[u8]) -> bool {
        matches!(serde_json::from_slice::<Value>(data), Ok(Value::Object(_)))
    }

    pub fn recovered_from_backup(&self) -> bool {
        self.recovered_from_backup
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
        let mut json =
            serde_json::to_string_pretty(&Value::Object(self.data.clone())).map_err(|source| {
                StoreError::Parse {
                    path: self.path.clone(),
                    source,
                }
            })?;
        json.push('\n');
        write_with_backup(&self.path, json.as_bytes(), Self::valid_object).map_err(|source| {
            StoreError::Write {
                path: self.path.clone(),
                source,
            }
        })
    }
}
