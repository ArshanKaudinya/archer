use std::fmt;

use crate::team::Team;

#[derive(Debug, PartialEq, Eq)]
pub enum UploadError {
    StorageFull { size: u64, free: u64 },
}

impl fmt::Display for UploadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UploadError::StorageFull { size, free } => {
                write!(f, "the file is {size} bytes and your team has {free} bytes left")
            }
        }
    }
}

impl std::error::Error for UploadError {}

/// Counts an upload of `size` bytes against the storage of `team`, or refuses it.
pub fn accept(team: &mut Team, size: u64) -> Result<(), UploadError> {
    let free = team.free_bytes();
    if size > free {
        return Err(UploadError::StorageFull { size, free });
    }
    team.used_bytes += size;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{accept, UploadError};
    use crate::plan::Plan;
    use crate::team::Team;

    #[test]
    fn an_upload_that_does_not_fit_says_how_much_is_left() {
        let used_bytes = Plan::Free.storage_bytes() - 10;
        let mut team = Team { name: "atlas".to_owned(), plan: Plan::Free, used_bytes };

        assert_eq!(accept(&mut team, 11), Err(UploadError::StorageFull { size: 11, free: 10 }));
        assert_eq!(accept(&mut team, 10), Ok(()));
        assert_eq!(team.free_bytes(), 0);
    }
}
