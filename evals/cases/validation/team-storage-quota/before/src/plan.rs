const GIB: u64 = 1024 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    Free,
    Studio,
}

impl Plan {
    pub fn storage_bytes(self) -> u64 {
        match self {
            Plan::Free => 5 * GIB,
            Plan::Studio => 500 * GIB,
        }
    }
}
