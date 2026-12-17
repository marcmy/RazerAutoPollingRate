use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use thiserror::Error;

pub const UPDATE_API_URL: &str =
    "https://api.github.com/repos/marcmy/RazerAutoPollingRate/releases/latest";
pub const UPDATE_RELEASES_URL: &str =
    "https://api.github.com/repos/marcmy/RazerAutoPollingRate/releases?per_page=5";
pub const FULL_CHANGELOG_URL: &str =
    "https://github.com/marcmy/RazerAutoPollingRate/blob/main/CHANGELOG.md";
const USER_AGENT: &str = "RazerAutoPollingRate";

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("HTTP request failed: {0}")]
    Http(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON parse error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DownloadProgress {
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub fraction: Option<f64>,
}

fn build_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(60)))
        .timeout_connect(Some(Duration::from_secs(15)))
        .build();
    config.into()
}

pub fn fetch_json<T: DeserializeOwned>(url: &str) -> Result<T, ClientError> {
    let agent = build_agent();
    let mut response = agent
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", USER_AGENT)
        .header("X-GitHub-Api-Version", "2022-11-28")
        .call()
        .map_err(|e| ClientError::Http(e.to_string()))?;
    let body = response
        .body_mut()
        .read_to_string()
        .map_err(|e| ClientError::Http(e.to_string()))?;
    Ok(serde_json::from_str(&body)?)
}

pub fn download_file(
    url: &str,
    destination: &Path,
    expected_bytes: Option<u64>,
    mut on_progress: impl FnMut(DownloadProgress),
) -> Result<(), ClientError> {
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }

    let mut partial_os = destination.as_os_str().to_os_string();
    partial_os.push(".partial");
    let partial_path = std::path::PathBuf::from(partial_os);
    let _ = fs::remove_file(&partial_path);

    let result = (|| -> Result<(), ClientError> {
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_body(Some(Duration::from_secs(120)))
            .build()
            .into();
        let agent: ureq::Agent = agent;
        let response = agent
            .get(url)
            .header("User-Agent", USER_AGENT)
            .call()
            .map_err(|e| ClientError::Http(e.to_string()))?;

        let content_length = response
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .or(expected_bytes);

        on_progress(DownloadProgress {
            downloaded_bytes: 0,
            total_bytes: content_length,
            fraction: content_length.map(|_| 0.0),
        });

        let mut reader = response.into_body().into_reader();
        let mut out_file = File::create(&partial_path)?;
        let mut buf = [0u8; 32 * 1024];
        let mut downloaded = 0u64;

        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out_file.write_all(&buf[..n])?;
            downloaded += n as u64;
            let fraction = content_length
                .filter(|&tot| tot > 0)
                .map(|tot| (downloaded as f64 / tot as f64).clamp(0.0, 1.0));
            on_progress(DownloadProgress {
                downloaded_bytes: downloaded,
                total_bytes: content_length,
                fraction,
            });
        }
        out_file.flush()?;
        drop(out_file);

        let final_total = content_length.or(Some(downloaded));
        on_progress(DownloadProgress {
            downloaded_bytes: downloaded,
            total_bytes: final_total,
            fraction: Some(1.0),
        });

        if destination.exists() {
            let _ = fs::remove_file(destination);
        }
        fs::rename(&partial_path, destination)?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&partial_path);
    }
    result
}

pub fn compute_file_sha256_hex(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

/// Verifies `path` against a GitHub asset digest string (`sha256:<64 hex chars>`).
pub fn verify_file_digest(path: &Path, expected_digest: &str) -> bool {
    let trimmed = expected_digest.trim();
    let Some(hex) = trimmed
        .strip_prefix("sha256:")
        .or_else(|| trimmed.strip_prefix("SHA256:"))
    else {
        return false;
    };
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    match compute_file_sha256_hex(path) {
        Ok(actual) => actual.eq_ignore_ascii_case(hex),
        Err(_) => false,
    }
}
