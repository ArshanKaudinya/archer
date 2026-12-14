//! Findings as a SARIF 2.1.0 log, for editors and code scanning.
//!
//! Every type serializes its fields in declaration order, so the same findings always give
//! the same bytes.

use archer_core::escape;
use archer_core::finding::{
    Category, Finding, FindingId, Fingerprint, Gate, Pass, Severity, State,
};
use serde::Serialize;

const SCHEMA: &str = "https://json.schemastore.org/sarif-2.1.0.json";
const VERSION: &str = "2.1.0";
const TOOL_NAME: &str = "Archer";
const SOURCE_ROOT: &str = "%SRCROOT%";

/// A SARIF log of one run of Archer.
#[derive(Serialize)]
pub(super) struct Log<'a> {
    #[serde(rename = "$schema")]
    schema: &'static str,
    version: &'static str,
    runs: [Run<'a>; 1],
}

#[derive(Serialize)]
struct Run<'a> {
    tool: Tool,
    results: Vec<SarifResult<'a>>,
}

#[derive(Serialize)]
struct Tool {
    driver: Driver,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Driver {
    name: &'static str,
    version: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    information_uri: Option<&'static str>,
    rules: Vec<Rule>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Rule {
    id: &'static str,
    short_description: Text,
}

#[derive(Serialize)]
struct Text {
    text: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifResult<'a> {
    rule_id: &'static str,
    rule_index: usize,
    level: Level,
    message: Text,
    locations: [Location; 1],
    partial_fingerprints: PartialFingerprints<'a>,
    properties: Properties,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Level {
    Error,
    Warning,
    Note,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Location {
    physical_location: PhysicalLocation,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PhysicalLocation {
    artifact_location: ArtifactLocation,
    region: Region,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ArtifactLocation {
    uri: String,
    uri_base_id: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Region {
    start_line: u32,
    end_line: u32,
}

/// Lets code scanning follow a finding when its lines move: the fingerprint hashes its path
/// and evidence, not its line numbers.
#[derive(Serialize)]
struct PartialFingerprints<'a> {
    #[serde(rename = "archerFingerprint/v1")]
    archer: &'a Fingerprint,
}

/// Archer's own fields, named as in the finding JSON.
#[derive(Serialize)]
struct Properties {
    id: FindingId,
    severity: Severity,
    confidence: f64,
    pass: Pass,
    state: State,
    gate: Gate,
}

/// The SARIF log of `findings`, in their order.
pub(super) fn log(findings: &[Finding]) -> Log<'_> {
    let categories = occurring(findings.iter().map(|finding| finding.category));
    let rules = categories
        .iter()
        .map(|&category| Rule {
            id: category.as_str(),
            short_description: Text { text: description(category).to_owned() },
        })
        .collect();
    let results = findings
        .iter()
        .map(|finding| SarifResult {
            rule_id: finding.category.as_str(),
            rule_index: rule_index(&categories, finding.category),
            level: level(finding.severity),
            message: Text { text: message(finding) },
            locations: [Location {
                physical_location: PhysicalLocation {
                    artifact_location: ArtifactLocation {
                        uri: uri_reference(&finding.path),
                        uri_base_id: SOURCE_ROOT,
                    },
                    region: Region { start_line: finding.line_start, end_line: finding.line_end },
                },
            }],
            partial_fingerprints: PartialFingerprints { archer: &finding.fingerprint },
            properties: Properties {
                id: finding.id,
                severity: finding.severity,
                confidence: finding.confidence,
                pass: finding.pass,
                state: finding.state,
                gate: finding.gate,
            },
        })
        .collect();
    Log {
        schema: SCHEMA,
        version: VERSION,
        runs: [Run {
            tool: Tool {
                driver: Driver {
                    name: TOOL_NAME,
                    version: env!("CARGO_PKG_VERSION"),
                    information_uri: Some(env!("CARGO_PKG_REPOSITORY"))
                        .filter(|uri| !uri.is_empty()),
                    rules,
                },
            },
            results,
        }],
    }
}

/// The categories among `categories`, each once, in [`Category::ALL`]'s order.
fn occurring(categories: impl IntoIterator<Item = Category>) -> Vec<Category> {
    let present: Vec<Category> = categories.into_iter().collect();
    Category::ALL.into_iter().filter(|category| present.contains(category)).collect()
}

/// Where `category`'s rule is among the rules of `categories`, which hold it.
fn rule_index(categories: &[Category], category: Category) -> usize {
    categories.iter().take_while(|&&rule| rule != category).count()
}

fn description(category: Category) -> &'static str {
    match category {
        Category::Logic => "The code computes the wrong result.",
        Category::ErrorHandling => "An error is ignored, lost or mishandled.",
        Category::ResourceLeak => "A resource such as a file, lock or connection is not released.",
        Category::Contract => "A function breaks what its callers rely on.",
        Category::Security => "A vulnerability.",
        Category::Intent => "The change does not do what its author was asked to do.",
        Category::TestGap => "Changed behaviour is not covered by a test.",
        Category::Rule => "The change breaks one of the project's own rules.",
    }
}

fn level(severity: Severity) -> Level {
    match severity {
        Severity::Critical | Severity::High => Level::Error,
        Severity::Medium => Level::Warning,
        Severity::Low => Level::Note,
    }
}

/// The title, then the body. Model text keeps the line breaks and tabs a viewer lays out,
/// and every other control character is escaped as Archer escapes it for the terminal.
fn message(finding: &Finding) -> String {
    let title = escape::for_display(&finding.title);
    if finding.body.is_empty() {
        return title.into_owned();
    }
    format!("{title}\n\n{}", escape_keeping_layout(&finding.body))
}

fn escape_keeping_layout(text: &str) -> String {
    text.split('\n')
        .map(|line| line.split('\t').map(escape::for_display).collect::<Vec<_>>().join("\t"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `path` as a relative URI reference: every byte but the unreserved characters, the
/// sub-delimiters, `@` and `/` percent-encoded. `:` is encoded too, so that a first segment
/// such as `c:` is never read as a scheme.
fn uri_reference(path: &str) -> String {
    let mut uri = String::with_capacity(path.len());
    for byte in path.bytes() {
        if is_kept_in_uri(byte) {
            uri.push(char::from(byte));
        } else {
            uri.push('%');
            uri.push(char::from(HEX_DIGITS[usize::from(byte >> 4)]));
            uri.push(char::from(HEX_DIGITS[usize::from(byte & 0x0f)]));
        }
    }
    uri
}

const HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";

fn is_kept_in_uri(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'-' | b'.'
                | b'_'
                | b'~'
                | b'!'
                | b'$'
                | b'&'
                | b'\''
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b';'
                | b'='
                | b'@'
                | b'/'
        )
}

#[cfg(test)]
mod tests {
    use archer_core::finding::{Category, Severity};

    use super::{Level, escape_keeping_layout, level, occurring, rule_index, uri_reference};

    #[test]
    fn critical_and_high_are_errors_medium_a_warning_and_low_a_note() {
        assert_eq!(level(Severity::Critical), Level::Error);
        assert_eq!(level(Severity::High), Level::Error);
        assert_eq!(level(Severity::Medium), Level::Warning);
        assert_eq!(level(Severity::Low), Level::Note);
    }

    #[test]
    fn only_categories_that_occur_become_rules_once_each_in_a_fixed_order() {
        let found = [Category::Security, Category::Logic, Category::Security, Category::TestGap];

        assert_eq!(occurring(found), [Category::Logic, Category::Security, Category::TestGap]);
    }

    #[test]
    fn a_rule_index_points_at_its_category_among_the_rules() {
        let rules = [Category::Logic, Category::Security, Category::TestGap];

        assert_eq!(rule_index(&rules, Category::Logic), 0);
        assert_eq!(rule_index(&rules, Category::Security), 1);
        assert_eq!(rule_index(&rules, Category::TestGap), 2);
    }

    #[test]
    fn no_findings_need_no_rules() {
        assert_eq!(occurring([]), []);
    }

    #[test]
    fn a_plain_nested_path_is_unchanged() {
        assert_eq!(
            uri_reference("services/billing/refund_handler.rs"),
            "services/billing/refund_handler.rs"
        );
    }

    #[test]
    fn a_space_is_encoded() {
        assert_eq!(uri_reference("my docs/read me.md"), "my%20docs/read%20me.md");
    }

    #[test]
    fn a_percent_sign_is_encoded_so_it_is_not_read_as_an_escape() {
        assert_eq!(uri_reference("100%.txt"), "100%25.txt");
    }

    #[test]
    fn a_hash_is_encoded_so_it_does_not_start_a_fragment() {
        assert_eq!(uri_reference("notes/#1.md"), "notes/%231.md");
    }

    #[test]
    fn a_question_mark_is_encoded_so_it_does_not_start_a_query() {
        assert_eq!(uri_reference("why?.md"), "why%3F.md");
    }

    #[test]
    fn a_colon_is_encoded_so_a_first_segment_is_not_a_scheme() {
        assert_eq!(uri_reference("c:/x.rs"), "c%3A/x.rs");
    }

    #[test]
    fn a_backslash_is_a_character_of_the_name_not_a_separator() {
        assert_eq!(uri_reference(r"odd\name.rs"), "odd%5Cname.rs");
    }

    #[test]
    fn non_ascii_is_encoded_as_its_utf8_bytes() {
        assert_eq!(uri_reference("src/naïve/日本.rs"), "src/na%C3%AFve/%E6%97%A5%E6%9C%AC.rs");
    }

    #[test]
    fn control_characters_are_encoded() {
        assert_eq!(uri_reference("a\u{1b}[2J\nb"), "a%1B%5B2J%0Ab");
    }

    #[test]
    fn sub_delimiters_and_unreserved_characters_are_kept() {
        assert_eq!(uri_reference("a-b_c.d~e!$&'()*+,;=@f"), "a-b_c.d~e!$&'()*+,;=@f");
    }

    #[test]
    fn line_breaks_and_tabs_are_kept_and_other_controls_escaped() {
        assert_eq!(
            escape_keeping_layout("one\n\tindented \u{1b}[31mred\rend"),
            "one\n\tindented \\u{001B}[31mred\\rend"
        );
    }
}
