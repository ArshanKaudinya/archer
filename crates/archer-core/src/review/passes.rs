//! The review passes, as data: when each runs. What a pass looks for is its kinds of defect,
//! in [`super::kinds`].

use crate::context::item::Source;
use crate::context::test_paths::is_test_path;
use crate::diff::FileDiff;
use crate::finding::Pass;

use super::kinds::Kind;
use super::triage::is_prose;

/// One review pass: the kinds of defect that are asked about under the same conditions.
#[derive(Debug)]
pub(crate) struct Definition {
    pub(crate) pass: Pass,
    /// The context sources it reviews against besides the diff, which every call has: a call
    /// that reads no item of any of them does not run it. Empty when the diff is enough. The
    /// intent counts only when it says what the change is for, as more than a branch name does.
    pub(crate) requires: &'static [Source],
    /// The changes it reviews.
    pub(crate) runs_on: Changes,
}

impl Definition {
    /// The kinds of defect it asks about.
    pub(crate) fn kinds(&self) -> impl Iterator<Item = Kind> + use<> {
        let pass = self.pass;
        Kind::ALL.into_iter().filter(move |kind| kind.pass() == pass)
    }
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

/// Every pass that asks about kinds of defect, in the order each call asks them. The
/// whole-change pass is not one: it reviews the whole change, once.
pub(crate) static PASSES: [Definition; 3] = [
    Definition { pass: Pass::Correctness, requires: &[], runs_on: Changes::Any },
    Definition { pass: Pass::Security, requires: &[], runs_on: Changes::OutsideTests },
    Definition {
        pass: Pass::Intent,
        requires: &[Source::Intent, Source::Notes],
        runs_on: Changes::Any,
    },
];
