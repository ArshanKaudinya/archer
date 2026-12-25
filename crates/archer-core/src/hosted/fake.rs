use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use serde_json::{Value, json};
use tempfile::TempDir;

use super::Provider;

/// A provider's program that prints what it is told to and keeps what it was asked.
pub(crate) struct FakeProgram {
    dir: TempDir,
}

impl FakeProgram {
    /// One that answers every question with `value`, for 2,400 tokens read and 100 written, and
    /// 1.2 cents where the program says what it costs.
    pub(crate) fn answering(provider: Provider, value: &Value) -> FakeProgram {
        let printed = match provider {
            Provider::Claude => json!({
                "structured_output": value,
                "total_cost_usd": 0.012,
                "usage": {
                    "input_tokens": 500, "cache_creation_input_tokens": 1500,
                    "cache_read_input_tokens": 400, "output_tokens": 100,
                },
            })
            .to_string(),
            Provider::Codex => [
                json!({ "type": "turn.started" }),
                json!({ "type": "item.completed", "item": {
                    "id": "item_0", "type": "agent_message", "text": value.to_string(),
                } }),
                json!({ "type": "turn.completed", "usage": {
                    "input_tokens": 2400, "cached_input_tokens": 400, "output_tokens": 100,
                } }),
            ]
            .map(|event| event.to_string())
            .join("\n"),
        };
        FakeProgram::printing(provider, &printed, 0)
    }

    pub(crate) fn printing(provider: Provider, printed: &str, status: u8) -> FakeProgram {
        let dir = TempDir::new().unwrap();
        let folder = dir.path().display();
        fs::create_dir(dir.path().join("bin")).unwrap();
        fs::write(dir.path().join("printed"), printed).unwrap();
        let script = format!(
            "#!/bin/sh\necho asked >> '{folder}/questions'\n\
             printf '%s\\n' \"$@\" > '{folder}/arguments'\npwd > '{folder}/ran-in'\n\
             find . -type f > '{folder}/files'\ncat > '{folder}/prompt'\n\
             cat '{folder}/printed'\nexit {status}\n"
        );
        // Written by a child process, so that no other thread's child can hold it open for
        // writing when it runs.
        let written = Command::new("/bin/sh")
            .args(["-c", r#"printf '%s' "$2" > "$1" && chmod 755 "$1""#, "sh"])
            .arg(dir.path().join("bin").join(provider.program()))
            .arg(script)
            .status()
            .unwrap();
        assert!(written.success());
        FakeProgram { dir }
    }

    /// The folder that holds only this program.
    pub(crate) fn folder(&self) -> PathBuf {
        self.dir.path().join("bin")
    }

    /// Archer's `PATH` with this program on it, and the `cat` it runs.
    pub(crate) fn search_path(&self) -> OsString {
        std::env::join_paths([self.folder(), "/bin".into(), "/usr/bin".into()]).unwrap()
    }

    /// The last arguments it was given, one a line.
    pub(crate) fn arguments(&self) -> String {
        fs::read_to_string(self.dir.path().join("arguments")).unwrap()
    }

    /// The folder it last ran in.
    pub(crate) fn ran_in(&self) -> PathBuf {
        PathBuf::from(fs::read_to_string(self.dir.path().join("ran-in")).unwrap().trim_end())
    }

    /// The files in the folder it last ran in, sorted.
    pub(crate) fn files(&self) -> Vec<String> {
        let files = fs::read_to_string(self.dir.path().join("files")).unwrap();
        let mut files: Vec<String> = files.lines().map(|path| path[2..].to_owned()).collect();
        files.sort();
        files
    }

    /// How many questions it was asked.
    pub(crate) fn questions(&self) -> usize {
        fs::read_to_string(self.dir.path().join("questions"))
            .map_or(0, |asked| asked.lines().count())
    }

    /// The last prompt it read.
    pub(crate) fn prompt(&self) -> String {
        fs::read_to_string(self.dir.path().join("prompt")).unwrap()
    }
}

/// Whether every object in `schema` requires each of its properties and allows no other, as
/// `OpenAI` demands.
pub(crate) fn is_strict(schema: &Value) -> bool {
    let is_strict_object = |object: &serde_json::Map<String, Value>| {
        let Some(properties) = object.get("properties").and_then(Value::as_object) else {
            return true;
        };
        let required = object.get("required").and_then(Value::as_array);
        object.get("additionalProperties") == Some(&json!(false))
            && required.is_some_and(|required| {
                properties.keys().all(|name| required.contains(&json!(name)))
            })
    };
    match schema {
        Value::Object(object) => is_strict_object(object) && object.values().all(is_strict),
        Value::Array(items) => items.iter().all(is_strict),
        _ => true,
    }
}
