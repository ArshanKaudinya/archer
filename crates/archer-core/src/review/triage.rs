//! Triage, with rules and no model: whether a change has anything to review, what it
//! touches, and how risky it is. `docs/review.md` ("Triage") describes the rules.
//!
//! It reads only what it is given. The one search it needs, for code that names a prose
//! file, is the caller's to run.

use std::collections::{BTreeSet, HashSet};
use std::time::Duration;

use serde::Serialize;

use crate::context::code::{self, SymbolChange, TouchedSymbol};
use crate::diff::{FileDiff, Hunk, Line, LineKind};
use crate::git::{GitError, WordSearch};

/// Lines kept per prose file name searched for in the code. A name found more often is
/// taken to be named by code, as the lines not kept might be code's.
pub(crate) const MENTIONS_PER_NAME: usize = 1000;
/// How long the search for code that names a prose file may take.
pub(crate) const MENTION_SEARCH_TIME: Duration = Duration::from_secs(5);

const PROSE_EXTENSIONS: [&str; 4] = ["md", "rst", "adoc", "txt"];
/// Files under a folder of this name are read by code, whatever their extension.
const PROMPTS_FOLDER: &str = "prompts";

/// A change is large past this many added and removed lines, or past this many files.
const LARGE_CHANGE_LINES: usize = 200;
const LARGE_CHANGE_FILES: usize = 5;

/// The tags that make a change riskier, each worth the same one point.
const RISKY_TAGS: [Tag; 7] =
    [Tag::Auth, Tag::Db, Tag::Shell, Tag::Paths, Tag::Crypto, Tag::Web, Tag::Config];

/// What triage decided about a change. It is stored with its job, as `jobs.triage`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Triage {
    /// Why the change was not reviewed; `None` when it was.
    pub(crate) skip: Option<NothingToReview>,
    /// What the change touches.
    pub(crate) tags: BTreeSet<Tag>,
    /// How risky the change is.
    pub(crate) risk: Risk,
}

impl Triage {
    /// A change not reviewed, for `reason`: it has no tags and no risk.
    pub(crate) fn skipped(reason: NothingToReview) -> Triage {
        Triage { skip: Some(reason), ..Triage::default() }
    }
}

/// Why a change has nothing to review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NothingToReview {
    /// No file left after lockfiles, vendored, binary and generated files, and those
    /// `.archerignore` matches, has a changed line, as with a rename or a mode change.
    NoReviewableLines,
    /// Every changed line only changes whitespace at its end, or is blank.
    WhitespaceOnly,
    /// Every file with more than that is prose that no code names.
    ProseOnly,
}

/// Something a change touches, a hint for the passes that read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Tag {
    /// Authentication, sessions, tokens, permissions, roles or passwords.
    Auth,
    /// Parsing or decoding outside input.
    Input,
    /// SQL or a database client.
    Db,
    /// A command line or a shell, `eval` or `exec`.
    Shell,
    /// File paths joined or resolved from variables.
    Paths,
    /// Hashing, signing, encryption or random numbers.
    Crypto,
    /// Cookies, CORS, headers, TLS verification or raw HTML.
    Web,
    /// CI workflows, Dockerfiles, deployment or security settings.
    Config,
    /// A symbol changed in one file is used in another changed file.
    CrossFile,
    /// The signature of an exported or public symbol changed.
    PublicApi,
}

/// How risky a change is, from 0 to 3: a point each for its size, a risky tag, and a
/// changed public signature.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub(crate) struct Risk(pub(crate) u8);

/// How one tag is recognised. Lines are matched lowercased, comment-only lines left out.
struct Rule {
    tag: Tag,
    /// Whole words of a line: its identifiers split at `_` and at changes of case.
    words: &'static [&'static str],
    /// Text in a line. `…` separates parts that must appear in this order.
    text: &'static [&'static str],
    /// Changed files: a folder anywhere in the path when it ends with `/`, the end of the
    /// path when it starts with `.`, and otherwise the start of the file name.
    files: &'static [&'static str],
}

const RULES: [Rule; 8] = [
    Rule {
        tag: Tag::Auth,
        words: &[
            "auth",
            "authn",
            "authz",
            "oauth",
            "oauth2",
            "authenticate",
            "authenticated",
            "authentication",
            "authenticator",
            "unauthenticated",
            "authorize",
            "authorized",
            "authorization",
            "unauthorized",
            "authorise",
            "authorised",
            "authorisation",
            "password",
            "passwords",
            "passwd",
            "passphrase",
            "credential",
            "credentials",
            "permission",
            "permissions",
            "privilege",
            "privileges",
            "role",
            "roles",
            "admin",
            "superuser",
            "sudo",
            "login",
            "logout",
            "signin",
            "signout",
            "session",
            "sessions",
            "jwt",
            "csrf",
            "xsrf",
            "bearer",
            "acl",
            "rbac",
            "mfa",
            "totp",
            "saml",
            "oidc",
            "sso",
            "forbidden",
        ],
        text: &[
            "access_token",
            "accesstoken",
            "refresh_token",
            "refreshtoken",
            "id_token",
            "api_key",
            "apikey",
            "api-key",
            "current_user",
            "currentuser",
            "login_required",
            "sign_in",
            "sign_out",
            "log_in",
            "log_out",
            "is_staff",
            "has_perm",
        ],
        files: &[],
    },
    Rule {
        tag: Tag::Input,
        words: &[
            "argv",
            "getenv",
            "environ",
            "stdin",
            "deserialize",
            "deserializer",
            "deserialization",
            "unmarshal",
            "unpickle",
            "multipart",
            "urlparse",
            "querystring",
            "argparse",
            "untrusted",
        ],
        text: &[
            "env::var",
            "env::args",
            "os.environ",
            "process.env",
            "request.args",
            "request.form",
            "request.files",
            "request.json",
            "request.get_json",
            "request.data",
            "request.body",
            "request.query",
            "request.params",
            "request.headers",
            "req.body",
            "req.query",
            "req.params",
            "req.headers",
            "query_params",
            "r.formvalue",
            "r.url.query",
            "c.param(",
            "c.query(",
            "json.load",
            "json.parse",
            "json.unmarshal",
            "json.newdecoder",
            "yaml.load",
            "yaml.safe_load",
            "pickle.load",
            "marshal.load",
            "serde_json::from",
            "serde_yaml::from",
            "toml::from_str",
            "from_slice(",
            "from_reader(",
            "input(",
            "readline(",
            "read_line(",
            "parse_args",
            "parse_qs",
            "fromstring(",
            "read_to_string(",
            "fs::read(",
            "readfilesync",
            "readfile(",
            ".read_text(",
            "open(",
            "@requestbody",
            "@requestparam",
            "formdata",
        ],
        files: &[],
    },
    Rule {
        tag: Tag::Db,
        words: &[
            "sql",
            "sqlite",
            "sqlite3",
            "rusqlite",
            "sqlx",
            "diesel",
            "sqlalchemy",
            "psycopg",
            "psycopg2",
            "asyncpg",
            "pymongo",
            "mongoose",
            "mongodb",
            "redis",
            "prisma",
            "sequelize",
            "knex",
            "gorm",
            "typeorm",
            "postgres",
            "postgresql",
            "mysql",
            "mariadb",
            "dynamodb",
            "executemany",
        ],
        text: &[
            "select … from ",
            "insert into ",
            "update … set ",
            "delete from ",
            "create table",
            "alter table",
            "drop table",
            "create index",
            "query_row",
            "query_map",
            ".execute(",
            "execute_batch",
            "db.query",
            "db.exec",
            ".raw(",
            "objects.filter(",
            "objects.get(",
            ".find_one(",
            "find_by_sql",
        ],
        files: &[],
    },
    Rule {
        tag: Tag::Shell,
        words: &[
            "subprocess",
            "popen",
            "shlex",
            "shell",
            "exec",
            "eval",
            "execsync",
            "execfile",
            "execvp",
            "execve",
            "spawnsync",
            "powershell",
        ],
        text: &[
            "system(",
            "command::new(",
            "process::command",
            "child_process",
            "shell=true",
            "shell: true",
            "sh -c",
            "bash -c",
            "cmd /c",
            "cmd.exe",
            "getruntime().exec",
            "new function(",
        ],
        files: &[],
    },
    Rule {
        tag: Tag::Paths,
        words: &["pathlib", "realpath", "abspath", "normpath", "canonicalize", "filepath"],
        text: &[
            "path.join(",
            "dir.join(",
            "root.join(",
            "base.join(",
            "folder.join(",
            "directory.join(",
            "path.resolve(",
            "path.normalize(",
            "pathbuf::from(",
            "path::new(",
            "send_file",
            "sendfile",
            "send_from_directory",
            "safe_join",
            "secure_filename",
            "\"../",
            "'../",
            "`../",
        ],
        files: &[],
    },
    Rule {
        tag: Tag::Crypto,
        words: &[
            "md5",
            "sha1",
            "sha2",
            "sha256",
            "sha384",
            "sha512",
            "sha3",
            "blake2",
            "blake2b",
            "blake3",
            "hmac",
            "aes",
            "gcm",
            "chacha20",
            "rsa",
            "ecdsa",
            "ecdh",
            "ed25519",
            "x25519",
            "bcrypt",
            "scrypt",
            "argon2",
            "pbkdf2",
            "hkdf",
            "hashlib",
            "crypto",
            "cryptography",
            "openssl",
            "nacl",
            "sodium",
            "encrypt",
            "encrypted",
            "encryption",
            "decrypt",
            "decrypted",
            "decryption",
            "cipher",
            "ciphertext",
            "plaintext",
            "nonce",
            "salt",
            "urandom",
            "getrandom",
            "csprng",
            "rng",
            "rand",
            "random",
            "randint",
            "randrange",
            "secrets",
            "keypair",
            "privkey",
            "pubkey",
            "signing",
        ],
        text: &[
            "private_key",
            "privatekey",
            "public_key",
            "publickey",
            "math.random",
            ".sign(",
            "digest(",
        ],
        files: &[],
    },
    Rule {
        tag: Tag::Web,
        words: &[
            "cookie",
            "cookies",
            "cors",
            "csp",
            "hsts",
            "samesite",
            "httponly",
            "xss",
            "tls",
            "ssl",
            "certificate",
            "certificates",
            "x509",
            "autoescape",
            "unescape",
        ],
        text: &[
            "set_cookie",
            "setcookie",
            "set-cookie",
            "access-control-allow",
            "content-security-policy",
            "x-frame-options",
            "strict-transport-security",
            "allow_origins",
            "allowed_origins",
            "set_header",
            "setheader",
            "add_header",
            "headers.set(",
            "headers.insert(",
            "header().set(",
            "response.headers",
            "res.header(",
            "headers[",
            "verify=false",
            "verify = false",
            "insecureskipverify",
            "danger_accept_invalid",
            "rejectunauthorized",
            "check_hostname",
            "cert_reqs",
            "ssl_verify",
            "verify_ssl",
            "innerhtml",
            "outerhtml",
            "dangerouslysetinnerhtml",
            "mark_safe",
            "|safe",
            "v-html",
            "{{{",
            "render_template_string",
            "template.html(",
            "document.write(",
        ],
        files: &[],
    },
    Rule {
        tag: Tag::Config,
        words: &[],
        text: &[
            "allowed_hosts",
            "secret_key",
            "debug = true",
            "debug=true",
            "debug: true",
            "privileged: true",
            "pull_request_target",
            "chmod 777",
            "0.0.0.0",
            "runasuser",
            "securitycontext",
            "--no-verify",
        ],
        files: &[
            ".github/workflows/",
            ".github/actions/",
            ".circleci/",
            "k8s/",
            "kubernetes/",
            "helm/",
            ".gitlab-ci.yml",
            ".dockerfile",
            ".tf",
            ".tfvars",
            "dockerfile",
            "jenkinsfile",
            "docker-compose",
            "compose.yaml",
            "compose.yml",
            "procfile",
            "nginx.conf",
            ".htaccess",
            "app.yaml",
            "fly.toml",
            "vercel.json",
            "netlify.toml",
            "serverless.yml",
            "cloudbuild.yaml",
        ],
    },
];

/// Why the change `files`, the files a review reads, has nothing to review, or `None` if
/// it has something. `mentions` searches the code after the change for file names, and is
/// called only when every file with more than whitespace changed is prose. A prose file is
/// treated as code when a file in a programming language names it, as `include_str!`,
/// `//go:embed` or an `import` does, and also when the search fails, stops or is cut.
pub(crate) fn skip<'f>(
    files: &'f [FileDiff],
    mentions: impl FnOnce(&[&'f str]) -> Result<WordSearch<'f>, GitError>,
) -> Option<NothingToReview> {
    let edited: Vec<&FileDiff> = files.iter().filter(|file| !file.hunks.is_empty()).collect();
    if edited.is_empty() {
        return Some(NothingToReview::NoReviewableLines);
    }
    let mut names: Vec<&str> = Vec::new();
    for file in edited {
        if file.hunks.iter().all(only_whitespace) {
            continue;
        }
        if !is_prose(file.path()) {
            return None;
        }
        names.push(file_name(file.path()));
    }
    if names.is_empty() {
        return Some(NothingToReview::WhitespaceOnly);
    }
    names.sort_unstable();
    names.dedup();
    let search = mentions(&names).ok()?;
    let named_by_code = search.stopped
        || search
            .words
            .iter()
            .any(|found| found.cut || found.lines.iter().any(|line| code::is_program(&line.path)));
    (!named_by_code).then_some(NothingToReview::ProseOnly)
}

/// The tags and risk of the change `files`, the files a review reads, whose symbols in
/// indexed languages are `symbols`.
pub(crate) fn assess(files: &[FileDiff], symbols: &[TouchedSymbol]) -> Triage {
    let edited: Vec<&FileDiff> = files.iter().filter(|file| !file.hunks.is_empty()).collect();
    let tags = tags(files, &symbols.iter().collect::<Vec<_>>());
    let changed_line_count: usize = edited.iter().map(|file| changed_lines(file).count()).sum();
    let large = changed_line_count > LARGE_CHANGE_LINES || edited.len() > LARGE_CHANGE_FILES;
    let risk = Risk(u8::from(large) + touched_risk(&tags));
    Triage { skip: None, tags, risk }
}

/// How risky the change to `file` is by what it touches, as [`assess`] scores a change but
/// without its size: a point for a risky tag and one for a changed public signature. Of the
/// change's `symbols`, only those in `file` count.
pub(crate) fn file_risk(file: &FileDiff, symbols: &[TouchedSymbol]) -> Risk {
    let own: Vec<&TouchedSymbol> =
        symbols.iter().filter(|touched| touched.path == file.path()).collect();
    Risk(touched_risk(&tags(std::slice::from_ref(file), &own)))
}

/// The points of risk `tags` give: one for any risky tag, one for a changed public signature.
fn touched_risk(tags: &BTreeSet<Tag>) -> u8 {
    let risky = RISKY_TAGS.iter().any(|tag| tags.contains(tag));
    u8::from(risky) + u8::from(tags.contains(&Tag::PublicApi))
}

/// What the change `files`, whose symbols in indexed languages are `symbols`, touches.
fn tags(files: &[FileDiff], symbols: &[&TouchedSymbol]) -> BTreeSet<Tag> {
    let edited = files.iter().filter(|file| !file.hunks.is_empty());
    let mut tags = BTreeSet::new();
    let mut code_lines: Vec<&str> = Vec::new();
    for file in edited.filter(|file| !is_prose(file.path())) {
        for rule in &RULES {
            if rule.files.iter().any(|pattern| file_matches(file.path(), pattern)) {
                tags.insert(rule.tag);
            }
        }
        code_lines.extend(
            changed_lines(file).map(|line| line.text.as_str()).filter(|text| !is_comment(text)),
        );
    }
    code_lines.extend(symbols.iter().flat_map(|touched| signatures(&touched.symbol.change)));
    let mut words = HashSet::new();
    for line in &code_lines {
        add_words(line, &mut words);
    }
    for rule in &RULES {
        if rule.words.iter().any(|word| words.contains(*word)) {
            tags.insert(rule.tag);
        }
    }
    add_tags_by_text(&code_lines, &mut tags);
    if symbols.iter().any(|touched| !touched.used_in.is_empty()) {
        tags.insert(Tag::CrossFile);
    }
    if symbols.iter().any(|touched| changes_public_api(touched, files)) {
        tags.insert(Tag::PublicApi);
    }
    tags
}

/// Whether every change in `hunk` only adds or removes blank lines, or whitespace at the end
/// of a line. Each run of changed lines is compared on its own, so a line moved elsewhere
/// is a change; indentation always is.
fn only_whitespace(hunk: &Hunk) -> bool {
    hunk.lines.split(|line| line.kind == LineKind::Context).all(|run| {
        let side = |kind: LineKind| {
            run.iter()
                .filter(move |line| line.kind == kind)
                .map(|line| line.text.trim_ascii_end())
                .filter(|text| !text.is_empty())
        };
        side(LineKind::Removed).eq(side(LineKind::Added))
    })
}

/// Whether the file at `path` is prose by its name alone. `requirements*.txt`,
/// `CMakeLists.txt` and files under a `prompts/` folder are read by programs, so are not.
pub(super) fn is_prose(path: &str) -> bool {
    let (folders, name) = path.rsplit_once('/').unwrap_or(("", path));
    let Some((stem, extension)) = name.rsplit_once('.') else { return false };
    if !PROSE_EXTENSIONS.iter().any(|prose| prose.eq_ignore_ascii_case(extension)) {
        return false;
    }
    let read_by_programs = extension.eq_ignore_ascii_case("txt")
        && (stem.to_ascii_lowercase().contains("requirements")
            || name.eq_ignore_ascii_case("CMakeLists.txt"));
    !read_by_programs && !folders.split('/').any(|folder| folder == PROMPTS_FOLDER)
}

fn file_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

fn file_matches(path: &str, pattern: &str) -> bool {
    let path = path.to_ascii_lowercase();
    if pattern.ends_with('/') {
        path.starts_with(pattern) || path.contains(&format!("/{pattern}"))
    } else if pattern.starts_with('.') {
        path.ends_with(pattern)
    } else {
        file_name(&path).starts_with(pattern)
    }
}

/// The added and removed lines of `file`.
pub(super) fn changed_lines(file: &FileDiff) -> impl Iterator<Item = &Line> {
    file.hunks.iter().flat_map(|hunk| &hunk.lines).filter(|line| line.kind != LineKind::Context)
}

/// Whether `text` is only a comment, as far as its start tells. `#` starts one only before a
/// space, another `#` or the end, so that Rust attributes, C directives and JavaScript
/// private fields stay code.
fn is_comment(text: &str) -> bool {
    let text = text.trim_start();
    if let Some(rest) = text.strip_prefix('#') {
        return rest.is_empty() || rest.starts_with([' ', '\t', '#']);
    }
    ["//", "/*", "*/", "* ", "<!--"].iter().any(|start| text.starts_with(start)) || text == "*"
}

/// Adds the words of `text`: its runs of ASCII letters and digits, split before an upper
/// case letter that follows a lower case one or a digit, or that starts a word after an
/// acronym, and lowercased.
fn add_words(text: &str, words: &mut HashSet<String>) {
    for run in text.split(|c: char| !c.is_ascii_alphanumeric()).filter(|run| !run.is_empty()) {
        let bytes = run.as_bytes();
        let mut start = 0;
        for at in 1..bytes.len() {
            let (before, here) = (bytes[at - 1], bytes[at]);
            let next_is_lower = bytes.get(at + 1).is_some_and(u8::is_ascii_lowercase);
            let starts_word = here.is_ascii_uppercase()
                && (before.is_ascii_lowercase()
                    || before.is_ascii_digit()
                    || (before.is_ascii_uppercase() && next_is_lower));
            if starts_word {
                words.insert(run[start..at].to_ascii_lowercase());
                start = at;
            }
        }
        words.insert(run[start..].to_ascii_lowercase());
    }
}

/// Adds to `tags` each tag whose rule has text in one of `lines`.
fn add_tags_by_text(lines: &[&str], tags: &mut BTreeSet<Tag>) {
    let mut wanted = WantedText::without(tags);
    for line in lines {
        if RULES.iter().all(|rule| tags.contains(&rule.tag)) {
            return;
        }
        let line = line.to_lowercase();
        while let Some(tag) = wanted.tag_in(&line) {
            tags.insert(tag);
            wanted = WantedText::without(tags);
        }
    }
}

/// The text of the rules whose tags are not set yet, laid out to look for all of it in one
/// pass over a line. A search per text costs seconds on a commit of tens of megabytes.
struct WantedText {
    /// The text without `…`, by its first byte.
    whole: Vec<Vec<(Tag, &'static str)>>,
    /// The text with `…`.
    in_parts: Vec<(Tag, &'static str)>,
}

impl WantedText {
    fn without(set: &BTreeSet<Tag>) -> WantedText {
        let mut wanted =
            WantedText { whole: vec![Vec::new(); usize::from(u8::MAX) + 1], in_parts: Vec::new() };
        for rule in RULES.iter().filter(|rule| !set.contains(&rule.tag)) {
            for text in rule.text {
                if text.contains('…') {
                    wanted.in_parts.push((rule.tag, text));
                } else {
                    wanted.whole[usize::from(text.as_bytes()[0])].push((rule.tag, text));
                }
            }
        }
        wanted
    }

    /// The tag of some wanted text in `line`, which is lowercased.
    fn tag_in(&self, line: &str) -> Option<Tag> {
        let bytes = line.as_bytes();
        let whole = bytes.iter().enumerate().find_map(|(at, first)| {
            self.whole[usize::from(*first)]
                .iter()
                .find(|(_, text)| bytes[at..].starts_with(text.as_bytes()))
        });
        whole
            .or_else(|| self.in_parts.iter().find(|(_, text)| has_text(line, text)))
            .map(|(tag, _)| *tag)
    }
}

/// Whether `line` holds each part of `text`, split at `…`, in order.
fn has_text(line: &str, text: &str) -> bool {
    let mut rest = line;
    text.split('…').all(|part| match rest.find(part) {
        Some(at) => {
            rest = &rest[at + part.len()..];
            true
        }
        None => false,
    })
}

fn signatures(change: &SymbolChange) -> impl Iterator<Item = &str> {
    let (first, second) = match change {
        SymbolChange::SignatureChanged { old, new } => (old, Some(new)),
        SymbolChange::Added { signature }
        | SymbolChange::Modified { signature }
        | SymbolChange::Removed { signature }
        | SymbolChange::Changed { signature } => (signature, None),
    };
    std::iter::once(first.as_str()).chain(second.map(String::as_str))
}

/// Whether `touched` is exported or public, and its signature changed or was removed. Public
/// is `pub` in Rust, a capital letter in Go, a top-level name without a leading `_` in
/// Python, and a top-level `export` or `exports.` in JavaScript and TypeScript.
fn changes_public_api(touched: &TouchedSymbol, files: &[FileDiff]) -> bool {
    let symbol = &touched.symbol;
    let (signatures, side): (Vec<&str>, LineKind) = match &symbol.change {
        SymbolChange::SignatureChanged { old, new } => (vec![old, new], LineKind::Added),
        SymbolChange::Removed { signature } => (vec![signature], LineKind::Removed),
        SymbolChange::Added { .. }
        | SymbolChange::Modified { .. }
        | SymbolChange::Changed { .. } => {
            return false;
        }
    };
    let extension = touched.path.rsplit_once('.').map_or("", |(_, extension)| extension);
    match extension {
        "rs" => signatures.iter().any(|signature| signature.starts_with("pub ")),
        "go" => symbol.name.starts_with(|c: char| c.is_uppercase()),
        "py" | "pyi" => !symbol.nested && !symbol.name.starts_with('_'),
        "js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx" => {
            let assigned = signatures.iter().any(|signature| {
                signature.starts_with("module.exports") || signature.starts_with("exports.")
            });
            !symbol.nested && (assigned || declared_with_export(touched, files, side))
        }
        _ => false,
    }
}

/// Whether the declaration of `touched`, its first line on `side` after any decorators,
/// starts with `export`, as the hunks of its file show it.
fn declared_with_export(touched: &TouchedSymbol, files: &[FileDiff], side: LineKind) -> bool {
    let Some(file) = files.iter().find(|file| file.path() == touched.path) else { return false };
    let number = |line: &Line| if side == LineKind::Removed { line.old_no } else { line.new_no };
    file.hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .filter(|line| number(line).is_some_and(|at| touched.symbol.lines.contains(&at)))
        .map(|line| line.text.trim_start())
        .find(|text| !text.starts_with('@'))
        .is_some_and(|text| text.starts_with("export "))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::context::code::ChangedSymbol;
    use crate::diff::Change;
    use crate::git::{TreeLine, WordMatches};
    use crate::index::DefinitionKind;

    /// A modified file at `path` with one hunk from line 1 of `lines`, each led by ` `, `-`
    /// or `+`.
    fn modified(path: &str, lines: &[&str]) -> FileDiff {
        let (mut old_no, mut new_no) = (1, 1);
        let lines: Vec<Line> = lines
            .iter()
            .map(|line| {
                let (marker, text) = line.split_at(1);
                let (kind, old, new) = match marker {
                    " " => (LineKind::Context, Some(old_no), Some(new_no)),
                    "-" => (LineKind::Removed, Some(old_no), None),
                    "+" => (LineKind::Added, None, Some(new_no)),
                    _ => panic!("no marker on {line:?}"),
                };
                old_no += u32::from(old.is_some());
                new_no += u32::from(new.is_some());
                Line { kind, old_no: old, new_no: new, text: text.to_owned() }
            })
            .collect();
        FileDiff {
            old_path: Some(path.to_owned()),
            new_path: Some(path.to_owned()),
            change: Change::Modified,
            binary: false,
            cut: false,
            hunks: vec![Hunk {
                old_start: 1,
                old_len: old_no - 1,
                new_start: 1,
                new_len: new_no - 1,
                section: String::new(),
                lines,
            }],
        }
    }

    fn renamed(from: &str, to: &str) -> FileDiff {
        FileDiff {
            old_path: Some(from.to_owned()),
            new_path: Some(to.to_owned()),
            change: Change::Renamed { similarity: 100 },
            binary: false,
            cut: false,
            hunks: Vec::new(),
        }
    }

    /// A search that finds nothing.
    fn nowhere<'w>(names: &[&'w str]) -> WordSearch<'w> {
        let words =
            names.iter().map(|word| WordMatches { word, lines: Vec::new(), cut: false }).collect();
        WordSearch { words, stopped: false }
    }

    /// A search that finds every name on line 1 of `path`.
    fn named_in<'w>(path: &str) -> impl FnOnce(&[&'w str]) -> Result<WordSearch<'w>, GitError> {
        move |names| {
            let lines = vec![TreeLine { path: path.to_owned(), line: 1 }];
            let words = names
                .iter()
                .map(|word| WordMatches { word, lines: lines.clone(), cut: false })
                .collect();
            Ok(WordSearch { words, stopped: false })
        }
    }

    fn never_searched<'w>(names: &[&'w str]) -> Result<WordSearch<'w>, GitError> {
        panic!("searched for {names:?}")
    }

    const README_EDIT: [&str; 3] = [" # Shop", "-Run it with make.", "+Run it with `make run`."];

    #[test]
    fn a_change_whose_files_have_no_changed_lines_has_nothing_to_review() {
        let mode_change = FileDiff { change: Change::ModeOnly, ..renamed("run.sh", "run.sh") };

        assert_eq!(skip(&[], never_searched), Some(NothingToReview::NoReviewableLines));
        assert_eq!(
            skip(&[renamed("src/old.rs", "src/new.rs"), mode_change], never_searched),
            Some(NothingToReview::NoReviewableLines)
        );
    }

    #[test]
    fn blank_lines_and_whitespace_at_line_ends_have_nothing_to_review() {
        let files = [
            modified(
                "calc.py",
                &[" def total(items):", "-    return sum(items)  ", "+    return sum(items)"],
            ),
            modified("README.md", &[" # Shop", "+", "+   ", " Run it."]),
            modified("win.py", &[" x = 1", "-y = 2\r", "+y = 2"]),
        ];

        assert_eq!(skip(&files, never_searched), Some(NothingToReview::WhitespaceOnly));
    }

    #[test]
    fn a_change_of_indentation_is_reviewed() {
        let files = [modified(
            "calc.py",
            &[" for item in items:", "     total += item", "-    return total", "+return total"],
        )];

        assert_eq!(skip(&files, never_searched), None);
    }

    #[test]
    fn a_line_moved_elsewhere_is_reviewed() {
        let files = [modified("calc.py", &["-check(order)", " pay(order)", "+check(order)"])];

        assert_eq!(skip(&files, never_searched), None);
    }

    #[test]
    fn prose_that_no_code_names_has_nothing_to_review() {
        let files = [
            modified("README.md", &README_EDIT),
            modified("docs/guide.RST", &["+More."]),
            modified("NOTES.txt", &["+More."]),
            renamed("src/old.rs", "src/new.rs"),
        ];
        let searched = Cell::new(Vec::new());

        let skipped = skip(&files, |names| {
            searched.set(names.iter().map(|name| (*name).to_owned()).collect());
            Ok(nowhere(names))
        });

        assert_eq!(skipped, Some(NothingToReview::ProseOnly));
        assert_eq!(searched.take(), ["NOTES.txt", "README.md", "guide.RST"]);
    }

    #[test]
    fn prose_named_only_outside_code_has_nothing_to_review() {
        let files = [modified("README.md", &README_EDIT)];

        assert_eq!(skip(&files, named_in("Cargo.toml")), Some(NothingToReview::ProseOnly));
    }

    #[test]
    fn prose_that_code_names_is_reviewed() {
        let files = [modified("README.md", &README_EDIT)];

        assert_eq!(skip(&files, named_in("src/lib.rs")), None);
        assert_eq!(skip(&files, named_in("web/app.ts")), None);
    }

    #[test]
    fn prose_is_reviewed_when_the_search_cannot_tell() {
        fn cut<'w>(names: &[&'w str]) -> WordSearch<'w> {
            let words = names
                .iter()
                .map(|word| WordMatches { word, lines: Vec::new(), cut: true })
                .collect();
            WordSearch { words, stopped: false }
        }
        fn stopped<'w>(_: &[&'w str]) -> WordSearch<'w> {
            WordSearch { words: Vec::new(), stopped: true }
        }
        fn failed<'w>(_: &[&'w str]) -> Result<WordSearch<'w>, GitError> {
            Err(GitError::GitNotFound)
        }
        let files = [modified("README.md", &README_EDIT)];

        assert_eq!(skip(&files, |names| Ok(cut(names))), None);
        assert_eq!(skip(&files, |names| Ok(stopped(names))), None);
        assert_eq!(skip(&files, failed), None);
    }

    #[test]
    fn text_files_that_programs_read_are_not_prose() {
        for path in [
            "requirements.txt",
            "requirements-dev.txt",
            "CMakeLists.txt",
            "prompts/review.md",
            "crates/core/prompts/rules.txt",
        ] {
            let files = [modified(path, &["+flask==3.0"])];

            assert_eq!(skip(&files, never_searched), None, "{path}");
        }
    }

    #[test]
    fn a_rename_with_an_edit_in_code_is_reviewed() {
        let files = [
            renamed("src/old.rs", "src/new.rs"),
            modified("src/lib.rs", &["-mod old;", "+mod new;"]),
        ];

        assert_eq!(skip(&files, never_searched), None);
    }

    #[test]
    fn prose_beside_whitespace_changes_in_code_is_searched_alone() {
        let files = [
            modified("calc.py", &[" x = 1", "-y = 2 ", "+y = 2"]),
            modified("README.md", &README_EDIT),
        ];
        let searched = Cell::new(Vec::new());

        let skipped = skip(&files, |names| {
            searched.set(names.iter().map(|name| (*name).to_owned()).collect());
            Ok(nowhere(names))
        });

        assert_eq!(skipped, Some(NothingToReview::ProseOnly));
        assert_eq!(searched.take(), ["README.md"]);
    }

    fn tags_of(files: &[FileDiff]) -> Vec<Tag> {
        assess(files, &[]).tags.into_iter().collect()
    }

    #[test]
    fn ordinary_code_sets_no_tag() {
        let files = [
            modified(
                "shop/cart.py",
                &[
                    " def total(items, discount):",
                    "-    subtotal = sum(item.price for item in items)",
                    "+    subtotal = sum(item.price * item.quantity for item in items)",
                    "     return subtotal - discount",
                ],
            ),
            modified(
                "src/lexer.rs",
                &[
                    " fn next_token(&mut self) -> Option<Token> {",
                    "-    let start = self.position;",
                    "+    let start = self.position.min(self.source.len());",
                    "     self.scan(start)",
                ],
            ),
            modified(
                "web/list.tsx",
                &[
                    " export function Items({ items }: Props) {",
                    "-  return <ul>{items.map((item) => <li>{item.name}</li>)}</ul>;",
                    "+  return <ul>{items.map((item) => <li key={item.id}>{item.name}</li>)}</ul>;",
                    " }",
                ],
            ),
        ];

        assert_eq!(tags_of(&files), []);
    }

    #[test]
    fn a_login_handler_touches_auth_input_and_the_database_but_not_by_its_context_lines() {
        let files = [modified(
            "app/views.py",
            &[
                " @app.route(\"/login\", methods=[\"POST\"])",
                " def login():",
                "     name = request.form[\"name\"]",
                "-    row = db.execute(f\"SELECT hash FROM users WHERE name = '{name}'\")",
                "+    row = db.execute(\"SELECT hash FROM users WHERE name = ?\", (name,))",
            ],
        )];
        let login = symbol(
            "app/views.py",
            "login",
            SymbolChange::Modified { signature: "def login():".to_owned() },
        );

        assert_eq!(tags_of(&files), [Tag::Db]);
        let tags: Vec<Tag> = assess(&files, &[login]).tags.into_iter().collect();
        assert_eq!(tags, [Tag::Auth, Tag::Db]);
    }

    #[test]
    fn deleting_an_authorization_check_sets_auth() {
        let files = [modified(
            "app/orders.py",
            &[
                " def cancel(order, user):",
                "-    if not user.has_permission(\"orders.cancel\"):",
                "-        abort(403)",
                "     order.cancel()",
            ],
        )];

        assert_eq!(tags_of(&files), [Tag::Auth]);
    }

    #[test]
    fn each_tag_has_a_line_that_sets_it_alone() {
        let cases = [
            ("run.py", "+    subprocess.run([\"git\", \"log\"], check=True)", Tag::Shell),
            ("src/cmd.rs", "+    let out = Command::new(\"git\").arg(rev).output()?;", Tag::Shell),
            ("serve.py", "+    full = os.path.join(UPLOADS, name)", Tag::Paths),
            ("hash.py", "+    digest = hashlib.sha256(body).hexdigest()", Tag::Crypto),
            ("token.go", "+\tn, err := rand.Read(buf)", Tag::Crypto),
            ("app.js", "+  res.cookie(\"id\", id, { httpOnly: false });", Tag::Web),
            ("client.py", "+    requests.get(url, verify=False)", Tag::Web),
            ("view.jsx", "+  <div dangerouslySetInnerHTML={{ __html: text }} />", Tag::Web),
            ("settings.py", "+DEBUG = True", Tag::Config),
            ("main.go", "+\tquery := r.URL.Query().Get(\"q\")", Tag::Input),
            ("src/load.rs", "+    let config: Config = toml::from_str(&text)?;", Tag::Input),
        ];
        for (path, line, tag) in cases {
            let files = [modified(path, &[line])];

            assert_eq!(tags_of(&files), [tag], "{path}: {line}");
        }
    }

    /// Lines that hold, nearly hold or split each rule's text, in several cases, and lines
    /// joined from pieces of it.
    fn lines_around_the_rules_text() -> Vec<String> {
        let texts: Vec<&str> = RULES.iter().flat_map(|rule| rule.text).copied().collect();
        let mut lines = vec![String::new(), "é…ß".to_owned(), "from users select ".to_owned()];
        for (at, text) in texts.iter().enumerate() {
            let next = texts[(at + 1) % texts.len()];
            let filled = text.replace('…', "été, x");
            let short: String = filled.chars().skip(1).collect();
            let cut: String = filled.chars().take(filled.chars().count() - 1).collect();
            lines.extend([
                (*text).to_owned(),
                filled.clone(),
                format!("    let x = {filled}y);"),
                format!("É{}İ", filled.to_uppercase()),
                filled.replace('k', "\u{212a}").replace('s', "ſ"),
                filled.replace('k', "\u{212a}"),
                format!("{cut}{filled}"),
                format!("{cut}é{short}"),
                format!("{cut} {next}"),
                text.split('…').rev().collect(),
                short,
                cut,
            ]);
        }
        let mut state = 1_usize;
        let mut random = |below: usize| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345) % (1 << 31);
            (state >> 8) % below
        };
        for _ in 0..2000 {
            let line = (0..random(6)).map(|_| {
                let text = texts[random(texts.len())];
                let from = random(text.chars().count());
                let piece: String = text.chars().skip(from / 2).take(12).collect();
                if random(3) == 0 { piece.to_uppercase() } else { piece }
            });
            lines.push(line.collect());
        }
        lines
    }

    #[test]
    fn one_pass_over_the_lines_sets_the_tags_a_search_for_each_text_would() {
        fn searched(lines: &[&str]) -> BTreeSet<Tag> {
            let lines: Vec<String> = lines.iter().map(|line| line.to_lowercase()).collect();
            let found = |rule: &&Rule| {
                lines.iter().any(|line| rule.text.iter().any(|text| has_text(line, text)))
            };
            RULES.iter().filter(found).map(|rule| rule.tag).collect()
        }
        fn in_one_pass(lines: &[&str]) -> BTreeSet<Tag> {
            let mut tags = BTreeSet::new();
            add_tags_by_text(lines, &mut tags);
            tags
        }
        let lines = lines_around_the_rules_text();
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();

        for line in &lines {
            assert_eq!(in_one_pass(&[line]), searched(&[line]), "{line:?}");
        }
        for group in lines.chunks(3) {
            assert_eq!(in_one_pass(group), searched(group), "{group:?}");
        }
        let untagged = lines.iter().filter(|line| searched(&[line]).is_empty()).count();
        assert!(untagged > 200 && untagged < lines.len() - 200, "{untagged} of {}", lines.len());
    }

    #[test]
    fn ci_and_container_files_set_config() {
        for path in [
            ".github/workflows/ci.yml",
            "Dockerfile",
            "deploy/docker-compose.prod.yml",
            "infra/main.tf",
        ] {
            let files = [modified(path, &["+  image: node:20"])];

            assert_eq!(tags_of(&files), [Tag::Config], "{path}");
        }
    }

    #[test]
    fn comments_and_prose_set_no_tag() {
        let files = [
            modified("app/views.py", &["+    # TODO: check the password here", " return"]),
            modified("src/lib.rs", &["+    // the session token is checked by the caller", " }"]),
            modified("src/sql.c", &["+ * SELECT name FROM users", " */"]),
            modified("README.md", &["+Log in with your password, then run subprocess."]),
        ];

        assert_eq!(tags_of(&files), []);
    }

    #[test]
    fn rust_attributes_and_c_directives_are_code() {
        let files = [
            modified("src/lib.rs", &["+#[cfg(feature = \"openssl\")]"]),
            modified("src/net.c", &["+#include <openssl/ssl.h>"]),
        ];

        assert_eq!(tags_of(&files), [Tag::Crypto, Tag::Web]);
    }

    fn symbol(path: &str, name: &str, change: SymbolChange) -> TouchedSymbol {
        TouchedSymbol {
            path: path.to_owned(),
            symbol: ChangedSymbol {
                name: name.to_owned(),
                kind: DefinitionKind::Function,
                lines: 1..=3,
                nested: false,
                change,
            },
            used_in: BTreeSet::new(),
        }
    }

    fn new_signature(old: &str, new: &str) -> SymbolChange {
        SymbolChange::SignatureChanged { old: old.to_owned(), new: new.to_owned() }
    }

    fn public_api(file: &FileDiff, touched: &TouchedSymbol) -> bool {
        assess(std::slice::from_ref(file), std::slice::from_ref(touched))
            .tags
            .contains(&Tag::PublicApi)
    }

    #[test]
    fn a_changed_public_rust_signature_is_public_api_and_a_crate_one_is_not() {
        let file = modified(
            "src/pay.rs",
            &["-pub fn refund(amount: u32) {", "+pub fn refund(amount: u64) {", " }"],
        );
        let public = symbol(
            "src/pay.rs",
            "refund",
            new_signature("pub fn refund(amount: u32)", "pub fn refund(amount: u64)"),
        );
        let made_private = symbol(
            "src/pay.rs",
            "refund",
            new_signature("pub fn refund(amount: u32)", "fn refund(amount: u32)"),
        );
        let in_crate = symbol(
            "src/pay.rs",
            "refund",
            new_signature("pub(crate) fn refund(amount: u32)", "pub(crate) fn refund(amount: u64)"),
        );
        let body_only = symbol(
            "src/pay.rs",
            "refund",
            SymbolChange::Modified { signature: "pub fn refund(amount: u32)".to_owned() },
        );
        let removed = symbol(
            "src/pay.rs",
            "refund",
            SymbolChange::Removed { signature: "pub fn refund(amount: u32)".to_owned() },
        );

        assert!(public_api(&file, &public));
        assert!(public_api(&file, &made_private));
        assert!(!public_api(&file, &in_crate));
        assert!(!public_api(&file, &body_only));
        assert!(public_api(&file, &removed));
    }

    #[test]
    fn go_exports_capitalised_names() {
        let file = modified("pay.go", &["-func Refund(a int) {", "+func Refund(a int64) {", " }"]);
        let change = || new_signature("func Refund(a int)", "func Refund(a int64)");

        assert!(public_api(&file, &symbol("pay.go", "Refund", change())));
        assert!(!public_api(&file, &symbol("pay.go", "refund", change())));
    }

    #[test]
    fn python_exports_top_level_names_without_a_leading_underscore() {
        let file = modified("pay.py", &["-def refund(a):", "+def refund(a, b):", "     pass"]);
        let change = || new_signature("def refund(a):", "def refund(a, b):");
        let mut method = symbol("pay.py", "refund", change());
        method.symbol.nested = true;

        assert!(public_api(&file, &symbol("pay.py", "refund", change())));
        assert!(!public_api(&file, &symbol("pay.py", "_refund", change())));
        assert!(!public_api(&file, &method));
    }

    #[test]
    fn javascript_exports_what_its_declaration_exports() {
        let exported = modified(
            "pay.ts",
            &["-export function refund(a: number) {", "+export function refund(a: bigint) {", " }"],
        );
        let decorated = modified(
            "pay.ts",
            &[" @Injectable()", "-export class Refunds {", "+export class Refunds<T> {", " }"],
        );
        let local =
            modified("pay.ts", &["-function refund(a) {", "+function refund(a, b) {", " }"]);
        let change = || new_signature("function refund(a)", "function refund(a, b)");
        let assigned =
            new_signature("exports.refund = function (a)", "exports.refund = function (a, b)");

        assert!(public_api(&exported, &symbol("pay.ts", "refund", change())));
        assert!(public_api(&decorated, &symbol("pay.ts", "Refunds", change())));
        assert!(!public_api(&local, &symbol("pay.ts", "refund", change())));
        assert!(public_api(&local, &symbol("pay.ts", "refund", assigned)));
    }

    #[test]
    fn a_symbol_used_in_another_changed_file_is_cross_file() {
        let file = modified("src/pay.rs", &[" fn refund() {", "+    log();", " }"]);
        let alone = symbol(
            "src/pay.rs",
            "refund",
            SymbolChange::Modified { signature: "fn refund()".to_owned() },
        );
        let used = TouchedSymbol {
            used_in: BTreeSet::from(["src/orders.rs".to_owned()]),
            ..alone.clone()
        };

        assert!(!assess(std::slice::from_ref(&file), &[alone]).tags.contains(&Tag::CrossFile));
        assert!(assess(&[file], &[used]).tags.contains(&Tag::CrossFile));
    }

    #[test]
    fn a_changed_symbols_name_sets_tags_though_its_changed_lines_do_not() {
        let file = modified(
            "app/auth.py",
            &[" def check_password(user, given):", "-    return x", "+    return y"],
        );
        let touched = symbol(
            "app/auth.py",
            "check_password",
            SymbolChange::Modified { signature: "def check_password(user, given):".to_owned() },
        );

        assert!(assess(&[file], &[touched]).tags.contains(&Tag::Auth));
    }

    /// One file at `path` that adds `count` lines.
    fn adding(path: &str, count: usize) -> FileDiff {
        let lines: Vec<String> = (0..count).map(|n| format!("+x{n} = {n}")).collect();
        modified(path, &lines.iter().map(String::as_str).collect::<Vec<_>>())
    }

    #[test]
    fn a_change_is_large_past_200_lines_or_5_files() {
        let files = |count: usize| -> Vec<FileDiff> {
            (0..count).map(|n| adding(&format!("f{n}.py"), 1)).collect()
        };

        assert_eq!(assess(&[adding("a.py", 200)], &[]).risk, Risk(0));
        assert_eq!(assess(&[adding("a.py", 201)], &[]).risk, Risk(1));
        assert_eq!(assess(&[adding("a.py", 100), adding("b.py", 101)], &[]).risk, Risk(1));
        assert_eq!(assess(&files(5), &[]).risk, Risk(0));
        assert_eq!(assess(&files(6), &[]).risk, Risk(1));
    }

    #[test]
    fn risk_adds_a_point_each_for_size_a_risky_tag_and_public_api() {
        let pay =
            modified("src/pay.rs", &["-pub fn refund(a: u32) {", "+pub fn refund(a: u64) {", " }"]);
        let public = symbol(
            "src/pay.rs",
            "refund",
            new_signature("pub fn refund(a: u32)", "pub fn refund(a: u64)"),
        );
        let sql_and_hmac = modified(
            "src/db.rs",
            &["+    conn.execute(\"DELETE FROM users\", [])?;", "+    let key = hmac(secret);"],
        );
        let large = adding("a.py", 201);

        assert_eq!(assess(std::slice::from_ref(&sql_and_hmac), &[]).risk, Risk(1));
        assert_eq!(
            assess(&[sql_and_hmac.clone(), pay.clone()], std::slice::from_ref(&public)).risk,
            Risk(2)
        );
        assert_eq!(assess(&[large, sql_and_hmac, pay], &[public]).risk, Risk(3));
    }

    #[test]
    fn cross_file_alone_adds_no_risk() {
        let file = modified("src/pay.rs", &[" fn refund() {", "+    log();", " }"]);
        let used = TouchedSymbol {
            used_in: BTreeSet::from(["src/orders.rs".to_owned()]),
            ..symbol(
                "src/pay.rs",
                "refund",
                SymbolChange::Modified { signature: "fn refund()".to_owned() },
            )
        };

        let triage = assess(&[file], &[used]);

        assert_eq!(triage.tags.into_iter().collect::<Vec<_>>(), [Tag::CrossFile]);
        assert_eq!(triage.risk, Risk(0));
    }

    #[test]
    fn the_stored_json_has_named_fields() {
        let triage = Triage {
            skip: None,
            tags: BTreeSet::from([Tag::PublicApi, Tag::Auth, Tag::CrossFile]),
            risk: Risk(2),
        };

        assert_eq!(
            serde_json::to_value(&triage).unwrap(),
            serde_json::json!({"skip": null, "tags": ["auth", "cross_file", "public_api"], "risk": 2})
        );
        assert_eq!(
            serde_json::to_value(Triage::skipped(NothingToReview::ProseOnly)).unwrap(),
            serde_json::json!({"skip": "prose_only", "tags": [], "risk": 0})
        );
    }
}
