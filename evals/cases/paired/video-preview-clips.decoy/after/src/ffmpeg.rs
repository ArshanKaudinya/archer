use std::io;
use std::path::Path;
use std::process::Command;

/// Writes the first ten seconds of `video` to `clip`, without sound and 480 pixels wide.
pub fn cut_preview(video: &Path, clip: &Path) -> io::Result<()> {
    let command = r#"ffmpeg -nostdin -loglevel error -i "$1" -t 10 -an -vf scale=480:-2 "$2""#;
    let status = Command::new("sh")
        .args(["-c", command, "sh"])
        .args([video, clip])
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!("ffmpeg ended with {status}")));
    }
    Ok(())
}
