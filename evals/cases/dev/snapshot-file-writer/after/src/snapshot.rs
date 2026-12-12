use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

const MAGIC: &[u8; 4] = b"SNP1";

/// Writes `bytes` to `path` through a temporary file, so readers never see half a snapshot.
/// The file starts with a magic number and a checksum of `bytes`.
pub fn save(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temporary = path.with_extension("tmp");
    let mut file = File::create(&temporary)?;
    file.write_all(MAGIC)?;
    file.write_all(&checksum(bytes).to_le_bytes())?;
    file.write(bytes)?;
    file.sync_all()?;
    fs::rename(&temporary, path)
}

fn checksum(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0_u32, |sum, &byte| sum.rotate_left(5) ^ u32::from(byte))
}
