//! The colors of the screens. They come from the terminal's own 16, so they suit its theme,
//! and only repeat what a word already says.

use std::ffi::OsStr;

use archer_core::finding::Severity;
use ratatui::style::{Color, Modifier, Style};

/// Whether the screens use color besides bold, dim and reverse video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Palette {
    Colored,
    Plain,
}

impl Palette {
    /// The palette `NO_COLOR` asks for: <https://no-color.org> turns color off when it is set
    /// to anything but nothing.
    pub(crate) fn from_env() -> Palette {
        Palette::for_no_color(std::env::var_os("NO_COLOR").as_deref())
    }

    fn for_no_color(no_color: Option<&OsStr>) -> Palette {
        if no_color.is_some_and(|value| !value.is_empty()) {
            Palette::Plain
        } else {
            Palette::Colored
        }
    }

    /// How the word for `severity` is drawn.
    pub(super) fn severity(self, severity: Severity) -> Style {
        let style = Style::new();
        match (self, severity) {
            (Palette::Plain, _) => style,
            (Palette::Colored, Severity::Critical) => {
                style.fg(Color::Red).add_modifier(Modifier::BOLD | Modifier::REVERSED)
            }
            (Palette::Colored, Severity::High) => style.fg(Color::Red),
            (Palette::Colored, Severity::Medium) => style.fg(Color::Yellow),
            (Palette::Colored, Severity::Low) => style.fg(Color::Cyan),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_color_set_to_anything_but_nothing_turns_color_off() {
        let palette = |value: Option<&str>| Palette::for_no_color(value.map(OsStr::new));

        assert_eq!(palette(None), Palette::Colored);
        assert_eq!(palette(Some("")), Palette::Colored);
        assert_eq!(palette(Some("1")), Palette::Plain);
        assert_eq!(palette(Some("0")), Palette::Plain);
    }

    #[test]
    fn every_severity_looks_different_and_a_plain_one_has_no_style() {
        for (i, severity) in Severity::ALL.into_iter().enumerate() {
            assert_eq!(Palette::Plain.severity(severity), Style::new());
            for other in &Severity::ALL[i + 1..] {
                let (one, two) = (Palette::Colored.severity(severity), *other);
                assert_ne!(one, Palette::Colored.severity(two), "{severity} and {other}");
            }
        }
    }
}
