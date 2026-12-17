use thiserror::Error;

pub const VALID_POLLING_RATES: [u32; 7] = [125, 250, 500, 1000, 2000, 4000, 8000];
pub const VALID_INACTIVE_POLLING_RATES: [u32; 4] = [125, 250, 500, 1000];

#[derive(Debug, Error, PartialEq, Eq)]
pub enum RateError {
    #[error("Invalid polling rate: {0}")]
    InvalidPollingRate(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPollingRate {
    pub rate: Option<u32>,
    pub supported: bool,
    pub warning: Option<String>,
}

pub fn is_valid_polling_rate(rate: u32) -> bool {
    VALID_POLLING_RATES.contains(&rate)
}

pub fn parse_polling_rate(value: &str) -> Option<u32> {
    let trimmed = value.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let parsed: u32 = trimmed.parse().ok()?;
    if is_valid_polling_rate(parsed) {
        Some(parsed)
    } else {
        None
    }
}

pub fn get_report_byte_for_rate(rate: u32) -> Result<u8, RateError> {
    match rate {
        8000 => Ok(0x01),
        4000 => Ok(0x02),
        2000 => Ok(0x04),
        1000 => Ok(0x08),
        500 => Ok(0x10),
        250 => Ok(0x20),
        125 => Ok(0x40),
        other => Err(RateError::InvalidPollingRate(other.to_string())),
    }
}

pub fn get_report_byte_for_rate_str(value: &str) -> Result<u8, RateError> {
    let rate = parse_polling_rate(value)
        .ok_or_else(|| RateError::InvalidPollingRate(value.to_string()))?;
    get_report_byte_for_rate(rate)
}

pub fn get_rate_for_report_byte(byte: u8) -> Option<u32> {
    match byte {
        0x01 => Some(8000),
        0x02 => Some(4000),
        0x04 => Some(2000),
        0x08 => Some(1000),
        0x10 => Some(500),
        0x20 => Some(250),
        0x40 => Some(125),
        _ => None,
    }
}

pub fn resolve_supported_polling_rate(
    requested_rate: u32,
    is_8k_compatible: bool,
) -> ResolvedPollingRate {
    if !is_valid_polling_rate(requested_rate) {
        return ResolvedPollingRate {
            rate: None,
            supported: false,
            warning: Some(format!("Invalid polling rate: {requested_rate}")),
        };
    }

    if requested_rate == 8000 && !is_8k_compatible {
        return ResolvedPollingRate {
            rate: Some(4000),
            supported: false,
            warning: Some(
                "8000 Hz is not supported by this dongle; falling back to 4000 Hz.".to_string(),
            ),
        };
    }

    ResolvedPollingRate {
        rate: Some(requested_rate),
        supported: true,
        warning: None,
    }
}
