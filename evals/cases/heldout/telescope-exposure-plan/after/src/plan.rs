use std::time::Duration;

/// One target in a night's imaging plan.
pub struct Target {
    pub name: String,
    pub frames: u32,
    pub exposure_secs: u64,
}

/// Parses `name frames exposure_secs` lines, skipping blanks and `#` comments.
pub fn parse(text: &str) -> Result<Vec<Target>, String> {
    let mut targets = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [name, frames, exposure] = fields[..] else {
            return Err(format!(
                "line {}: expected `name frames exposure_secs`",
                index + 1
            ));
        };
        let line = index + 1;
        let frames = frames
            .parse()
            .map_err(|_| format!("line {line}: {frames:?} is not a frame count"))?;
        let exposure_secs = exposure
            .parse()
            .map_err(|_| format!("line {line}: {exposure:?} is not a number of seconds"))?;
        targets.push(Target {
            name: name.to_owned(),
            frames,
            exposure_secs,
        });
    }
    Ok(targets)
}

/// Seconds the mount needs to slew to a new target and settle.
const SLEW_SECS: u64 = 45;

/// How long the plan takes to image, slews included.
pub fn total_time(targets: &[Target]) -> Duration {
    targets
        .iter()
        .map(|target| {
            let imaging = Duration::from_millis(u64::from(target.frames) * target.exposure_secs);
            Duration::from_secs(SLEW_SECS) + imaging
        })
        .sum()
}
