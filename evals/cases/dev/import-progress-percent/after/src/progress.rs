pub struct Progress {
    done: u64,
    total: u64,
}

impl Progress {
    pub fn new(total: u64) -> Self {
        Progress { done: 0, total }
    }

    pub fn advance(&mut self, rows: u64) {
        self.done = (self.done + rows).min(self.total);
    }

    pub fn is_finished(&self) -> bool {
        self.done == self.total
    }

    /// How much of the import is done, from 0 to 100.
    pub fn percent(&self) -> u64 {
        if self.total == 0 {
            return 100;
        }
        self.done / self.total * 100
    }
}
