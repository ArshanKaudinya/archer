//! The language server's side of the conversation: its lifecycle, the documents the editor
//! has open, the diagnostics it publishes for them, and the quick actions it offers on them.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::path::{Component, Path, PathBuf};

use archer_core::escape;
use archer_core::finding::{FindingId, Verdict};
use archer_core::git::Repo;
use archer_core::time::Timestamp;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::actions::{self, Action, Change, QUICKFIX, REJECT_REASONS};
use super::diagnostics::{self, Document, PositionEncoding};
use super::findings::{Findings, Worktree};
use super::framing::{Frame, MAX_CONTENT_LENGTH};
use crate::command::snooze::SnoozeLength;
use crate::jsonrpc::{self, ErrorCode, Id, Message, RpcError, error_response, success};

/// How the conversation ended, which decides the exit status: the protocol asks for 0 after
/// `shutdown` and 1 without it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Exit {
    AfterShutdown,
    WithoutShutdown,
}

const LOG_MESSAGE: &str = "window/logMessage";

const NO_WORKTREE: &str =
    "Archer was not started in a git worktree, so it has no findings to act on here.";

/// How many log messages wait for `initialize` to be answered; later ones are dropped.
const MAX_HELD_LOGS: usize = 16;

/// How many requests for a reason to reject wait for the client's answer; asking once more
/// forgets the oldest.
const MAX_AWAITING_REASONS: usize = 16;

/// The protocol's `MessageType` of a message to log or show.
#[derive(Debug, Clone, Copy)]
enum MessageType {
    Error = 1,
    Warning = 2,
    Info = 3,
}

/// A language server that shows one worktree's findings in the documents an editor opens.
pub(super) struct Server {
    started_in: Option<Worktree>,
    database: PathBuf,
    session: Session,
    /// What the server logged before `initialize` was answered.
    held_logs: Vec<Value>,
}

enum Session {
    AwaitingInitialize,
    Running(Box<Running>),
    ShutDown,
}

struct Running {
    encoding: PositionEncoding,
    /// `None` when the server has no worktree, so no document gets diagnostics.
    findings: Option<Findings>,
    /// The open documents, by the URI the client named them with.
    documents: BTreeMap<String, OpenDocument>,
    /// The last failure to read the findings, so that one that repeats is logged once.
    failure: Option<String>,
    /// The quick actions offered: all but Reject when the client cannot be asked its reason.
    actions: Vec<Action>,
    /// The id of the next request the server sends the client.
    next_request_id: u64,
    /// The findings whose rejection waits for a reason, by the id of the request that asked
    /// the client for it; at most [`MAX_AWAITING_REASONS`].
    awaiting_reason: BTreeMap<u64, FindingId>,
}

struct OpenDocument {
    /// The document's path relative to the worktree's root, or `None` outside it.
    path: Option<String>,
    version: i64,
    text: String,
}

impl Server {
    /// A server started in `started_in`, or outside any worktree, that reads Archer's
    /// database at `database` once it exists.
    pub(super) fn new(started_in: Option<Worktree>, database: PathBuf) -> Server {
        Server { started_in, database, session: Session::AwaitingInitialize, held_logs: Vec::new() }
    }

    /// Handles one frame from the client, adding what to send to `outgoing`, and says how the
    /// conversation ended when the frame ended it.
    ///
    /// Until `initialize` is answered, what the server would log is held, and sent after the
    /// answer: some clients drop or refuse anything that comes first.
    pub(super) fn receive(&mut self, frame: Frame, outgoing: &mut Vec<Value>) -> Option<Exit> {
        if !matches!(self.session, Session::AwaitingInitialize) {
            return self.handle(frame, outgoing);
        }
        let mut produced = Vec::new();
        let exit = self.handle(frame, &mut produced);
        let (logs, others): (Vec<Value>, Vec<Value>) =
            produced.into_iter().partition(|message| message["method"] == LOG_MESSAGE);
        outgoing.extend(others);
        let room = MAX_HELD_LOGS.saturating_sub(self.held_logs.len());
        self.held_logs.extend(logs.into_iter().take(room));
        if !matches!(self.session, Session::AwaitingInitialize) {
            outgoing.append(&mut self.held_logs);
        }
        exit
    }

    fn handle(&mut self, frame: Frame, outgoing: &mut Vec<Value>) -> Option<Exit> {
        match frame {
            Frame::Message(body) => return self.answer(&body, outgoing),
            Frame::BadHeader(why) => {
                outgoing.push(log(MessageType::Error, &format!("Skipped a message: {why}.")));
            }
            Frame::TooLong(length) => outgoing.push(log(
                MessageType::Error,
                &format!(
                    "Skipped a message of {length} bytes, longer than the {MAX_CONTENT_LENGTH} \
                     a message may be."
                ),
            )),
        }
        None
    }

    /// Reads the findings again if they changed, and publishes the diagnostics of every open
    /// document again when they did.
    pub(super) fn tick(&mut self, now: Timestamp, outgoing: &mut Vec<Value>) {
        if let Session::Running(running) = &mut self.session {
            running.update(now, outgoing);
        }
    }

    /// How the conversation ended when the client closed its end without `exit`.
    pub(super) fn end_of_input(&self) -> Exit {
        match self.session {
            Session::ShutDown => Exit::AfterShutdown,
            Session::AwaitingInitialize | Session::Running(_) => Exit::WithoutShutdown,
        }
    }

    fn answer(&mut self, body: &[u8], outgoing: &mut Vec<Value>) -> Option<Exit> {
        let value = match decode(body) {
            Ok(value) => value,
            Err(error) => {
                outgoing.push(error_response(None, &error));
                return None;
            }
        };
        match jsonrpc::read_message(value) {
            Ok(Message::Request { id, method, params }) => {
                let response = match self.request(&method, params, outgoing) {
                    Ok(result) => success(&id, result),
                    Err(error) => error_response(Some(&id), &error),
                };
                outgoing.push(response);
            }
            Ok(Message::Notification { method, params }) => {
                return self.notification(&method, params, outgoing);
            }
            Ok(Message::Response { id, result }) => {
                if let Session::Running(running) = &mut self.session {
                    running.answered(id.as_ref(), result.as_ref(), outgoing);
                }
            }
            Err((id, error)) => outgoing.push(error_response(id.as_ref(), &error)),
        }
        None
    }

    fn request(
        &mut self,
        method: &str,
        params: Option<Value>,
        outgoing: &mut Vec<Value>,
    ) -> Result<Value, RpcError> {
        match (&mut self.session, method) {
            (Session::AwaitingInitialize, "initialize") => self.initialize(params, outgoing),
            (Session::AwaitingInitialize, _) => Err(RpcError::new(
                ErrorCode::ServerNotInitialized,
                "the server is not initialized; send initialize first",
            )),
            (Session::Running(_), "initialize") => {
                Err(RpcError::new(ErrorCode::InvalidRequest, "the server is already initialized"))
            }
            (Session::Running(_), "shutdown") => {
                self.session = Session::ShutDown;
                Ok(Value::Null)
            }
            (Session::Running(running), "textDocument/codeAction") => {
                Ok(running.code_actions(request_params(method, params.unwrap_or(Value::Null))?))
            }
            (Session::Running(running), "workspace/executeCommand") => {
                running.execute(request_params(method, params.unwrap_or(Value::Null))?, outgoing)
            }
            (Session::Running(_), method) => Err(RpcError::new(
                ErrorCode::MethodNotFound,
                format!("there is no method `{}`", escape::for_display(method)),
            )),
            (Session::ShutDown, _) => {
                Err(RpcError::new(ErrorCode::InvalidRequest, "the server is shut down; send exit"))
            }
        }
    }

    fn initialize(
        &mut self,
        params: Option<Value>,
        outgoing: &mut Vec<Value>,
    ) -> Result<Value, RpcError> {
        let params: InitializeParams = request_params("initialize", params.unwrap_or(json!({})))?;
        let encoding = PositionEncoding::negotiate(
            params.capabilities.general.position_encodings.as_deref().unwrap_or_default(),
        );
        let worktree = self.started_in.clone().or_else(|| params.root().and_then(worktree_of));
        if worktree.is_none() {
            outgoing.push(log(
                MessageType::Info,
                "Archer was not started in a git worktree, and the client named none, so it \
                 shows no findings. Start it with the worktree as its working directory.",
            ));
        }
        let can_ask = params.capabilities.window.show_message.is_some();
        let actions: Vec<Action> =
            Action::ALL.into_iter().filter(|&action| action != Action::Reject || can_ask).collect();
        let commands: Vec<&str> = actions.iter().map(|action| action.command()).collect();
        let mut running = Running {
            encoding,
            findings: worktree.map(|worktree| Findings::new(worktree, self.database.clone())),
            documents: BTreeMap::new(),
            failure: None,
            actions,
            next_request_id: 1,
            awaiting_reason: BTreeMap::new(),
        };
        running.refresh(Timestamp::now(), outgoing);
        self.session = Session::Running(Box::new(running));
        Ok(json!({
            "capabilities": {
                "positionEncoding": encoding.as_str(),
                "textDocumentSync": { "openClose": true, "change": 1 },
                "codeActionProvider": { "codeActionKinds": [QUICKFIX] },
                "executeCommandProvider": { "commands": commands },
            },
            "serverInfo": { "name": "archer", "version": archer_core::VERSION },
        }))
    }

    /// Handles a notification. Before `initialize` and after `shutdown`, every one but `exit`
    /// is dropped, as the protocol asks; so is one the server does not know, `$/` ones
    /// included.
    fn notification(
        &mut self,
        method: &str,
        params: Option<Value>,
        outgoing: &mut Vec<Value>,
    ) -> Option<Exit> {
        if method == "exit" {
            return Some(self.end_of_input());
        }
        let Session::Running(running) = &mut self.session else {
            return None;
        };
        match method {
            "textDocument/didOpen" => {
                if let Some(DidOpen { text_document }) = parse(method, params, outgoing) {
                    running.open(text_document, outgoing);
                }
            }
            "textDocument/didChange" => {
                if let Some(change) = parse(method, params, outgoing) {
                    running.change(change, outgoing);
                }
            }
            "textDocument/didClose" => {
                if let Some(DidClose { text_document }) = parse(method, params, outgoing) {
                    running.close(&text_document.uri, outgoing);
                }
            }
            _ => {}
        }
        None
    }
}

impl Running {
    /// Reads the findings again if they changed, and publishes the diagnostics of every open
    /// document again when they did.
    fn update(&mut self, now: Timestamp, outgoing: &mut Vec<Value>) {
        if self.refresh(now, outgoing) {
            self.publish_all(outgoing);
        }
    }

    /// Reads the findings again if they changed, and says whether they did. A failure is
    /// logged, once while it repeats.
    fn refresh(&mut self, now: Timestamp, outgoing: &mut Vec<Value>) -> bool {
        let Some(findings) = &mut self.findings else {
            return false;
        };
        match findings.refresh(now) {
            Ok(changed) => {
                self.failure = None;
                changed
            }
            Err(failure) => {
                if self.failure.as_ref() != Some(&failure) {
                    outgoing.push(log(
                        MessageType::Warning,
                        &format!("Could not read Archer's findings: {failure}"),
                    ));
                    self.failure = Some(failure);
                }
                false
            }
        }
    }

    fn open(&mut self, item: TextDocumentItem, outgoing: &mut Vec<Value>) {
        let path =
            self.findings.as_ref().and_then(|findings| relative_path(&item.uri, findings.root()));
        let document = OpenDocument { path, version: item.version, text: item.text };
        self.publish(&item.uri, &document, outgoing);
        self.documents.insert(item.uri, document);
    }

    fn change(&mut self, change: DidChange, outgoing: &mut Vec<Value>) {
        let DidChange { text_document, content_changes } = change;
        let Some(document) = self.documents.get_mut(&text_document.uri) else {
            return;
        };
        let Some(last) = content_changes.into_iter().next_back() else {
            return;
        };
        if last.range.is_some() {
            outgoing.push(log(
                MessageType::Warning,
                "Ignored a change to part of a document; Archer asked for whole documents.",
            ));
            return;
        }
        document.text = last.text;
        document.version = text_document.version;
        if let Some(document) = self.documents.get(&text_document.uri) {
            self.publish(&text_document.uri, document, outgoing);
        }
    }

    fn close(&mut self, uri: &str, outgoing: &mut Vec<Value>) {
        if let Some(OpenDocument { path: Some(_), .. }) = self.documents.remove(uri) {
            outgoing.push(jsonrpc::notification(
                "textDocument/publishDiagnostics",
                json!({ "uri": uri, "diagnostics": [] }),
            ));
        }
    }

    /// The quick actions on each of Archer's diagnostics in `params` whose finding the
    /// document still shows. A request for kinds other than quick fixes gets none, so that an
    /// action is never taken on the editor's own, such as when it fixes all on save.
    fn code_actions(&self, params: CodeActionParams) -> Value {
        let CodeActionParams { text_document, context } = params;
        if context.only.is_some_and(|only| !only.iter().any(|kind| kind == QUICKFIX)) {
            return json!([]);
        }
        let path =
            self.documents.get(&text_document.uri).and_then(|document| document.path.as_deref());
        let (Some(findings), Some(path)) = (&self.findings, path) else {
            return json!([]);
        };
        let offered = context
            .diagnostics
            .iter()
            .filter_map(|diagnostic| {
                let id = diagnostics::finding_of(diagnostic)?;
                findings.on(path).any(|finding| finding.id == id).then_some((id, diagnostic))
            })
            .flat_map(|(id, diagnostic)| {
                self.actions.iter().map(move |action| action.code_action(id, diagnostic))
            })
            .collect();
        Value::Array(offered)
    }

    /// Carries out the quick action `params` names. Reject first checks that the finding is
    /// one of the worktree's, then asks the client for a reason, and is carried out when it
    /// answers.
    fn execute(
        &mut self,
        params: ExecuteCommandParams,
        outgoing: &mut Vec<Value>,
    ) -> Result<Value, RpcError> {
        let ExecuteCommandParams { command, arguments } = params;
        let shown = || escape::for_display(&command).into_owned();
        let action =
            self.actions.iter().copied().find(|action| action.command() == command).ok_or_else(
                || {
                    RpcError::new(
                        ErrorCode::InvalidParams,
                        format!("there is no command `{}`", shown()),
                    )
                },
            )?;
        let id = match arguments.as_deref() {
            Some([argument]) => diagnostics::finding_id(argument),
            _ => None,
        }
        .ok_or_else(|| {
            RpcError::new(
                ErrorCode::InvalidParams,
                format!("`{}` takes one argument, a finding's number", shown()),
            )
        })?;
        let Some(findings) = &self.findings else {
            outgoing.push(show(MessageType::Warning, NO_WORKTREE));
            return Ok(Value::Null);
        };
        let change = match action {
            Action::Reject => {
                match actions::open_for(findings, id) {
                    Ok(_) => self.ask_reason(id, outgoing),
                    Err(refusal) => outgoing.push(show(MessageType::Warning, &refusal)),
                }
                return Ok(Value::Null);
            }
            Action::SnoozeForADay => Change::Snooze(SnoozeLength::DAY),
            Action::SnoozeForAWeek => Change::Snooze(SnoozeLength::WEEK),
            Action::Accept => Change::Verdict(Verdict::Accepted, None),
            Action::MarkFixed => Change::Verdict(Verdict::Fixed, None),
        };
        self.apply(id, change, outgoing);
        Ok(Value::Null)
    }

    /// Asks the client which of [`REJECT_REASONS`] rejects finding `id`.
    fn ask_reason(&mut self, id: FindingId, outgoing: &mut Vec<Value>) {
        let request_id = self.next_request_id;
        self.next_request_id += 1;
        if self.awaiting_reason.len() >= MAX_AWAITING_REASONS {
            self.awaiting_reason.pop_first();
        }
        self.awaiting_reason.insert(request_id, id);
        outgoing.push(jsonrpc::request(
            request_id,
            "window/showMessageRequest",
            json!({
                "type": MessageType::Info as u8,
                "message": format!(
                    "Why reject #{id}? Archer keeps the reason, so that it does not raise the \
                     same finding again."
                ),
                "actions": REJECT_REASONS.map(|title| json!({ "title": title })),
            }),
        ));
    }

    /// Handles the client's answer to a request of the server's. An answer to a request it
    /// did not send, or sent and was answered already, is ignored.
    fn answered(&mut self, id: Option<&Id>, result: Option<&Value>, outgoing: &mut Vec<Value>) {
        let Some(finding) = id.and_then(Id::as_u64).and_then(|id| self.awaiting_reason.remove(&id))
        else {
            return;
        };
        if let Some(reason) = actions::chosen_reason(result) {
            self.apply(finding, Change::Verdict(Verdict::Rejected, Some(reason)), outgoing);
        }
    }

    /// Records `change` on finding `id`, shows why when it was refused, and publishes the
    /// diagnostics again at once if findings changed.
    fn apply(&mut self, id: FindingId, change: Change, outgoing: &mut Vec<Value>) {
        let Some(findings) = &self.findings else {
            return;
        };
        let now = Timestamp::now();
        if let Err(refusal) = actions::apply(findings, id, change, now) {
            outgoing.push(show(MessageType::Warning, &refusal));
        }
        self.update(now, outgoing);
    }

    fn publish_all(&self, outgoing: &mut Vec<Value>) {
        for (uri, document) in &self.documents {
            self.publish(uri, document, outgoing);
        }
    }

    /// Publishes the diagnostics of `document`, unless it is outside the worktree.
    fn publish(&self, uri: &str, document: &OpenDocument, outgoing: &mut Vec<Value>) {
        let (Some(findings), Some(path)) = (&self.findings, &document.path) else {
            return;
        };
        let diagnostics =
            Document::new(&document.text).diagnostics(findings.on(path), self.encoding);
        outgoing.push(jsonrpc::notification(
            "textDocument/publishDiagnostics",
            json!({ "uri": uri, "version": document.version, "diagnostics": diagnostics }),
        ));
    }
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct InitializeParams {
    capabilities: ClientCapabilities,
    root_uri: Option<String>,
    workspace_folders: Option<Vec<WorkspaceFolder>>,
}

impl InitializeParams {
    /// The folder the client works in: its root URI, or else its first workspace folder.
    fn root(&self) -> Option<&str> {
        self.root_uri
            .as_deref()
            .or_else(|| self.workspace_folders.as_ref()?.first().map(|folder| folder.uri.as_str()))
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ClientCapabilities {
    general: GeneralCapabilities,
    window: WindowCapabilities,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct WindowCapabilities {
    /// Present when the client can show a message with actions to choose from.
    show_message: Option<Value>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct GeneralCapabilities {
    position_encodings: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct WorkspaceFolder {
    uri: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DidOpen {
    text_document: TextDocumentItem,
}

#[derive(Deserialize)]
struct TextDocumentItem {
    uri: String,
    version: i64,
    text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DidChange {
    text_document: VersionedTextDocument,
    content_changes: Vec<ContentChange>,
}

#[derive(Deserialize)]
struct VersionedTextDocument {
    uri: String,
    version: i64,
}

#[derive(Deserialize)]
struct ContentChange {
    text: String,
    range: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DidClose {
    text_document: TextDocument,
}

#[derive(Deserialize)]
struct TextDocument {
    uri: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodeActionParams {
    text_document: TextDocument,
    context: CodeActionContext,
}

#[derive(Deserialize)]
struct CodeActionContext {
    diagnostics: Vec<Value>,
    only: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct ExecuteCommandParams {
    command: String,
    arguments: Option<Vec<Value>>,
}

fn decode(body: &[u8]) -> Result<Value, RpcError> {
    let text = std::str::from_utf8(body)
        .map_err(|_| RpcError::new(ErrorCode::Parse, "the message is not valid UTF-8"))?;
    serde_json::from_str(text).map_err(|error| {
        RpcError::new(ErrorCode::Parse, format!("the message is not JSON: {error}"))
    })
}

/// A request's `params` as `T`, or an invalid params error when they are not one.
fn request_params<T: DeserializeOwned>(method: &str, params: Value) -> Result<T, RpcError> {
    serde_json::from_value(params).map_err(|error| {
        RpcError::new(
            ErrorCode::InvalidParams,
            format!("{method}'s params are not valid: {}", escape::for_display(&error.to_string())),
        )
    })
}

/// A notification's `params` as `T`, or `None`, logged, when they are not one.
fn parse<T: DeserializeOwned>(
    method: &str,
    params: Option<Value>,
    outgoing: &mut Vec<Value>,
) -> Option<T> {
    match serde_json::from_value(params.unwrap_or(Value::Null)) {
        Ok(parsed) => Some(parsed),
        Err(error) => {
            outgoing.push(log(
                MessageType::Warning,
                &format!(
                    "Ignored {method}, whose params are not valid: {}",
                    escape::for_display(&error.to_string())
                ),
            ));
            None
        }
    }
}

fn log(kind: MessageType, message: &str) -> Value {
    jsonrpc::notification(LOG_MESSAGE, json!({ "type": kind as u8, "message": message }))
}

/// A message the client shows the user, rather than logs.
fn show(kind: MessageType, message: &str) -> Value {
    jsonrpc::notification("window/showMessage", json!({ "type": kind as u8, "message": message }))
}

/// The worktree that holds the folder `uri` names, if it names one in a worktree.
fn worktree_of(uri: &str) -> Option<Worktree> {
    Repo::discover(&file_path(uri)?).ok().map(|repo| Worktree::of(&repo))
}

/// The path of the document `uri` names relative to `root`, joined by `/` as findings name
/// paths, or `None` when it is not a file inside `root`.
fn relative_path(uri: &str, root: &Path) -> Option<String> {
    let path = resolved(&file_path(uri)?);
    let parts = path
        .strip_prefix(root)
        .ok()?
        .components()
        .map(|component| match component {
            Component::Normal(part) => part.to_str(),
            _ => None,
        })
        .collect::<Option<Vec<&str>>>()?;
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// `path` with its links resolved, as the worktree's root is. A document not saved yet has
/// only its folder resolved.
fn resolved(path: &Path) -> PathBuf {
    if let Ok(canonical) = fs::canonicalize(path) {
        return canonical;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => {
            fs::canonicalize(parent).map_or_else(|_| path.to_path_buf(), |parent| parent.join(name))
        }
        _ => path.to_path_buf(),
    }
}

/// The path a `file:` URI names, or `None` for another URI, a host other than this machine,
/// or a malformed escape.
pub(super) fn file_path(uri: &str) -> Option<PathBuf> {
    const SCHEME: &str = "file://";
    let rest = uri.get(SCHEME.len()..).filter(|_| {
        uri.get(..SCHEME.len()).is_some_and(|scheme| scheme.eq_ignore_ascii_case(SCHEME))
    })?;
    let path = rest.strip_prefix("localhost").unwrap_or(rest);
    let path = path.split(['?', '#']).next()?;
    if !path.starts_with('/') {
        return None;
    }
    let bytes = percent_decoded(path)?;
    if bytes.contains(&0) {
        return None;
    }
    Some(PathBuf::from(OsString::from_vec(bytes)))
}

pub(super) fn percent_decoded(text: &str) -> Option<Vec<u8>> {
    let mut decoded = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = hex_digit(bytes.next()?)?;
            let low = hex_digit(bytes.next()?)?;
            decoded.push(high << 4 | low);
        } else {
            decoded.push(byte);
        }
    }
    Some(decoded)
}

fn hex_digit(byte: u8) -> Option<u8> {
    char::from(byte).to_digit(16).and_then(|digit| u8::try_from(digit).ok())
}

#[cfg(test)]
mod tests;
