//! What a work folder keeps of its suite, written as it goes, so that a suite that was
//! interrupted can be finished: what it runs, and the result of each review that ended.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use archer_core::escape;
use serde::{Deserialize, Serialize};

use crate::case::Case;
use crate::report::{Report, Suite};
use crate::score::RunResult;

/// The version of the JSON in [`PLAN_FILE`].
const VERSION: u32 = 1;
const PLAN_FILE: &str = "suite.json";
const RESULTS_FILE: &str = "results.jsonl";

/// What a suite runs, and the `archer` it measures.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Plan {
    /// Git's hash of the `archer` binary.
    pub(crate) archer: String,
    #[serde(flatten)]
    pub(crate) suite: Suite,
}

#[derive(Serialize, Deserialize)]
struct Versioned<T> {
    v: u32,
    #[serde(flatten)]
    plan: T,
}

/// Why a work folder's suite could not be recorded or resumed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RecordError {
    #[error("could not {action} {}: {source}", shown(path))]
    Io { action: &'static str, path: PathBuf, source: io::Error },
    #[error(
        "{} holds no suite to resume: it has no {PLAN_FILE}, which a suite writes before its \
         first review",
        shown(work)
    )]
    NoSuite { work: PathBuf },
    #[error("{} is not what archer-evals writes: {}", shown(path), escape::for_display(reason))]
    Damaged { path: PathBuf, reason: String },
    #[error("another archer-evals is running the suite in {}", shown(work))]
    Busy { work: PathBuf },
    #[error(
        "the suite in {} cannot be resumed, as its results would not all measure the same: {}; \
         start a new one",
        shown(work),
        escape::for_display(difference)
    )]
    Changed { work: PathBuf, difference: String },
}

fn shown(path: &Path) -> String {
    escape::for_display(&path.display().to_string()).into_owned()
}

fn io_error(action: &'static str, path: &Path) -> impl FnOnce(io::Error) -> RecordError {
    let path = path.to_owned();
    move |source| RecordError::Io { action, path, source }
}

/// The results file, locked so that no two runners add to it.
#[derive(Debug)]
struct LockedFile(File);

impl Drop for LockedFile {
    fn drop(&mut self) {
        // A child another thread spawns holds a copy of this descriptor until it execs, so
        // closing ours alone can leave the lock held.
        let _ = self.0.unlock();
    }
}

/// A suite and the results it has so far.
#[derive(Debug)]
pub(crate) struct Record {
    work: PathBuf,
    plan: Plan,
    file: LockedFile,
    results: Vec<RunResult>,
}

/// Every review of a suite in the order it runs them: all cases once before any twice, so
/// that no review follows one of the same commit and gains from the model server's prompt
/// cache.
fn planned<T>(cases: &[T], runs: u32) -> impl Iterator<Item = (&T, u32)> {
    (1..=runs).flat_map(move |run| cases.iter().map(move |case| (case, run)))
}

impl Record {
    /// Starts the record of `plan` in `work`, which holds none.
    pub(crate) fn create(work: &Path, plan: Plan) -> Result<Self, RecordError> {
        let path = work.join(PLAN_FILE);
        let text = serde_json::to_string(&Versioned { v: VERSION, plan: &plan })
            .map_err(|source| io_error("write", &path)(source.into()))?;
        let mut file = File::create_new(&path).map_err(io_error("create", &path))?;
        writeln!(file, "{text}")
            .and_then(|()| file.sync_all())
            .map_err(io_error("write", &path))?;
        Ok(Self { work: work.to_owned(), plan, file: open_results(work)?, results: Vec::new() })
    }

    /// Opens the record a suite left in `work`. A last line cut off as it was written is
    /// dropped, as its review has no result.
    pub(crate) fn open(work: &Path) -> Result<Self, RecordError> {
        let path = work.join(PLAN_FILE);
        let text = match fs::read(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(RecordError::NoSuite { work: work.to_owned() });
            }
            Err(error) => return Err(io_error("read", &path)(error)),
        };
        let damaged = |reason: String| RecordError::Damaged { path: path.clone(), reason };
        let Versioned { v, plan }: Versioned<Plan> =
            serde_json::from_slice(&text).map_err(|error| damaged(error.to_string()))?;
        if v != VERSION {
            return Err(damaged(format!("version {v}, where this one reads {VERSION}")));
        }
        let mut file = open_results(work)?;
        let path = work.join(RESULTS_FILE);
        let mut text = Vec::new();
        file.0.read_to_end(&mut text).map_err(io_error("read", &path))?;
        let whole = text.iter().rposition(|byte| *byte == b'\n').map_or(0, |end| end + 1);
        if whole < text.len() {
            text.truncate(whole);
            file.0.set_len(whole as u64).map_err(io_error("cut the unfinished line of", &path))?;
        }
        let results = parse_results(&text, &plan.suite)
            .map_err(|reason| RecordError::Damaged { path, reason })?;
        Ok(Self { work: work.to_owned(), plan, file, results })
    }

    pub(crate) fn suite(&self) -> &Suite {
        &self.plan.suite
    }

    /// The reviews that have no result yet, in the order to run them. `cases` are the suite's.
    pub(crate) fn remaining<'a>(&self, cases: &'a [Case]) -> Vec<(&'a Case, u32)> {
        planned(cases, self.plan.suite.runs_per_case).skip(self.results.len()).collect()
    }

    pub(crate) fn is_complete(&self) -> bool {
        let suite = &self.plan.suite;
        planned(&suite.cases, suite.runs_per_case).nth(self.results.len()).is_none()
    }

    /// Refuses to go on when `now`, what the rest of the suite would run, is not what it
    /// began with.
    pub(crate) fn check_unchanged(&self, now: &Plan) -> Result<(), RecordError> {
        self.plan.difference(now).map_or(Ok(()), |difference| {
            Err(RecordError::Changed { work: self.work.clone(), difference })
        })
    }

    /// A folder in the work folder, not made yet, for the repositories and Archer's home of
    /// the runs a resumed suite still has to do. They are never the interrupted runner's,
    /// whose database still queues the review it was in the middle of.
    pub(crate) fn unused_dir(&self) -> PathBuf {
        let mut number = 1;
        loop {
            let dir = self.work.join(format!("r{number}"));
            if !dir.exists() {
                return dir;
            }
            number += 1;
        }
    }

    /// Adds the result of the next review, on disk before this returns.
    pub(crate) fn push(&mut self, result: RunResult) -> Result<(), RecordError> {
        let path = self.work.join(RESULTS_FILE);
        let mut line = serde_json::to_vec(&result)
            .map_err(|source| io_error("write", &path)(source.into()))?;
        line.push(b'\n');
        let file = &mut self.file.0;
        file.write_all(&line).and_then(|()| file.sync_data()).map_err(io_error("write", &path))?;
        self.results.push(result);
        Ok(())
    }

    pub(crate) fn done(&self) -> usize {
        self.results.len()
    }

    pub(crate) fn into_report(self) -> Report {
        Report { suite: self.plan.suite, results: self.results }
    }
}

/// Opens the results in `work` to read and add to, and locks them.
fn open_results(work: &Path) -> Result<LockedFile, RecordError> {
    let path = work.join(RESULTS_FILE);
    let file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(&path)
        .map_err(io_error("open", &path))?;
    match file.try_lock() {
        Ok(()) => Ok(LockedFile(file)),
        Err(TryLockError::WouldBlock) => Err(RecordError::Busy { work: work.to_owned() }),
        Err(TryLockError::Error(source)) => Err(io_error("lock", &path)(source)),
    }
}

/// The results in `text`, which must be those of the first reviews `suite` runs, in order.
fn parse_results(text: &[u8], suite: &Suite) -> Result<Vec<RunResult>, String> {
    let mut planned = planned(&suite.cases, suite.runs_per_case);
    let mut results = Vec::new();
    for (index, line) in text.split_inclusive(|byte| *byte == b'\n').enumerate() {
        let number = index + 1;
        let result: RunResult =
            serde_json::from_slice(line).map_err(|error| format!("line {number}: {error}"))?;
        let Some((case, run)) = planned.next() else {
            return Err(format!("line {number} is one more than the suite has reviews"));
        };
        if (&result.case, result.kind, result.run) != (&case.name, case.kind, run) {
            return Err(format!("line {number} is not run {run} of {}", case.name));
        }
        results.push(result);
    }
    Ok(results)
}

impl Plan {
    /// The first thing that differs in `now`, if anything does.
    fn difference(&self, now: &Plan) -> Option<String> {
        let (then_model, now_model) = (&self.suite.model, &now.suite.model);
        if self.archer != now.archer {
            return Some("the archer binary is not the one it began with".to_owned());
        }
        if then_model != now_model {
            return Some(format!(
                "it began with the model {} at {}, and now has {} at {}",
                then_model.name, then_model.url, now_model.name, now_model.url
            ));
        }
        let edited = self.suite.cases.iter().find(|case| !now.suite.cases.contains(case));
        if let Some(case) = edited {
            return Some(format!("case {} was edited", case.name));
        }
        (self != now).then(|| "its cases, runs, stages or delivery minimums differ".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, OpenOptions};
    use std::io::Write;

    use archer_core::finding::Threshold;
    use tempfile::TempDir;

    use super::{PLAN_FILE, Plan, RESULTS_FILE, Record, RecordError};
    use crate::case::{Kind, Set};
    use crate::report::{CaseRef, Model, Suite};
    use crate::score::{Outcome, RunResult};

    fn plan() -> Plan {
        let case = |name: &str, kind| CaseRef {
            name: name.to_owned(),
            kind,
            id: Some(format!("{name} v1")),
            variant: None,
        };
        Plan {
            archer: "a1".to_owned(),
            suite: Suite {
                set: Set::Dev,
                model: Model { name: "m:14b".to_owned(), url: "http://127.0.0.1:1".to_owned() },
                runs_per_case: 2,
                with: Vec::new(),
                gate: Some(Threshold::DEFAULT.into()),
                cases: vec![case("refund", Kind::Bug), case("rename", Kind::Clean)],
            },
        }
    }

    fn result(case: &str, kind: Kind, run: u32) -> RunResult {
        let found = if kind == Kind::Bug { vec![false] } else { Vec::new() };
        let error = format!("line one\nline two of {case}");
        let outcome = Outcome::Failed { job_ms: 5, error };
        RunResult { case: case.to_owned(), kind, run, found, outcome }
    }

    /// A work folder whose suite was interrupted in its third review of four.
    fn interrupted() -> TempDir {
        let work = TempDir::new().unwrap();
        let mut record = Record::create(work.path(), plan()).unwrap();
        record.push(result("refund", Kind::Bug, 1)).unwrap();
        record.push(result("rename", Kind::Clean, 1)).unwrap();
        work
    }

    fn append(work: &TempDir, text: &str) {
        let path = work.path().join(RESULTS_FILE);
        OpenOptions::new().append(true).open(path).unwrap().write_all(text.as_bytes()).unwrap();
    }

    #[test]
    fn a_record_opens_with_what_it_ran_and_the_results_it_had() {
        let work = interrupted();

        let mut record = Record::open(work.path()).unwrap();

        assert_eq!(record.plan, plan());
        assert_eq!((record.done(), record.is_complete()), (2, false));
        record.push(result("refund", Kind::Bug, 2)).unwrap();
        record.push(result("rename", Kind::Clean, 2)).unwrap();
        assert!(record.is_complete());
        drop(record);
        let results = Record::open(work.path()).unwrap().into_report().results;
        assert_eq!(
            results,
            [
                result("refund", Kind::Bug, 1),
                result("rename", Kind::Clean, 1),
                result("refund", Kind::Bug, 2),
                result("rename", Kind::Clean, 2),
            ]
        );
    }

    #[test]
    fn a_line_cut_off_as_it_was_written_is_dropped_and_written_again_whole() {
        let work = interrupted();
        append(&work, "{\"case\":\"refund\",\"ki");

        let mut record = Record::open(work.path()).unwrap();
        assert_eq!(record.done(), 2);
        record.push(result("refund", Kind::Bug, 2)).unwrap();
        drop(record);

        assert_eq!(Record::open(work.path()).unwrap().done(), 3);
    }

    #[test]
    fn whole_lines_that_are_not_the_suites_next_reviews_are_refused() {
        let refused = |line: String| {
            let work = interrupted();
            append(&work, &format!("{line}\n"));
            match Record::open(work.path()) {
                Err(RecordError::Damaged { reason, .. }) => reason,
                other => panic!("{other:?}"),
            }
        };
        let line = |result: &RunResult| serde_json::to_string(result).unwrap();

        assert!(refused("{}".to_owned()).starts_with("line 3: "));
        assert_eq!(refused(line(&result("refund", Kind::Bug, 1))), "line 3 is not run 2 of refund");
        let (third, fourth) = (result("refund", Kind::Bug, 2), result("rename", Kind::Clean, 2));
        let lines = [line(&third), line(&fourth), line(&fourth)].join("\n");
        assert_eq!(refused(lines), "line 5 is one more than the suite has reviews");
    }

    #[test]
    fn a_folder_without_a_suite_is_refused() {
        let work = TempDir::new().unwrap();

        assert!(matches!(Record::open(work.path()), Err(RecordError::NoSuite { .. })));
        assert!(!work.path().join(RESULTS_FILE).exists());
    }

    #[test]
    fn a_record_of_another_version_is_refused() {
        let work = interrupted();
        let path = work.path().join(PLAN_FILE);
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, text.replacen("\"v\":1", "\"v\":2", 1)).unwrap();

        let error = Record::open(work.path()).unwrap_err().to_string();

        assert!(error.ends_with("version 2, where this one reads 1"), "{error}");
    }

    #[test]
    fn a_suite_that_is_running_is_not_resumed() {
        let work = TempDir::new().unwrap();
        let running = Record::create(work.path(), plan()).unwrap();

        assert!(matches!(Record::open(work.path()), Err(RecordError::Busy { .. })));
        drop(running);
        assert!(Record::open(work.path()).is_ok());
    }

    #[test]
    fn a_changed_binary_model_or_case_is_named() {
        let changed = |edit: &dyn Fn(&mut Plan)| {
            let mut now = plan();
            edit(&mut now);
            plan().difference(&now)
        };

        assert_eq!(changed(&|_| {}), None);
        assert_eq!(
            changed(&|now| now.archer = "b2".to_owned()).unwrap(),
            "the archer binary is not the one it began with"
        );
        assert_eq!(
            changed(&|now| now.suite.model.name = "m:32b".to_owned()).unwrap(),
            "it began with the model m:14b at http://127.0.0.1:1, and now has m:32b at \
             http://127.0.0.1:1"
        );
        assert_eq!(
            changed(&|now| now.suite.cases[1].id = Some("rename v2".to_owned())).unwrap(),
            "case rename was edited"
        );
        assert!(changed(&|now| now.suite.gate = None).is_some());
    }
}
