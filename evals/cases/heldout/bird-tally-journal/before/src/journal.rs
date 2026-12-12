use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

/// Sightings per species, stored as `species<TAB>count` lines.
pub type Tally = BTreeMap<String, u32>;

pub fn load(path: &Path) -> io::Result<Tally> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    Ok(text
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter_map(|(species, count)| Some((species.to_owned(), count.parse().ok()?)))
        .collect())
}

pub fn save(path: &Path, tally: &Tally) -> io::Result<()> {
    let text: String = tally
        .iter()
        .map(|(species, count)| format!("{species}\t{count}\n"))
        .collect();
    fs::write(path, text)
}

/// Adds one sighting and returns the species' new count.
pub fn record(path: &Path, species: &str) -> io::Result<u32> {
    let mut tally = load(path)?;
    let count = tally.entry(species.to_owned()).or_insert(0);
    *count += 1;
    let count = *count;
    save(path, &tally)?;
    Ok(count)
}
