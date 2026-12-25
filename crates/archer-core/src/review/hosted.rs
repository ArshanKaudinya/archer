//! A hosted model's review: one question for every defect of a call of the plan. It needs
//! neither the screening nor the verification that make a local model's findings worth
//! reading, and could not answer them: it does not say how probable an answer is.

use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::Value;

use super::claim::{Claims, ListedDefect};
use super::{
    Asked, Asking, Dropped, Planned, Prompt, Recovery, Review, ReviewError, Stage, ask,
    context_message, delimited_task, display_paths, skip_for_time, truncated,
};
use crate::finding::{Category, Pass};
use crate::hosted::Provider;

pub(super) const SYSTEM_PROMPT: &str = include_str!("../../prompts/hosted.md");

const TASK: &str = "Report the defects that this change introduces.\n";

/// Stored with its findings. Raise it whenever `hosted.md`, [`TASK`] or the schema changes.
pub(super) const PROMPT_VERSION: u32 = 1;

pub(super) const SCHEMA_TEXT: &str = include_str!("../../prompts/hosted.schema.json");

/// Falls back to `Null` only if the embedded file is not JSON, which
/// `the_schema_lists_the_categories_and_the_limit_the_answer_is_checked_for` rules out for
/// every build.
static SCHEMA: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(SCHEMA_TEXT).unwrap_or_default());

const CATEGORIES: [Category; 6] = [
    Category::Logic,
    Category::Contract,
    Category::ErrorHandling,
    Category::ResourceLeak,
    Category::Security,
    Category::Intent,
];

const MAX_FINDINGS: usize = 10;

/// The confidence of every finding of `provider`'s model: the share of them that held up on
/// real commits, as docs/review.md says, since it gives none of its own that means anything.
const fn confidence_in(provider: Provider) -> f64 {
    match provider {
        Provider::Claude => 0.8,
        Provider::Codex => 0.2,
    }
}

/// Far over the window its calls are planned for, so that a prompt that takes more tokens than
/// planned is not mistaken for one that was cut: a provider refuses one it has no room for.
const MODEL_WINDOW: u32 = 1_000_000;

/// The most tokens an answer may take. No provider's program has an option for it, so it only
/// tells one kept answer from another.
const ANSWER_TOKENS: u32 = super::ANSWER_ROOM;

/// The end of the user message.
pub(super) fn task() -> String {
    delimited_task(Pass::Hosted.as_str(), TASK)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    findings: Vec<ListedDefect>,
}

fn parse_answer(content: &str) -> Result<Claims, String> {
    let answer: Answer = serde_json::from_str(content).map_err(|error| error.to_string())?;
    let properties = &SCHEMA["properties"]["findings"]["items"]["properties"];
    Claims::checked(answer.findings, MAX_FINDINGS, Pass::Hosted, &CATEGORIES, properties)
}

/// Asks for the defects of one call of the plan, and keeps in `review` those whose evidence is
/// in the diff the call shows.
///
/// # Errors
///
/// [`ReviewError::Model`] if the model gave no answer.
pub(super) fn review_call(
    provider: Provider,
    asking: &Asking<'_>,
    planned: &Planned<'_>,
    review: &mut Review,
) -> Result<(), ReviewError> {
    let Planned { chunk, files, kept, .. } = *planned;
    let prompt = Prompt {
        system: SYSTEM_PROMPT,
        user: context_message(files, kept) + &task(),
        schema: &SCHEMA,
    };
    let asking = Asking { context_tokens: MODEL_WINDOW, ..*asking };
    let stage = Stage::Hosted { chunk };
    let claims = match ask(&asking, stage, &prompt, ANSWER_TOKENS, review, parse_answer)? {
        Asked::Answer(claims) => claims,
        Asked::OutOfTime => {
            skip_for_time(Pass::Hosted, display_paths(files), review);
            return Ok(());
        }
        Asked::Cut(cut) => {
            review.dropped.push(truncated(files, cut.prompt_tokens, Recovery::NotReviewed));
            return Ok(());
        }
        Asked::Invalid { detail } => {
            let paths = display_paths(files);
            review.dropped.push(Dropped::InvalidAnswer { pass: Pass::Hosted, paths, detail });
            return Ok(());
        }
    };
    for detail in claims.invalid {
        let paths = display_paths(files);
        review.dropped.push(Dropped::InvalidClaim { pass: Pass::Hosted, paths, detail });
    }
    for claim in claims.valid {
        match claim.grounded(files) {
            Ok(claim) => {
                review.findings.push(claim.into_found(confidence_in(provider), PROMPT_VERSION));
            }
            Err(ungrounded) => review.dropped.push(ungrounded),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::finding::Severity;
    use crate::hosted::fake::is_strict;

    fn defect() -> Value {
        json!({
            "path": "a.py", "evidence": "x = 1", "line_start": 1, "line_end": 1,
            "title": "Wrong", "body": "It is wrong.", "category": "logic", "severity": "high",
        })
    }

    #[test]
    fn the_schema_lists_the_categories_and_the_limit_the_answer_is_checked_for() {
        let findings = &SCHEMA["properties"]["findings"];
        let properties = &findings["items"]["properties"];

        assert_eq!(findings["maxItems"], json!(MAX_FINDINGS));
        assert_eq!(properties["category"]["enum"], json!(CATEGORIES.map(Category::as_str)));
        assert_eq!(properties["severity"]["enum"], json!(Severity::ALL.map(Severity::as_str)));
        for category in CATEGORIES {
            assert!(SYSTEM_PROMPT.contains(&format!("`{category}`")), "{category}");
        }
    }

    #[test]
    fn the_schema_is_one_every_provider_takes() {
        assert!(is_strict(&SCHEMA));
    }

    #[test]
    fn a_claim_outside_the_schema_is_dropped_and_the_others_are_kept() {
        let mut outside = defect();
        outside["category"] = json!("rule");
        let answer = json!({ "findings": [outside, defect()] });

        let claims = parse_answer(&answer.to_string()).unwrap();

        assert_eq!((claims.valid.len(), claims.invalid.len()), (1, 1));
        assert_eq!(claims.valid[0].pass, Pass::Hosted);
    }

    #[test]
    fn an_answer_of_another_shape_or_with_too_many_findings_is_refused() {
        let many = json!({ "findings": vec![defect(); MAX_FINDINGS + 1] });

        assert!(parse_answer(&many.to_string()).is_err());
        assert!(parse_answer(r#"{"findings":[],"verdict":"fine"}"#).is_err());
    }
}
