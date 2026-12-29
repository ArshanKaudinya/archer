use std::fmt;

/// A position past the end of the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoSuchPosition(pub usize);

impl fmt::Display for NoSuchPosition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the queue has no track at position {}", self.0)
    }
}

impl std::error::Error for NoSuchPosition {}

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

    /// Moves the track at `from` so that it ends up at `to`. The playing track keeps playing,
    /// wherever it lands.
    pub fn move_track(&mut self, from: usize, to: usize) -> Result<(), NoSuchPosition> {
        for position in [from, to] {
            if position >= self.tracks.len() {
                return Err(NoSuchPosition(position));
            }
        }
        let track = self.tracks.remove(from);
        self.tracks.insert(to, track);
        self.current = if self.current == from {
            to
        } else if from < self.current && self.current <= to {
            self.current - 1
        } else if to <= self.current && self.current < from {
            self.current + 1
        } else {
            self.current
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{NoSuchPosition, Queue};

    fn queue() -> Queue {
        Queue::new(["a", "b", "c", "d"].map(str::to_owned).to_vec())
    }

    #[test]
    fn a_moved_track_ends_up_at_its_new_position() {
        let mut queue = queue();

        assert_eq!(queue.move_track(0, 2), Ok(()));
        assert_eq!(queue.tracks(), ["b", "c", "a", "d"]);
        assert_eq!(queue.move_track(3, 0), Ok(()));
        assert_eq!(queue.tracks(), ["d", "b", "c", "a"]);
    }

    #[test]
    fn the_playing_track_keeps_playing_after_any_move() {
        for from in 0..4 {
            for to in 0..4 {
                for skips in 0..4 {
                    let mut queue = queue();
                    for _ in 0..skips {
                        queue.skip();
                    }
                    let playing = queue.playing().map(str::to_owned);

                    assert_eq!(queue.move_track(from, to), Ok(()));

                    assert_eq!(queue.playing().map(str::to_owned), playing, "{from} to {to}");
                }
            }
        }
    }

    #[test]
    fn a_position_outside_the_queue_is_refused() {
        let mut queue = queue();

        assert_eq!(queue.move_track(0, 4), Err(NoSuchPosition(4)));
        assert_eq!(queue.move_track(4, 0), Err(NoSuchPosition(4)));
        assert_eq!(queue.tracks(), ["a", "b", "c", "d"]);
    }
}
