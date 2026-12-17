use thiserror::Error;

pub const REPORT_ID: u8 = 0x08;
pub const REPORT_SIZE: usize = 17;

pub const CMD_GET_DEVICE_STATUS: u8 = 0x03;
pub const CMD_GET_BATTERY: u8 = 0x04;
pub const CMD_WRITE_MEMORY: u8 = 0x07;
pub const CMD_READ_MEMORY: u8 = 0x08;
pub const CMD_GET_ACTIVE_PROFILE: u8 = 0x0E;

pub const POLLING_RATE_ADDRESS: u16 = 0x0000;
pub const TURBO_MODE_ADDRESS: u16 = 0x00B5;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PulsarProtocolError {
    #[error("CrazyLight reply is too short ({0} bytes)")]
    ShortReply(usize),
    #[error("Unexpected CrazyLight report ID 0x{0:02x}")]
    UnexpectedReportId(u8),
    #[error("Unexpected CrazyLight command 0x{actual:02x} (expected 0x{expected:02x})")]
    UnexpectedCommand { expected: u8, actual: u8 },
    #[error("CrazyLight reply checksum mismatch (expected 0x{expected:02x}, got 0x{actual:02x})")]
    ChecksumMismatch { expected: u8, actual: u8 },
    #[error("CrazyLight memory address mismatch (expected 0x{expected:04x}, got 0x{actual:04x})")]
    AddressMismatch { expected: u16, actual: u16 },
    #[error("CrazyLight memory reply length {actual} is shorter than requested {expected}")]
    ShortPayloadLength { expected: usize, actual: usize },
    #[error("Invalid memory operation: {0}")]
    InvalidMemoryOp(String),
    #[error("Unsupported battery reply payload: {0}")]
    UnsupportedBattery(String),
    #[error("Invalid connection status reply: {0}")]
    InvalidConnectionStatus(String),
    #[error("Unsupported Turbo Mode value: {0}")]
    UnsupportedTurbo(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceStatusReply {
    pub online: bool,
    pub battery_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatteryReply {
    pub battery_percent: u8,
    pub charging: bool,
    pub voltage_mv: Option<u16>,
    pub battery_id: Option<String>,
}

/// Checksum over bytes `0..16` (including Report ID `0x08` at byte 0): `(0x55 - sum) & 0xff`.
pub fn calculate_checksum(report: &[u8]) -> u8 {
    let sum = report
        .iter()
        .take(16)
        .fold(0u8, |acc, &b| acc.wrapping_add(b));
    0x55u8.wrapping_sub(sum)
}

pub fn build_command_packet(command: u8) -> [u8; REPORT_SIZE] {
    let mut pkt = [0u8; REPORT_SIZE];
    pkt[0] = REPORT_ID;
    pkt[1] = command;
    pkt[16] = calculate_checksum(&pkt);
    pkt
}

pub fn build_memory_read_packet(
    address: u16,
    length: u8,
) -> Result<[u8; REPORT_SIZE], PulsarProtocolError> {
    if !(1..=10).contains(&length) {
        return Err(PulsarProtocolError::InvalidMemoryOp(format!(
            "length must be 1..=10, got {length}"
        )));
    }
    if u32::from(address) + u32::from(length) - 1 > 0xFFFF {
        return Err(PulsarProtocolError::InvalidMemoryOp(format!(
            "address range 0x{address:04x}+{length} overflows 16-bit space"
        )));
    }
    let mut pkt = [0u8; REPORT_SIZE];
    pkt[0] = REPORT_ID;
    pkt[1] = CMD_READ_MEMORY;
    pkt[3] = (address >> 8) as u8;
    pkt[4] = (address & 0xFF) as u8;
    pkt[5] = length;
    pkt[16] = calculate_checksum(&pkt);
    Ok(pkt)
}

pub fn build_memory_write_packet(
    address: u16,
    data: &[u8],
) -> Result<[u8; REPORT_SIZE], PulsarProtocolError> {
    if data.is_empty() || data.len() > 10 {
        return Err(PulsarProtocolError::InvalidMemoryOp(format!(
            "write payload length must be 1..=10, got {}",
            data.len()
        )));
    }
    if u32::from(address) + (data.len() as u32) - 1 > 0xFFFF {
        return Err(PulsarProtocolError::InvalidMemoryOp(format!(
            "address range 0x{address:04x}+{} overflows 16-bit space",
            data.len()
        )));
    }
    let mut pkt = [0u8; REPORT_SIZE];
    pkt[0] = REPORT_ID;
    pkt[1] = CMD_WRITE_MEMORY;
    pkt[3] = (address >> 8) as u8;
    pkt[4] = (address & 0xFF) as u8;
    pkt[5] = data.len() as u8;
    pkt[6..6 + data.len()].copy_from_slice(data);
    pkt[16] = calculate_checksum(&pkt);
    Ok(pkt)
}

pub fn encode_polling_rate(rate: u32) -> Option<u8> {
    match rate {
        125 => Some(0x08),
        250 => Some(0x04),
        500 => Some(0x02),
        1000 => Some(0x01),
        2000 => Some(0x10),
        4000 => Some(0x20),
        8000 => Some(0x40),
        _ => None,
    }
}

pub fn decode_polling_rate(byte: u8) -> Option<u32> {
    match byte {
        0x08 => Some(125),
        0x04 => Some(250),
        0x02 => Some(500),
        0x01 => Some(1000),
        0x10 => Some(2000),
        0x20 => Some(4000),
        0x40 => Some(8000),
        _ => None,
    }
}

pub fn value_complement(value: u8) -> u8 {
    0x55u8.wrapping_sub(value)
}

pub fn validate_reply(report: &[u8], expected_command: u8) -> Result<(), PulsarProtocolError> {
    if report.len() < REPORT_SIZE {
        return Err(PulsarProtocolError::ShortReply(report.len()));
    }
    if report[0] != REPORT_ID {
        return Err(PulsarProtocolError::UnexpectedReportId(report[0]));
    }
    if report[1] != expected_command {
        return Err(PulsarProtocolError::UnexpectedCommand {
            expected: expected_command,
            actual: report[1],
        });
    }
    let expected_crc = calculate_checksum(report);
    if report[16] != expected_crc {
        return Err(PulsarProtocolError::ChecksumMismatch {
            expected: expected_crc,
            actual: report[16],
        });
    }
    Ok(())
}

pub fn parse_active_profile_reply(report: &[u8]) -> Result<u8, PulsarProtocolError> {
    validate_reply(report, CMD_GET_ACTIVE_PROFILE)?;
    Ok(report[6].wrapping_add(1))
}

pub fn parse_memory_read_reply(
    report: &[u8],
    expected_address: u16,
    expected_length: usize,
) -> Result<Vec<u8>, PulsarProtocolError> {
    validate_reply(report, CMD_READ_MEMORY)?;
    let actual_address = u16::from_be_bytes([report[3], report[4]]);
    if actual_address != expected_address {
        return Err(PulsarProtocolError::AddressMismatch {
            expected: expected_address,
            actual: actual_address,
        });
    }
    let actual_length = report[5] as usize;
    if actual_length < expected_length || 6 + expected_length > 16 {
        return Err(PulsarProtocolError::ShortPayloadLength {
            expected: expected_length,
            actual: actual_length,
        });
    }
    Ok(report[6..6 + expected_length].to_vec())
}

pub fn parse_device_status_reply(report: &[u8]) -> Result<DeviceStatusReply, PulsarProtocolError> {
    validate_reply(report, CMD_GET_DEVICE_STATUS)?;
    if report[5] < 1 {
        return Err(PulsarProtocolError::InvalidConnectionStatus(format!(
            "payload length {} < 1",
            report[5]
        )));
    }
    let online = match report[6] {
        0 => false,
        1 => true,
        other => {
            return Err(PulsarProtocolError::InvalidConnectionStatus(format!(
                "unexpected online flag {other}"
            )));
        }
    };
    let address = format!("{:02x}{:02x}{:02x}", report[9], report[8], report[7]);
    let battery_id = if address != "000000" && address != "ffffff" {
        Some(address)
    } else {
        None
    };
    Ok(DeviceStatusReply { online, battery_id })
}

pub fn parse_battery_reply(report: &[u8]) -> Result<BatteryReply, PulsarProtocolError> {
    validate_reply(report, CMD_GET_BATTERY)?;
    if report[5] < 2 {
        return Err(PulsarProtocolError::UnsupportedBattery(format!(
            "payload length {} < 2",
            report[5]
        )));
    }
    let percent = report[6];
    if percent > 100 {
        return Err(PulsarProtocolError::UnsupportedBattery(format!(
            "percentage {percent} out of range 0..=100"
        )));
    }
    let charging = match report[7] {
        0 => false,
        1 => true,
        other => {
            return Err(PulsarProtocolError::UnsupportedBattery(format!(
                "charging flag {other} not in {{0, 1}}"
            )));
        }
    };
    let raw_mv = u16::from_be_bytes([report[8], report[9]]);
    let voltage_mv = if (2500..=4500).contains(&raw_mv) {
        Some(raw_mv)
    } else {
        None
    };
    Ok(BatteryReply {
        battery_percent: percent,
        charging,
        voltage_mv,
        battery_id: None,
    })
}

pub fn parse_turbo_memory_pair(bytes: &[u8]) -> Result<bool, PulsarProtocolError> {
    if bytes.len() < 2 {
        return Err(PulsarProtocolError::UnsupportedTurbo(
            "expected 2 bytes at 0x00B5".to_string(),
        ));
    }
    let val = bytes[0];
    let check = bytes[1];
    if (val != 0 && val != 1) || check != value_complement(val) {
        return Err(PulsarProtocolError::UnsupportedTurbo(format!(
            "invalid stored Turbo pair [0x{val:02x}, 0x{check:02x}]"
        )));
    }
    Ok(val == 1)
}
