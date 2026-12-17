use serde::{Deserialize, Serialize};

use crate::config::rates::parse_polling_rate;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleDetectionMode {
    #[default]
    Default,
    Foreground,
    Running,
}

impl RuleDetectionMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "default" => Some(Self::Default),
            "foreground" => Some(Self::Foreground),
            "running" => Some(Self::Running),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Foreground => "foreground",
            Self::Running => "running",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleEntry {
    pub process_name: String,
    pub raw_process_name: String,
    pub executable_path: Option<String>,
    pub raw_target: String,
    pub is_path_rule: bool,
    pub polling_rate: Option<u32>,
    pub uses_default_polling_rate: bool,
    pub detection_mode: RuleDetectionMode,
    pub turbo_mode: bool,
    pub line_number: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParseConfigResult {
    pub entries: Vec<RuleEntry>,
    pub warnings: Vec<String>,
}

pub fn normalize_process_name(name: &str) -> String {
    name.trim().to_ascii_lowercase()
}

pub fn normalize_executable_path(value: &str) -> String {
    value.trim().replace('/', "\\").to_ascii_lowercase()
}

pub fn is_full_executable_path(value: &str) -> bool {
    let trimmed = value.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() < 7 {
        return false;
    }
    bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
        && trimmed.to_ascii_lowercase().ends_with(".exe")
}

pub fn is_valid_process_name(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.len() <= 4 || !trimmed.to_ascii_lowercase().ends_with(".exe") {
        return false;
    }
    !trimmed.bytes().any(|b| {
        matches!(
            b,
            b'\\' | b'/' | b':' | b'*' | b'?' | b'"' | b'<' | b'>' | b'|'
        )
    })
}

pub fn win32_basename(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

pub fn format_rule_target(target: &str) -> String {
    let clean = target.trim().replace('"', "");
    if is_full_executable_path(&clean) || clean.chars().any(char::is_whitespace) {
        format!("\"{clean}\"")
    } else {
        clean
    }
}

fn strip_inline_comment(raw_line: &str) -> &str {
    let mut in_quotes = false;
    let bytes = raw_line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => in_quotes = !in_quotes,
            b'#' if !in_quotes && i > 0 && bytes[i - 1].is_ascii_whitespace() => {
                // Walk back over whitespace before '#'
                let mut end = i;
                while end > 0 && bytes[end - 1].is_ascii_whitespace() {
                    end -= 1;
                }
                return raw_line[..end].trim();
            }
            _ => {}
        }
        i += 1;
    }
    raw_line.trim()
}

fn parse_target_and_rest(trimmed: &str) -> Result<(String, &str), String> {
    if let Some(after_quote) = trimmed.strip_prefix('"') {
        let Some(close_idx) = after_quote.find('"') else {
            return Err(
                "unterminated quoted path; expected \"process.exe pollingRate\"".to_string(),
            );
        };
        let target = after_quote[..close_idx].trim().to_string();
        let rest = after_quote[close_idx + 1..].trim();
        Ok((target, rest))
    } else {
        let mut iter = trimmed.splitn(2, char::is_whitespace);
        let first = iter.next().unwrap_or("").trim().to_string();
        let rest = iter.next().unwrap_or("").trim();
        Ok((first, rest))
    }
}

pub fn parse_process_config(content: &str) -> ParseConfigResult {
    let mut entries = Vec::new();
    let mut warnings = Vec::new();

    for (idx, raw_line) in content.lines().enumerate() {
        let line_number = idx + 1;
        let trimmed_raw = raw_line.trim();
        if trimmed_raw.is_empty() || trimmed_raw.starts_with('#') {
            continue;
        }

        let cleaned = strip_inline_comment(trimmed_raw);
        if cleaned.is_empty() || cleaned.starts_with('#') {
            continue;
        }

        let (raw_target, rest) = match parse_target_and_rest(cleaned) {
            Ok(pair) => pair,
            Err(msg) => {
                warnings.push(format!("Line {line_number}: {msg}"));
                continue;
            }
        };

        let mut tokens: Vec<&str> = rest.split_whitespace().collect();
        if raw_target.is_empty() || tokens.is_empty() {
            warnings.push(format!(
                "Line {line_number}: expected \"process.exe pollingRate\" (got \"{cleaned}\")"
            ));
            continue;
        }

        let is_path = is_full_executable_path(&raw_target);
        if !is_path && !is_valid_process_name(&raw_target) {
            warnings.push(format!(
                "Line {line_number}: expected \"process.exe pollingRate\" (got \"{cleaned}\")"
            ));
            continue;
        }

        // Exact lowercase trailing `turbo=on` flag is popped first.
        let mut turbo_mode = false;
        if tokens.last() == Some(&"turbo=on") {
            turbo_mode = true;
            tokens.pop();
        }

        if tokens.is_empty() || tokens.len() > 2 {
            warnings.push(format!(
                "Line {line_number}: expected \"process.exe pollingRate\" (got \"{cleaned}\")"
            ));
            continue;
        }

        let rate_token = tokens[0];
        let (polling_rate, uses_default_polling_rate) =
            if rate_token.eq_ignore_ascii_case("default") {
                (None, true)
            } else {
                match parse_polling_rate(rate_token) {
                    Some(rate) => (Some(rate), false),
                    None => {
                        warnings.push(format!(
                            "Line {line_number}: \"{rate_token}\" is not a valid polling rate"
                        ));
                        continue;
                    }
                }
            };

        let detection_mode = if tokens.len() == 2 {
            match RuleDetectionMode::parse(tokens[1]) {
                Some(mode) => mode,
                None => {
                    warnings.push(format!(
                        "Line {line_number}: \"{}\" is not a valid detection mode",
                        tokens[1]
                    ));
                    continue;
                }
            }
        } else {
            RuleDetectionMode::Default
        };

        let raw_process_name = if is_path {
            win32_basename(&raw_target).to_string()
        } else {
            raw_target.clone()
        };
        let process_name = normalize_process_name(&raw_process_name);
        let executable_path = if is_path {
            Some(normalize_executable_path(&raw_target))
        } else {
            None
        };

        entries.push(RuleEntry {
            process_name,
            raw_process_name,
            executable_path,
            raw_target: raw_target.replace('/', "\\"),
            is_path_rule: is_path,
            polling_rate,
            uses_default_polling_rate,
            detection_mode,
            turbo_mode,
            line_number,
        });
    }

    ParseConfigResult { entries, warnings }
}

pub fn serialize_rule_entry(entry: &RuleEntry) -> String {
    let target = format_rule_target(&entry.raw_target);
    let rate = if entry.uses_default_polling_rate {
        "default".to_string()
    } else {
        entry
            .polling_rate
            .map(|r| r.to_string())
            .unwrap_or_else(|| "default".to_string())
    };
    let mut parts = vec![target, rate];
    if entry.detection_mode != RuleDetectionMode::Default {
        parts.push(entry.detection_mode.as_str().to_string());
    }
    if entry.turbo_mode {
        parts.push("turbo=on".to_string());
    }
    parts.join(" ")
}

pub fn serialize_process_config(entries: &[RuleEntry]) -> String {
    entries
        .iter()
        .map(serialize_rule_entry)
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn is_same_rule_target(left: &RuleEntry, right: &RuleEntry) -> bool {
    match (&left.executable_path, &right.executable_path) {
        (Some(a), Some(b)) => normalize_executable_path(a) == normalize_executable_path(b),
        (None, None) => {
            normalize_process_name(&left.process_name)
                == normalize_process_name(&right.process_name)
        }
        _ => false,
    }
}
