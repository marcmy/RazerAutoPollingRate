pub const RAZER_REPORT_LENGTH: usize = 90;

/// Builds a 90-byte Razer HID feature report.
/// Byte 88 is the XOR checksum over bytes `2..=87` (bytes 0 and 1 are excluded).
pub fn get_razer_report(
    transaction_id: u8,
    command_class: u8,
    command_id: u8,
    data_size: u8,
    argument0: u8,
    argument1: u8,
) -> [u8; RAZER_REPORT_LENGTH] {
    let mut msg = [0u8; RAZER_REPORT_LENGTH];
    msg[0] = 0x00;
    msg[1] = transaction_id;
    msg[5] = data_size;
    msg[6] = command_class;
    msg[7] = command_id;
    msg[8] = argument0;
    msg[9] = argument1;

    let mut crc = 0u8;
    for &byte in &msg[2..88] {
        crc ^= byte;
    }
    msg[88] = crc;
    msg[89] = 0x00;
    msg
}
