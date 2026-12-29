//! Taking over the terminal and giving it back. Raw mode and the alternate screen are
//! entered through a [`Guard`], which leaves both when it is dropped, whether the screen
//! quits, fails or unwinds from a panic, and a panic hook leaves them before the panic's
//! message is printed, so that the message is shown and the terminal stays usable. Only the
//! thread that entered the screen restores it. The
//! signals that would otherwise kill the process in raw mode are caught by [`StopSignals`],
//! so that the screen quits through the same path as `q`.
//!
//! The terminal is read on a thread of its own, which sends what it reads over a channel
//! that [`wait`] watches along with the stop signals. Crossterm's read never returns once
//! the terminal has closed, so a screen that waited in it would never notice the hangup.

use std::ffi::c_int;
use std::io::{self, IsTerminal, Write};
use std::mem::ManuallyDrop;
use std::panic::{self, PanicHookInfo};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use crossterm::cursor::Show;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::Backend;
use rustix::process::getpgrp;
use rustix::termios::tcgetpgrp;
use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};

use super::screen::Key;

/// The signals that stop the screen: a request to end, its terminal closing, and requests to
/// interrupt or quit sent by another process. Raw mode turns the keyboard's signals off, so
/// Ctrl-C arrives as a key instead.
const STOP_SIGNALS: [c_int; 4] = [SIGTERM, SIGHUP, SIGINT, SIGQUIT];

/// How long a stop signal may wait to be noticed.
const SIGNAL_CHECK_EVERY: Duration = Duration::from_millis(100);

/// How long a failure of the terminal waits for the hangup signal that may explain it.
const HANGUP_GRACE: Duration = Duration::from_millis(200);

/// The terminal in raw mode on the alternate screen, until dropped.
pub(crate) struct Guard {
    /// Dropped after the terminal is restored, which puts the previous panic hook back.
    _panic_hook: RestoringPanicHook,
}

impl Guard {
    /// Puts the terminal in raw mode on the alternate screen.
    ///
    /// # Errors
    ///
    /// Fails if the terminal refuses either; it is then left as it was.
    pub(crate) fn enter() -> io::Result<Guard> {
        let guard = Guard { _panic_hook: RestoringPanicHook::install(restore) };
        enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen)?;
        Ok(guard)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        restore();
    }
}

type PanicHook = dyn Fn(&PanicHookInfo<'_>) + Send + Sync;

/// A panic hook that runs `restore` and then the hook it replaced, until dropped.
///
/// Only the thread that installed it restores the terminal. Another thread could not: the
/// installing thread holds standard output's lock for the whole run, so writing to it would
/// block the panicking thread forever, holding the panic hook's lock. That thread's panic is
/// only reported, and the installing thread restores the terminal when it learns of it.
struct RestoringPanicHook {
    previous: Arc<PanicHook>,
}

impl RestoringPanicHook {
    fn install(restore: fn()) -> RestoringPanicHook {
        let previous: Arc<PanicHook> = Arc::from(panic::take_hook());
        let chained = Arc::clone(&previous);
        let installer = thread::current().id();
        panic::set_hook(Box::new(move |info| {
            if thread::current().id() == installer {
                restore();
            }
            chained(info);
        }));
        RestoringPanicHook { previous }
    }
}

impl Drop for RestoringPanicHook {
    /// Puts the previous hook back, unless this thread is panicking: the hook cannot be
    /// changed then, and trying would abort the process. It stays until the process exits.
    fn drop(&mut self) {
        if thread::panicking() {
            return;
        }
        let previous = Arc::clone(&self.previous);
        panic::set_hook(Box::new(move |info| previous(info)));
    }
}

/// Catches the [`STOP_SIGNALS`] from when it is registered until the process exits, and
/// remembers the last one received.
pub(crate) struct StopSignals {
    received: Arc<AtomicUsize>,
}

impl StopSignals {
    /// Catches the stop signals instead of letting them kill the process. They stay caught
    /// once the screen is gone, since uncatching one would make the process ignore it; the
    /// process exits right after.
    ///
    /// # Errors
    ///
    /// Fails if a signal's handler cannot be installed.
    pub(crate) fn register() -> io::Result<StopSignals> {
        let received = Arc::new(AtomicUsize::new(0));
        for signal in STOP_SIGNALS {
            let number = usize::try_from(signal).map_err(io::Error::other)?;
            signal_hook::flag::register_usize(signal, Arc::clone(&received), number)?;
        }
        Ok(StopSignals { received })
    }

    /// The stop signal received, if one was.
    pub(crate) fn received(&self) -> Option<c_int> {
        match self.received.load(Ordering::Relaxed) {
            0 => None,
            number => c_int::try_from(number).ok(),
        }
    }

    /// The stop signal received, or one that arrives within [`HANGUP_GRACE`]. A terminal
    /// that hangs up sends SIGHUP and fails every read and write, in either order, so a
    /// screen whose terminal failed asks this before it reports the failure.
    pub(crate) fn received_soon(&self) -> Option<c_int> {
        let deadline = Instant::now() + HANGUP_GRACE;
        loop {
            if let Some(signal) = self.received() {
                return Some(signal);
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(HANGUP_GRACE / 20);
        }
    }
}

/// `terminal`, which is never dropped: ratatui's drop shows the cursor and prints a failure
/// with `eprintln!`, which panics once a hangup has closed the terminal. The [`Guard`]
/// restores the terminal instead, and the process exits soon after.
pub(crate) fn never_dropped<B: Backend>(terminal: Terminal<B>) -> ManuallyDrop<Terminal<B>> {
    ManuallyDrop::new(terminal)
}

/// How a command that has a screen shows what it has: `archer`, the engine, and `archer ui`.
#[derive(Debug, PartialEq)]
pub(crate) enum Shown {
    Screen,
    Lines,
}

/// Where the command runs, as far as showing a screen goes.
pub(crate) struct Attached {
    pub(crate) stdin: bool,
    pub(crate) stdout: bool,
    /// The process is in the terminal's foreground process group. In the background, as with
    /// `archer &`, taking the terminal over would stop it with SIGTTOU.
    pub(crate) foreground: bool,
}

impl Attached {
    pub(crate) fn now() -> Attached {
        let stdin = io::stdin();
        Attached {
            foreground: tcgetpgrp(&stdin).is_ok_and(|group| group == getpgrp()),
            stdin: stdin.is_terminal(),
            stdout: io::stdout().is_terminal(),
        }
    }
}

/// The screen in the foreground of a terminal, unless `--json` or `--plain` asks for lines;
/// lines anywhere else.
pub(crate) fn shown(attached: &Attached, json: bool, plain: bool) -> Shown {
    let Attached { stdin, stdout, foreground } = *attached;
    if stdin && stdout && foreground && !json && !plain { Shown::Screen } else { Shown::Lines }
}

/// Reads the terminal on a thread of its own and sends each event, or the error that ends
/// the reading, to `sender` as `wrap` makes it. The thread ends with the process, or once
/// nothing receives what it sends.
///
/// # Errors
///
/// Fails if the thread cannot be started.
pub(crate) fn read_on_a_thread<T: Send + 'static>(
    sender: Sender<T>,
    wrap: fn(io::Result<Event>) -> T,
) -> io::Result<()> {
    spawn_reader(event::read, sender, wrap)
}

fn spawn_reader<T: Send + 'static>(
    mut read: impl FnMut() -> io::Result<Event> + Send + 'static,
    sender: Sender<T>,
    wrap: fn(io::Result<Event>) -> T,
) -> io::Result<()> {
    thread::Builder::new().name("archer-terminal".to_owned()).spawn(move || {
        loop {
            let read = read();
            let failed = read.is_err();
            if sender.send(wrap(read)).is_err() || failed {
                return;
            }
        }
    })?;
    Ok(())
}

/// What waiting for input came to.
#[derive(Debug, PartialEq)]
pub(crate) enum Waited<T> {
    Input(T),
    /// This stop signal was received.
    Stopped(c_int),
    /// The deadline passed with no input.
    TimedOut,
    /// Nothing is left to send input.
    Closed,
}

/// Waits for the next input until `deadline`, checking for a stop signal first and at least
/// every [`SIGNAL_CHECK_EVERY`].
pub(crate) fn wait<T>(inputs: &Receiver<T>, signals: &StopSignals, deadline: Instant) -> Waited<T> {
    loop {
        if let Some(signal) = signals.received() {
            return Waited::Stopped(signal);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Waited::TimedOut;
        }
        match inputs.recv_timeout(left.min(SIGNAL_CHECK_EVERY)) {
            Ok(input) => return Waited::Input(input),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Waited::Closed,
        }
    }
}

/// Leaves the alternate screen and raw mode, and shows the cursor. Each step is tried even
/// if one before it failed, and a failure is dropped: this runs while quitting, failing or
/// panicking, with nowhere better to report it, and leaving a mode the terminal is not in
/// is harmless.
fn restore() {
    let mut stdout = io::stdout();
    let _ = execute!(stdout, LeaveAlternateScreen, Show);
    let _ = disable_raw_mode();
    let _ = stdout.flush();
}

/// The [`Key`] a key press means, if the screen responds to it.
pub(crate) fn key(event: KeyEvent) -> Option<Key> {
    if event.kind == KeyEventKind::Release {
        return None;
    }
    if event.modifiers.contains(KeyModifiers::CONTROL) {
        return (event.code == KeyCode::Char('c')).then_some(Key::Interrupt);
    }
    match event.code {
        KeyCode::Up => Some(Key::Up),
        KeyCode::Down => Some(Key::Down),
        KeyCode::Enter => Some(Key::Enter),
        KeyCode::Esc => Some(Key::Esc),
        KeyCode::Backspace => Some(Key::Backspace),
        KeyCode::Tab => Some(Key::Tab),
        KeyCode::PageUp => Some(Key::PageUp),
        KeyCode::PageDown => Some(Key::PageDown),
        KeyCode::Home => Some(Key::Home),
        KeyCode::End => Some(Key::End),
        KeyCode::Char(typed) => Some(Key::Char(typed)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::panic;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, MutexGuard, mpsc};
    use std::thread;
    use std::time::{Duration, Instant};

    use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
    use signal_hook::consts::SIGHUP;

    use super::{
        Attached, RestoringPanicHook, Shown, StopSignals, Waited, key, shown, spawn_reader, wait,
    };
    use crate::command::ui::screen::Key;

    fn no_signal_yet() -> (StopSignals, Arc<AtomicUsize>) {
        let received = Arc::new(AtomicUsize::new(0));
        (StopSignals { received: Arc::clone(&received) }, received)
    }

    #[test]
    fn a_hangup_ends_the_wait_while_the_terminal_read_never_returns() {
        let (sender, inputs) = mpsc::channel();
        spawn_reader(
            || loop {
                thread::park();
            },
            sender,
            |read: io::Result<Event>| read.map_err(|error| error.kind()),
        )
        .unwrap();
        let (signals, received) = no_signal_yet();
        let raiser = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            received.store(SIGHUP.try_into().unwrap(), Ordering::Relaxed);
        });

        let started = Instant::now();
        let waited = wait(&inputs, &signals, started + Duration::from_secs(30));

        assert_eq!(waited, Waited::Stopped(SIGHUP));
        assert!(started.elapsed() < Duration::from_secs(5));
        raiser.join().unwrap();
    }

    #[test]
    fn a_failed_terminal_waits_briefly_for_the_hangup_that_explains_it() {
        let (signals, received) = no_signal_yet();
        assert_eq!(signals.received_soon(), None);

        let raiser = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            received.store(SIGHUP.try_into().unwrap(), Ordering::Relaxed);
        });
        assert_eq!(signals.received_soon(), Some(SIGHUP));
        raiser.join().unwrap();
    }

    #[test]
    fn events_arrive_in_order_and_a_failed_read_is_the_last() {
        let mut reads = vec![
            Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
            Ok(Event::FocusGained),
            Ok(Event::Resize(80, 24)),
        ];
        let (sender, inputs) = mpsc::channel();
        spawn_reader(
            move || reads.pop().unwrap_or(Ok(Event::FocusLost)),
            sender,
            |read: io::Result<Event>| read.map_err(|error| error.kind()),
        )
        .unwrap();
        let (signals, _) = no_signal_yet();
        let deadline = Instant::now() + Duration::from_secs(30);

        assert_eq!(wait(&inputs, &signals, deadline), Waited::Input(Ok(Event::Resize(80, 24))));
        assert_eq!(wait(&inputs, &signals, deadline), Waited::Input(Ok(Event::FocusGained)));
        assert_eq!(
            wait(&inputs, &signals, deadline),
            Waited::Input(Err(io::ErrorKind::UnexpectedEof))
        );
        assert_eq!(wait(&inputs, &signals, deadline), Waited::Closed);
    }

    #[test]
    fn a_wait_with_no_input_ends_at_its_deadline() {
        let (_sender, inputs) = mpsc::channel::<()>();
        let (signals, _) = no_signal_yet();

        assert_eq!(wait(&inputs, &signals, Instant::now()), Waited::TimedOut);
        assert_eq!(
            wait(&inputs, &signals, Instant::now() + Duration::from_millis(30)),
            Waited::TimedOut
        );
    }

    const FOREGROUND_TERMINAL: Attached = Attached { stdin: true, stdout: true, foreground: true };

    #[test]
    fn the_screen_is_shown_only_in_the_foreground_of_a_terminal_when_no_lines_are_asked_for() {
        assert_eq!(shown(&FOREGROUND_TERMINAL, false, false), Shown::Screen);

        for attached in [
            Attached { stdin: false, ..FOREGROUND_TERMINAL },
            Attached { stdout: false, ..FOREGROUND_TERMINAL },
            Attached { foreground: false, ..FOREGROUND_TERMINAL },
        ] {
            assert_eq!(shown(&attached, false, false), Shown::Lines);
        }
        assert_eq!(shown(&FOREGROUND_TERMINAL, true, false), Shown::Lines);
        assert_eq!(shown(&FOREGROUND_TERMINAL, false, true), Shown::Lines);
    }

    #[test]
    fn archer_ui_in_the_background_prints_lines() {
        let background = Attached { foreground: false, ..FOREGROUND_TERMINAL };

        assert_eq!(shown(&background, false, false), Shown::Lines);
    }

    /// Held by each test that changes the process's panic hook, one at a time.
    static HOOK: Mutex<()> = Mutex::new(());

    /// What ran on a panic, in order.
    static RAN: Mutex<Vec<&str>> = Mutex::new(Vec::new());

    fn ran(what: &'static str) {
        RAN.lock().unwrap().push(what);
    }

    fn changing_the_hook() -> MutexGuard<'static, ()> {
        let held = HOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        RAN.lock().unwrap().clear();
        held
    }

    #[test]
    fn a_hook_dropped_while_its_thread_panics_stays_and_the_panic_unwinds_without_aborting() {
        let _held = changing_the_hook();
        let original = panic::take_hook();
        panic::set_hook(Box::new(|_| ran("previous hook")));

        let unwound = panic::catch_unwind(|| {
            let _hook = RestoringPanicHook::install(|| ran("restore"));
            panic!("while the screen is up");
        });
        assert!(unwound.is_err());
        assert!(panic::catch_unwind(|| panic!("after the screen")).is_err());

        panic::set_hook(original);
        assert_eq!(*RAN.lock().unwrap(), ["restore", "previous hook", "restore", "previous hook"]);
    }

    #[test]
    fn a_panic_on_another_thread_is_reported_and_leaves_the_terminal_to_the_installing_one() {
        let _held = changing_the_hook();
        let original = panic::take_hook();
        panic::set_hook(Box::new(|_| ran("previous hook")));

        let hook = RestoringPanicHook::install(|| ran("restore"));
        assert!(thread::spawn(|| panic!("on the engine's thread")).join().is_err());
        assert!(panic::catch_unwind(|| panic!("on the screen's thread")).is_err());
        drop(hook);

        panic::set_hook(original);
        assert_eq!(*RAN.lock().unwrap(), ["previous hook", "restore", "previous hook"]);
    }

    #[test]
    fn a_panic_restores_the_terminal_before_the_previous_hook_reports_it_until_dropped() {
        let _held = changing_the_hook();
        let original = panic::take_hook();
        panic::set_hook(Box::new(|_| ran("previous hook")));

        let hook = RestoringPanicHook::install(|| ran("restore"));
        assert!(panic::catch_unwind(|| panic!("in a dependency")).is_err());
        drop(hook);
        assert!(panic::catch_unwind(|| panic!("after the screen")).is_err());

        panic::set_hook(original);
        assert_eq!(*RAN.lock().unwrap(), ["restore", "previous hook", "previous hook"]);
    }

    fn press(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn ctrl_c_interrupts_and_other_control_keys_mean_nothing() {
        assert_eq!(key(press(KeyCode::Char('c'), KeyModifiers::CONTROL)), Some(Key::Interrupt));
        assert_eq!(key(press(KeyCode::Char('a'), KeyModifiers::CONTROL)), None);
    }

    #[test]
    fn a_shifted_letter_is_its_capital_and_a_release_is_ignored() {
        assert_eq!(key(press(KeyCode::Char('S'), KeyModifiers::SHIFT)), Some(Key::Char('S')));
        let mut release = press(KeyCode::Char('q'), KeyModifiers::NONE);
        release.kind = KeyEventKind::Release;
        assert_eq!(key(release), None);
    }

    #[test]
    fn the_keys_that_type_nothing_are_read() {
        for (code, expected) in [
            (KeyCode::Up, Key::Up),
            (KeyCode::Down, Key::Down),
            (KeyCode::Enter, Key::Enter),
            (KeyCode::Esc, Key::Esc),
            (KeyCode::Backspace, Key::Backspace),
            (KeyCode::Tab, Key::Tab),
            (KeyCode::PageUp, Key::PageUp),
            (KeyCode::PageDown, Key::PageDown),
            (KeyCode::Home, Key::Home),
            (KeyCode::End, Key::End),
        ] {
            assert_eq!(key(press(code, KeyModifiers::NONE)), Some(expected));
        }
        assert_eq!(key(press(KeyCode::F(1), KeyModifiers::NONE)), None);
    }
}
