//! Taking over the terminal and giving it back. Raw mode and the alternate screen are
//! entered through a [`Guard`], which leaves both when it is dropped, whether the screen
//! quits, fails or unwinds from a panic, and a panic hook leaves them before the panic's
//! message is printed, so that the message is shown and the terminal stays usable. The
//! signals that would otherwise kill the process in raw mode are caught by [`StopSignals`],
//! so that the screen quits through the same path as `q`.

use std::ffi::c_int;
use std::io::{self, Write};
use std::panic::{self, PanicHookInfo};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crossterm::cursor::Show;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};

use super::screen::Key;

/// The signals that stop the screen: a request to end, its terminal closing, and requests to
/// interrupt or quit sent by another process. Raw mode turns the keyboard's signals off, so
/// Ctrl-C arrives as a key instead.
const STOP_SIGNALS: [c_int; 4] = [SIGTERM, SIGHUP, SIGINT, SIGQUIT];

/// The terminal in raw mode on the alternate screen, until dropped.
pub(super) struct Guard {
    /// Dropped after the terminal is restored, which puts the previous panic hook back.
    _panic_hook: RestoringPanicHook,
}

impl Guard {
    /// Puts the terminal in raw mode on the alternate screen.
    ///
    /// # Errors
    ///
    /// Fails if the terminal refuses either; it is then left as it was.
    pub(super) fn enter() -> io::Result<Guard> {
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
struct RestoringPanicHook {
    previous: Arc<PanicHook>,
}

impl RestoringPanicHook {
    fn install(restore: fn()) -> RestoringPanicHook {
        let previous: Arc<PanicHook> = Arc::from(panic::take_hook());
        let chained = Arc::clone(&previous);
        panic::set_hook(Box::new(move |info| {
            restore();
            chained(info);
        }));
        RestoringPanicHook { previous }
    }
}

impl Drop for RestoringPanicHook {
    fn drop(&mut self) {
        let previous = Arc::clone(&self.previous);
        panic::set_hook(Box::new(move |info| previous(info)));
    }
}

/// Catches the [`STOP_SIGNALS`] from when it is registered until the process exits, and
/// remembers the last one received.
pub(super) struct StopSignals {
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
    pub(super) fn register() -> io::Result<StopSignals> {
        let received = Arc::new(AtomicUsize::new(0));
        for signal in STOP_SIGNALS {
            let number = usize::try_from(signal).map_err(io::Error::other)?;
            signal_hook::flag::register_usize(signal, Arc::clone(&received), number)?;
        }
        Ok(StopSignals { received })
    }

    /// The stop signal received, if one was.
    pub(super) fn received(&self) -> Option<c_int> {
        match self.received.load(Ordering::Relaxed) {
            0 => None,
            number => c_int::try_from(number).ok(),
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
pub(super) fn key(event: KeyEvent) -> Option<Key> {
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
        KeyCode::Char(typed) => Some(Key::Char(typed)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::panic;
    use std::sync::Mutex;

    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

    use super::{RestoringPanicHook, key};
    use crate::command::ui::screen::Key;

    /// What ran on a panic, in order.
    static RAN: Mutex<Vec<&str>> = Mutex::new(Vec::new());

    fn ran(what: &'static str) {
        RAN.lock().unwrap().push(what);
    }

    #[test]
    fn a_panic_restores_the_terminal_before_the_previous_hook_reports_it_until_dropped() {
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
    fn arrows_enter_esc_and_backspace_are_read() {
        for (code, expected) in [
            (KeyCode::Up, Key::Up),
            (KeyCode::Down, Key::Down),
            (KeyCode::Enter, Key::Enter),
            (KeyCode::Esc, Key::Esc),
            (KeyCode::Backspace, Key::Backspace),
        ] {
            assert_eq!(key(press(code, KeyModifiers::NONE)), Some(expected));
        }
        assert_eq!(key(press(KeyCode::F(1), KeyModifiers::NONE)), None);
    }
}
