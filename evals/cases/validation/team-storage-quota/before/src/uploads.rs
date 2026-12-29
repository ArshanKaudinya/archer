use crate::team::Team;

#[derive(Debug, PartialEq, Eq)]
pub enum UploadError {
    StorageFull,
}

/// Counts an upload of `size` bytes against the storage of `team`, or refuses it.
pub fn accept(team: &mut Team, size: u64) -> Result<(), UploadError> {
    if team.used_bytes.saturating_add(size) > team.plan.storage_bytes() {
        return Err(UploadError::StorageFull);
    }
    team.used_bytes += size;
    Ok(())
}
