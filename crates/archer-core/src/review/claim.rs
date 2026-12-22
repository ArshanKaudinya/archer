//! A defect the model claims, before anything judged how likely it is to be real.

use serde_json::Value;

use super::grounding::{self, Location};
use super::kinds::Kind;
use super::{Dropped, Found};
use crate::diff::FileDiff;
use crate::finding::{Category, NewFinding, Pass, Report, Severity};

/// A defect as the model stated it. It becomes a finding only once its evidence was found in
/// the diff and a verification gave it a confidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Claim {
    pub(crate) pass: Pass,
    /// The kind of defect it was asked for; `None` from the whole-change pass, which asks for
    /// no single kind.
    pub(crate) kind: Option<Kind>,
    pub(crate) category: Category,
    pub(crate) severity: Severity,
    pub(crate) path: String,
    pub(crate) line_start: u32,
    pub(crate) line_end: u32,
    pub(crate) title: String,
    pub(crate) body: String,
    pub(crate) evidence: String,
}

impl Claim {
    /// The claim that `finding` was before it had a confidence. The kind it was asked for is
    /// not known any more.
    pub(crate) fn of(finding: &NewFinding) -> Claim {
        Claim {
            pass: finding.pass,
            kind: None,
            category: finding.category,
            severity: finding.severity,
            path: finding.path.clone(),
            line_start: finding.line_start,
            line_end: finding.line_end,
            title: finding.title.clone(),
            body: finding.body.clone(),
            evidence: finding.evidence.clone(),
        }
    }

    /// Checks what the schema constrains but serde cannot, plus the non-blank text that
    /// storing a finding requires. `properties` are those the schema gives a claim.
    pub(super) fn check(&self, properties: &Value) -> Result<(), String> {
        if self.line_start == 0 {
            return Err("line_start is 0; lines are numbered from 1".to_owned());
        }
        if self.line_end < self.line_start {
            return Err(format!(
                "line_end {} is before line_start {}",
                self.line_end, self.line_start
            ));
        }
        for (field, text) in [("path", &self.path), ("evidence", &self.evidence)] {
            if text.is_empty() {
                return Err(format!("{field} is empty"));
            }
        }
        for (field, text) in [("title", &self.title), ("body", &self.body)] {
            if text.trim().is_empty() {
                return Err(format!("{field} is blank"));
            }
        }
        for (field, text) in
            [("title", &self.title), ("body", &self.body), ("evidence", &self.evidence)]
        {
            within_max_length(properties, field, text)?;
        }
        Ok(())
    }

    /// The claim at the place in `files` where its evidence is, or why it is dropped.
    pub(super) fn grounded(self, files: &[FileDiff]) -> Result<Claim, Dropped> {
        let claimed = self.line_start..=self.line_end;
        match grounding::locate(files, &self.path, claimed, &self.evidence) {
            Location::Found(place) => Ok(Claim {
                path: place.path,
                line_start: place.line_start,
                line_end: place.line_end,
                evidence: place.evidence,
                ..self
            }),
            Location::UnknownPath => Err(Dropped::UnknownPath(self)),
            Location::NotFound => Err(Dropped::Ungrounded(self)),
        }
    }

    /// The finding it is once a verification gave it `confidence`.
    pub(super) fn into_found(self, confidence: f64, prompt_version: u32) -> Found {
        let finding = NewFinding {
            path: self.path,
            line_start: self.line_start,
            line_end: self.line_end,
            pass: self.pass,
            category: self.category,
            severity: self.severity,
            confidence,
            title: self.title,
            body: self.body,
            evidence: self.evidence,
        };
        Found::reported(Report { finding, prompt_version })
    }
}

/// Checks `text` against the `maxLength` the schema's `properties` give `field`, so that the
/// schema is the one place it is set. A property without one has no limit.
pub(super) fn within_max_length(properties: &Value, field: &str, text: &str) -> Result<(), String> {
    let Some(max) = properties[field]["maxLength"].as_u64() else { return Ok(()) };
    let length = text.chars().count();
    if u64::try_from(length).unwrap_or(u64::MAX) > max {
        return Err(format!("{field} has {length} characters, more than the {max} allowed"));
    }
    Ok(())
}
