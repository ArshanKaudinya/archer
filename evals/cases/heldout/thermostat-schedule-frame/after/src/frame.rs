/// Message types the firmware understands.
#[derive(Clone, Copy)]
enum Kind {
    SetPoint = 0x01,
    Schedule = 0x02,
}

/// A temperature in tenths of a degree Celsius.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tenths(pub i16);

/// From `start_minute` after midnight, hold `target`.
#[derive(Clone, Copy, Debug)]
pub struct Slot {
    pub start_minute: u16,
    pub target: Tenths,
}

/// The most slots whose 4-byte entries fit in one frame.
pub const MAX_SLOTS: usize = 63;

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

/// Replaces the daily schedule, or returns `None` when it has more than [`MAX_SLOTS`].
pub fn schedule(slots: &[Slot]) -> Option<Vec<u8>> {
    if slots.len() > MAX_SLOTS {
        return None;
    }
    let mut payload = Vec::with_capacity(slots.len() * 4);
    for slot in slots {
        payload.extend_from_slice(&slot.start_minute.to_be_bytes());
        payload.extend_from_slice(&slot.target.0.to_be_bytes());
    }
    Some(frame(Kind::Schedule, &payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_point_frame() {
        assert_eq!(set_point(Tenths(215)), [0x01, 0x02, 0xD7, 0x00, 0xD4]);
    }

    #[test]
    fn too_many_slots_are_refused() {
        let slot = Slot {
            start_minute: 0,
            target: Tenths(180),
        };
        assert!(schedule(&[slot; MAX_SLOTS]).is_some());
        assert!(schedule(&[slot; MAX_SLOTS + 1]).is_none());
    }
}
