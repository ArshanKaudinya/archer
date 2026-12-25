//! Codex, asked with `codex exec`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{self, Command};

use serde::Deserialize;

use super::{Answer, NoAnswer, Provider, Question};

/// Where the `ChatGPT` app for macOS keeps the `codex` it comes with.
pub(super) const APP_FOLDER: &str = "/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin";

/// How long the model thinks. At `medium` it answered most questions without thinking at all.
const EFFORT: &str = "high";

/// What runs commands, which is how the model reads files.
const SHELL_FEATURES: [&str; 2] = ["shell_tool", "unified_exec"];

/// What else would give the model something to do besides answering. Codex has no one switch for
/// it.
const FEATURES_OFF: [&str; 11] = [
    "hooks",
    "plugins",
    "apps",
    "multi_agent",
    "browser_use",
    "computer_use",
    "view_image",
    "goals",
    "image_generation",
    "sleep_tool",
    "tool_suggest",
];

/// Settings that keep the web, approvals, and what Codex tells the model of your computer and
/// skills out of the question.
const SETTINGS: [&str; 9] = [
    "web_search=\"disabled\"",
    "approval_policy=\"never\"",
    "skills.include_instructions=false",
    "skills.bundled.enabled=false",
    "include_environment_context=false",
    "include_permissions_instructions=false",
    "include_apps_instructions=false",
    "project_doc_max_bytes=0",
    // What a command prints is sent again with every later step.
    "tool_output_token_limit=5000",
];

/// What a command may touch: it reads the folder Codex runs in and the system's own programs,
/// writes nothing, has no network, and sees none of Archer's environment.
const SANDBOX: [&str; 4] = [
    "default_permissions=\"archer\"",
    "permissions.archer.filesystem={\":minimal\"=\"read\",\":slash_tmp\"=\"deny\",\
     \":tmpdir\"=\"deny\",\":workspace_roots\"={\".\"=\"read\"}}",
    "permissions.archer.network={enabled=false}",
    "shell_environment_policy={inherit=\"none\",set={PATH=\"/usr/bin:/bin\"}}",
];

/// Runs in the folder of the question's files, or without files in an empty folder in `dir` with
/// no shell, and without your settings or a saved session. The [`SANDBOX`] holds for every tool
/// Codex gives the model. With `--strict-config` a Codex too old to know the sandbox's settings
/// fails, where it would otherwise let the model read everything you can. Your own `AGENTS.md`
/// in the Codex folder is still read; Codex cannot leave it out.
pub(super) fn command(program: &Path, dir: &Path, question: &Question<'_>) -> io::Result<Command> {
    let system = kept(dir, "md", question.system)?;
    let schema = kept(dir, "json", &question.schema.to_string())?;
    let mut command = Command::new(program);
    command
        .args(["exec", "--model", Provider::Codex.model(), "--json", "--color", "never"])
        .args(["--strict-config", "--ephemeral", "--skip-git-repo-check"])
        .args(["--ignore-user-config", "--ignore-rules", "--no-subagents"]);
    for feature in FEATURES_OFF {
        command.args(["--disable", feature]);
    }
    for setting in SETTINGS.iter().chain(&SANDBOX) {
        command.args(["-c", setting]);
    }
    if let Some(files) = question.files {
        command.current_dir(files);
    } else {
        for feature in SHELL_FEATURES {
            command.args(["--disable", feature]);
        }
        let empty = dir.join("empty");
        fs::create_dir_all(&empty)?;
        command.current_dir(empty);
    }
    command
        .args(["-c", &format!("model_reasoning_effort=\"{EFFORT}\"")])
        // Not a TOML string, so taken as it is written.
        .arg("-c")
        .arg(format!("model_instructions_file={}", system.display()))
        .arg("--output-schema")
        .arg(schema)
        .arg("-");
    Ok(command)
}

/// The file of `dir` that holds `text`, named for what it holds, so that questions asked at
/// the same time can share it. It appears whole.
fn kept(dir: &Path, extension: &str, text: &str) -> io::Result<PathBuf> {
    let name = blake3::hash(text.as_bytes()).to_hex();
    let path = dir.join(format!("{name}.{extension}"));
    if !path.exists() {
        let partial = dir.join(format!("{name}.{extension}.{}", process::id()));
        fs::write(&partial, text)?;
        fs::rename(partial, &path)?;
    }
    Ok(path)
}

/// Reads the events `codex exec --json` prints, one a line. The answer is the last message.
pub(super) fn read(printed: &[u8]) -> Result<Answer, NoAnswer> {
    let mut message = None;
    let mut usage = Usage::default();
    let mut said = None;
    for line in printed.split(|&byte| byte == b'\n').filter(|line| !line.trim_ascii().is_empty()) {
        let event =
            serde_json::from_slice(line).map_err(|error| NoAnswer::Garbled(error.to_string()))?;
        match event {
            Event::Item { item: Item::Message { text } } => message = Some(text),
            Event::Completed { usage: used } => usage = used,
            Event::Failed { error: Failed { message } } => return Err(NoAnswer::Said(message)),
            // It also says so when it connects again, and then goes on.
            Event::Error { message } => said = Some(message),
            Event::Item { item: Item::Other } | Event::Other => {}
        }
    }
    let message = message.ok_or_else(|| {
        said.map_or_else(|| NoAnswer::Garbled("it gave no message".to_owned()), NoAnswer::Said)
    })?;
    let value = serde_json::from_str(&message).map_err(|_| NoAnswer::Said(message))?;
    Ok(Answer {
        value,
        prompt_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cost_micros: None,
    })
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Event {
    #[serde(rename = "item.completed")]
    Item { item: Item },
    #[serde(rename = "turn.completed")]
    Completed { usage: Usage },
    #[serde(rename = "turn.failed")]
    Failed { error: Failed },
    #[serde(rename = "error")]
    Error { message: String },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Item {
    #[serde(rename = "agent_message")]
    Message { text: String },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Failed {
    message: String,
}

/// The tokens of a question, those of the instructions Codex adds included.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Usage {
    input_tokens: u32,
    output_tokens: u32,
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Duration;

    use serde_json::json;

    use super::*;
    use crate::hosted::fake::FakeProgram;
    use crate::hosted::{HostedError, HostedModel};

    fn ask(codex: &FakeProgram) -> Result<Answer, HostedError> {
        ask_with(codex, None)
    }

    fn ask_with(codex: &FakeProgram, files: Option<&Path>) -> Result<Answer, HostedError> {
        let dir = codex.folder().with_file_name("kept");
        let model = HostedModel::new(Provider::Codex, codex.search_path(), &[], dir);
        let schema = json!({ "type": "object" });
        let question = Question { system: "Review.", prompt: "<diff>", schema: &schema, files };
        model.ask(&question, Duration::from_secs(60))
    }

    fn failure(events: &str, status: u8) -> String {
        ask(&FakeProgram::printing(Provider::Codex, events, status)).unwrap_err().to_string()
    }

    /// The value of the option `name`, one argument a line.
    fn given<'a>(arguments: &'a str, name: &str) -> &'a str {
        let mut rest = arguments.lines().skip_while(|argument| *argument != name);
        rest.nth(1).unwrap()
    }

    #[test]
    fn without_files_codex_is_given_nothing_to_use_and_runs_in_an_empty_folder() {
        let codex = FakeProgram::answering(Provider::Codex, &json!({}));

        ask(&codex).unwrap();

        let arguments = codex.arguments();
        assert_eq!(given(&arguments, "--model"), "gpt-6-luna");
        for argument in ["--ephemeral", "--ignore-user-config", "--ignore-rules", "--no-subagents"]
        {
            assert!(arguments.lines().any(|given| given == argument), "{argument}");
        }
        assert_sandboxed(&arguments);
        for feature in ["shell_tool", "unified_exec", "hooks", "plugins", "apps", "view_image"] {
            assert!(arguments.contains(&format!("--disable\n{feature}\n")), "{feature}");
        }
        assert!(arguments.contains("web_search=\"disabled\"\n"));
        assert_eq!(fs::read_dir(codex.ran_in()).unwrap().count(), 0);
    }

    /// `--sandbox` would replace the settings, and without `--strict-config` a Codex that does
    /// not know them would run without them.
    fn assert_sandboxed(arguments: &str) {
        assert!(arguments.lines().any(|given| given == "--strict-config"));
        assert!(arguments.lines().all(|given| given != "--sandbox"));
        for setting in SANDBOX {
            assert!(arguments.contains(&format!("-c\n{setting}\n")), "{setting}");
        }
    }

    #[test]
    fn with_files_codex_runs_among_them_with_a_sandboxed_shell() {
        let codex = FakeProgram::answering(Provider::Codex, &json!({}));
        let files = codex.folder().with_file_name("checkout");
        fs::create_dir(&files).unwrap();
        fs::write(files.join("a.py"), "x = 1").unwrap();

        ask_with(&codex, Some(&files)).unwrap();

        let arguments = codex.arguments();
        assert_eq!(codex.files(), ["a.py"]);
        assert_sandboxed(&arguments);
        assert!(!arguments.contains("shell_tool") && !arguments.contains("unified_exec"));
        assert!(arguments.contains("--disable\nhooks\n"));
    }

    #[test]
    fn the_instructions_and_the_schema_are_given_as_files() {
        let codex = FakeProgram::answering(Provider::Codex, &json!({}));

        ask(&codex).unwrap();
        ask(&codex).unwrap();

        let arguments = codex.arguments();
        let system =
            arguments.lines().find_map(|line| line.strip_prefix("model_instructions_file="));
        assert_eq!(fs::read_to_string(system.unwrap()).unwrap(), "Review.");
        let schema = given(&arguments, "--output-schema");
        assert_eq!(fs::read_to_string(schema).unwrap(), r#"{"type":"object"}"#);
        let kept = fs::read_dir(codex.folder().with_file_name("kept")).unwrap().count();
        assert_eq!(kept, 3, "the two files and the empty folder");
    }

    #[test]
    fn the_last_message_is_the_answer_even_after_codex_connected_again() {
        let events = [
            json!({ "type": "error", "message": "Reconnecting... 1/5" }),
            json!({ "type": "item.completed", "item": { "type": "reasoning", "text": "Hm" } }),
            json!({ "type": "item.completed", "item": { "type": "agent_message", "text": "One moment." } }),
            json!({ "type": "item.completed", "item": { "type": "agent_message", "text": "{\"a\":1}" } }),
            json!({ "type": "turn.completed", "usage": { "input_tokens": 9, "output_tokens": 4 } }),
        ]
        .map(|event| event.to_string())
        .join("\n");

        let answer = ask(&FakeProgram::printing(Provider::Codex, &events, 0)).unwrap();

        assert_eq!(answer.value, json!({ "a": 1 }));
        assert_eq!((answer.prompt_tokens, answer.output_tokens), (9, 4));
    }

    #[test]
    fn a_codex_without_an_answer_says_why() {
        assert_eq!(
            failure(r#"{"type":"error","message":"You've hit your usage limit."}"#, 1),
            "`codex` failed (exit status: 1): You've hit your usage limit."
        );
        assert_eq!(
            failure(r#"{"type":"turn.failed","error":{"message":"No \u001b[2J"}}"#, 0),
            "the answer of `codex` could not be read: No \\u{001B}[2J"
        );
        let prose =
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"I cannot."}}"#;
        assert_eq!(failure(prose, 0), "the answer of `codex` could not be read: I cannot.");
        assert_eq!(failure("", 0), "the answer of `codex` could not be read: it gave no message");
        assert!(failure("{\"type\":", 0).contains("could not be read: EOF"));
    }

    #[test]
    fn output_without_a_reason_leaves_it_to_what_codex_wrote_beside_it() {
        assert!(matches!(read(b""), Err(NoAnswer::Garbled(_))));
    }
}
