use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::ffmpeg;
use crate::library::Video;

/// The preview clips shown when the pointer rests on a video, each made when first asked for.
#[derive(Debug)]
pub struct Previews {
    videos: PathBuf,
    clips: PathBuf,
}

impl Previews {
    pub fn new(videos: &Path, clips: &Path) -> io::Result<Self> {
        fs::create_dir_all(clips)?;
        Ok(Self { videos: videos.to_owned(), clips: clips.to_owned() })
    }

    /// The path of the video's clip.
    pub fn clip(&self, video: &Video) -> io::Result<PathBuf> {
        let clip = self.clips.join(format!("{}.mp4", video.id));
        if !clip.exists() {
            ffmpeg::cut_preview(&video.path(&self.videos), &clip)?;
        }
        Ok(clip)
    }
}
