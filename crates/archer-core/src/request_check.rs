//! The request check: whether the commits of an agent's finished turn do what you asked for,
//! or the agent told you what they do not do.
//!
//! It is off until you turn on `request_check.enabled`, because it sends the turn's requests,
//! commits and report to a hosted model through its provider's program. docs/review.md says what
//! it asks and why.

mod ask;
mod check;
mod turn;

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;

pub(crate) use self::check::{Answer, Checked, Checker};
use crate::escape;
use crate::queue::{QueueError, RepoId};
use crate::store::{Store, StoreError};
use crate::time::Timestamp;

/// How long after a turn ended it is checked. Claude Code writes the end of its transcript
/// a moment after the hook runs, and a turn that Archer's own findings keep going has by then
/// shown that it did not end.
const SETTLE: Duration = Duration::from_secs(30);

/// How long after a turn ended its check is still worth its cost. A turn that waited longer,
/// because Archer was not running, is not checked.
const STALE: Duration = Duration::from_secs(24 * 60 * 60);

/// A gap in the database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct GapId(i64);

impl fmt::Display for GapId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for GapId {
    type Err = InvalidGapId;

    /// Parses an id written in decimal digits, such as `7`.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let digits_only = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
        text.parse()
            .ok()
            .filter(|&id| digits_only && id >= 1)
            .map(GapId)
            .ok_or_else(|| InvalidGapId(escape::for_display(text).into_owned()))
    }
}

/// Text that is not a gap id.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is not a gap id; ids are whole numbers from 1, such as 7")]
pub struct InvalidGapId(String);

/// Something you asked for that a turn's commits do not do and its report does not say.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Gap {
    /// Its number.
    pub id: GapId,
    /// Your words, or the agent's that you agreed to, quoted from the turn.
    pub asked: String,
    /// What the commits do instead, in the model's words.
    pub got: String,
    /// What goes wrong because of it, in the model's words.
    pub consequence: String,
    /// The last commit before the turn's.
    pub base_commit: String,
    /// The last commit of the turn.
    pub head_commit: String,
    /// When the check found it.
    pub found_at: Timestamp,
}

/// How the latest request check of a repository ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LastCheck {
    /// When it ended.
    pub finished_at: Timestamp,
    /// Why it gave no answer, if it gave none.
    pub error: Option<String>,
}

/// A turn waiting for its check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QueuedCheck {
    id: i64,
    pub(crate) repo: RepoId,
    pub(crate) worktree: PathBuf,
    pub(crate) session: String,
    pub(crate) transcript: PathBuf,
    pub(crate) turn_ended_at: Timestamp,
}

impl QueuedCheck {
    pub(crate) fn due_at(&self) -> Timestamp {
        self.turn_ended_at.saturating_add(SETTLE)
    }

    pub(crate) fn is_stale(&self, now: Timestamp) -> bool {
        self.turn_ended_at.saturating_add(STALE) < now
    }
}

/// Queues the check of the turn that ended at `turn_ended_at` in the Claude Code session
/// `session`, whose transcript is at `transcript`. The same turn end is queued once.
///
/// # Errors
///
/// Fails if a path is not UTF-8 or the database fails.
pub(crate) fn enqueue(
    store: &mut Store,
    repo: RepoId,
    worktree: &Path,
    session: &str,
    transcript: &Path,
    turn_ended_at: Timestamp,
) -> Result<(), QueueError> {
    let utf8 = |path: &Path| {
        path.to_str()
            .map(str::to_owned)
            .ok_or_else(|| QueueError::NonUtf8Path { path: path.to_owned() })
    };
    let (worktree, transcript) = (utf8(worktree)?, utf8(transcript)?);
    Ok(store.write(|tx| {
        tx.execute(
            "INSERT INTO request_checks
                 (repo_id, worktree, session, transcript, turn_ended_at, state)
             VALUES (?1, ?2, ?3, ?4, ?5, 'queued')
             ON CONFLICT (session, turn_ended_at) DO NOTHING",
            params![repo.0, worktree, session, transcript, turn_ended_at.as_millis()],
        )?;
        Ok(())
    })?)
}

/// The queued check whose turn ended first, due or not.
pub(crate) fn next_queued(store: &Store) -> Result<Option<QueuedCheck>, StoreError> {
    store.read(|conn| {
        Ok(conn
            .query_row(
                "SELECT id, repo_id, worktree, session, transcript, turn_ended_at
                 FROM request_checks WHERE state = 'queued' ORDER BY turn_ended_at, id LIMIT 1",
                [],
                |row| {
                    Ok(QueuedCheck {
                        id: row.get(0)?,
                        repo: RepoId(row.get(1)?),
                        worktree: row.get::<_, String>(2)?.into(),
                        session: row.get(3)?,
                        transcript: row.get::<_, String>(4)?.into(),
                        turn_ended_at: Timestamp::from_millis(row.get(5)?),
                    })
                },
            )
            .optional()?)
    })
}

/// Forgets `check`, which there is no reason to make.
pub(crate) fn forget(store: &mut Store, check: &QueuedCheck) -> Result<(), StoreError> {
    store.write(|tx| {
        tx.execute("DELETE FROM request_checks WHERE id = ?1", [check.id])?;
        Ok(())
    })
}

/// Whether the turn of `session` that began at `started_at` was checked up to `head`.
fn is_checked(
    store: &Store,
    session: &str,
    started_at: Timestamp,
    head: &str,
) -> Result<bool, StoreError> {
    store.read(|conn| {
        Ok(conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM request_checks WHERE state = 'done'
                 AND session = ?1 AND turn_started_at = ?2 AND head_commit = ?3)",
            params![session, started_at.as_millis(), head],
            |row| row.get(0),
        )?)
    })
}

/// Records `answer` to `check`, in place of what an earlier check of the same turn found
/// before the turn went on.
pub(crate) fn record(
    store: &mut Store,
    check: &QueuedCheck,
    answer: &Answer,
    now: Timestamp,
) -> Result<(), StoreError> {
    let started_at = answer.turn_started_at.as_millis();
    store.write(|tx| {
        tx.execute(
            "DELETE FROM request_checks WHERE session = ?1 AND turn_started_at = ?2",
            params![check.session, started_at],
        )?;
        tx.execute(
            "UPDATE request_checks SET state = 'done', turn_started_at = ?2, base_commit = ?3,
                 head_commit = ?4, cost_micros = ?5, finished_at = ?6
             WHERE id = ?1",
            params![
                check.id,
                started_at,
                answer.base.as_str(),
                answer.head.as_str(),
                answer.cost_micros,
                now.as_millis()
            ],
        )?;
        for gap in &answer.gaps {
            tx.execute(
                "INSERT INTO request_gaps (check_id, asked, got, consequence)
                 VALUES (?1, ?2, ?3, ?4)",
                params![check.id, gap.asked, gap.got, gap.consequence],
            )?;
        }
        Ok(())
    })
}

/// Records that `check` could not be made. It is not tried again: the next turn is checked
/// in its own right, and a second try would often fail, or cost, the same.
pub(crate) fn record_failure(
    store: &mut Store,
    check: &QueuedCheck,
    error: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    store.write(|tx| {
        tx.execute(
            "UPDATE request_checks SET state = 'failed', error = ?2, finished_at = ?3
             WHERE id = ?1",
            params![check.id, error, now.as_millis()],
        )?;
        Ok(())
    })
}

const SELECT_GAPS: &str = "SELECT g.id, g.asked, g.got, g.consequence, c.base_commit, \
     c.head_commit, c.finished_at FROM request_gaps g JOIN request_checks c ON c.id = g.check_id";

fn gap_in(row: &Row<'_>) -> rusqlite::Result<Gap> {
    Ok(Gap {
        id: GapId(row.get(0)?),
        asked: row.get(1)?,
        got: row.get(2)?,
        consequence: row.get(3)?,
        base_commit: row.get(4)?,
        head_commit: row.get(5)?,
        found_at: Timestamp::from_millis(row.get(6)?),
    })
}

/// The gaps of `repo` you have not dismissed, newest first.
///
/// # Errors
///
/// Fails if the database fails.
pub fn gaps(store: &Store, repo: RepoId) -> Result<Vec<Gap>, StoreError> {
    store.read(|conn| {
        Ok(conn
            .prepare(&format!(
                "{SELECT_GAPS} WHERE c.repo_id = ?1 AND g.dismissed_at IS NULL ORDER BY g.id DESC"
            ))?
            .query_map([repo.0], gap_in)?
            .collect::<rusqlite::Result<_>>()?)
    })
}

/// How the latest check of `repo` ended, or `None` when none has.
///
/// # Errors
///
/// Fails if the database fails.
pub fn last_check(store: &Store, repo: RepoId) -> Result<Option<LastCheck>, StoreError> {
    store.read(|conn| {
        Ok(conn
            .query_row(
                "SELECT finished_at, error FROM request_checks
                 WHERE repo_id = ?1 AND state <> 'queued' ORDER BY id DESC LIMIT 1",
                [repo.0],
                |row| {
                    Ok(LastCheck {
                        finished_at: Timestamp::from_millis(row.get(0)?),
                        error: row.get(1)?,
                    })
                },
            )
            .optional()?)
    })
}

/// Dismisses gap `id`, so that it is neither listed nor delivered again. Returns whether it
/// was listed until now, or `None` when there is no such gap.
///
/// # Errors
///
/// Fails if the database fails.
pub fn dismiss(store: &mut Store, id: GapId, now: Timestamp) -> Result<Option<bool>, StoreError> {
    store.write(|tx| {
        let dismissed = tx.execute(
            "UPDATE request_gaps SET dismissed_at = ?2 WHERE id = ?1 AND dismissed_at IS NULL",
            params![id.0, now.as_millis()],
        )?;
        Ok((dismissed > 0 || exists(tx, id)?).then_some(dismissed > 0))
    })
}

fn exists(conn: &Connection, id: GapId) -> rusqlite::Result<bool> {
    conn.query_row("SELECT EXISTS (SELECT 1 FROM request_gaps WHERE id = ?1)", [id.0], |row| {
        row.get(0)
    })
}

/// The gaps of the turns of `session` that no hook has sent it and you have not dismissed,
/// oldest first.
///
/// # Errors
///
/// Fails if the database fails.
pub fn undelivered(store: &Store, session: &str) -> Result<Vec<Gap>, StoreError> {
    store.read(|conn| {
        Ok(conn
            .prepare(&format!(
                "{SELECT_GAPS} WHERE c.session = ?1 AND g.delivered_at IS NULL
                     AND g.dismissed_at IS NULL ORDER BY g.id"
            ))?
            .query_map([session], gap_in)?
            .collect::<rusqlite::Result<_>>()?)
    })
}

/// Records that `gaps` are being sent to the session whose turn left them.
///
/// # Errors
///
/// Fails if the database fails.
pub fn record_delivery(store: &mut Store, gaps: &[Gap], now: Timestamp) -> Result<(), StoreError> {
    store.write(|tx| {
        for gap in gaps {
            tx.execute(
                "UPDATE request_gaps SET delivered_at = ?2 WHERE id = ?1",
                params![gap.id.0, now.as_millis()],
            )?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::queue;
    use crate::request_check::ask::NewGap;

    const T0: Timestamp = Timestamp::from_millis(1_765_540_800_000);

    fn after(seconds: u64) -> Timestamp {
        T0.saturating_add(Duration::from_secs(seconds))
    }

    fn store_and_repo() -> (Store, RepoId) {
        let mut store = Store::open_in_memory().unwrap();
        let repo = queue::register_repo(&mut store, Path::new("/src/shop/.git"), T0).unwrap();
        (store, repo)
    }

    fn queue_turn(store: &mut Store, repo: RepoId, ended_at: Timestamp) {
        let (worktree, transcript) = (Path::new("/src/shop"), Path::new("/t.jsonl"));
        enqueue(store, repo, worktree, "s1", transcript, ended_at).unwrap();
    }

    fn found(gaps: &[&str]) -> Answer {
        Answer {
            turn_started_at: T0,
            base: "a".repeat(40).parse().unwrap(),
            head: "b".repeat(40).parse().unwrap(),
            commits: 1,
            gaps: gaps
                .iter()
                .map(|asked| NewGap {
                    asked: (*asked).to_owned(),
                    got: "Nothing.".to_owned(),
                    consequence: "It is missing.".to_owned(),
                })
                .collect(),
            cost_micros: Some(80_000),
        }
    }

    /// Checks the turn that ended at `ended_at`, finding `gaps`.
    fn check_turn(store: &mut Store, repo: RepoId, ended_at: Timestamp, gaps: &[&str]) {
        queue_turn(store, repo, ended_at);
        let queued = next_queued(store).unwrap().unwrap();
        record(store, &queued, &found(gaps), ended_at).unwrap();
    }

    fn asked(gaps: &[Gap]) -> Vec<&str> {
        gaps.iter().map(|gap| gap.asked.as_str()).collect()
    }

    #[test]
    fn a_turn_end_reported_twice_is_queued_once_and_waits_for_the_transcript() {
        let (mut store, repo) = store_and_repo();
        queue_turn(&mut store, repo, after(10));
        queue_turn(&mut store, repo, after(10));

        let queued = next_queued(&store).unwrap().unwrap();
        forget(&mut store, &queued).unwrap();

        assert_eq!(next_queued(&store).unwrap(), None);
        assert_eq!(queued.due_at(), after(40));
        assert!(!queued.is_stale(after(24 * 60 * 60)));
        assert!(queued.is_stale(after(24 * 60 * 60 + 11)));
    }

    #[test]
    fn a_later_check_of_a_turn_replaces_the_earlier_one() {
        let (mut store, repo) = store_and_repo();
        check_turn(&mut store, repo, after(10), &["log each one", "cap it"]);

        check_turn(&mut store, repo, after(90), &["cap it"]);

        assert_eq!(asked(&gaps(&store, repo).unwrap()), ["cap it"]);
    }

    #[test]
    fn a_failed_check_is_the_last_check_and_is_not_queued_again() {
        let (mut store, repo) = store_and_repo();
        assert_eq!(last_check(&store, repo).unwrap(), None);
        queue_turn(&mut store, repo, after(10));
        let queued = next_queued(&store).unwrap().unwrap();

        record_failure(&mut store, &queued, "not logged in", after(50)).unwrap();

        assert_eq!(next_queued(&store).unwrap(), None);
        assert_eq!(
            last_check(&store, repo).unwrap(),
            Some(LastCheck { finished_at: after(50), error: Some("not logged in".to_owned()) })
        );
    }

    #[test]
    fn a_gap_is_delivered_once_to_its_session_and_listed_until_dismissed() {
        let (mut store, repo) = store_and_repo();
        check_turn(&mut store, repo, after(10), &["log each one", "cap it"]);
        let waiting = undelivered(&store, "s1").unwrap();
        assert_eq!(asked(&waiting), ["log each one", "cap it"]);
        assert!(undelivered(&store, "s2").unwrap().is_empty());

        record_delivery(&mut store, &waiting[..1], after(20)).unwrap();
        assert_eq!(asked(&undelivered(&store, "s1").unwrap()), ["cap it"]);

        assert_eq!(dismiss(&mut store, waiting[1].id, after(30)).unwrap(), Some(true));
        assert_eq!(dismiss(&mut store, waiting[1].id, after(31)).unwrap(), Some(false));
        assert_eq!(dismiss(&mut store, GapId(99), after(32)).unwrap(), None);
        assert!(undelivered(&store, "s1").unwrap().is_empty());
        assert_eq!(asked(&gaps(&store, repo).unwrap()), ["log each one"]);
    }

    #[test]
    fn a_gap_id_is_a_whole_number_from_1() {
        assert_eq!("7".parse(), Ok(GapId(7)));
        for text in ["", "0", "-1", "+7", "x"] {
            assert!(text.parse::<GapId>().is_err(), "{text}");
        }
    }
}
