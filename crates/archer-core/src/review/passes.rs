//! The review passes, as data: what each looks for, and how its answer is read.

use std::sync::LazyLock;

use serde_json::Value;

use crate::context::item::Source;
use crate::context::test_paths::is_test_path;
use crate::diff::FileDiff;
use crate::finding::{Category, Pass};

use super::triage::{Tag, is_prose};

/// One review pass. Every pass of a call shares the system message and the start of the user
/// message; only its instructions, at the end of the user message, and its schema differ.
#[derive(Debug)]
pub(crate) struct Definition {
    pub(crate) pass: Pass,
    /// What it looks for: the block that ends the user message of each of its calls.
    pub(crate) instructions: &'static str,
    /// What its answer must match. The model server applies it while sampling, so a schema
    /// that differs from another pass's costs no prompt tokens.
    pub(crate) schema: &'static LazyLock<Value>,
    /// The categories its findings may have, as its schema lists them.
    pub(crate) categories: &'static [Category],
    /// Stored with each of its findings. Raise it whenever its instructions, its schema or
    /// the shared `reviewer.md` change.
    pub(crate) prompt_version: u32,
    /// The context sources it reviews against besides the diff, which every call has: a call
    /// that reads no item of any of them does not run it. Empty when the diff is enough. The
    /// intent counts only when it holds a request from the agent's user or a linked issue,
    /// because commit messages and a branch name rarely say anything code can contradict.
    pub(crate) requires: &'static [Source],
    /// Whether a review is worth nothing without it, so that its answers about a call being
    /// invalid twice fail the review, rather than only leave that call unreviewed by it.
    pub(crate) essential: bool,
    /// The changes it reviews.
    pub(crate) runs_on: Changes,
    /// A line for each tag that focuses it, which its task gains when triage sets the tag.
    pub(crate) focus: &'static [(Tag, &'static str)],
}

/// The changes a pass reviews.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Changes {
    Any,
    /// A change with a changed file that is neither prose nor a test. A workflow, a
    /// Dockerfile or a settings file counts, because insecure settings live there.
    OutsideTests,
}

impl Changes {
    /// Whether the change `files`, the files a review reads, is one of these.
    pub(crate) fn include(self, files: &[FileDiff]) -> bool {
        match self {
            Changes::Any => true,
            Changes::OutsideTests => files
                .iter()
                .filter(|file| !file.hunks.is_empty())
                .any(|file| !is_prose(file.path()) && !is_test_path(file.path())),
        }
    }
}

/// Every pass that exists, in the order each call runs them. A [`Pass`] without an entry is
/// never run.
pub(crate) static PASSES: [&Definition; 3] = [&CORRECTNESS, &SECURITY, &INTENT];

pub(super) static CORRECTNESS: Definition = Definition {
    pass: Pass::Correctness,
    instructions: include_str!("../../prompts/correctness.md"),
    schema: &CORRECTNESS_SCHEMA,
    categories: &[Category::Logic, Category::ErrorHandling],
    prompt_version: 3,
    requires: &[],
    essential: true,
    runs_on: Changes::Any,
    focus: &[],
};

pub(super) const CORRECTNESS_SCHEMA_TEXT: &str =
    include_str!("../../prompts/correctness.schema.json");

/// Falls back to `Null` only if the embedded file is not JSON, which
/// `schema_requires_exactly_the_specified_fields` rules out for every build.
pub(super) static CORRECTNESS_SCHEMA: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(CORRECTNESS_SCHEMA_TEXT).unwrap_or_default());

pub(super) static SECURITY: Definition = Definition {
    pass: Pass::Security,
    instructions: include_str!("../../prompts/security.md"),
    schema: &SECURITY_SCHEMA,
    categories: &[Category::Security],
    prompt_version: 1,
    requires: &[],
    essential: false,
    runs_on: Changes::OutsideTests,
    focus: &SECURITY_FOCUS,
};

/// What the security pass checks first, for each tag that says where to look.
const SECURITY_FOCUS: [(Tag, &str); 8] = [
    (
        Tag::Auth,
        "authentication or authorization: is every action still checked against who asks, \
         and was any check removed or loosened?",
    ),
    (
        Tag::Input,
        "outside input: follow each value from a request, an argument, a file or the \
         environment to where it is used.",
    ),
    (Tag::Db, "a database: does every query pass outside values as parameters, never as SQL text?"),
    (
        Tag::Shell,
        "a shell or a command line: can an outside value reach the command or its arguments?",
    ),
    (Tag::Paths, "file paths: does each path built from a variable stay inside its folder?"),
    (
        Tag::Crypto,
        "cryptography or randomness: are secrets drawn from a secure generator, and is each \
         algorithm strong and used as intended?",
    ),
    (Tag::Web, "web settings: cookies, CORS, headers, TLS verification and raw HTML output."),
    (
        Tag::Config,
        "CI or deployment settings: untrusted input in a `run:` step, secrets in plain text, and \
         debug or permissive settings.",
    ),
];

pub(super) const SECURITY_SCHEMA_TEXT: &str = include_str!("../../prompts/security.schema.json");

/// Falls back to `Null` only if the embedded file is not JSON, which
/// `schema_requires_exactly_the_specified_fields` rules out for every build.
pub(super) static SECURITY_SCHEMA: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(SECURITY_SCHEMA_TEXT).unwrap_or_default());

pub(super) static INTENT: Definition = Definition {
    pass: Pass::Intent,
    instructions: include_str!("../../prompts/intent.md"),
    schema: &INTENT_SCHEMA,
    categories: &[Category::Intent, Category::Rule],
    prompt_version: 1,
    requires: &[Source::Intent, Source::Notes],
    essential: false,
    runs_on: Changes::Any,
    focus: &[],
};

pub(super) const INTENT_SCHEMA_TEXT: &str = include_str!("../../prompts/intent.schema.json");

/// Falls back to `Null` only if the embedded file is not JSON, which
/// `schema_requires_exactly_the_specified_fields` rules out for every build.
pub(super) static INTENT_SCHEMA: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(INTENT_SCHEMA_TEXT).unwrap_or_default());

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::refute;

    /// Each pass, the version of its prompt, and the hash of that prompt: `reviewer.md`, its
    /// instructions, its schema and its focus lines.
    const PINNED: [(Pass, u32, &str); 3] = [
        (Pass::Correctness, 3, "10bcfee2008371cdc1e66d5c9ed5a14b2446949a6bb8c530ff486534e7e65688"),
        (Pass::Security, 1, "f2da151bdf1f1628da9385aa29dbcea6b8e21669c34a33203031a40cd81f5962"),
        (Pass::Intent, 1, "3848e31acb7f7661cba73bcffc0745ed29fb950c8aab1fc093723c7b332ac982"),
    ];

    /// The version of the refutation prompt, which is no pass, and the hash of its prompt:
    /// `reviewer.md`, its instructions and its schema.
    const REFUTATION_PINNED: (u32, &str) =
        (1, "556d76e53d8b518379faa1d69f413e1ed7c236d1dd3b8b04717aec80007aa7f4");

    fn prompt_hash(definition: &Definition) -> String {
        let focus = definition.focus.iter().map(|(_, line)| *line);
        hash_of(definition.instructions, definition.schema, focus)
    }

    fn hash_of<'a>(
        instructions: &'a str,
        schema: &Value,
        focus: impl Iterator<Item = &'a str>,
    ) -> String {
        let mut hasher = blake3::Hasher::new();
        let schema = schema.to_string();
        let prompt = [include_str!("../../prompts/reviewer.md"), instructions, schema.as_str()];
        for part in prompt.into_iter().chain(focus.collect::<Vec<_>>()) {
            hasher.update(&(part.len() as u64).to_le_bytes());
            hasher.update(part.as_bytes());
        }
        hasher.finalize().to_hex().to_string()
    }

    #[test]
    fn a_pass_whose_prompt_changes_gets_a_new_prompt_version() {
        let passes: Vec<Pass> = PASSES.iter().map(|definition| definition.pass).collect();
        let pinned: Vec<Pass> = PINNED.iter().map(|(pass, _, _)| *pass).collect();
        assert_eq!(passes, pinned, "pin the prompt of every pass here");

        for (definition, (_, version, hash)) in PASSES.iter().zip(PINNED) {
            let actual = prompt_hash(definition);
            assert!(
                (definition.prompt_version, actual.as_str()) == (version, hash),
                "the prompt of the {} pass changed: raise its prompt_version in \
                 review/passes.rs past {version}, then pin the new version here with the hash \
                 {actual}",
                definition.pass
            );
        }
    }

    /// The version and hash of the whole-change pass's plan. Nothing stores its version, so
    /// it lives here: raise it with every change to the plan's prompt.
    const PLAN_PINNED: (u32, &str) =
        (1, "f86e56bddf2da20406506e7874eecc7d220fb903dad4695e8318202f511de0ae");

    /// The version and hash of the whole-change pass's answer, whose version its findings
    /// store.
    const ANSWER_PINNED: (u32, &str) =
        (1, "acf250f50e03fcb1c884144b18715505178631277a196bd72d4aab8f106f97a1");

    #[test]
    fn a_whole_change_call_whose_prompt_changes_gets_a_new_prompt_version() {
        use super::super::whole_change::{ANSWER, PLAN_INSTRUCTIONS, PLAN_SCHEMA};
        let (version, hash) = PLAN_PINNED;
        let actual = hash_of(PLAN_INSTRUCTIONS, &PLAN_SCHEMA, std::iter::empty());
        assert!(
            actual == hash,
            "the prompt of the whole_change_plan call changed: pin version {} and the hash \
             {actual} in PLAN_PINNED",
            version + 1
        );
        let (version, hash) = ANSWER_PINNED;
        let actual = prompt_hash(&ANSWER);
        assert!(
            (ANSWER.prompt_version, actual.as_str()) == (version, hash),
            "the prompt of the whole_change call changed: raise its prompt_version in \
             review/whole_change.rs past {version}, then pin the new version here with the hash \
             {actual}"
        );
    }

    #[test]
    fn a_refutation_prompt_that_changes_gets_a_new_prompt_version() {
        let (version, pinned) = REFUTATION_PINNED;
        let actual = hash_of(refute::INSTRUCTIONS, &refute::SCHEMA, std::iter::empty());

        assert!(
            actual == pinned,
            "the refutation prompt changed: raise the version in REFUTATION_PINNED in \
             review/passes.rs past {version}, and pin the hash {actual} with it"
        );
    }
}
