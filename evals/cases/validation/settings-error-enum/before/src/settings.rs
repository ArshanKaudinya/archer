/// The settings of a site, from its `site.conf`: one `key = value` a line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub title: String,
    pub posts_per_page: usize,
}

pub fn parse(text: &str) -> Result<Settings, String> {
    let mut title = None;
    let mut posts_per_page = 10;
    for (index, line) in text.lines().enumerate() {
        let number = index + 1;
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) =
            line.split_once('=').ok_or(format!("line {number}: expected key = value"))?;
        let value = value.trim();
        match key.trim() {
            "title" => title = Some(value.to_owned()),
            "posts_per_page" => {
                posts_per_page = match value.parse() {
                    Ok(count) if count > 0 => count,
                    _ => {
                        return Err(format!("line {number}: posts_per_page must be at least 1"));
                    }
                };
            }
            other => return Err(format!("line {number}: unknown key {other}")),
        }
    }
    Ok(Settings { title: title.ok_or("title is missing")?, posts_per_page })
}
