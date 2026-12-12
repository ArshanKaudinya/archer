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
}
