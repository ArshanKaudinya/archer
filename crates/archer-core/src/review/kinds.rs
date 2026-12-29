//! The kinds of defect a review looks for, as data: how each is described to the model, and
//! the pass and the category its findings are stored with.

use crate::closed_set;
use crate::finding::{Category, Pass};

/// Stored with each finding of a kind. Raise it whenever `reviewer.md`, the description of a
/// kind, or the prompt or schema of screening, investigation or verification changes.
pub(crate) const PROMPT_VERSION: u32 = 5;

/// Where a prompt names the kind it asks about.
const PLACEHOLDER: &str = "{kind}";

closed_set! {
    /// One kind of defect, which each question and each investigation is about.
    Kind as "kind" {
        /// A wrong condition, comparison, index or bound.
        Condition = "condition",
        /// An empty, zero, null or missing value mishandled.
        Value = "value",
        /// Wrong units or arithmetic.
        Units = "units",
        /// An error or a partial result ignored or hidden.
        Swallowed = "swallowed",
        /// A resource left open or blocked.
        Cleanup = "cleanup",
        /// Shared state used without what guards it.
        Race = "race",
        /// An action done twice by a retry or a repeated event.
        Repeat = "repeat",
        /// Stored state that misses something it depends on.
        State = "state",
        /// A meaning changed while something still relies on the old one.
        Contract = "contract",
        /// A hostile value that reaches where it does harm.
        Injection = "injection",
        /// Something open to someone who should not have it.
        Access = "access",
        /// A secret leaked, guessable or compared unsafely.
        Secret = "secret",
        /// Code that contradicts what was asked or recorded.
        Intent = "intent",
    }
}

impl Kind {
    /// What the model is told to look for.
    const fn description(self) -> &'static str {
        match self {
            Kind::Condition => {
                "a condition, comparison, operator, index or bound that is wrong or inverted, \
                 such as an off-by-one"
            }
            Kind::Value => {
                "an empty, zero, null, missing or falsy value that can occur and that the \
                 changed code mishandles"
            }
            Kind::Units => {
                "wrong units or arithmetic: seconds for milliseconds, a percentage for a \
                 fraction, an integer division or conversion that loses what matters, an exact \
                 comparison of computed floats"
            }
            Kind::Swallowed => {
                "an error, failure or partial result that the changed code ignores, hides, \
                 overwrites or reports as success"
            }
            Kind::Cleanup => {
                "a file, lock, transaction, connection, goroutine or other resource that stays \
                 open or blocked when something fails or returns early"
            }
            Kind::Race => {
                "shared state used outside its lock, or a check and an update that two threads, \
                 requests or processes can do at the same time"
            }
            Kind::Repeat => {
                "an action with an effect, such as a charge or a creation, that a retry or a \
                 repeated event does twice"
            }
            Kind::State => {
                "a cache key, cursor, sort order or stored state that misses something it \
                 depends on, so that a wrong or missing result is returned"
            }
            Kind::Contract => {
                "a function, result, field or meaning that the change alters while a caller, a \
                 test, the schema or the configuration shown still relies on the old one"
            }
            Kind::Injection => {
                "a value from a request, cookie, file or user that reaches SQL, a shell, a \
                 template, a path, a URL, a deserializer or a stored record without a check that \
                 stops a hostile value"
            }
            Kind::Access => {
                "an action or record open to someone who should not have it, because a check of \
                 the user, owner, tenant or origin was removed or is missing where similar code \
                 has it"
            }
            Kind::Secret => {
                "a secret written to a log or to the code, a token that can be guessed, or a \
                 secret compared in variable time"
            }
            Kind::Intent => {
                "code that contradicts what the user's request, the commit message, a comment, a \
                 note or a project rule says: another limit, unit, order, default or behaviour"
            }
        }
    }

    /// The pass that looks for it, which its findings are stored with.
    pub(crate) const fn pass(self) -> Pass {
        match self {
            Kind::Condition
            | Kind::Value
            | Kind::Units
            | Kind::Swallowed
            | Kind::Cleanup
            | Kind::Race
            | Kind::Repeat
            | Kind::State
            | Kind::Contract => Pass::Correctness,
            Kind::Injection | Kind::Access | Kind::Secret => Pass::Security,
            Kind::Intent => Pass::Intent,
        }
    }

    /// The category of its findings. A finding of [`Kind::Intent`] that names the project
    /// rule or note it breaks is a [`Category::Rule`] instead, as `investigation` decides.
    pub(crate) const fn category(self) -> Category {
        match self {
            Kind::Condition
            | Kind::Value
            | Kind::Units
            | Kind::Race
            | Kind::Repeat
            | Kind::State => Category::Logic,
            Kind::Swallowed | Kind::Cleanup => Category::ErrorHandling,
            Kind::Contract => Category::Contract,
            Kind::Injection | Kind::Access | Kind::Secret => Category::Security,
            Kind::Intent => Category::Intent,
        }
    }

    /// `prompt` about this kind.
    pub(super) fn named_in(self, prompt: &str) -> String {
        prompt.replace(PLACEHOLDER, self.description())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::passes::{Definition, PASSES};

    #[test]
    fn every_kind_is_asked_about_by_one_pass_in_the_order_of_the_passes() {
        let asked: Vec<Kind> = PASSES.iter().flat_map(Definition::kinds).collect();

        assert_eq!(asked, Kind::ALL);
    }

    #[test]
    fn a_prompt_names_the_kind_it_is_about() {
        for kind in Kind::ALL {
            let named = kind.named_in("Look for {kind}.");
            assert_eq!(named, format!("Look for {}.", kind.description()));
            assert!(!kind.description().contains("  "), "{kind}");
        }
    }
}
