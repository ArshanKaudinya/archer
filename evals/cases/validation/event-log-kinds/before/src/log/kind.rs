/// What happened to the document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Created,
    Edited,
    Shared,
    Deleted,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Created, Kind::Edited, Kind::Shared, Kind::Deleted];

    pub fn to_byte(self) -> u8 {
        self as u8
    }

    pub fn from_byte(byte: u8) -> Option<Kind> {
        Kind::ALL.get(usize::from(byte)).copied()
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Created => "created",
            Kind::Edited => "edited",
            Kind::Shared => "shared",
            Kind::Deleted => "deleted",
        }
    }
}
