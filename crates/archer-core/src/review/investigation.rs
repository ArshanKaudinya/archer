//! Investigation: one call about one suspicious kind of defect, which must write the one
//! finding of that kind the change most likely has.

use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::Value;

use super::claim::{Claim, within_max_length};
use super::kinds::Kind;
use super::{
    Asked, Asking, Prompt, Review, ReviewError, SYSTEM_PROMPT, Stage, ask, delimited_task,
};
use crate::context::item::{Item, Source};
use crate::finding::{Category, Severity};

/// The most tokens one finding may take. The longest the schema allows takes about 400, and
/// the answers measured at most 311; a model stuck in a loop is stopped here.
pub(super) const ANSWER_TOKENS: u32 = 700;

pub(super) const INSTRUCTIONS: &str = include_str!("../../prompts/investigation.md");
pub(super) const SCHEMA_TEXT: &str = include_str!("../../prompts/investigation.schema.json");

/// Falls back to `Null` only if the embedded file is not JSON, which
/// `the_schema_requires_exactly_the_fields_of_an_answer` rules out for every build.
pub(super) static SCHEMA: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(SCHEMA_TEXT).unwrap_or_default());

/// The model's answer, as the schema describes it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    /// What the model reasons before it writes the finding, so that the finding follows from
    /// it; only its length is checked.
    analysis: String,
    path: String,
    evidence: String,
    line_start: u32,
    line_end: u32,
    title: String,
    body: String,
    severity: Severity,
}

/// The end of the user message that asks for the finding of `kind`.
pub(super) fn task(kind: Kind) -> String {
    delimited_task("finding", &kind.named_in(INSTRUCTIONS))
}

/// Asks for the finding of `kind` in the call that `user_start` shows, whose context items are
/// `kept`.
pub(super) fn investigate(
    asking: &Asking<'_>,
    chunk: u32,
    kind: Kind,
    user_start: &str,
    kept: &[&Item],
    review: &mut Review,
) -> Result<Asked<Claim>, ReviewError> {
    let user = format!("{user_start}{}", task(kind));
    let prompt = Prompt { system: SYSTEM_PROMPT, user, schema: &SCHEMA };
    let parse = |content: &str| parse_answer(content, kind, kept);
    ask(asking, Stage::Investigation { kind, chunk }, &prompt, ANSWER_TOKENS, review, parse)
}

fn parse_answer(content: &str, kind: Kind, kept: &[&Item]) -> Result<Claim, String> {
    let answer: Answer = serde_json::from_str(content).map_err(|error| error.to_string())?;
    let properties = &SCHEMA["properties"];
    within_max_length(properties, "analysis", &answer.analysis)?;
    let claim = Claim {
        pass: kind.pass(),
        kind: Some(kind),
        category: if kind == Kind::Intent && names_a_rule(&answer.body, kept) {
            Category::Rule
        } else {
            kind.category()
        },
        severity: answer.severity,
        path: answer.path,
        line_start: answer.line_start,
        line_end: answer.line_end,
        title: answer.title,
        body: answer.body,
        evidence: answer.evidence,
    };
    claim.check(properties)?;
    Ok(claim)
}

/// Whether `body` names the file of a note or of a project rule that the call reads, as the
/// system message asks of a finding that breaks one.
fn names_a_rule(body: &str, kept: &[&Item]) -> bool {
    kept.iter()
        .filter(|item| {
            matches!(item.source(), Source::Notes | Source::RelatedNotes | Source::Rules)
        })
        .filter_map(|item| item.title().split_whitespace().last())
        .any(|file| body.contains(file))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn valid() -> Value {
        json!({
            "analysis": "",
            "path": "a.py",
            "evidence": "return total - 1",
            "line_start": 2,
            "line_end": 3,
            "title": "The total loses one",
            "body": "One is subtracted.",
            "severity": "high",
        })
    }

    fn with(field: &str, value: Value) -> String {
        let mut answer = valid();
        answer[field] = value;
        answer.to_string()
    }

    fn problem_with(answer: &str) -> String {
        parse_answer(answer, Kind::Units, &[]).unwrap_err()
    }

    #[test]
    fn a_valid_answer_is_a_claim_of_the_kind_it_was_asked_for() {
        let claim = parse_answer(&valid().to_string(), Kind::Swallowed, &[]).unwrap();

        assert_eq!(
            claim,
            Claim {
                pass: crate::finding::Pass::Correctness,
                kind: Some(Kind::Swallowed),
                category: Category::ErrorHandling,
                severity: Severity::High,
                path: "a.py".to_owned(),
                line_start: 2,
                line_end: 3,
                title: "The total loses one".to_owned(),
                body: "One is subtracted.".to_owned(),
                evidence: "return total - 1".to_owned(),
            }
        );
    }

    #[test]
    fn an_answer_that_breaks_the_schema_is_invalid() {
        let mut no_evidence = valid();
        no_evidence.as_object_mut().unwrap().remove("evidence");
        let mut no_analysis = valid();
        no_analysis.as_object_mut().unwrap().remove("analysis");

        for (answer, problem) in [
            ("not json".to_owned(), "expected ident"),
            ("[]".to_owned(), "invalid"),
            (no_evidence.to_string(), "missing field `evidence`"),
            (no_analysis.to_string(), "missing field `analysis`"),
            (with("confidence", json!(0.9)), "unknown field `confidence`"),
            (with("severity", json!("blocker")), "blocker"),
            (with("line_start", json!(0)), "line_start is 0"),
            (with("line_end", json!(1)), "line_end 1 is before line_start 2"),
            (with("path", json!("")), "path is empty"),
            (with("evidence", json!("")), "evidence is empty"),
            (with("title", json!("  ")), "title is blank"),
            (with("body", json!("\n")), "body is blank"),
        ] {
            let actual = problem_with(&answer);
            assert!(actual.contains(problem), "{answer}: {actual}");
        }
    }

    #[test]
    fn a_text_may_be_as_long_as_the_schema_allows_and_no_longer() {
        for (field, max) in [("analysis", 400), ("evidence", 300), ("title", 120), ("body", 500)] {
            let longest = with(field, json!("é".repeat(max)));
            assert!(parse_answer(&longest, Kind::Units, &[]).is_ok(), "{field}");

            let problem = problem_with(&with(field, json!("é".repeat(max + 1))));
            let expected =
                format!("{field} has {} characters, more than the {max} allowed", max + 1);
            assert_eq!(problem, expected);
        }
    }

    #[test]
    fn the_schema_requires_exactly_the_fields_of_an_answer() {
        let schema: Value = serde_json::from_str(SCHEMA_TEXT).unwrap();
        let mut fields: Vec<String> = valid().as_object().unwrap().keys().cloned().collect();
        let mut properties: Vec<String> =
            schema["properties"].as_object().unwrap().keys().cloned().collect();
        let mut required: Vec<String> = serde_json::from_value(schema["required"].clone()).unwrap();
        assert_eq!(required[0], "analysis", "the model reasons before it writes the finding");
        fields.sort();
        properties.sort();
        required.sort();

        assert_eq!(*SCHEMA, schema);
        assert_eq!(schema["additionalProperties"], json!(false));
        assert_eq!((&properties, &required), (&fields, &fields));
        assert_eq!(
            schema["properties"]["severity"]["enum"],
            json!(Severity::ALL.map(Severity::as_str))
        );
    }

    #[test]
    fn an_intent_finding_that_names_a_rules_or_notes_file_breaks_a_rule() {
        let item = |source, title: &str| {
            Item::new(source, title.to_owned(), Vec::new(), "text".to_owned())
        };
        let note = item(Source::Notes, "Note docs/refunds.md");
        let rules = item(Source::Rules, "Rules from CLAUDE.md");
        let tests = item(Source::Tests, "Tests in tests/test_total.py");
        let kept = [&note, &rules, &tests];
        let category = |kind, body: &str| {
            parse_answer(&with("body", json!(body)), kind, &kept).unwrap().category
        };

        assert_eq!(category(Kind::Intent, "docs/refunds.md caps it."), Category::Rule);
        assert_eq!(category(Kind::Intent, "`CLAUDE.md` says otherwise."), Category::Rule);
        assert_eq!(category(Kind::Intent, "The request says 10."), Category::Intent);
        assert_eq!(category(Kind::Intent, "tests/test_total.py fails."), Category::Intent);
        assert_eq!(category(Kind::Units, "docs/refunds.md caps it."), Category::Logic);
    }
}
