use std::path::{Path, PathBuf};

/// A video somebody uploaded.
#[derive(Debug, Clone)]
pub struct Video {
    pub id: u64,
    /// The name the uploader's file had. Uploads whose name holds a `/` are refused.
    pub file_name: String,
}

impl Video {
    /// Where the upload is kept: `<root>/<id>/<file name>`.
    pub fn path(&self, root: &Path) -> PathBuf {
        root.join(self.id.to_string()).join(&self.file_name)
    }
}
