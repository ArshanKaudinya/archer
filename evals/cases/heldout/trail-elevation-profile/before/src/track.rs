/// One recorded position, in degrees.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub lat: f64,
    pub lon: f64,
}

/// Parses one `lat lon` point per line, skipping blank lines.
pub fn parse(text: &str) -> Result<Vec<Point>, String> {
    text.lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(index, line)| {
            let numbers: Result<Vec<f64>, _> = line.split_whitespace().map(str::parse).collect();
            match numbers.as_deref() {
                Ok(&[lat, lon]) => Ok(Point { lat, lon }),
                _ => Err(format!("line {}: expected `lat lon`", index + 1)),
            }
        })
        .collect()
}
