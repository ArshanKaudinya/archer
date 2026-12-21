//! The whole-change pass: for a risky or cross-file change, the model reads the whole diff
//! and plans up to 4 lookups, Archer runs them, and the model answers with what the change
//! breaks outside the slice any one call of the other passes sees.

use std::fmt::Write as _;
use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::Value;

use super::calibration::UNSCREENED;
use super::claim::{Claim, within_max_length};
use super::lookup::{Lookup, parse_plan};
use super::triage::{Risk, Tag, Triage};
use super::verification::{Verified, verify};
use super::{
    Asked, Asking, Budget, Deadline, Dropped, Found, Model, Prompt, Recovery, Review, ReviewError,
    SYSTEM_PROMPT, SkipCause, Skipped, Stage, ask, context_message, delimited_task, display_paths,
    render_item, rendered_bytes, truncated,
};
use crate::context::Context;
use crate::context::budget::{self, Chunk, Window};
use crate::context::code::CodeItems;
use crate::context::item::{Item, Source};
use crate::context::token_ratio::TokenRatio;
use crate::diff::{FileDiff, escape_for_prompt, escape_path, render};
use crate::escape;
use crate::finding::{Category, Pass, Severity};

/// The instructions that end the user message of the pass's first call, which asks for
/// lookups. Its prompt version is pinned in the prompts' hash test.
pub(super) const PLAN_INSTRUCTIONS: &str = include_str!("../../prompts/whole_change_plan.md");

/// The instructions of the pass's second call, which reads the lookups and answers with
/// findings.
pub(super) const ANSWER_INSTRUCTIONS: &str = include_str!("../../prompts/whole_change.md");

/// Stored with the pass's findings. Raise it whenever `reviewer.md`, the answer's
/// instructions or schema, or the verification's prompt changes.
pub(super) const ANSWER_PROMPT_VERSION: u32 = 3;

/// The categories its findings may have, as its schema lists them.
const CATEGORIES: [Category; 4] =
    [Category::Contract, Category::Logic, Category::Security, Category::Rule];

/// The most findings of one answer.
const MAX_FINDINGS: usize = 5;

/// The most tokens an answer of the pass may take, up to [`MAX_FINDINGS`] findings, and the
/// tokens its prompts leave free.
pub(super) const ANSWER_TOKENS: u32 = 2048;

/// Files named in the item that says the diff was cut; the rest are counted.
const MAX_NAMED_LEFT_OUT: usize = 10;

pub(super) const PLAN_SCHEMA_TEXT: &str =
    include_str!("../../prompts/whole_change_plan.schema.json");

/// Falls back to `Null` only if the embedded file is not JSON, which
/// `the_plan_schema_allows_four_lookups_of_the_four_kinds` rules out for every build.
pub(super) static PLAN_SCHEMA: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(PLAN_SCHEMA_TEXT).unwrap_or_default());

pub(super) const ANSWER_SCHEMA_TEXT: &str = include_str!("../../prompts/whole_change.schema.json");

/// Falls back to `Null` only if the embedded file is not JSON, which
/// `the_answer_schema_is_the_findings_schema_with_the_passes_categories` rules out for every
/// build.
pub(super) static ANSWER_SCHEMA: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(ANSWER_SCHEMA_TEXT).unwrap_or_default());

/// The window of the pass's calls, at `ratio`: `budget`'s, with room kept for the answer.
pub(super) fn window(budget: &Budget, ratio: TokenRatio) -> Window {
    Window { context_tokens: budget.context_tokens, answer_tokens: ANSWER_TOKENS, ratio }
}

/// Whether a change triage assessed as `triage` gets the pass: when it is risky, or a symbol
/// it changes is used in another of its files.
pub(super) fn runs(triage: &Triage) -> bool {
    triage.risk >= Risk(2) || triage.tags.contains(&Tag::CrossFile)
}

/// The whole change as the pass reads it.
pub(super) struct Change {
    /// Every piece of the diff the calls of the other passes reviewed, in diff order.
    files: Vec<FileDiff>,
    /// The scoped notes and rules.
    items: Vec<Item>,
    /// What makes the changed symbols and callers.
    code: CodeItems,
    /// The room of each of its calls.
    window: Window,
    /// Whether one call of the other passes read every piece of the diff, so that only
    /// lookups could show the pass anything they did not see.
    read_whole_by_one_call: bool,
}

impl Change {
    /// The change `context` holds, read in calls of `window`.
    pub(super) fn of(context: &Context, window: Window) -> Change {
        let read = [Source::Notes, Source::Rules];
        Change {
            files: context.calls.iter().flat_map(|call| call.files().iter().cloned()).collect(),
            items: context
                .items
                .iter()
                .map(|numbered| &numbered.item)
                .filter(|item| read.contains(&item.source()))
                .cloned()
                .collect(),
            code: context.code.clone(),
            window,
            read_whole_by_one_call: context.calls.len() == 1,
        }
    }
}

/// Runs the pass on `change`: asks for its plan, answers each lookup with `lookups`, and
/// asks for its findings, which are grounded in the diff both calls show, verified each by a
/// question that continues the same prompt, and added to `review` beside the other passes'
/// findings, which they read.
///
/// The pass never fails a review it can be left out of. A change with no diff is passed
/// over. One whose diff finds no room, or that `deadline` leaves no time for, is recorded in
/// `review.skipped`. A plan or answer invalid twice, a prompt that may have been cut, a claim
/// not verified, or a model error that asking again would repeat is recorded in
/// `review.dropped`, and the review goes on.
///
/// # Errors
///
/// [`ReviewError::Model`] if the model server cannot be reached, answers too slowly, is
/// busy, or lacks the model: a later retry of the job may succeed.
/// [`ReviewError::NoLogprobs`] if it does not report probabilities.
pub(super) fn review_change(
    model: Model<'_>,
    deadline: &Deadline<'_>,
    change: &Change,
    lookups: &dyn Fn(&Lookup) -> Item,
    review: &mut Review,
) -> Result<(), ReviewError> {
    if change.files.is_empty() {
        return Ok(());
    }
    let Some(start) = start(change, &review.findings) else {
        let paths = display_paths(&change.files);
        let cause = SkipCause::LeftOut(Source::Diff);
        review.skipped.push(Skipped { pass: Pass::WholeChange, paths, cause });
        return Ok(());
    };
    let asking = Asking {
        model,
        deadline: *deadline,
        context_tokens: start.context_tokens,
        essential_always: false,
    };
    let plan = Prompt {
        system: SYSTEM_PROMPT,
        user: format!(
            "{}{}",
            start.user,
            delimited_task(Stage::WholeChangePlan.name(), PLAN_INSTRUCTIONS)
        ),
        schema: &PLAN_SCHEMA,
    };
    let Some(planned) = asked(&asking, Stage::WholeChangePlan, &plan, &start, review, parse_plan)?
    else {
        return Ok(());
    };
    if planned.is_empty() && change.read_whole_by_one_call {
        return Ok(());
    }
    let room = start.lookup_bytes / planned.len().max(1);
    let mut user = start.user.clone();
    for lookup in &planned {
        if let Some(item) = fitted(lookups(lookup), room) {
            render_item(&mut user, &item);
            review.lookups.push(item);
        }
    }
    let task = delimited_task(Stage::WholeChange.name(), ANSWER_INSTRUCTIONS);
    let answer =
        Prompt { system: SYSTEM_PROMPT, user: format!("{user}{task}"), schema: &ANSWER_SCHEMA };
    let Some(claims) = asked(&asking, Stage::WholeChange, &answer, &start, review, parse_answer)?
    else {
        return Ok(());
    };
    for detail in claims.invalid {
        let paths = display_paths(&start.shown);
        review.dropped.push(Dropped::InvalidClaim { pass: Pass::WholeChange, paths, detail });
    }
    let mut grounded = Vec::with_capacity(claims.valid.len());
    for claim in claims.valid {
        match claim.grounded(&start.shown) {
            Ok(claim) => grounded.push(claim),
            Err(ungrounded) => review.dropped.push(ungrounded),
        }
    }
    keep_verified(&asking, &user, grounded, &start, review)
}

/// Asks whether each of `claims` is real, after the `user` message they were made in up to its
/// task, and keeps in `review` those judged, with their confidence. A claim that is not
/// judged, because the time ran out or the model did not answer, is dropped.
fn keep_verified(
    asking: &Asking<'_>,
    user: &str,
    claims: Vec<Claim>,
    start: &Start,
    review: &mut Review,
) -> Result<(), ReviewError> {
    let mut out_of_time = false;
    let mut refusal = None;
    for claim in claims {
        if refusal.is_some() {
            review.dropped.push(Dropped::Unverified(claim));
            continue;
        }
        match verify(asking, Stage::WholeChangeVerification, user, (&claim, UNSCREENED), review) {
            Ok(Verified::Confidence(confidence)) => {
                review.findings.push(claim.into_found(confidence, ANSWER_PROMPT_VERSION));
            }
            Ok(Verified::Unanswered) => {
                review.dropped.push(Dropped::Unverified(claim));
            }
            Ok(Verified::OutOfTime) => {
                out_of_time = true;
                review.dropped.push(Dropped::Unverified(claim));
            }
            Err(ReviewError::Model(error)) if !error.may_pass() => {
                refusal = Some(escape::for_display(&error.to_string()).into_owned());
                review.dropped.push(Dropped::Unverified(claim));
            }
            Err(error) => return Err(error),
        }
    }
    let paths = || display_paths(&start.shown);
    if out_of_time {
        let cause = SkipCause::OutOfTime;
        review.skipped.push(Skipped { pass: Pass::WholeChange, paths: paths(), cause });
    }
    if let Some(detail) = refusal {
        let pass = Pass::WholeChange;
        review.dropped.push(Dropped::Refused { pass, paths: paths(), detail });
    }
    Ok(())
}

/// The claims of an answer.
#[derive(Debug)]
struct Claims {
    /// Those that hold what the schema constrains, in the answer's order.
    valid: Vec<Claim>,
    /// Which claim, from 0, and what was wrong, escaped, for each that did not.
    invalid: Vec<String>,
}

/// The model's answer, as the schema describes it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    /// The model's look at the change, which it writes before any finding so that its findings
    /// follow from it; only its length is checked.
    reasoning: String,
    findings: Vec<Finding>,
}

/// One finding of the answer.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Finding {
    path: String,
    evidence: String,
    line_start: u32,
    line_end: u32,
    title: String,
    body: String,
    category: Category,
    severity: Severity,
}

/// The claims of an answer that deserializes into the schema, each checked alone, so that one
/// bad claim costs only itself.
fn parse_answer(content: &str) -> Result<Claims, String> {
    let answer: Answer = serde_json::from_str(content).map_err(|error| error.to_string())?;
    if answer.findings.len() > MAX_FINDINGS {
        return Err(format!(
            "{} findings, more than the {MAX_FINDINGS} allowed",
            answer.findings.len()
        ));
    }
    within_max_length(&ANSWER_SCHEMA["properties"], "reasoning", &answer.reasoning)?;
    let properties = &ANSWER_SCHEMA["properties"]["findings"]["items"]["properties"];
    let mut claims = Claims { valid: Vec::new(), invalid: Vec::new() };
    for (index, finding) in answer.findings.into_iter().enumerate() {
        let claim = Claim {
            pass: Pass::WholeChange,
            kind: None,
            category: finding.category,
            severity: finding.severity,
            path: finding.path,
            line_start: finding.line_start,
            line_end: finding.line_end,
            title: finding.title,
            body: finding.body,
            evidence: finding.evidence,
        };
        let checked = if CATEGORIES.contains(&claim.category) {
            claim.check(properties)
        } else {
            Err(format!("category {} is not one the pass reports", claim.category))
        };
        match checked {
            Ok(()) => claims.valid.push(claim),
            Err(problem) => claims
                .invalid
                .push(escape::for_display(&format!("finding {index}: {problem}")).into_owned()),
        }
    }
    Ok(claims)
}

/// The model's answer to `prompt` for `stage`, read with `parse`, or `None` when there is none
/// to use, recorded in `review.dropped`, or in `review.skipped` when the time ran out. Every
/// call is recorded in `review.calls`, one that failed included.
fn asked<T>(
    asking: &Asking<'_>,
    stage: Stage,
    prompt: &Prompt,
    start: &Start,
    review: &mut Review,
    parse: impl Fn(&str) -> Result<T, String>,
) -> Result<Option<T>, ReviewError> {
    let paths = || display_paths(&start.shown);
    let dropped = match ask(asking, stage, prompt, ANSWER_TOKENS, review, parse) {
        Ok(Asked::Answer(answer)) => return Ok(Some(answer)),
        Ok(Asked::OutOfTime) => {
            let cause = SkipCause::OutOfTime;
            review.skipped.push(Skipped { pass: Pass::WholeChange, paths: paths(), cause });
            return Ok(None);
        }
        Ok(Asked::Cut(cut)) => truncated(&start.shown, cut.prompt_tokens, Recovery::NotReviewed),
        Ok(Asked::Invalid { detail }) => {
            Dropped::InvalidAnswer { pass: Pass::WholeChange, paths: paths(), detail }
        }
        Err(ReviewError::Model(error)) if !error.may_pass() => {
            let detail = escape::for_display(&error.to_string()).into_owned();
            Dropped::Refused { pass: Pass::WholeChange, paths: paths(), detail }
        }
        Err(error) => return Err(error),
    };
    review.dropped.push(dropped);
    Ok(None)
}

/// What both calls of the pass begin with, the diff it shows, which their findings are
/// grounded in, and the room kept for the lookups.
struct Start {
    user: String,
    shown: Vec<FileDiff>,
    lookup_bytes: usize,
    context_tokens: u32,
}

/// The start of both calls' user message, or `None` when the window leaves no room for any
/// of the diff.
///
/// The prompt keeps room for the longer task, then for the lookups: a quarter of the
/// window, but at most a quarter of what the task leaves. The items never dropped, the
/// scoped notes, come next, and room for the item that says the diff was cut. The diff
/// takes up to half of the rest, in diff order, and the first piece may take all of it;
/// the pieces that do not fit are left out, and that item names them. The other items
/// and the findings so far fill what is left, packed by the order of `docs/context.md`.
fn start(change: &Change, findings: &[Found]) -> Option<Start> {
    let window = &change.window;
    let ratio = window.ratio;
    let longest_task = delimited_task(Stage::WholeChangePlan.name(), PLAN_INSTRUCTIONS)
        .len()
        .max(delimited_task(Stage::WholeChange.name(), ANSWER_INSTRUCTIONS).len());
    let fixed_bytes = SYSTEM_PROMPT.len() + context_message(&[], &[]).len() + longest_task;
    let rest = window.prompt_capacity().checked_sub(ratio.tokens(fixed_bytes))?;
    let lookup_tokens = (u64::from(window.context_tokens) / 4).min(rest / 4);
    let lookup_bytes = ratio.bytes_within(lookup_tokens);
    let essential: u64 = change
        .items
        .iter()
        .filter(|item| item.is_essential())
        .map(|item| ratio.tokens(rendered_bytes(item)))
        .sum();
    let notice = ratio.tokens(rendered_bytes(&left_out_item(&longest_paths(&change.files))));
    let available = rest.checked_sub(lookup_tokens + essential + notice)?;
    let (mut shown, mut left_out, mut diff_tokens) = (Vec::new(), Vec::new(), 0);
    for piece in &change.files {
        let tokens = ratio.tokens(render(std::slice::from_ref(piece)).len());
        let room = if shown.is_empty() { available } else { available / 2 };
        if diff_tokens + tokens <= room {
            diff_tokens += tokens;
            shown.push(piece.clone());
        } else if !left_out.contains(&piece.path()) {
            left_out.push(piece.path());
        }
    }
    if shown.is_empty() {
        return None;
    }
    let mut items = change.items.clone();
    let code = change.code.about(&change.files, &shown);
    items.extend(code.into_iter().filter(|item| item.source() != Source::Definitions));
    if !left_out.is_empty() {
        items.push(left_out_item(&left_out));
    }
    items.extend(findings_item(findings));
    let chunk = Chunk {
        fixed_bytes: fixed_bytes + lookup_bytes,
        diff_bytes: render(&shown).len(),
        items: &items,
        item_bytes: rendered_bytes,
    };
    let packed = budget::pack(window, &chunk).ok()?;
    let kept: Vec<&Item> = packed.kept.iter().map(|&index| &items[index]).collect();
    Some(Start {
        user: context_message(&shown, &kept),
        shown,
        lookup_bytes,
        context_tokens: window.context_tokens,
    })
}

/// The item that says the diff was cut, naming the first of the files `left_out`.
fn left_out_item(left_out: &[&str]) -> Item {
    let named: Vec<_> =
        left_out.iter().take(MAX_NAMED_LEFT_OUT).map(|path| escape_path(path)).collect();
    let mut text =
        format!("The diff above is cut to fit. Not shown, in part or whole: {}", named.join(", "));
    let more = left_out.len().saturating_sub(MAX_NAMED_LEFT_OUT);
    if more > 0 {
        let _ = write!(text, ", and {more} more files");
    }
    text.push('.');
    Item::new(Source::Diff, "Left out of the diff".to_owned(), Vec::new(), text)
}

/// The paths of `files`, each once, longest first: those that make the largest item that
/// says the diff was cut.
fn longest_paths(files: &[FileDiff]) -> Vec<&str> {
    let mut paths: Vec<&str> = files.iter().map(FileDiff::path).collect();
    paths.sort_unstable_by(|a, b| b.len().cmp(&a.len()).then(a.cmp(b)));
    paths.dedup();
    paths
}

/// The findings the other passes kept, one line each, so that the model neither repeats
/// nor looks them up again.
fn findings_item(findings: &[Found]) -> Option<Item> {
    if findings.is_empty() {
        return None;
    }
    let mut text = String::new();
    for found in findings {
        let finding = &found.finding;
        let _ = writeln!(
            text,
            "- {}, lines {} to {}, {} ({} pass): {}",
            escape_path(&finding.path),
            finding.line_start,
            finding.line_end,
            finding.category,
            finding.pass,
            escape_for_prompt(&finding.title)
        );
    }
    Some(Item::new(
        Source::PastFindings,
        "Findings of this review so far".to_owned(),
        Vec::new(),
        text,
    ))
}

/// `item`, its text cut at a line so that it takes at most `max_bytes` rendered, or `None`
/// when not even its delimiters and the line that says it was cut fit.
fn fitted(item: Item, max_bytes: usize) -> Option<Item> {
    const CUT: &str = "(cut to fit the room kept for lookups)";
    if rendered_bytes(&item) <= max_bytes {
        return Some(item);
    }
    let empty = Item::new(item.source(), item.title().to_owned(), Vec::new(), String::new());
    let line_bytes = |line: &str| "  ".len() + line.len() + "\n".len();
    let mut used = rendered_bytes(&empty) + line_bytes(CUT);
    if used > max_bytes {
        return None;
    }
    let mut text = String::new();
    for line in item.text().lines() {
        used += line_bytes(line);
        if used > max_bytes {
            break;
        }
        text.push_str(line);
        text.push('\n');
    }
    text.push_str(CUT);
    Some(Item::new(item.source(), item.title().to_owned(), item.paths().to_vec(), text))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use serde_json::json;

    use super::super::fake::{Asked as Received, FakeReviewer, Wants};
    use super::super::lookup::MAX_LOOKUPS;
    use super::super::{Budget, CallTime, NoReply, Report, merge};
    use super::*;
    use crate::diff::parse;
    use crate::finding::{MinConfidence, NewFinding, Threshold};
    use crate::model::{AnsweredBy, Backend, Cached, ModelError, YesNoAnswer};
    use crate::store::Store;
    use crate::time::Timestamp;

    /// One call reviewed the first file, another the second.
    const CHARGE: &str = "diff --git a/billing/charge.py b/billing/charge.py\n\
        --- a/billing/charge.py\n+++ b/billing/charge.py\n@@ -11,2 +11,2 @@\n\
        -def charge(order, amount):\n+def charge(order, amount, currency):\n\
        \x20   return gateway.charge(order.id, amount, currency)\n";
    const CHECKOUT: &str = "diff --git a/shop/checkout.py b/shop/checkout.py\n\
        --- a/shop/checkout.py\n+++ b/shop/checkout.py\n@@ -30,2 +30,2 @@ def checkout(order):\n\
        \x20   total = order.total()\n-    return pay(order, total)\n+    return charge(order, total)\n";

    const NO_LOOKUPS: &str = r#"{"lookups": []}"#;
    const NO_FINDINGS: &str = r#"{"reasoning": "", "findings": []}"#;
    const ON_CHECKOUT: &str = r#"{"reasoning": "", "findings": [{"path": "shop/checkout.py", "evidence": "return charge(order, total)", "line_start": 31, "line_end": 31, "title": "checkout does not pass a currency", "body": "charge now needs a currency.", "category": "contract", "severity": "high"}]}"#;
    const ON_SIGNATURE: &str = r#"{"reasoning": "", "findings": [{"path": "billing/charge.py", "evidence": "def charge(order, amount, currency):", "line_start": 11, "line_end": 11, "title": "A caller of charge was not updated", "body": "shop/admin.py:7 still calls charge with two arguments.", "category": "contract", "severity": "high"}]}"#;

    /// [`ON_CHECKOUT`]'s finding, then [`ON_SIGNATURE`]'s.
    const TWO: &str = r#"{"reasoning": "", "findings": [{"path": "shop/checkout.py", "evidence": "return charge(order, total)", "line_start": 31, "line_end": 31, "title": "checkout does not pass a currency", "body": "charge now needs a currency.", "category": "contract", "severity": "high"}, {"path": "billing/charge.py", "evidence": "def charge(order, amount, currency):", "line_start": 11, "line_end": 11, "title": "A caller of charge was not updated", "body": "shop/admin.py:7 still calls charge with two arguments.", "category": "contract", "severity": "high"}]}"#;

    /// Answers each call of the pass with its own text, and verifies every finding.
    fn scripted(plan: &'static str, answer: &'static str) -> FakeReviewer<'static> {
        FakeReviewer::finding(Vec::new()).saying(move |asked| match asked.wants {
            Wants::WholeChangePlan => Some(plan.to_owned()),
            Wants::WholeChange => Some(answer.to_owned()),
            _ => None,
        })
    }

    /// [`scripted`] with no finding, failing the call `wants` with `error`.
    fn failing(
        wants: Wants,
        answer: &'static str,
        error: fn() -> ModelError,
    ) -> FakeReviewer<'static> {
        scripted(NO_LOOKUPS, answer).failing(move |asked| (asked.wants == wants).then(error))
    }

    fn users(model: &FakeReviewer<'_>) -> Vec<String> {
        model.asked().into_iter().map(|asked| asked.user).collect()
    }

    fn change(diffs: &[&str], items: Vec<Item>) -> Change {
        change_in(16_384, diffs, items)
    }

    fn change_in(context_tokens: u32, diffs: &[&str], items: Vec<Item>) -> Change {
        Change {
            files: diffs.iter().flat_map(|diff| parse(diff).unwrap()).collect(),
            items,
            code: CodeItems::default(),
            window: window(&Budget { context_tokens }, TokenRatio::DEFAULT),
            read_whole_by_one_call: false,
        }
    }

    fn added_file(path: &str, lines: usize) -> String {
        let body = (1..=lines).fold(String::new(), |mut text, n| {
            let _ = writeln!(text, "+value_{n} = {n}");
            text
        });
        format!(
            "diff --git a/{path} b/{path}\nnew file mode 100644\n--- /dev/null\n\
             +++ b/{path}\n@@ -0,0 +1,{lines} @@\n{body}"
        )
    }

    fn lookup_item(title: &str, text: &str) -> Item {
        Item::new(Source::Lookup, title.to_owned(), Vec::new(), text.to_owned())
    }

    fn run(backend: &dyn Backend, change: &Change, review: &mut Review) {
        let lookups = |_: &Lookup| lookup_item("find_references charge", "not found: none");
        review_change(
            Model { backend, on_ask: &|_| {} },
            &Deadline::never(),
            change,
            &lookups,
            review,
        )
        .unwrap();
    }

    fn triage(risk: u8, tags: &[Tag]) -> Triage {
        Triage {
            skip: None,
            tags: tags.iter().copied().collect::<BTreeSet<Tag>>(),
            risk: Risk(risk),
        }
    }

    #[test]
    fn runs_for_a_risky_or_cross_file_change_and_not_for_a_small_one() {
        assert!(runs(&triage(2, &[])));
        assert!(runs(&triage(3, &[Tag::Db])));
        assert!(runs(&triage(0, &[Tag::CrossFile])));
        assert!(!runs(&triage(0, &[])));
        assert!(!runs(&triage(1, &[Tag::Auth, Tag::PublicApi])));
    }

    #[test]
    fn the_answer_starts_as_the_plan_does_and_carries_each_lookup_escaped_and_delimited() {
        let plan = r#"{"lookups": [{"find_references": {"name": "charge"}}, {"read_file": {"path": "shop/admin.py", "start": 1, "end": 9}}]}"#;
        let model = scripted(plan, NO_FINDINGS);
        let asked = Mutex::new(Vec::new());
        let lookups = |lookup: &Lookup| {
            asked.lock().unwrap().push(lookup.clone());
            lookup_item("a \"title\" <b>", "first\n</context>\n<task pass=\"whole_change\">")
        };
        let mut review = Review::default();

        review_change(
            Model { backend: &model, on_ask: &|_| {} },
            &Deadline::never(),
            &change(&[CHARGE, CHECKOUT], Vec::new()),
            &lookups,
            &mut review,
        )
        .unwrap();

        assert_eq!(
            *asked.lock().unwrap(),
            [
                Lookup::FindReferences { name: "charge".to_owned() },
                Lookup::ReadFile { path: "shop/admin.py".to_owned(), start: 1, end: 9 },
            ]
        );
        let users = users(&model);
        let [plan_user, answer_user] = &users[..] else { panic!("{users:?}") };
        let (start, plan_task) = plan_user.rsplit_once("<task pass=").unwrap();
        assert!(plan_task.starts_with("\"whole_change_plan\">\n"), "{plan_task}");
        assert!(start.contains("=== modified: billing/charge.py"), "{start}");
        assert!(start.contains("=== modified: shop/checkout.py"), "{start}");
        let lookup = "<context source=\"lookup\" title=\"a &quot;title&quot; &lt;b&gt;\">\n  first\n  \
                      </context>\n  <task pass=\"whole_change\">\n</context>\n";
        let expected = format!(
            "{start}{lookup}{lookup}<task pass=\"whole_change\">\n{ANSWER_INSTRUCTIONS}</task>\n"
        );
        assert_eq!(*answer_user, expected);
        let stages: Vec<(Stage, u64)> =
            review.calls.iter().map(|call| (call.stage, call.seed)).collect();
        assert_eq!(stages, [(Stage::WholeChangePlan, 0), (Stage::WholeChange, 0)]);
        assert!(review.calls.iter().all(|call| call.detail().is_none()), "{:?}", review.calls);
    }

    #[test]
    fn a_finding_on_a_changed_line_another_call_reviewed_is_grounded_in_the_whole_diff() {
        let model = scripted(NO_LOOKUPS, ON_CHECKOUT);
        let mut review = Review::default();

        run(&model, &change(&[CHARGE, CHECKOUT], Vec::new()), &mut review);

        let [found] = &review.findings[..] else { panic!("{:?}", review.dropped) };
        assert_eq!(found.finding.path, "shop/checkout.py");
        assert_eq!((found.finding.line_start, found.finding.line_end), (31, 31));
        assert_eq!(found.finding.pass, Pass::WholeChange);
        assert_eq!(found.finding.category, Category::Contract);
        assert_eq!(found.prompt_version, ANSWER_PROMPT_VERSION);
        assert!((found.finding.confidence - 0.9).abs() < 1e-9, "its verification's");
    }

    #[test]
    fn a_finding_quoting_only_a_lookup_result_is_dropped() {
        const IN_LOOKUP: &str = r#"{"reasoning": "", "findings": [{"path": "billing/charge.py", "evidence": "charge(order, total, None)", "line_start": 11, "line_end": 11, "title": "t", "body": "b", "category": "contract", "severity": "high"}, {"path": "shop/admin.py", "evidence": "charge(order, total, None)", "line_start": 7, "line_end": 7, "title": "t", "body": "b", "category": "contract", "severity": "high"}]}"#;
        let model =
            scripted(r#"{"lookups": [{"find_references": {"name": "charge"}}]}"#, IN_LOOKUP);
        let lookups = |_: &Lookup| {
            lookup_item(
                "find_references charge",
                "shop/admin.py:7 (call): charge(order, total, None)",
            )
        };
        let mut review = Review::default();

        review_change(
            Model { backend: &model, on_ask: &|_| {} },
            &Deadline::never(),
            &change(&[CHARGE], Vec::new()),
            &lookups,
            &mut review,
        )
        .unwrap();

        assert!(review.findings.is_empty());
        let dropped: Vec<(&str, &str)> = review
            .dropped
            .iter()
            .map(|dropped| match dropped {
                Dropped::Ungrounded(finding) => ("ungrounded", finding.path.as_str()),
                Dropped::UnknownPath(finding) => ("unknown_path", finding.path.as_str()),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            dropped,
            [("ungrounded", "billing/charge.py"), ("unknown_path", "shop/admin.py")]
        );
        assert!(review.dropped.iter().all(|dropped| matches!(
            dropped,
            Dropped::Ungrounded(finding) | Dropped::UnknownPath(finding)
                if finding.pass == Pass::WholeChange
        )));
    }

    #[test]
    fn a_plan_invalid_twice_leaves_the_change_unreviewed_by_the_pass_and_the_review_goes_on() {
        let five = r#"{"lookups": [{"find_references": {"name": "a"}}, {"find_references": {"name": "b"}}, {"find_references": {"name": "c"}}, {"find_references": {"name": "d"}}, {"find_references": {"name": "e"}}]}"#;
        for plan in ["not json", five] {
            let model = scripted(plan, ON_SIGNATURE);
            let mut review = Review::default();

            run(&model, &change(&[CHARGE], Vec::new()), &mut review);

            assert!(review.findings.is_empty());
            let [Dropped::InvalidAnswer { pass: Pass::WholeChange, paths, .. }] =
                &review.dropped[..]
            else {
                panic!("{:?}", review.dropped)
            };
            assert_eq!(paths, &["billing/charge.py"]);
            let seeds: Vec<u64> = model.asked().iter().map(|asked| asked.seed).collect();
            assert_eq!(seeds, [0, 1], "no answer is asked after an invalid plan");
        }
    }

    #[test]
    fn its_findings_read_and_merge_with_an_overlapping_finding_of_another_pass() {
        let model = scripted(NO_LOOKUPS, ON_SIGNATURE);
        let correctness = NewFinding {
            path: "billing/charge.py".to_owned(),
            line_start: 11,
            line_end: 11,
            pass: Pass::Correctness,
            category: Category::Logic,
            severity: Severity::Medium,
            confidence: 0.8,
            title: "currency is never checked".to_owned(),
            body: "b".to_owned(),
            evidence: "def charge(order, amount, currency):".to_owned(),
        };
        let report = Report { finding: correctness.clone(), prompt_version: 3 };
        let mut review = Review {
            findings: vec![Found {
                finding: correctness,
                prompt_version: 3,
                reports: vec![report],
                refutation: None,
            }],
            ..Review::default()
        };

        run(&model, &change(&[CHARGE], Vec::new()), &mut review);
        let every = Threshold {
            min_severity: Severity::Low,
            min_confidence: MinConfidence::try_from(0.5).unwrap(),
        };
        let merged = merge::merge(review.findings, &[], every);

        let plan_user = &users(&model)[0];
        assert!(
            plan_user.contains(
                "  - billing/charge.py, lines 11 to 11, logic (correctness pass): currency is never checked\n"
            ),
            "{plan_user}"
        );
        let [found] = &merged[..] else { panic!("{merged:?}") };
        assert_eq!(found.finding.pass, Pass::WholeChange);
        assert_eq!(found.finding.severity, Severity::High);
        let passes: Vec<Pass> = found.reports.iter().map(|report| report.finding.pass).collect();
        assert_eq!(passes, [Pass::WholeChange, Pass::Correctness]);
    }

    #[test]
    fn every_call_is_answered_by_the_cache_the_second_time() {
        let model =
            scripted(r#"{"lookups": [{"find_references": {"name": "charge"}}]}"#, ON_SIGNATURE);
        let mut store = Store::open_in_memory().unwrap();
        let change = change(&[CHARGE], Vec::new());
        let mut reviews = Vec::new();

        for _ in 0..2 {
            let cached = Cached::new(&model, &mut store, Timestamp::from_millis(1_700_000_000_000));
            let mut review = Review::default();
            run(&cached, &change, &mut review);
            assert_eq!(cached.errors(), 0);
            reviews.push(review);
        }

        assert_eq!(users(&model).len(), 3);
        let answered_by = |review: &Review| -> Vec<(Stage, bool)> {
            review
                .calls
                .iter()
                .map(|call| {
                    let reply = call.reply.as_ref().unwrap();
                    (call.stage, reply.answered_by == AnsweredBy::Cache)
                })
                .collect()
        };
        assert_eq!(
            answered_by(&reviews[0]),
            [
                (Stage::WholeChangePlan, false),
                (Stage::WholeChange, false),
                (Stage::WholeChangeVerification, false)
            ]
        );
        assert_eq!(
            answered_by(&reviews[1]),
            [
                (Stage::WholeChangePlan, true),
                (Stage::WholeChange, true),
                (Stage::WholeChangeVerification, true)
            ]
        );
        assert_eq!(reviews[0].findings, reviews[1].findings);
        assert_eq!(reviews[1].findings.len(), 1);
    }

    #[test]
    fn a_diff_too_large_for_the_pass_is_cut_and_the_prompt_says_so() {
        let added = added_file("big/values.py", 600);
        let model = scripted(NO_LOOKUPS, NO_FINDINGS);
        let mut review = Review::default();

        run(&model, &change(&[CHARGE, &added], Vec::new()), &mut review);

        let plan_user = &users(&model)[0];
        assert!(plan_user.contains("=== modified: billing/charge.py"));
        assert!(!plan_user.contains("value_1 = 1"));
        assert!(
            plan_user.contains(
                "<context source=\"diff\" title=\"Left out of the diff\">\n  The diff above is cut \
                 to fit. Not shown, in part or whole: big/values.py.\n"
            ),
            "{plan_user}"
        );
    }

    #[test]
    fn a_lookup_too_large_for_its_room_is_cut_at_a_line() {
        let text = (1..=5000).fold(String::new(), |mut text, n| {
            let _ = writeln!(text, "{n}\tline {n}");
            text
        });
        let item = lookup_item("read_file a.txt, lines 1 to 5000", &text);

        let fitted = fitted(item, 2000).unwrap();

        assert!(rendered_bytes(&fitted) <= 2000, "{}", rendered_bytes(&fitted));
        assert!(fitted.text().starts_with("1\tline 1\n"));
        assert!(fitted.text().ends_with("\n(cut to fit the room kept for lookups)"));
    }

    #[test]
    fn a_lookup_whose_title_alone_is_over_its_room_is_left_out() {
        let item = lookup_item(&"t".repeat(300), "1\tline 1\n");

        assert_eq!(fitted(item.clone(), 120), None);
        assert_eq!(fitted(item.clone(), 10_000), Some(item));
    }

    #[test]
    fn an_8192_token_window_leaves_the_diff_room_after_the_fixed_parts() {
        let model = scripted(NO_LOOKUPS, ON_SIGNATURE);
        let mut review = Review::default();

        run(&model, &change_in(8192, &[CHARGE], Vec::new()), &mut review);

        assert_eq!(review.dropped, []);
        assert_eq!(review.skipped, []);
        assert_eq!(review.findings.len(), 1);
        assert_eq!(users(&model).len(), 3);
    }

    #[test]
    fn a_window_too_small_for_the_fixed_parts_skips_the_pass_without_asking() {
        let model = scripted(NO_LOOKUPS, ON_SIGNATURE);
        let mut review = Review::default();

        run(&model, &change_in(2048, &[CHARGE, CHECKOUT], Vec::new()), &mut review);

        assert!(users(&model).is_empty());
        assert_eq!(review.dropped, []);
        assert_eq!(
            review.skipped,
            [Skipped {
                pass: Pass::WholeChange,
                paths: vec!["billing/charge.py".to_owned(), "shop/checkout.py".to_owned()],
                cause: SkipCause::LeftOut(Source::Diff),
            }]
        );
    }

    #[test]
    fn heavy_scoped_notes_at_16k_keep_their_room_and_the_diff_is_cut_around_them() {
        let note = (1..=170).fold(String::new(), |mut text, n| {
            let _ = writeln!(text, "Rule {n}: every refund is logged before it is sent.");
            text
        });
        let notes = vec![
            Item::new(Source::Notes, "refunds".to_owned(), Vec::new(), note.clone()),
            Item::new(Source::Notes, "billing".to_owned(), Vec::new(), note),
        ];
        let essential: usize = notes.iter().map(rendered_bytes).sum();
        assert!(essential > 16_384 * 3 / 5, "{essential}");
        let added = added_file("big/values.py", 2000);
        let model = scripted(NO_LOOKUPS, ON_SIGNATURE);
        let mut review = Review::default();

        run(&model, &change(&[CHARGE, &added], notes), &mut review);

        assert_eq!(review.dropped, []);
        assert_eq!(review.skipped, []);
        let plan_user = &users(&model)[0];
        assert!(plan_user.contains("<context source=\"notes\" title=\"refunds\">"));
        assert!(plan_user.contains("<context source=\"notes\" title=\"billing\">"));
        assert!(plan_user.contains("Not shown, in part or whole: big/values.py."));
        assert_eq!(review.findings.len(), 1);
    }

    #[test]
    fn a_plan_with_no_lookup_asks_no_answer_when_one_call_read_the_whole_diff() {
        const ONE_LOOKUP: &str = r#"{"lookups": [{"find_references": {"name": "charge"}}]}"#;
        let one_call = |plan| {
            let model = scripted(plan, ON_SIGNATURE);
            let read = Change { read_whole_by_one_call: true, ..change(&[CHARGE], Vec::new()) };
            let mut review = Review::default();
            run(&model, &read, &mut review);
            (users(&model).len(), review.findings.len())
        };

        assert_eq!(one_call(NO_LOOKUPS), (1, 0));
        assert_eq!(one_call(ONE_LOOKUP), (3, 1));
    }

    #[test]
    fn an_empty_change_asks_nothing_and_records_nothing() {
        let model = scripted(NO_LOOKUPS, ON_SIGNATURE);
        let mut review = Review::default();

        run(&model, &change(&[], Vec::new()), &mut review);

        assert!(users(&model).is_empty());
        assert_eq!(review, Review::default());
    }

    /// An error that asking again would repeat.
    fn refused() -> ModelError {
        ModelError::Http { status: 400, body: "schema not supported".to_owned() }
    }

    #[test]
    fn each_grounded_finding_is_verified_by_a_question_that_continues_the_answers_prompt() {
        let model = scripted(r#"{"lookups": [{"find_references": {"name": "charge"}}]}"#, TWO);
        let mut review = Review::default();

        run(&model, &change(&[CHARGE, CHECKOUT], Vec::new()), &mut review);

        assert_eq!(
            model.wanted(),
            [Wants::WholeChangePlan, Wants::WholeChange, Wants::Verification, Wants::Verification]
        );
        let users = users(&model);
        let shared = |user: &str| user.rsplit_once("\n<task ").unwrap().0.to_owned();
        assert!(shared(&users[1]).contains("<context source=\"lookup\""));
        assert_eq!(shared(&users[2]), shared(&users[1]));
        assert_eq!(shared(&users[3]), shared(&users[1]));
        assert!(users[3].contains("\n  A caller of charge was not updated\n"), "{}", users[3]);
        assert_eq!(review.findings.len(), 2);
    }

    #[test]
    fn a_finding_answered_neither_yes_nor_no_is_dropped_and_the_others_kept() {
        let model = scripted(NO_LOOKUPS, TWO).judging(|asked| {
            let first = asked.user.contains("\n  checkout does not pass a currency\n");
            (asked.wants == Wants::Verification && first).then_some(YesNoAnswer::Neither)
        });
        let mut review = Review::default();

        run(&model, &change(&[CHARGE, CHECKOUT], Vec::new()), &mut review);

        let [found] = &review.findings[..] else { panic!("{:?}", review.findings) };
        assert_eq!(found.finding.path, "billing/charge.py");
        let [Dropped::Unverified(claim)] = &review.dropped[..] else {
            panic!("{:?}", review.dropped)
        };
        assert_eq!((claim.kind, claim.path.as_str()), (None, "shop/checkout.py"));
        assert!(review.skipped.is_empty());
    }

    #[test]
    fn a_verification_the_model_refuses_drops_every_finding_left_without_asking_again() {
        let model = failing(Wants::Verification, TWO, refused);
        let mut review = Review::default();

        run(&model, &change(&[CHARGE, CHECKOUT], Vec::new()), &mut review);

        assert!(review.findings.is_empty());
        assert!(
            matches!(
                &review.dropped[..],
                [
                    Dropped::Unverified(_),
                    Dropped::Unverified(_),
                    Dropped::Refused { pass: Pass::WholeChange, .. }
                ]
            ),
            "{:?}",
            review.dropped
        );
        assert_eq!(users(&model).len(), 3);
    }

    #[test]
    fn findings_the_time_ran_out_to_verify_are_dropped_and_the_pass_recorded_as_unfinished() {
        let now = std::sync::atomic::AtomicU64::new(0);
        let zero = Instant::now();
        let clock = || zero + Duration::from_secs(now.load(std::sync::atomic::Ordering::SeqCst));
        let model = scripted(NO_LOOKUPS, TWO).failing(|asked: &Received| {
            if asked.wants == Wants::WholeChange {
                now.store(99, std::sync::atomic::Ordering::SeqCst);
            }
            None
        });
        let deadline = Deadline::new(Duration::from_secs(100), &clock);
        let mut review = Review::default();

        review_change(
            Model { backend: &model, on_ask: &|_| {} },
            &deadline,
            &change(&[CHARGE, CHECKOUT], Vec::new()),
            &|_| lookup_item("t", "x"),
            &mut review,
        )
        .unwrap();

        assert!(matches!(deadline.call_time(), CallTime::TooLittle));
        assert!(review.findings.is_empty());
        assert!(
            matches!(&review.dropped[..], [Dropped::Unverified(_), Dropped::Unverified(_)]),
            "{:?}",
            review.dropped
        );
        let paths = vec!["billing/charge.py".to_owned(), "shop/checkout.py".to_owned()];
        let cause = SkipCause::OutOfTime;
        assert_eq!(review.skipped, [Skipped { pass: Pass::WholeChange, paths, cause }]);
    }

    #[test]
    fn an_answer_that_breaks_the_schema_is_invalid_and_a_claim_that_does_costs_only_itself() {
        let valid = json!({
            "path": "a.py", "evidence": "return total", "line_start": 2, "line_end": 2,
            "title": "t", "body": "b", "category": "logic", "severity": "high",
        });
        let with = |field: &str, value: Value| {
            let mut finding = valid.clone();
            finding[field] = value;
            finding
        };
        let answer =
            |findings: Vec<Value>| json!({ "reasoning": "", "findings": findings }).to_string();

        for invalid in [
            "not json".to_owned(),
            json!({ "findings": [] }).to_string(),
            answer(vec![with("confidence", json!(0.9))]),
            answer(vec![with("category", json!("blunder"))]),
            answer(vec![valid.clone(); 6]),
            json!({ "reasoning": "é".repeat(801), "findings": [] }).to_string(),
        ] {
            assert!(parse_answer(&invalid).is_err(), "{invalid}");
        }
        let claims = parse_answer(&answer(vec![
            with("line_end", json!(1)),
            valid.clone(),
            with("category", json!("intent")),
            with("title", json!("\u{1b}[2J".repeat(40))),
        ]))
        .unwrap();
        assert_eq!(claims.valid.len(), 1);
        assert_eq!(
            claims.invalid,
            [
                "finding 0: line_end 1 is before line_start 2",
                "finding 2: category intent is not one the pass reports",
                "finding 3: title has 160 characters, more than the 120 allowed",
            ]
        );
    }

    #[test]
    fn a_model_error_that_would_repeat_is_recorded_and_the_review_goes_on() {
        let model = failing(Wants::WholeChange, NO_FINDINGS, refused);
        let mut review = Review::default();

        run(&model, &change(&[CHARGE], Vec::new()), &mut review);

        let [Dropped::Refused { pass: Pass::WholeChange, paths, detail }] = &review.dropped[..]
        else {
            panic!("{:?}", review.dropped)
        };
        assert_eq!(paths, &["billing/charge.py"]);
        assert!(detail.contains("400"), "{detail}");
        let [plan, answer] = &review.calls[..] else { panic!("{:?}", review.calls) };
        assert_eq!((plan.stage, plan.detail()), (Stage::WholeChangePlan, None));
        assert_eq!(answer.stage, Stage::WholeChange);
        let Err(NoReply::Failed(error)) = &answer.reply else { panic!("{answer:?}") };
        assert!(error.contains("400"), "{error}");
    }

    #[test]
    fn a_model_error_that_may_pass_fails_the_review_so_the_job_is_retried() {
        let model = failing(Wants::WholeChange, NO_FINDINGS, || ModelError::Unreachable {
            url: "http://127.0.0.1:9".to_owned(),
        });
        let mut review = Review::default();
        let lookups = |_: &Lookup| lookup_item("t", "x");

        let result = review_change(
            Model { backend: &model, on_ask: &|_| {} },
            &Deadline::never(),
            &change(&[CHARGE], Vec::new()),
            &lookups,
            &mut review,
        );

        assert!(matches!(result, Err(ReviewError::Model(ModelError::Unreachable { .. }))));
        let stages: Vec<Stage> = review.calls.iter().map(|call| call.stage).collect();
        assert_eq!(
            stages,
            [Stage::WholeChangePlan, Stage::WholeChange],
            "kept for the job's record"
        );
        assert!(review.calls[1].reply.is_err());
    }

    #[test]
    fn the_plan_schema_allows_four_lookups_of_the_four_kinds() {
        let schema: Value = serde_json::from_str(PLAN_SCHEMA_TEXT).unwrap();
        let lookups = &schema["properties"]["lookups"];
        let kinds: Vec<String> = lookups["items"]["oneOf"]
            .as_array()
            .unwrap()
            .iter()
            .map(|kind| kind["required"][0].as_str().unwrap().to_owned())
            .collect();

        assert_eq!(*PLAN_SCHEMA, schema);
        assert_eq!(schema["required"], json!(["lookups"]));
        assert_eq!(lookups["maxItems"], json!(MAX_LOOKUPS));
        assert_eq!(kinds, ["read_file", "find_references", "search_notes", "line_history"]);
    }

    #[test]
    fn the_answer_schema_requires_exactly_the_fields_of_an_answer_and_its_categories() {
        let schema: Value = serde_json::from_str(ANSWER_SCHEMA_TEXT).unwrap();
        let findings = &schema["properties"]["findings"];
        let item = &findings["items"];
        let sorted = |mut names: Vec<String>| {
            names.sort();
            names
        };
        let fields =
            ["body", "category", "evidence", "line_end", "line_start", "path", "severity", "title"];

        assert_eq!(*ANSWER_SCHEMA, schema);
        assert_eq!(schema["required"], json!(["reasoning", "findings"]));
        assert_eq!(schema["additionalProperties"], json!(false));
        assert_eq!(findings["maxItems"], json!(MAX_FINDINGS));
        assert_eq!(item["additionalProperties"], json!(false));
        assert_eq!(sorted(serde_json::from_value(item["required"].clone()).unwrap()), fields);
        let properties = item["properties"].as_object().unwrap().keys().cloned().collect();
        assert_eq!(sorted(properties), fields);
        assert_eq!(item["properties"]["category"]["enum"], json!(CATEGORIES.map(Category::as_str)));
        assert_eq!(
            item["properties"]["severity"]["enum"],
            json!(Severity::ALL.map(Severity::as_str))
        );
    }

    #[test]
    fn every_example_answer_is_valid_quotes_its_own_diff_and_is_about_an_example_path() {
        let examples: Vec<&str> = ANSWER_INSTRUCTIONS.split("<example>\n").skip(1).collect();

        assert_eq!(examples.len(), 4);
        for example in examples {
            let (shown, rest) = example.split_once("Answer: ").unwrap();
            let (answer, _) = rest.split_once('\n').unwrap();
            let diff = &shown[shown.find("<diff>").unwrap()..shown.find("</diff>").unwrap()];
            let claims = parse_answer(answer).unwrap();
            assert!(claims.invalid.is_empty(), "{answer}: {:?}", claims.invalid);
            for claim in claims.valid {
                assert!(claim.path.starts_with("example/"), "{answer}");
                assert!(diff.contains(&claim.evidence), "{answer}");
            }
        }
        assert!(ANSWER_INSTRUCTIONS.contains("\"findings\": []}"));
        assert!(
            PLAN_INSTRUCTIONS
                .lines()
                .filter(|line| line.contains("\"path\""))
                .all(|line| line.contains("example/"))
        );
    }
}
