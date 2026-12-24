//! Choosing which findings an agent session sees next, and recording that it saw them.

mod message;
mod rounds;
mod shell;

use std::path::Path;

use rusqlite::Transaction;

use crate::agent::Agent;
use crate::finding::{self, Filter, Finding, FindingError, FindingId, Gate, State};
use crate::queue::{Job, RepoId};
use crate::store::{Store, StoreError};
use crate::time::Timestamp;

pub use message::{
    Batch, CLAIMS_NOTICE, Encoding, Extent, annotation, finding_text, gaps_message, headline,
    message, rounds_note, select,
};
pub use shell::{CommitCommand, git_commit, summarises};

/// The open findings of `repo` whose review came from `worktree` and whose gate delivers
/// them, most severe first. A delivered finding is no longer open, so it is never chosen
/// again.
///
/// # Errors
///
/// Fails if the database fails or a finding's row is malformed.
pub fn pending(store: &Store, repo: RepoId, worktree: &Path) -> Result<Vec<Finding>, FindingError> {
    open_findings(store, repo, |finding| finding.worktree == worktree)
}

/// The open findings that `job`, a commit or a range, reported and whose gate delivers them,
/// most severe first.
///
/// # Errors
///
/// Fails if the database fails or a finding's row is malformed.
pub fn pending_from_job(store: &Store, job: &Job) -> Result<Vec<Finding>, FindingError> {
    open_findings(store, job.repo, |finding| finding.job == job.id)
}

/// When a hook pushes findings into a session, which decides whether the push counts as one
/// of the session's rounds and whether it may still be made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Push {
    /// With your prompt. It starts the session's rounds over, and is never limited or counted.
    Prompt,
    /// Without you, by a hook that can also show you a note in place of findings: the end of
    /// a turn or the start of a session.
    Unprompted,
    /// Without you, by a commit's wake-up. Anything it says wakes the agent, so once the
    /// session has had its rounds it says nothing.
    Wake,
}

/// What a hook sends a session.
#[derive(Debug, Clone, PartialEq)]
pub enum Claim {
    /// The findings the session did not have yet, in order, now recorded as delivered to it.
    /// Empty when it had them all.
    Findings(Vec<Finding>),
    /// No findings, because the session has had `rounds` rounds since your last prompt. The
    /// hook says so instead, this once until your next prompt.
    Limited {
        /// The session's rounds since your last prompt.
        rounds: u32,
    },
    /// Nothing: the session has had its rounds, and was told so or cannot be told.
    Withheld,
}

/// Records that `agent`'s session is being sent `findings` by `push`, and returns what the
/// hook sends it: the findings it did not have yet, unless it has had `max_rounds` rounds
/// since your last prompt. A round is one push, other than with a prompt, that delivers a
/// finding from a review of a change the session made. A session without an id cannot be
/// told apart from another, so its rounds are never counted.
///
/// The findings are claimed in one transaction with the count, before they are shown, so two
/// hooks running at once neither both show a finding nor both push the last round. A hook
/// that dies after the claim loses that push, which still counts as a round.
///
/// # Errors
///
/// Fails if the database fails or a finding no longer exists, and then records nothing.
pub fn claim(
    store: &mut Store,
    findings: &[Finding],
    agent: Agent,
    session: Option<&str>,
    push: Push,
    max_rounds: u32,
    now: Timestamp,
) -> Result<Claim, FindingError> {
    if findings.is_empty() {
        if push == Push::Prompt {
            start_rounds_over(store, agent, session, now)?;
        }
        return Ok(Claim::Findings(Vec::new()));
    }
    let session = session.filter(|id| !id.is_empty());
    let claimed = store.write_unless_refused(|tx| {
        let Some(session) = session else {
            return Ok(record_deliveries(tx, findings, agent, None, now)?.map(Claim::Findings));
        };
        let at = rounds::next_moment(tx, agent, session, now)?;
        if push == Push::Prompt {
            rounds::record_prompt(tx, agent, session, at)?;
        } else {
            let rounds = rounds::since_prompt(tx, agent, session)?;
            if rounds >= max_rounds {
                if push == Push::Wake || rounds::noted_since_prompt(tx, agent, session)? {
                    return Ok(Ok(Claim::Withheld));
                }
                rounds::record_note(tx, agent, session, at)?;
                return Ok(Ok(Claim::Limited { rounds }));
            }
        }
        Ok(record_deliveries(tx, findings, agent, Some(session), at)?.map(Claim::Findings))
    })?;
    claimed.map_err(FindingError::NotFound)
}

/// Records your prompt in `agent`'s session, which starts its rounds over. A session without
/// an id, or without rounds since your last prompt, has nothing to start over, so nothing is
/// written for it and no write lock is taken: a hook with nothing to do never waits for a
/// busy engine.
///
/// # Errors
///
/// Fails if the database fails.
pub fn start_rounds_over(
    store: &mut Store,
    agent: Agent,
    session: Option<&str>,
    now: Timestamp,
) -> Result<(), StoreError> {
    let Some(session) = session.filter(|id| !id.is_empty()) else {
        return Ok(());
    };
    if store.read(|conn| rounds::since_prompt(conn, agent, session))? == 0 {
        return Ok(());
    }
    store.write(|tx| {
        let at = rounds::next_moment(tx, agent, session, now)?;
        rounds::record_prompt(tx, agent, session, at)
    })
}

/// Records each of `findings` as delivered to the session at `at`, and returns those it did
/// not have yet, or the first that no longer exists.
fn record_deliveries(
    tx: &Transaction<'_>,
    findings: &[Finding],
    agent: Agent,
    session: Option<&str>,
    at: Timestamp,
) -> Result<Result<Vec<Finding>, FindingId>, StoreError> {
    let mut claimed = Vec::with_capacity(findings.len());
    for found in findings {
        match finding::record_delivery(tx, found.id, agent, session, at)? {
            None => return Ok(Err(found.id)),
            Some(true) => claimed.push(found.clone()),
            Some(false) => {}
        }
    }
    Ok(Ok(claimed))
}

fn open_findings(
    store: &Store,
    repo: RepoId,
    keep: impl Fn(&Finding) -> bool,
) -> Result<Vec<Finding>, FindingError> {
    let filter = Filter { repo: Some(repo), states: vec![State::Open], limit: None };
    Ok(finding::list(store, &filter)?
        .into_iter()
        .filter(|found| found.gate == Gate::Deliver && keep(found))
        .collect())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::finding::{
        Actor, Category, MinConfidence, NewFinding, Origin, Pass, Severity, Stored, Threshold,
        Verdict,
    };
    use crate::git::CommitId;
    use crate::queue::{self, Enqueued, NewJob, Priority, Request, Target};

    const T0: Timestamp = Timestamp::from_millis(1_765_532_461_000);
    const SHOP: &str = "/home/ana/src/shop";
    const SHOP_WORKTREE: &str = "/home/ana/src/shop-feature";

    fn commit(c: char) -> CommitId {
        c.to_string().repeat(40).parse().unwrap()
    }

    fn setup() -> (Store, RepoId) {
        let mut store = Store::open_in_memory().unwrap();
        let repo =
            queue::register_repo(&mut store, Path::new("/home/ana/src/shop/.git"), T0).unwrap();
        (store, repo)
    }

    fn job(store: &mut Store, repo: RepoId, worktree: &str, target: char) -> Job {
        enqueue(store, repo, worktree, target, None)
    }

    /// A job for a commit that Claude made in `session`.
    fn session_job(store: &mut Store, repo: RepoId, target: char, session: &str) -> Job {
        enqueue(store, repo, SHOP, target, Some(session))
    }

    fn enqueue(
        store: &mut Store,
        repo: RepoId,
        worktree: &str,
        target: char,
        session: Option<&str>,
    ) -> Job {
        let new = NewJob {
            repo,
            worktree: PathBuf::from(worktree),
            target: Target::Commit(commit(target)),
            priority: if session.is_some() { Priority::AgentCommit } else { Priority::UserCommit },
            agent: session.map(|_| Agent::Claude),
            session: session.map(str::to_owned),
            transcript: None,
            requested: Request::Event,
        };
        let (Enqueued::New(id)
        | Enqueued::Requeued(id)
        | Enqueued::Merged(id)
        | Enqueued::Unchanged(id)
        | Enqueued::AlreadyDone(id)) = queue::enqueue(store, &new, T0).unwrap();
        queue::get(store, id).unwrap().unwrap()
    }

    fn add(store: &mut Store, job: &Job, title: &str, severity: Severity) -> finding::FindingId {
        add_gated(store, job, title, severity, Severity::Low)
    }

    fn add_gated(
        store: &mut Store,
        job: &Job,
        title: &str,
        severity: Severity,
        min_severity: Severity,
    ) -> finding::FindingId {
        let origin = Origin {
            job: job.id,
            commit: match &job.target {
                Target::Commit(id) => Some(id.clone()),
                _ => None,
            },
            model: "model".to_owned(),
            prompt_version: 1,
        };
        let new = NewFinding {
            path: "src/lib.rs".to_owned(),
            line_start: 1,
            line_end: 1,
            pass: Pass::Correctness,
            category: Category::Logic,
            severity,
            confidence: 0.5,
            title: title.to_owned(),
            body: format!("Why {title}."),
            evidence: format!("evidence of {title}"),
        };
        let threshold =
            Threshold { min_severity, min_confidence: MinConfidence::try_from(0.5).unwrap() };
        match finding::store(store, &origin, &new, &[], threshold, T0).unwrap() {
            Stored::Inserted(id) => id,
            other => panic!("expected a new finding, got {other:?}"),
        }
    }

    fn titles(findings: &[Finding]) -> Vec<&str> {
        findings.iter().map(|found| found.title.as_str()).collect()
    }

    /// The findings a claim sent, for a claim that must have sent findings.
    fn sent(claim: Claim) -> Vec<Finding> {
        match claim {
            Claim::Findings(findings) => findings,
            other => panic!("expected findings, got {other:?}"),
        }
    }

    fn at(seconds: i64) -> Timestamp {
        Timestamp::from_millis(T0.as_millis() + seconds * 1000)
    }

    /// Pushes the open findings of `SHOP` into Claude's `session`, as a hook does, with the
    /// default limit of 2 rounds.
    fn push_pending(
        store: &mut Store,
        repo: RepoId,
        session: Option<&str>,
        push: Push,
        now: Timestamp,
    ) -> Claim {
        let findings = pending(store, repo, Path::new(SHOP)).unwrap();
        claim(store, &findings, Agent::Claude, session, push, 2, now).unwrap()
    }

    fn agent_sessions(store: &Store) -> i64 {
        store
            .read(|conn| {
                Ok(conn.query_row("SELECT count(*) FROM agent_sessions", [], |row| row.get(0))?)
            })
            .unwrap()
    }

    fn state(store: &Store, id: finding::FindingId) -> State {
        finding::get(store, id).unwrap().unwrap().state
    }

    #[test]
    fn pending_lists_the_most_severe_first() {
        let (mut store, repo) = setup();
        let job = job(&mut store, repo, SHOP, 'a');
        add(&mut store, &job, "low", Severity::Low);
        add(&mut store, &job, "critical", Severity::Critical);
        add(&mut store, &job, "medium", Severity::Medium);

        let found = pending(&store, repo, Path::new(SHOP)).unwrap();

        assert_eq!(titles(&found), ["critical", "medium", "low"]);
    }

    #[test]
    fn pending_takes_only_findings_reviewed_from_this_worktree() {
        let (mut store, repo) = setup();
        let here = job(&mut store, repo, SHOP, 'a');
        let elsewhere = job(&mut store, repo, SHOP_WORKTREE, 'b');
        add(&mut store, &here, "here", Severity::Low);
        add(&mut store, &elsewhere, "elsewhere", Severity::Critical);

        let found = pending(&store, repo, Path::new(SHOP)).unwrap();

        assert_eq!(titles(&found), ["here"]);
    }

    #[test]
    fn pending_never_offers_a_finding_again_once_it_is_claimed() {
        let (mut store, repo) = setup();
        let job = job(&mut store, repo, SHOP, 'a');
        add(&mut store, &job, "first", Severity::High);
        let offered = pending(&store, repo, Path::new(SHOP)).unwrap();

        claim(&mut store, &offered, Agent::Claude, Some("s1"), Push::Unprompted, 2, T0).unwrap();

        assert_eq!(state(&store, offered[0].id), State::Delivered);
        assert!(pending(&store, repo, Path::new(SHOP)).unwrap().is_empty());
    }

    #[test]
    fn pending_skips_findings_that_are_no_longer_open() {
        let (mut store, repo) = setup();
        let job = job(&mut store, repo, SHOP, 'a');
        let rejected = add(&mut store, &job, "rejected", Severity::High);
        finding::resolve(&mut store, rejected, Verdict::Rejected, "no", Actor::User, None, T0)
            .unwrap();
        add(&mut store, &job, "open", Severity::Low);

        let found = pending(&store, repo, Path::new(SHOP)).unwrap();

        assert_eq!(titles(&found), ["open"]);
    }

    #[test]
    fn pending_from_job_takes_only_that_jobs_findings() {
        let (mut store, repo) = setup();
        let earlier = job(&mut store, repo, SHOP, 'a');
        let this = job(&mut store, repo, SHOP, 'b');
        add(&mut store, &earlier, "earlier", Severity::Critical);
        add(&mut store, &this, "this low", Severity::Low);
        add(&mut store, &this, "this high", Severity::High);

        let found = pending_from_job(&store, &this).unwrap();

        assert_eq!(titles(&found), ["this high", "this low"]);
    }

    #[test]
    fn a_finding_below_the_minimum_severity_is_never_pending() {
        let (mut store, repo) = setup();
        let job = job(&mut store, repo, SHOP, 'a');
        add_gated(&mut store, &job, "low", Severity::Low, Severity::Medium);
        add_gated(&mut store, &job, "medium", Severity::Medium, Severity::Medium);

        assert_eq!(titles(&pending(&store, repo, Path::new(SHOP)).unwrap()), ["medium"]);
        assert_eq!(titles(&pending_from_job(&store, &job).unwrap()), ["medium"]);
    }

    #[test]
    fn a_session_claims_a_finding_once_even_when_two_hooks_read_it_as_open() {
        let (mut store, repo) = setup();
        let job = job(&mut store, repo, SHOP, 'a');
        add(&mut store, &job, "first", Severity::High);
        add(&mut store, &job, "second", Severity::Low);
        let read_by_one_hook = pending(&store, repo, Path::new(SHOP)).unwrap();
        let read_by_another = read_by_one_hook.clone();

        let mut claim_for = |findings: &[Finding], session| {
            sent(
                claim(&mut store, findings, Agent::Claude, Some(session), Push::Wake, 2, T0)
                    .unwrap(),
            )
        };

        let first = claim_for(&read_by_one_hook[..1], "s1");
        let second = claim_for(&read_by_another, "s1");
        let other_session = claim_for(&read_by_another, "s2");

        assert_eq!(titles(&first), ["first"]);
        assert_eq!(titles(&second), ["second"]);
        assert_eq!(titles(&other_session), ["first", "second"]);
    }

    #[test]
    fn claiming_a_finding_that_does_not_exist_fails_and_claims_none() {
        let (mut store, repo) = setup();
        let job = session_job(&mut store, repo, 'a', "s1");
        let real = add(&mut store, &job, "real", Severity::High);
        add(&mut store, &job, "ghost", Severity::Low);
        let mut offered = pending(&store, repo, Path::new(SHOP)).unwrap();
        offered[1].id = finding::FindingId(999);

        let error =
            claim(&mut store, &offered, Agent::Claude, Some("s1"), Push::Wake, 2, T0).unwrap_err();

        assert!(matches!(error, FindingError::NotFound(id) if id == finding::FindingId(999)));
        assert_eq!(state(&store, real), State::Open);
    }

    #[test]
    fn a_session_gets_two_rounds_of_findings_on_its_own_changes_and_not_a_third() {
        let (mut store, repo) = setup();
        let mut held = None;
        let mut claims = Vec::new();
        for (round, target) in [(1, 'a'), (2, 'b'), (3, 'c')] {
            let job = session_job(&mut store, repo, target, "s1");
            held = Some(add(&mut store, &job, &format!("round {round}"), Severity::High));
            claims.push(push_pending(&mut store, repo, Some("s1"), Push::Wake, at(round)));
        }

        assert_eq!(titles(&sent(claims[0].clone())), ["round 1"]);
        assert_eq!(titles(&sent(claims[1].clone())), ["round 2"]);
        assert_eq!(claims[2], Claim::Withheld);
        assert_eq!(state(&store, held.unwrap()), State::Open, "held back, not lost");
    }

    #[test]
    fn a_lower_limit_allows_fewer_rounds() {
        let (mut store, repo) = setup();
        let first = session_job(&mut store, repo, 'a', "s1");
        let one = add(&mut store, &first, "one", Severity::High);
        let second = session_job(&mut store, repo, 'b', "s1");
        let two = add(&mut store, &second, "two", Severity::High);
        let mut push_one = |found: finding::FindingId, now| {
            let found = finding::get(&store, found).unwrap().unwrap();
            claim(&mut store, &[found], Agent::Claude, Some("s1"), Push::Wake, 1, now).unwrap()
        };

        assert_eq!(titles(&sent(push_one(one, at(1)))), ["one"]);
        assert_eq!(push_one(two, at(2)), Claim::Withheld);
    }

    #[test]
    fn once_the_rounds_are_spent_the_note_is_given_once_and_never_by_a_wake() {
        let (mut store, repo) = setup();
        for (round, target) in [(1, 'a'), (2, 'b')] {
            let job = session_job(&mut store, repo, target, "s1");
            add(&mut store, &job, &format!("round {round}"), Severity::High);
            push_pending(&mut store, repo, Some("s1"), Push::Wake, at(round));
        }
        let job = session_job(&mut store, repo, 'c', "s1");
        add(&mut store, &job, "held", Severity::High);

        let wake = push_pending(&mut store, repo, Some("s1"), Push::Wake, at(3));
        let stop = push_pending(&mut store, repo, Some("s1"), Push::Unprompted, at(4));
        let next_stop = push_pending(&mut store, repo, Some("s1"), Push::Unprompted, at(5));

        assert_eq!(wake, Claim::Withheld, "a wake cannot carry the note, so it is kept");
        assert_eq!(stop, Claim::Limited { rounds: 2 });
        assert_eq!(next_stop, Claim::Withheld);
    }

    #[test]
    fn with_nothing_to_send_the_note_is_kept_for_a_push_that_would_send_something() {
        let (mut store, repo) = setup();
        for (round, target) in [(1, 'a'), (2, 'b')] {
            let job = session_job(&mut store, repo, target, "s1");
            add(&mut store, &job, &format!("round {round}"), Severity::High);
            push_pending(&mut store, repo, Some("s1"), Push::Wake, at(round));
        }

        let idle = push_pending(&mut store, repo, Some("s1"), Push::Unprompted, at(3));
        let job = session_job(&mut store, repo, 'c', "s1");
        add(&mut store, &job, "held", Severity::High);
        let stop = push_pending(&mut store, repo, Some("s1"), Push::Unprompted, at(4));

        assert_eq!(idle, Claim::Findings(Vec::new()));
        assert_eq!(stop, Claim::Limited { rounds: 2 });
    }

    #[test]
    fn a_prompt_starts_the_rounds_over_and_its_own_push_is_not_a_round() {
        let (mut store, repo) = setup();
        for (round, target) in [(1, 'a'), (2, 'b')] {
            let job = session_job(&mut store, repo, target, "s1");
            add(&mut store, &job, &format!("round {round}"), Severity::High);
            push_pending(&mut store, repo, Some("s1"), Push::Wake, at(round));
        }
        let job = session_job(&mut store, repo, 'c', "s1");
        add(&mut store, &job, "held", Severity::High);
        assert_eq!(
            push_pending(&mut store, repo, Some("s1"), Push::Unprompted, at(3)),
            Claim::Limited { rounds: 2 }
        );

        let prompt = push_pending(&mut store, repo, Some("s1"), Push::Prompt, at(4));
        let mut after = Vec::new();
        for (round, target) in [(5, 'd'), (6, 'e'), (7, 'f')] {
            let job = session_job(&mut store, repo, target, "s1");
            add(&mut store, &job, &format!("after {round}"), Severity::High);
            after.push(push_pending(&mut store, repo, Some("s1"), Push::Unprompted, at(round)));
        }

        assert_eq!(titles(&sent(prompt)), ["held"]);
        assert_eq!(titles(&sent(after[0].clone())), ["after 5"]);
        assert_eq!(titles(&sent(after[1].clone())), ["after 6"]);
        assert_eq!(after[2], Claim::Limited { rounds: 2 }, "the note is given again");
    }

    #[test]
    fn a_prompt_with_nothing_to_send_still_starts_the_rounds_over() {
        let (mut store, repo) = setup();
        for (round, target) in [(1, 'a'), (2, 'b')] {
            let job = session_job(&mut store, repo, target, "s1");
            add(&mut store, &job, &format!("round {round}"), Severity::High);
            push_pending(&mut store, repo, Some("s1"), Push::Wake, at(round));
        }

        let prompt = push_pending(&mut store, repo, Some("s1"), Push::Prompt, at(3));
        let job = session_job(&mut store, repo, 'c', "s1");
        add(&mut store, &job, "new work", Severity::High);
        let wake = push_pending(&mut store, repo, Some("s1"), Push::Wake, at(4));

        assert_eq!(prompt, Claim::Findings(Vec::new()));
        assert_eq!(titles(&sent(wake)), ["new work"]);
    }

    #[test]
    fn a_session_without_an_id_is_never_limited() {
        for session in [None, Some("")] {
            let (mut store, repo) = setup();
            let pushes = [
                (1, 'a', Push::Wake),
                (2, 'b', Push::Wake),
                (3, 'c', Push::Wake),
                (4, 'd', Push::Unprompted),
                (5, 'e', Push::Prompt),
                (6, 'f', Push::Unprompted),
            ];
            for (round, target, push) in pushes {
                let job = job(&mut store, repo, SHOP, target);
                add(&mut store, &job, &format!("round {round}"), Severity::High);

                let claim = push_pending(&mut store, repo, session, push, at(round));

                assert_eq!(titles(&sent(claim)), [format!("round {round}")], "{session:?}");
            }
            assert_eq!(agent_sessions(&store), 0, "{session:?}");
        }
    }

    #[test]
    fn a_prompt_with_nothing_to_send_to_a_session_without_rounds_writes_nothing() {
        let (mut store, repo) = setup();

        let prompt = push_pending(&mut store, repo, Some("s1"), Push::Prompt, at(1));
        start_rounds_over(&mut store, Agent::Claude, Some("s2"), at(2)).unwrap();

        assert_eq!(prompt, Claim::Findings(Vec::new()));
        assert_eq!(agent_sessions(&store), 0);
    }

    #[test]
    fn starting_the_rounds_over_without_a_push_lets_the_session_have_its_rounds_again() {
        let (mut store, repo) = setup();
        for (round, target) in [(1, 'a'), (2, 'b')] {
            let job = session_job(&mut store, repo, target, "s1");
            add(&mut store, &job, &format!("round {round}"), Severity::High);
            push_pending(&mut store, repo, Some("s1"), Push::Wake, at(round));
        }

        start_rounds_over(&mut store, Agent::Claude, Some("s1"), at(3)).unwrap();
        let job = session_job(&mut store, repo, 'c', "s1");
        add(&mut store, &job, "after the prompt", Severity::High);
        let wake = push_pending(&mut store, repo, Some("s1"), Push::Wake, at(4));

        assert_eq!(titles(&sent(wake)), ["after the prompt"]);
    }

    #[test]
    fn two_sessions_are_counted_apart() {
        let (mut store, repo) = setup();
        for (round, target) in [(1, 'a'), (2, 'b')] {
            let job = session_job(&mut store, repo, target, "s1");
            add(&mut store, &job, &format!("s1 round {round}"), Severity::High);
            push_pending(&mut store, repo, Some("s1"), Push::Wake, at(round));
        }
        let job = session_job(&mut store, repo, 'c', "s2");
        add(&mut store, &job, "s2 round 1", Severity::High);

        let claim = push_pending(&mut store, repo, Some("s2"), Push::Wake, at(3));

        assert_eq!(titles(&sent(claim)), ["s2 round 1"]);
    }

    #[test]
    fn a_push_of_findings_only_on_changes_the_session_did_not_make_is_not_a_round() {
        let (mut store, repo) = setup();
        for (n, target) in [(1, 'a'), (2, 'b'), (3, 'c')] {
            let yours = job(&mut store, repo, SHOP, target);
            add(&mut store, &yours, &format!("yours {n}"), Severity::High);
            push_pending(&mut store, repo, Some("s1"), Push::Unprompted, at(n));
        }
        let mut claims = Vec::new();
        for (round, target) in [(4, 'd'), (5, 'e')] {
            let job = session_job(&mut store, repo, target, "s1");
            add(&mut store, &job, &format!("own {round}"), Severity::High);
            claims.push(push_pending(&mut store, repo, Some("s1"), Push::Wake, at(round)));
        }

        assert_eq!(titles(&sent(claims[0].clone())), ["own 4"]);
        assert_eq!(titles(&sent(claims[1].clone())), ["own 5"]);
    }

    #[test]
    fn pushes_in_the_same_millisecond_are_still_separate_rounds() {
        let (mut store, repo) = setup();
        let mut claims = Vec::new();
        for target in ['a', 'b', 'c'] {
            let job = session_job(&mut store, repo, target, "s1");
            add(&mut store, &job, &format!("commit {target}"), Severity::High);
            claims.push(push_pending(&mut store, repo, Some("s1"), Push::Unprompted, T0));
        }

        assert_eq!(titles(&sent(claims[0].clone())), ["commit a"]);
        assert_eq!(titles(&sent(claims[1].clone())), ["commit b"]);
        assert_eq!(claims[2], Claim::Limited { rounds: 2 });
    }

    /// A hook dies after its claim commits and before it prints. Its findings are delivered
    /// and its round counted, so the agent saw one push fewer than was counted: the session
    /// may get fewer rounds than the limit, never more. Running the hook again finds nothing
    /// left to claim, and a push that claims nothing records nothing, so it is not counted
    /// twice.
    #[test]
    fn a_hook_that_dies_between_its_claim_and_its_print_never_lets_a_third_round_through() {
        let (mut store, repo) = setup();
        let job = session_job(&mut store, repo, 'a', "s1");
        let lost = add(&mut store, &job, "lost", Severity::High);
        let offered = pending(&store, repo, Path::new(SHOP)).unwrap();
        let died = claim(&mut store, &offered, Agent::Claude, Some("s1"), Push::Wake, 2, at(1));
        drop(died);

        let rerun = claim(&mut store, &offered, Agent::Claude, Some("s1"), Push::Wake, 2, at(2));
        let job = session_job(&mut store, repo, 'b', "s1");
        add(&mut store, &job, "second", Severity::High);
        let second = push_pending(&mut store, repo, Some("s1"), Push::Wake, at(3));
        let job = session_job(&mut store, repo, 'c', "s1");
        add(&mut store, &job, "third", Severity::High);
        let third = push_pending(&mut store, repo, Some("s1"), Push::Unprompted, at(4));

        assert_eq!(state(&store, lost), State::Delivered);
        assert_eq!(rerun.unwrap(), Claim::Findings(Vec::new()));
        assert_eq!(titles(&sent(second)), ["second"]);
        assert_eq!(third, Claim::Limited { rounds: 2 });
    }
}
