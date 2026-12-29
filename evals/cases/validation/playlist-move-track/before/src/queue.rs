/// The tracks to play and which of them is playing.
#[derive(Debug, Default)]
pub struct Queue {
    tracks: Vec<String>,
    /// The position of the playing track. Always inside `tracks`, unless that is empty.
    current: usize,
}

impl Queue {
    pub fn new(tracks: Vec<String>) -> Self {
        Self { tracks, current: 0 }
    }

    pub fn tracks(&self) -> &[String] {
        &self.tracks
    }

    pub fn playing(&self) -> Option<&str> {
        self.tracks.get(self.current).map(String::as_str)
    }

    /// Goes on to the next track. Returns false, and stays, on the last one.
    pub fn skip(&mut self) -> bool {
        let has_next = self.current + 1 < self.tracks.len();
        if has_next {
            self.current += 1;
        }
        has_next
    }
}
