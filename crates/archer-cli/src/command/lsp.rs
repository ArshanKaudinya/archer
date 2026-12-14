//! `archer lsp`: a language server on stdin and stdout that shows this worktree's findings as
//! diagnostics in the documents an editor has open, keeps them current while findings
//! change, and offers quick actions that record your verdict on them.

mod actions;
mod diagnostics;
mod findings;
mod framing;
mod server;

use std::io::{self, Write};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use archer_core::paths::Paths;
use archer_core::time::Timestamp;

use self::findings::Worktree;
use self::framing::Frame;
use self::server::{Exit, Server};
use super::current_repo;
use crate::jsonrpc::{self, Framing};
use crate::output::{Failure, Message, Output};

/// How often the server checks whether findings changed, such as by a review or a verdict.
const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// How many frames read from stdin may wait for the server before reading pauses.
const PENDING_FRAMES: usize = 2;

/// Arguments of `archer lsp`.
#[derive(Debug, Clone, Copy, clap::Args)]
pub(crate) struct Args {}

/// What the thread that reads stdin hands the server.
enum Incoming {
    Frame(Frame),
    End,
    Failed(io::Error),
}

pub(crate) fn run(_args: Args, out: &mut Output) -> Result<(), Failure> {
    let started_in = current_repo()?.map(|repo| Worktree::of(&repo));
    let database = Paths::from_env()?.database();
    let incoming = read_stdin_on_a_thread()?;
    let mut server = Server::new(started_in, database);
    match serve(&incoming, out.protocol_stream(), &mut server)? {
        Exit::AfterShutdown => Ok(()),
        Exit::WithoutShutdown => Err(Box::new(Message(
            "the client ended the session without asking the server to shut down first".to_owned(),
        ))),
    }
}

/// Reads frames from stdin on a thread of its own, so that the server can wait for the next
/// one and still check for changed findings on time.
fn read_stdin_on_a_thread() -> Result<Receiver<Incoming>, Failure> {
    let (sender, receiver) = mpsc::sync_channel(PENDING_FRAMES);
    thread::Builder::new()
        .name("archer-lsp-stdin".to_owned())
        .spawn(move || {
            let mut input = io::stdin().lock();
            loop {
                let incoming = match framing::read_frame(&mut input) {
                    Ok(Some(frame)) => Incoming::Frame(frame),
                    Ok(None) => Incoming::End,
                    Err(error) => Incoming::Failed(error),
                };
                let last = !matches!(incoming, Incoming::Frame(_));
                if sender.send(incoming).is_err() || last {
                    return;
                }
            }
        })
        .map_err(|error| Message(format!("could not start a thread to read stdin: {error}")))?;
    Ok(receiver)
}

/// Hands `server` each frame from `incoming` and checks for changed findings every
/// [`POLL_INTERVAL`], writing what it sends to `output`, until the conversation ends.
fn serve(
    incoming: &Receiver<Incoming>,
    output: &mut impl Write,
    server: &mut Server,
) -> Result<Exit, Failure> {
    let mut outgoing = Vec::new();
    let mut next_poll = Instant::now() + POLL_INTERVAL;
    loop {
        let wait = next_poll.saturating_duration_since(Instant::now());
        let exit = match incoming.recv_timeout(wait) {
            Ok(Incoming::Frame(frame)) => server.receive(frame, &mut outgoing),
            Ok(Incoming::End) | Err(RecvTimeoutError::Disconnected) => Some(server.end_of_input()),
            Ok(Incoming::Failed(error)) => {
                return Err(Box::new(Message(format!(
                    "could not read the client's messages on stdin: {error}"
                ))));
            }
            Err(RecvTimeoutError::Timeout) => None,
        };
        if exit.is_none() && Instant::now() >= next_poll {
            server.tick(Timestamp::now(), &mut outgoing);
            next_poll = Instant::now() + POLL_INTERVAL;
        }
        for message in outgoing.drain(..) {
            // Not an `io::Error`: a closed stdout ends other commands quietly, but the protocol
            // counts a client that went away before `shutdown` as a failure.
            jsonrpc::write(output, Framing::ContentLength, &message).map_err(|error| {
                Message(format!("could not write to the client on stdout: {error}"))
            })?;
        }
        if let Some(exit) = exit {
            return Ok(exit);
        }
    }
}
