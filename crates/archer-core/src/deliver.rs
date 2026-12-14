//! Choosing which findings an agent session sees next, and recording that it saw them.

mod message;
mod shell;

use std::path::Path;

use crate::agent::Agent;
use crate::finding::{self, Filter, Finding, FindingError, Gate, State};
use crate::queue::{Job, RepoId};
use crate::store::Store;
use crate::time::Timestamp;

pub use message::{
    Batch, CLAIMS_NOTICE, Encoding, Extent, finding_text, headline, message, select,
};
pub use shell::runs_git_commit;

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

/// Records, one finding at a time, that `agent`'s session is being sent `findings`, and
/// returns those the session did not have yet, in order. Each delivered finding is claimed
/// before it is shown, so two hooks of one session never both show it.
///
/// # Errors
///
/// Fails if the database fails or a finding no longer exists. The findings before the one
/// that failed stay claimed.
pub fn claim(
    store: &mut Store,
    findings: &[Finding],
    agent: Agent,
    session: Option<&str>,
    now: Timestamp,
) -> Result<Vec<Finding>, FindingError> {
    let mut claimed = Vec::with_capacity(findings.len());
    for found in findings {
        if finding::mark_delivered(store, found.id, agent, session, now)? {
            claimed.push(found.clone());
        }
    }
    Ok(claimed)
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
        let new = NewJob {
            repo,
            worktree: PathBuf::from(worktree),
            target: Target::Commit(commit(target)),
            priority: Priority::UserCommit,
            agent: None,
            session: None,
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

        claim(&mut store, &offered, Agent::Claude, Some("s1"), T0).unwrap();

        assert_eq!(finding::get(&store, offered[0].id).unwrap().unwrap().state, State::Delivered);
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

        let first =
            claim(&mut store, &read_by_one_hook[..1], Agent::Claude, Some("s1"), T0).unwrap();
        let second = claim(&mut store, &read_by_another, Agent::Claude, Some("s1"), T0).unwrap();
        let other_session =
            claim(&mut store, &read_by_another, Agent::Claude, Some("s2"), T0).unwrap();

        assert_eq!(titles(&first), ["first"]);
        assert_eq!(titles(&second), ["second"]);
        assert_eq!(titles(&other_session), ["first", "second"]);
    }

    #[test]
    fn claiming_a_finding_that_does_not_exist_fails() {
        let (mut store, repo) = setup();
        let job = job(&mut store, repo, SHOP, 'a');
        add(&mut store, &job, "real", Severity::Low);
        let mut ghost = pending(&store, repo, Path::new(SHOP)).unwrap();
        ghost[0].id = finding::FindingId(999);

        let error = claim(&mut store, &ghost, Agent::Claude, None, T0).unwrap_err();

        assert!(matches!(error, FindingError::NotFound(id) if id == finding::FindingId(999)));
    }
}
