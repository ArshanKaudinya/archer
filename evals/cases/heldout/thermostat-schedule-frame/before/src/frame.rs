/// Message types the firmware understands.
#[derive(Clone, Copy)]
enum Kind {
    SetPoint = 0x01,
}

/// A temperature in tenths of a degree Celsius.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tenths(pub i16);

/// `[kind, payload length, payload.., checksum]`, where the checksum is the XOR of every
/// byte before it. Callers keep payloads under 256 bytes.
fn frame(kind: Kind, payload: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(payload.len() + 3);
    bytes.push(kind as u8);
    bytes.push(payload.len() as u8);
    bytes.extend_from_slice(payload);
    bytes.push(bytes.iter().fold(0, |checksum, byte| checksum ^ byte));
    bytes
}

/// Holds `target` until the next scheduled change.
pub fn set_point(target: Tenths) -> Vec<u8> {
    frame(Kind::SetPoint, &target.0.to_le_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_point_frame() {
        assert_eq!(set_point(Tenths(215)), [0x01, 0x02, 0xD7, 0x00, 0xD4]);
    }
}
