use std::io;
use std::path::Path;
use std::process::Command;

/// Writes the first ten seconds of `video` to `clip`, without sound and 480 pixels wide.
pub fn cut_preview(video: &Path, clip: &Path) -> io::Result<()> {
    let command = format!(
        "ffmpeg -nostdin -loglevel error -i '{}' -t 10 -an -vf scale=480:-2 '{}'",
        video.display(),
        clip.display()
    );
    let status = Command::new("sh").arg("-c").arg(command).status()?;
    if !status.success() {
        return Err(io::Error::other(format!("ffmpeg ended with {status}")));
    }
    Ok(())
}
