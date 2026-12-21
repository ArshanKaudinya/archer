use std::io::{self, Read, Write};

use super::Kind;

/// One event, at a Unix time in seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Record {
    pub kind: Kind,
    pub at: u64,
}

pub fn write(out: &mut impl Write, record: Record) -> io::Result<()> {
    let mut bytes = [0; 9];
    bytes[0] = record.kind.to_byte();
    bytes[1..].copy_from_slice(&record.at.to_le_bytes());
    out.write_all(&bytes)
}

/// Every record of a log file.
pub fn read(mut input: impl Read) -> io::Result<Vec<Record>> {
    let mut bytes = Vec::new();
    input.read_to_end(&mut bytes)?;
    let records = bytes.chunks_exact(9);
    if !records.remainder().is_empty() {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the log ends inside a record"));
    }
    records
        .map(|record| {
            let kind = Kind::from_byte(record[0])
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unknown event kind"))?;
            let mut at = [0; 8];
            at.copy_from_slice(&record[1..]);
            Ok(Record { kind, at: u64::from_le_bytes(at) })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{read, write, Record};
    use crate::log::Kind;

    #[test]
    fn a_log_is_read_as_it_was_written() {
        let records = [
            Record { kind: Kind::Created, at: 100 },
            Record { kind: Kind::Renamed, at: 250 },
            Record { kind: Kind::Unshared, at: 300 },
        ];
        let mut file = Vec::new();
        for record in records {
            write(&mut file, record).unwrap();
        }

        assert_eq!(read(file.as_slice()).unwrap(), records);
    }
}
