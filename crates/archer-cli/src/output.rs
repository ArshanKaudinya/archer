//! Writing results and errors, as text or as JSON.
//!
//! Every command writes through [`Output`], so `--json` behaves the same everywhere and a
//! closed pipe (`archer findings | head`) ends the command quietly instead of panicking.

use std::error::Error;
use std::fmt;
use std::io::{self, Write};

use archer_core::escape;
use serde::Serialize;

/// Where a command writes its results.
pub(crate) struct Output {
    json: bool,
    stdout: io::StdoutLock<'static>,
}

impl Output {
    pub(crate) fn new(json: bool) -> Self {
        Self { json, stdout: io::stdout().lock() }
    }

    /// Whether the user asked for JSON.
    pub(crate) fn is_json(&self) -> bool {
        self.json
    }

    /// Standard output itself, for a command that speaks a protocol of its own on it.
    pub(crate) fn protocol_stream(&mut self) -> &mut impl Write {
        &mut self.stdout
    }

    /// Writes one line of text. Callers escape text from outside Archer first.
    pub(crate) fn line(&mut self, text: impl fmt::Display) -> io::Result<()> {
        writeln!(self.stdout, "{text}")
    }

    /// Writes `value` as one line of JSON.
    pub(crate) fn json(&mut self, value: &impl Serialize) -> io::Result<()> {
        // `io::Error::from` keeps the kind of a write error, so a closed pipe stays recognisable.
        serde_json::to_writer(&mut self.stdout, value).map_err(io::Error::from)?;
        writeln!(self.stdout)
    }
}

/// A failure explained in words, for errors that start in the CLI itself.
#[derive(Debug)]
pub(crate) struct Message(pub(crate) String);

impl fmt::Display for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Error for Message {}

/// What a command returns when it fails.
pub(crate) type Failure = Box<dyn Error>;

/// Prints `error` and every cause not already part of its message: as escaped text on stderr,
/// or as JSON on stdout when the user asked for JSON, so a script reads it where it reads
/// results.
pub(crate) fn report(error: &dyn Error, json: bool) {
    let message = error.to_string();
    let causes = new_causes(error);

    if json {
        let value =
            serde_json::json!({ "v": 1, "error": { "message": message, "causes": causes } });
        let _ = Output::new(true).json(&value);
    } else {
        let mut stderr = io::stderr().lock();
        let _ = writeln!(stderr, "archer: {}", escape::for_display(&message));
        for cause in causes {
            let _ = writeln!(stderr, "  because: {}", escape::for_display(&cause));
        }
    }
}

/// `error` and every cause not already part of its message, joined with `: ` and escaped onto
/// one line.
pub(crate) fn one_line(error: &dyn Error) -> String {
    let mut text = error.to_string();
    for cause in new_causes(error) {
        text.push_str(": ");
        text.push_str(&cause);
    }
    escape::for_display(&text).into_owned()
}

/// The messages of `error`'s causes, leaving out any already contained in what came before.
fn new_causes(error: &dyn Error) -> Vec<String> {
    let mut said = error.to_string();
    let mut causes = Vec::new();
    let mut cause = error.source();
    while let Some(source) = cause {
        let text = source.to_string();
        if !said.contains(&text) {
            said.push_str(&text);
            causes.push(text);
        }
        cause = source.source();
    }
    causes
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fmt;

    #[derive(Debug)]
    struct Layer(&'static str, Option<Box<Layer>>);

    impl fmt::Display for Layer {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.0)
        }
    }

    impl Error for Layer {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            self.1.as_deref().map(|layer| layer as &(dyn Error + 'static))
        }
    }

    #[test]
    fn a_cause_already_in_the_message_is_not_repeated() {
        let error = Layer(
            "could not open the database: disk full",
            Some(Box::new(Layer("disk full", Some(Box::new(Layer("errno 28", None)))))),
        );

        assert_eq!(super::new_causes(&error), ["errno 28"]);
    }

    #[test]
    fn one_line_joins_new_causes_and_escapes_them() {
        let error = Layer("bad ref \u{1b}[2J", Some(Box::new(Layer("line\nbreak", None))));
        let error = Layer("cannot run\u{2028}git", Some(Box::new(error)));

        assert_eq!(
            super::one_line(&error),
            r"cannot run\u{2028}git: bad ref \u{001B}[2J: line\nbreak"
        );
    }
}
