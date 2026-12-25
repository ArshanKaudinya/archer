//! The version and the hash of every prompt of a review, so that no prompt changes without
//! its version.

use serde_json::Value;

use super::claim::Claim;
use super::kinds::{Kind, PROMPT_VERSION};
use super::{SYSTEM_PROMPT, hosted, investigation, refute, screening, verification, whole_change};
use crate::finding::{Category, Pass, Severity};

/// The prompts about kinds of defect, whose version their findings store.
const KINDS: (u32, &str) = (5, "eb61a5b9a7650e9c86e837c6ce283b5b11a87574ca57bc05daac2341e0d7b0f6");
/// The whole-change pass's plan. Nothing stores its version, so it lives here.
const WHOLE_CHANGE_PLAN: (u32, &str) =
    (2, "506d87540701d4c82382d31f61c8df30cb34e799d22190b5f728ce9ea80edfef");
/// The whole-change pass's answer and its verification, whose version its findings store.
const WHOLE_CHANGE_ANSWER: (u32, &str) =
    (3, "a04339b17ac5409c60757a87a31194e8c3159bacdd610ad3efb66b388821aab7");
/// The refutation. Nothing stores its version, so it lives here.
const REFUTATION: (u32, &str) =
    (2, "505e31b59369449b2d1f8553e0e2654945cca3e4ca6f671bebbe42cfd1ebfb76");
/// The hosted model's review, whose version its findings store.
const HOSTED: (u32, &str) = (1, "b2fe590cbaa917a3e1494c53f1add60d8ded33c8c4fc69d7431258b60d4ac33e");

fn hash_of(parts: &[&str]) -> String {
    let mut hasher = blake3::Hasher::new();
    for part in parts {
        hasher.update(&(part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    hasher.finalize().to_hex().to_string()
}

/// The task that verifies one claim, which shows how every claim is written.
fn verification_task() -> String {
    verification::task(&Claim {
        pass: Pass::Correctness,
        kind: None,
        category: Category::Logic,
        severity: Severity::High,
        path: "a.py".to_owned(),
        line_start: 1,
        line_end: 2,
        title: "title".to_owned(),
        body: "body".to_owned(),
        evidence: "first\nsecond".to_owned(),
    })
}

/// The hash of all that screening, investigation and verification send but the diff and its
/// context, and of the schema an investigation answers in.
pub(super) fn kinds_hash() -> String {
    let mut parts = vec![SYSTEM_PROMPT.to_owned(), investigation::SCHEMA.to_string()];
    parts.extend(Kind::ALL.map(screening::task));
    parts.extend(Kind::ALL.map(investigation::task));
    parts.push(verification_task());
    hash_of(&parts.iter().map(String::as_str).collect::<Vec<_>>())
}

fn assert_pinned(prompt: &str, version: u32, actual: &str, pinned: (u32, &str)) {
    assert!(
        (version, actual) == pinned,
        "the prompt of {prompt} changed: raise its version past {}, then pin the new version in \
         review/pins.rs with the hash {actual}",
        pinned.0
    );
}

#[test]
fn a_prompt_about_kinds_that_changes_gets_a_new_version() {
    assert_pinned("the kinds of defect", PROMPT_VERSION, &kinds_hash(), KINDS);
}

#[test]
fn a_whole_change_prompt_that_changes_gets_a_new_version() {
    let json = |schema: &Value| schema.to_string();
    let plan = hash_of(&[
        SYSTEM_PROMPT,
        whole_change::PLAN_INSTRUCTIONS,
        &json(&whole_change::PLAN_SCHEMA),
    ]);
    let answer = hash_of(&[
        SYSTEM_PROMPT,
        whole_change::ANSWER_INSTRUCTIONS,
        &json(&whole_change::ANSWER_SCHEMA),
        &verification_task(),
    ]);

    assert_pinned("the whole-change plan", WHOLE_CHANGE_PLAN.0, &plan, WHOLE_CHANGE_PLAN);
    let version = whole_change::ANSWER_PROMPT_VERSION;
    assert_pinned("the whole-change answer", version, &answer, WHOLE_CHANGE_ANSWER);
}

#[test]
fn a_refutation_prompt_that_changes_gets_a_new_version() {
    let schema = refute::SCHEMA.to_string();
    let actual = hash_of(&[SYSTEM_PROMPT, refute::INSTRUCTIONS, &schema]);

    assert_pinned("the refutation", REFUTATION.0, &actual, REFUTATION);
}

#[test]
fn a_hosted_prompt_that_changes_gets_a_new_version() {
    let actual = hash_of(&[hosted::SYSTEM_PROMPT, &hosted::task(), hosted::SCHEMA_TEXT]);

    assert_pinned("the hosted review", hosted::PROMPT_VERSION, &actual, HOSTED);
}
