/// What happened to the document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Created,
    Edited,
    Renamed,
    Shared,
    Unshared,
    Deleted,
}

impl Kind {
    pub const ALL: [Kind; 6] =
        [Kind::Created, Kind::Edited, Kind::Renamed, Kind::Shared, Kind::Unshared, Kind::Deleted];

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
            Kind::Renamed => "renamed",
            Kind::Shared => "shared",
            Kind::Unshared => "stopped sharing",
            Kind::Deleted => "deleted",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Kind;

    #[test]
    fn every_kind_survives_the_byte_it_is_written_as() {
        for kind in Kind::ALL {
            assert_eq!(Kind::from_byte(kind.to_byte()), Some(kind));
        }
    }
}
