//! A session's rounds: each push of findings into it, since your last prompt, that carried a
//! finding from a review of a change it made. They are read from `deliveries`, where one
//! push is the deliveries it recorded at one moment; `agent_sessions` keeps only your last
//! prompt and the last note that Archer held findings back, which nothing else records.

use rusqlite::{Connection, OptionalExtension, params};

use crate::agent::Agent;
use crate::store::StoreError;
use crate::time::Timestamp;

/// The moment to record the session's next push, prompt or note at: `now`, or just after the
/// latest one when the clock has not moved past it, so that two pushes never share a moment
/// and are never counted as one round.
pub(super) fn next_moment(
    conn: &Connection,
    agent: Agent,
    session: &str,
    now: Timestamp,
) -> Result<Timestamp, StoreError> {
    let latest: Option<i64> = conn.query_row(
        "SELECT max(at) FROM (
             SELECT at FROM deliveries WHERE agent = ?1 AND session = ?2
             UNION ALL
             SELECT max(ifnull(prompted_at, 0), ifnull(noted_at, 0)) FROM agent_sessions
             WHERE agent = ?1 AND session = ?2
         )",
        params![agent.as_str(), session],
        |row| row.get(0),
    )?;
    let after_latest = latest.map_or(i64::MIN, |at| at.saturating_add(1));
    Ok(Timestamp::from_millis(now.as_millis().max(after_latest)))
}

/// The session's rounds since your last prompt, or since it began.
pub(super) fn since_prompt(
    conn: &Connection,
    agent: Agent,
    session: &str,
) -> Result<u32, StoreError> {
    let rounds: i64 = conn.query_row(
        "SELECT count(DISTINCT d.at)
         FROM deliveries d
         JOIN findings f ON f.id = d.finding_id
         JOIN jobs j ON j.id = f.job_id
         WHERE d.agent = ?1 AND d.session = ?2 AND j.agent = ?1 AND j.session = ?2
           AND NOT EXISTS (
               SELECT 1 FROM agent_sessions s
               WHERE s.agent = ?1 AND s.session = ?2 AND s.prompted_at >= d.at
           )",
        params![agent.as_str(), session],
        |row| row.get(0),
    )?;
    Ok(u32::try_from(rounds).unwrap_or(u32::MAX))
}

/// Whether Archer has told the session it holds findings back since your last prompt.
pub(super) fn noted_since_prompt(
    conn: &Connection,
    agent: Agent,
    session: &str,
) -> Result<bool, StoreError> {
    let noted = conn
        .query_row(
            "SELECT noted_at IS NOT NULL AND (prompted_at IS NULL OR noted_at > prompted_at)
             FROM agent_sessions WHERE agent = ?1 AND session = ?2",
            params![agent.as_str(), session],
            |row| row.get(0),
        )
        .optional()?;
    Ok(noted.unwrap_or(false))
}

/// Records your prompt in the session at `at`, which starts its rounds over.
pub(super) fn record_prompt(
    conn: &Connection,
    agent: Agent,
    session: &str,
    at: Timestamp,
) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO agent_sessions (agent, session, prompted_at) VALUES (?1, ?2, ?3)
         ON CONFLICT (agent, session) DO UPDATE SET prompted_at = excluded.prompted_at",
        params![agent.as_str(), session, at.as_millis()],
    )?;
    Ok(())
}

/// Records that Archer told the session, at `at`, that it holds findings back.
pub(super) fn record_note(
    conn: &Connection,
    agent: Agent,
    session: &str,
    at: Timestamp,
) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO agent_sessions (agent, session, noted_at) VALUES (?1, ?2, ?3)
         ON CONFLICT (agent, session) DO UPDATE SET noted_at = excluded.noted_at",
        params![agent.as_str(), session, at.as_millis()],
    )?;
    Ok(())
}
