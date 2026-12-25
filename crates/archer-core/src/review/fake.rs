//! A model for tests, which answers every prompt of a review from the defects it has in mind.

use std::sync::Mutex;
use std::time::Duration;

use serde_json::json;

use super::kinds::Kind;
use super::{calibration, investigation, screening};
use crate::finding::Severity;
use crate::model::{
    AnsweredBy, Backend, ChatRequest, ChatResponse, ModelError, StopReason, Timings, YesNoAnswer,
    YesNoQuestion, YesNoReply,
};

/// The prompt and answer tokens the fake reports, unless [`FakeReviewer::measuring`] says
/// otherwise.
pub(crate) const PROMPT_TOKENS: u32 = 1000;
pub(crate) const OUTPUT_TOKENS: u32 = 50;

/// A defect the fake finds when it is asked about its kind, and how sure of it the fake is.
#[derive(Debug, Clone)]
pub(crate) struct Defect {
    pub(crate) kind: Kind,
    pub(crate) path: String,
    /// The first and the last line.
    pub(crate) lines: (u32, u32),
    pub(crate) evidence: String,
    pub(crate) title: String,
    pub(crate) body: String,
    pub(crate) severity: Severity,
    /// The confidence its verification gives it.
    pub(crate) confidence: f64,
}

impl Defect {
    /// The answer to an investigation that describes it.
    pub(crate) fn answer(&self) -> String {
        json!({
            "analysis": "",
            "path": self.path,
            "evidence": self.evidence,
            "line_start": self.lines.0,
            "line_end": self.lines.1,
            "title": self.title,
            "body": self.body,
            "severity": self.severity,
        })
        .to_string()
    }

    /// What the fake writes about a kind it has no defect of: a model must write one finding
    /// all the same, and this one quotes no code.
    fn made_up(kind: Kind) -> Defect {
        Defect {
            kind,
            path: "made_up.py".to_owned(),
            lines: (1, 1),
            evidence: "code that is nowhere".to_owned(),
            title: format!("A made-up {kind} defect"),
            body: "Nothing shows it.".to_owned(),
            severity: Severity::High,
            confidence: 0.0,
        }
    }
}

/// What a prompt asks for, by the task that ends it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wants {
    Screening(Kind),
    Investigation(Kind),
    Verification,
    WholeChangePlan,
    WholeChange,
    Refutation,
    /// Every defect at once, which only [`FakeReviewer::saying`] answers.
    Hosted,
    /// The rules of an instruction file, which no review asks for.
    Rules,
}

impl Wants {
    fn of(user: &str) -> Wants {
        let Some((_, task)) = user.rsplit_once("\n<task pass=\"") else { return Wants::Rules };
        let kind_whose = |task_of: fn(Kind) -> String| {
            Kind::ALL.into_iter().find(|&kind| user.ends_with(&task_of(kind))).unwrap()
        };
        match task.split_once('"').unwrap().0 {
            "question" => Wants::Screening(kind_whose(screening::task)),
            "finding" => Wants::Investigation(kind_whose(investigation::task)),
            "verify" => Wants::Verification,
            "whole_change_plan" => Wants::WholeChangePlan,
            "whole_change" => Wants::WholeChange,
            "refutation" => Wants::Refutation,
            "hosted" => Wants::Hosted,
            other => panic!("no stage has the task {other}"),
        }
    }
}

/// A prompt as the fake received it.
#[derive(Debug, Clone)]
pub(crate) struct Asked {
    pub(crate) wants: Wants,
    pub(crate) system: String,
    pub(crate) user: String,
    pub(crate) seed: u64,
    pub(crate) time_limit: Option<Duration>,
}

impl Asked {
    /// The bytes of both messages.
    pub(crate) fn bytes(&self) -> usize {
        self.system.len() + self.user.len()
    }
}

/// How suspicious the kind of the defect at `rank` is screened as.
fn suspicion_of(rank: usize) -> f64 {
    3.0 - 0.1 * f64::from(u32::try_from(rank).unwrap())
}

/// How suspicious a kind with no defect is screened as: a little less than the one before it,
/// so that the kinds are investigated in the order of [`Kind::ALL`].
fn unsuspicious(kind: Kind) -> f64 {
    let place = Kind::ALL.iter().position(|&asked| asked == kind).unwrap();
    -0.01 * f64::from(u32::try_from(place).unwrap())
}

type InMind<'a> = Box<dyn Fn(&str) -> Vec<Defect> + Send + Sync + 'a>;
type Hook<'a, T> = Box<dyn Fn(&Asked) -> Option<T> + Send + Sync + 'a>;

/// A model that has some defects in mind. It finds their kinds suspicious, in the order given,
/// describes each when its kind is investigated, and is as sure of each as the defect says.
/// Asked for a finding of any other kind, it makes one up that quotes no code.
pub(crate) struct FakeReviewer<'a> {
    model_id: &'static str,
    in_mind: InMind<'a>,
    failure: Hook<'a, ModelError>,
    wording: Hook<'a, String>,
    judgement: Hook<'a, YesNoAnswer>,
    tokens_of: Box<dyn Fn(&Asked) -> u32 + Send + Sync + 'a>,
    timings: Timings,
    asked: Mutex<Vec<Asked>>,
}

impl<'a> FakeReviewer<'a> {
    /// Has `defects` in mind about every call.
    pub(crate) fn finding(defects: Vec<Defect>) -> FakeReviewer<'a> {
        FakeReviewer::finding_in(move |_| defects.clone())
    }

    /// Has in mind the defects `in_mind` gives for the user message it reads.
    pub(crate) fn finding_in(
        in_mind: impl Fn(&str) -> Vec<Defect> + Send + Sync + 'a,
    ) -> FakeReviewer<'a> {
        FakeReviewer {
            model_id: "model@sha256:test",
            in_mind: Box::new(in_mind),
            failure: Box::new(|_| None),
            wording: Box::new(|_| None),
            judgement: Box::new(|_| None),
            tokens_of: Box::new(|_| PROMPT_TOKENS),
            timings: Timings::default(),
            asked: Mutex::default(),
        }
    }

    pub(crate) fn named(self, model_id: &'static str) -> FakeReviewer<'a> {
        FakeReviewer { model_id, ..self }
    }

    /// Fails each prompt `failure` gives an error for. It runs before every answer, so it may
    /// also move a clock on.
    pub(crate) fn failing(
        self,
        failure: impl Fn(&Asked) -> Option<ModelError> + Send + Sync + 'a,
    ) -> FakeReviewer<'a> {
        FakeReviewer { failure: Box::new(failure), ..self }
    }

    /// Answers each prompt that `wording` gives a text for with that text.
    pub(crate) fn saying(
        self,
        wording: impl Fn(&Asked) -> Option<String> + Send + Sync + 'a,
    ) -> FakeReviewer<'a> {
        FakeReviewer { wording: Box::new(wording), ..self }
    }

    /// Answers each yes or no question that `judgement` gives an answer for with that answer.
    pub(crate) fn judging(
        self,
        judgement: impl Fn(&Asked) -> Option<YesNoAnswer> + Send + Sync + 'a,
    ) -> FakeReviewer<'a> {
        FakeReviewer { judgement: Box::new(judgement), ..self }
    }

    /// Reads each prompt as the tokens `tokens_of` gives for it, and cuts one longer than the
    /// window to the window, as Ollama does.
    pub(crate) fn measuring(
        self,
        tokens_of: impl Fn(&Asked) -> u32 + Send + Sync + 'a,
    ) -> FakeReviewer<'a> {
        FakeReviewer { tokens_of: Box::new(tokens_of), ..self }
    }

    pub(crate) fn taking(self, timings: Timings) -> FakeReviewer<'a> {
        FakeReviewer { timings, ..self }
    }

    /// Every prompt received so far.
    pub(crate) fn asked(&self) -> Vec<Asked> {
        self.asked.lock().unwrap().clone()
    }

    /// What the prompts of reviews so far asked for, leaving out those for rules.
    pub(crate) fn wanted(&self) -> Vec<Wants> {
        self.asked().iter().map(|asked| asked.wants).filter(|&w| w != Wants::Rules).collect()
    }

    fn receive(
        &self,
        (system, user, seed): (&str, &str, u64),
        time_limit: Option<Duration>,
    ) -> Result<Asked, ModelError> {
        let asked = Asked {
            wants: Wants::of(user),
            system: system.to_owned(),
            user: user.to_owned(),
            seed,
            time_limit,
        };
        self.asked.lock().unwrap().push(asked.clone());
        (self.failure)(&asked).map_or(Ok(asked), Err)
    }

    fn prompt_tokens(&self, asked: &Asked, context_tokens: u32) -> u32 {
        (self.tokens_of)(asked).min(context_tokens)
    }
}

impl Backend for FakeReviewer<'_> {
    fn chat(&self, request: &ChatRequest<'_>) -> Result<ChatResponse, ModelError> {
        let prompt = (request.system, request.user, request.sampling.seed);
        let asked = self.receive(prompt, request.time_limit)?;
        let content = match (self.wording)(&asked) {
            Some(content) => content,
            None => match asked.wants {
                Wants::Investigation(kind) => (self.in_mind)(&asked.user)
                    .into_iter()
                    .find(|defect| defect.kind == kind)
                    .unwrap_or_else(|| Defect::made_up(kind))
                    .answer(),
                _ => {
                    return Err(ModelError::NoRecording { key: format!("{:?}", asked.wants) });
                }
            },
        };
        Ok(ChatResponse {
            content,
            prompt_tokens: self.prompt_tokens(&asked, request.sampling.context_tokens),
            output_tokens: OUTPUT_TOKENS,
            stop: StopReason::Finished,
            answered_by: AnsweredBy::Model(self.timings),
        })
    }

    fn ask_yes_no(&self, question: &YesNoQuestion<'_>) -> Result<YesNoReply, ModelError> {
        let asked = self.receive((question.system, question.user, 0), question.time_limit)?;
        let defects = (self.in_mind)(&asked.user);
        let answer = (self.judgement)(&asked).unwrap_or_else(|| {
            YesNoAnswer::ProbabilityOfYes(if let Wants::Screening(kind) = asked.wants {
                let rank = defects.iter().position(|defect| defect.kind == kind);
                calibration::probability_at(kind, rank.map_or(unsuspicious(kind), suspicion_of))
            } else {
                let (_, task) = asked.user.rsplit_once("\n<task ").unwrap();
                let claimed = defects.iter().enumerate().find(|(_, defect)| {
                    task.contains(&format!("\n  {}\n", defect.title))
                        && task.contains(&format!("\n  {}, lines", defect.path))
                });
                let (confidence, suspicion) = claimed
                    .map_or((0.9, calibration::UNSCREENED), |(rank, defect)| {
                        (defect.confidence, suspicion_of(rank))
                    });
                calibration::probability_for(confidence, suspicion)
            })
        });
        Ok(YesNoReply {
            answer,
            prompt_tokens: self.prompt_tokens(&asked, question.context_tokens),
            output_tokens: 1,
            answered_by: AnsweredBy::Model(self.timings),
        })
    }

    fn model_id(&self) -> &str {
        self.model_id
    }
}
