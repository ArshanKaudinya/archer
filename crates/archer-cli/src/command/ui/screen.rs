//! What the screen shows and how a key changes it. Nothing here reads the database or the
//! terminal: a key turns one [`Screen`] into the next, and into the [`Effect`] the caller
//! carries out, so that every key can be tested without either.

use archer_core::finding::{Finding, FindingId, Verdict};
use archer_core::time::Timestamp;

use crate::command::snooze::SnoozeLength;

/// A key the screen responds to, read from the terminal by the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Key {
    Up,
    Down,
    Enter,
    Esc,
    Backspace,
    Tab,
    Char(char),
    /// Ctrl-C, which quits whatever the screen is doing.
    Interrupt,
}

/// What the screen is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Listing the findings, one of them selected.
    List,
    /// Showing finding `id` in full, from row `scroll`.
    Detail { id: FindingId, scroll: u16 },
    /// Asking why finding `id` is rejected, with what has been typed so far.
    Reason { id: FindingId, input: String },
}

/// A request a key makes of the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Effect {
    Quit,
    Change(Change),
}

/// A change to a finding, recorded as your verdict or snooze.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Change {
    Verdict { id: FindingId, verdict: Verdict, reason: Option<String> },
    Snooze { id: FindingId, length: SnoozeLength },
}

/// Everything the screen shows.
#[derive(Debug, Clone)]
pub(crate) struct Screen {
    findings: Vec<Finding>,
    /// When `findings` were read, which decides whether a snooze shows as ended.
    read_at: Timestamp,
    selected: usize,
    mode: Mode,
    /// The outcome of the last change, or why the findings could not be read again.
    status: Option<String>,
    /// The finding you just asked to change, until the findings are read again, so that its
    /// leaving the list is known to be your doing.
    changing: Option<FindingId>,
    /// The finding that was selected when it was resolved elsewhere, which moved the selection
    /// to another. The next action key was meant for it, so that key acts on nothing, unless
    /// you move first.
    resolved_elsewhere: Option<FindingId>,
    /// Whether the page that lists the keys covers the screen, until the next key.
    help: bool,
    /// The furthest a finding shown in full can scroll at the terminal's current size.
    scroll_limit: u16,
}

impl Screen {
    /// A list of `findings`, read at `read_at`, with the first selected.
    pub(crate) fn new(findings: Vec<Finding>, read_at: Timestamp) -> Screen {
        Screen {
            findings,
            read_at,
            selected: 0,
            mode: Mode::List,
            status: None,
            changing: None,
            resolved_elsewhere: None,
            help: false,
            scroll_limit: 0,
        }
    }

    pub(crate) fn findings(&self) -> &[Finding] {
        &self.findings
    }

    pub(crate) fn read_at(&self) -> Timestamp {
        self.read_at
    }

    /// The selected row, when there is one.
    pub(crate) fn selected(&self) -> Option<usize> {
        (!self.findings.is_empty()).then_some(self.selected)
    }

    pub(crate) fn mode(&self) -> &Mode {
        &self.mode
    }

    /// What the status line says: the outcome of the last change, or else that the selection
    /// moved because its finding was resolved elsewhere.
    pub(crate) fn status(&self) -> Option<String> {
        self.status.clone().or_else(|| {
            let gone = self.resolved_elsewhere?;
            Some(match self.selected_id() {
                Some(id) => format!("#{gone} was resolved elsewhere. Now on #{id}."),
                None => format!("#{gone} was resolved elsewhere."),
            })
        })
    }

    pub(crate) fn shows_help(&self) -> bool {
        self.help
    }

    fn selected_id(&self) -> Option<FindingId> {
        self.findings.get(self.selected).map(|finding| finding.id)
    }

    /// The finding `id`, if it is still listed.
    pub(crate) fn finding(&self, id: FindingId) -> Option<&Finding> {
        self.findings.iter().find(|finding| finding.id == id)
    }

    /// The finding to draw in full: the one shown alone, or else, where the list has room
    /// beside it, the one a key would act on.
    pub(crate) fn in_full(&self, beside_the_list: bool) -> Option<&Finding> {
        match self.mode {
            Mode::Detail { id, .. } => self.finding(id),
            Mode::Reason { id, .. } if beside_the_list => self.finding(id),
            Mode::List if beside_the_list => self.findings.get(self.selected),
            Mode::List | Mode::Reason { .. } => None,
        }
    }

    /// The screen after `key`, and what the caller must do for it. Any key but Tab, which
    /// means nothing here, clears the status line, which says what the key before it did. The
    /// help page takes the key that closes it.
    pub(crate) fn on_key(mut self, key: Key) -> (Screen, Option<Effect>) {
        if key == Key::Interrupt {
            return (self, Some(Effect::Quit));
        }
        if std::mem::take(&mut self.help) || key == Key::Tab {
            return (self, None);
        }
        self.status = None;
        if key == Key::Char('?') && !matches!(self.mode, Mode::Reason { .. }) {
            self.help = true;
            return (self, None);
        }
        match std::mem::replace(&mut self.mode, Mode::List) {
            Mode::List => self.on_list_key(key),
            Mode::Detail { id, scroll } => self.on_detail_key(id, scroll, key),
            Mode::Reason { id, input } => self.on_reason_key(id, input, key),
        }
    }

    fn on_list_key(mut self, key: Key) -> (Screen, Option<Effect>) {
        match (key, self.selected_id()) {
            (Key::Char('q') | Key::Esc, _) => return (self, Some(Effect::Quit)),
            (Key::Up | Key::Char('k'), _) => self.select(self.selected.saturating_sub(1)),
            (Key::Down | Key::Char('j'), _) => self.select(self.selected + 1),
            (Key::Enter, Some(id)) => {
                self.resolved_elsewhere = None;
                self.mode = Mode::Detail { id, scroll: 0 };
            }
            (_, Some(id)) => return self.act(id, key),
            (_, None) => {}
        }
        (self, None)
    }

    /// Selects `row`, or the last one there is, as you asked.
    fn select(&mut self, row: usize) {
        self.selected = row.min(self.findings.len().saturating_sub(1));
        self.resolved_elsewhere = None;
    }

    fn on_detail_key(mut self, id: FindingId, scroll: u16, key: Key) -> (Screen, Option<Effect>) {
        self.mode = match key {
            Key::Char('q') => return (self, Some(Effect::Quit)),
            Key::Enter | Key::Esc => Mode::List,
            Key::Up | Key::Char('k') => Mode::Detail { id, scroll: scroll.saturating_sub(1) },
            Key::Down | Key::Char('j') => {
                Mode::Detail { id, scroll: scroll.saturating_add(1).min(self.scroll_limit) }
            }
            Key::Char('n') => self.beside(id, scroll, self.selected.checked_add(1)),
            Key::Char('p') => self.beside(id, scroll, self.selected.checked_sub(1)),
            _ => {
                self.mode = Mode::Detail { id, scroll };
                return self.act(id, key);
            }
        };
        (self, None)
    }

    /// The finding at `row` in full and selected, or `id` as it was when there is no such row.
    fn beside(&mut self, id: FindingId, scroll: u16, row: Option<usize>) -> Mode {
        match row.and_then(|row| Some((row, self.findings.get(row)?.id))) {
            Some((row, next)) => {
                self.select(row);
                Mode::Detail { id: next, scroll: 0 }
            }
            None => Mode::Detail { id, scroll },
        }
    }

    fn on_reason_key(
        mut self,
        id: FindingId,
        mut input: String,
        key: Key,
    ) -> (Screen, Option<Effect>) {
        match key {
            Key::Enter => {
                let change =
                    Change::Verdict { id, verdict: Verdict::Rejected, reason: Some(input) };
                self.changing = Some(id);
                return (self, Some(Effect::Change(change)));
            }
            Key::Esc => return (self, None),
            Key::Backspace => {
                input.pop();
            }
            Key::Char(typed) if !typed.is_control() => input.push(typed),
            _ => {}
        }
        self.mode = Mode::Reason { id, input };
        (self, None)
    }

    /// What an action key does to finding `id`: records a change, or asks for a reason, but
    /// nothing when it was meant for a finding resolved elsewhere. Any other key does nothing.
    fn act(mut self, id: FindingId, key: Key) -> (Screen, Option<Effect>) {
        if let (Key::Char(pressed @ ('a' | 'f' | 'r' | 's' | 'S')), Some(gone)) =
            (key, self.resolved_elsewhere)
        {
            self.resolved_elsewhere = None;
            self.status = Some(format!(
                "#{gone} was resolved elsewhere. Now on #{id}: press {pressed} again to act on it."
            ));
            return (self, None);
        }
        let change = match key {
            Key::Char('a') => Change::Verdict { id, verdict: Verdict::Accepted, reason: None },
            Key::Char('f') => Change::Verdict { id, verdict: Verdict::Fixed, reason: None },
            Key::Char('s') => Change::Snooze { id, length: SnoozeLength::DAY },
            Key::Char('S') => Change::Snooze { id, length: SnoozeLength::WEEK },
            Key::Char('r') => {
                self.mode = Mode::Reason { id, input: String::new() };
                return (self, None);
            }
            _ => return (self, None),
        };
        self.changing = Some(id);
        (self, Some(Effect::Change(change)))
    }

    /// The screen after a change was carried out: `outcome` on the status line, and back to
    /// the list, since the finding has usually left it.
    pub(crate) fn changed(mut self, outcome: String) -> Screen {
        self.mode = Mode::List;
        self.status = Some(outcome);
        self
    }

    /// The screen with `findings`, read again at `read_at`. The selection stays on the same
    /// finding while it is listed, and on the same row otherwise. When a finding other than
    /// the one you just changed left the list from under the selection, the status line says
    /// so, and the next action key acts on nothing. A finding shown in full that is no longer
    /// listed goes back to the list.
    pub(crate) fn reread(mut self, findings: Vec<Finding>, read_at: Timestamp) -> Screen {
        let selected = self.selected_id();
        let changed = self.changing.take();
        self.findings = findings;
        self.read_at = read_at;
        let row = selected.and_then(|id| self.findings.iter().position(|found| found.id == id));
        self.selected = row.unwrap_or(self.selected).min(self.findings.len().saturating_sub(1));
        if row.is_none() && selected.is_some() && selected != changed {
            self.resolved_elsewhere = selected;
            self.status = None;
        }
        if let Mode::Detail { id, .. } = self.mode
            && self.finding(id).is_none()
        {
            self.mode = Mode::List;
        }
        self
    }

    /// The screen after the findings could not be read again: those last read stay, and
    /// `failure` shows on the status line.
    pub(crate) fn reread_failed(mut self, failure: String) -> Screen {
        self.status = Some(failure);
        self
    }

    /// The screen at a terminal size where a finding shown in full scrolls at most `limit`
    /// rows.
    pub(crate) fn with_scroll_limit(mut self, limit: u16) -> Screen {
        self.scroll_limit = limit;
        if let Mode::Detail { scroll, .. } = &mut self.mode {
            *scroll = (*scroll).min(limit);
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use archer_core::finding::Severity;

    use super::*;
    use crate::command::ui::fixture::Fixture;

    const T_AFTER: Timestamp = Timestamp::from_millis(1_765_532_405_000);

    fn screen(fixture: &Fixture) -> Screen {
        Screen::new(fixture.findings(), Timestamp::now())
    }

    /// `screen` after each of `keys`, with the effect of the last.
    fn press(screen: Screen, keys: &[Key]) -> (Screen, Option<Effect>) {
        keys.iter().fold((screen, None), |(screen, _), &key| screen.on_key(key))
    }

    fn three() -> Fixture {
        Fixture::with(&[
            (Severity::High, "src/a.rs", "First"),
            (Severity::Medium, "src/b.rs", "Second"),
            (Severity::Low, "src/c.rs", "Third"),
        ])
    }

    fn id_of(screen: &Screen, row: usize) -> FindingId {
        screen.findings()[row].id
    }

    #[test]
    fn down_and_up_move_the_selection_and_stop_at_either_end() {
        let fixture = three();

        let (screen, effect) = press(screen(&fixture), &[Key::Down, Key::Char('j')]);
        assert_eq!((screen.selected(), effect), (Some(2), None));
        let (screen, _) = press(screen, &[Key::Down]);
        assert_eq!(screen.selected(), Some(2));
        let (screen, _) = press(screen, &[Key::Up, Key::Char('k'), Key::Up]);
        assert_eq!(screen.selected(), Some(0));
    }

    #[test]
    fn q_esc_and_ctrl_c_quit_the_list() {
        let fixture = three();

        for key in [Key::Char('q'), Key::Esc, Key::Interrupt] {
            assert_eq!(screen(&fixture).on_key(key).1, Some(Effect::Quit), "{key:?}");
        }
    }

    #[test]
    fn action_keys_ask_for_your_verdict_or_snooze_on_the_selected_finding() {
        let fixture = three();
        let selected = id_of(&screen(&fixture), 1);
        let verdict = |verdict| Change::Verdict { id: selected, verdict, reason: None };
        let snooze = |length| Change::Snooze { id: selected, length };

        for (key, change) in [
            ('a', verdict(Verdict::Accepted)),
            ('f', verdict(Verdict::Fixed)),
            ('s', snooze(SnoozeLength::DAY)),
            ('S', snooze(SnoozeLength::WEEK)),
        ] {
            let (screen, effect) = press(screen(&fixture), &[Key::Down, Key::Char(key)]);
            assert_eq!(effect, Some(Effect::Change(change)), "{key}");
            assert_eq!(screen.mode(), &Mode::List);
        }
    }

    #[test]
    fn other_keys_do_nothing_in_the_list() {
        let fixture = three();

        for key in [Key::Backspace, Key::Char('x'), Key::Char('A')] {
            let (screen, effect) = screen(&fixture).on_key(key);
            assert_eq!((screen.mode(), screen.selected(), effect), (&Mode::List, Some(0), None));
        }
    }

    #[test]
    fn an_empty_list_moves_nowhere_acts_on_nothing_and_still_quits() {
        let screen = Screen::new(Vec::new(), Timestamp::now());

        for key in [Key::Up, Key::Down, Key::Enter, Key::Char('a'), Key::Char('r')] {
            let (after, effect) = screen.clone().on_key(key);
            assert_eq!((after.mode(), after.selected(), effect), (&Mode::List, None, None));
        }
        assert_eq!(screen.on_key(Key::Char('q')).1, Some(Effect::Quit));
    }

    #[test]
    fn enter_shows_the_selected_finding_and_enter_or_esc_go_back() {
        let fixture = three();
        let (screen, effect) = press(screen(&fixture), &[Key::Down, Key::Enter]);
        let shown = id_of(&screen, 1);
        assert_eq!((screen.mode(), effect), (&Mode::Detail { id: shown, scroll: 0 }, None));

        for key in [Key::Enter, Key::Esc] {
            let (back, effect) = screen.clone().on_key(key);
            assert_eq!((back.mode(), back.selected(), effect), (&Mode::List, Some(1), None));
        }
        assert_eq!(screen.clone().on_key(Key::Char('q')).1, Some(Effect::Quit));
        assert_eq!(screen.on_key(Key::Interrupt).1, Some(Effect::Quit));
    }

    #[test]
    fn a_finding_shown_in_full_scrolls_within_its_limit() {
        let fixture = three();
        let (screen, _) = press(screen(&fixture).with_scroll_limit(2), &[Key::Enter]);
        let id = id_of(&screen, 0);

        let (screen, _) = press(screen, &[Key::Down, Key::Char('j'), Key::Down]);
        assert_eq!(screen.mode(), &Mode::Detail { id, scroll: 2 });
        let (screen, _) = press(screen, &[Key::Up, Key::Char('k'), Key::Up]);
        assert_eq!(screen.mode(), &Mode::Detail { id, scroll: 0 });
        let (screen, _) = press(screen, &[Key::Down, Key::Down]);
        assert_eq!(screen.with_scroll_limit(1).mode(), &Mode::Detail { id, scroll: 1 });
    }

    #[test]
    fn n_and_p_show_the_next_and_previous_finding_in_full_from_its_top() {
        let fixture = three();
        let all = fixture.findings();
        let (screen, _) = press(screen(&fixture).with_scroll_limit(2), &[Key::Enter, Key::Down]);

        let (next, effect) = press(screen, &[Key::Char('n')]);
        assert_eq!((next.mode(), effect), (&Mode::Detail { id: all[1].id, scroll: 0 }, None));
        assert_eq!(next.selected(), Some(1));
        let (last, _) = press(next, &[Key::Char('n'), Key::Down, Key::Char('n')]);
        assert_eq!(last.mode(), &Mode::Detail { id: all[2].id, scroll: 1 }, "there is no next");
        let (first, _) = press(last, &[Key::Char('p'), Key::Char('p'), Key::Char('p')]);
        assert_eq!(first.mode(), &Mode::Detail { id: all[0].id, scroll: 0 });
        assert_eq!(press(first, &[Key::Esc]).0.selected(), Some(0));
    }

    #[test]
    fn the_finding_in_full_is_the_one_a_key_acts_on() {
        let fixture = three();
        let all = fixture.findings();
        let id = |screen: &Screen, beside| screen.in_full(beside).map(|finding| finding.id);

        let (list, _) = press(screen(&fixture), &[Key::Down]);
        assert_eq!((id(&list, false), id(&list, true)), (None, Some(all[1].id)));
        let (asking, _) = press(list.clone(), &[Key::Char('r')]);
        assert_eq!((id(&asking, false), id(&asking, true)), (None, Some(all[1].id)));
        let (detail, _) = press(list, &[Key::Enter]);
        assert_eq!((id(&detail, false), id(&detail, true)), (Some(all[1].id), Some(all[1].id)));
        assert_eq!(id(&Screen::new(Vec::new(), T_AFTER), true), None);
    }

    #[test]
    fn action_keys_act_on_the_finding_shown_in_full() {
        let fixture = three();
        let (screen, _) = press(screen(&fixture), &[Key::Down, Key::Down, Key::Enter]);
        let shown = id_of(&screen, 2);

        let (_, effect) = screen.clone().on_key(Key::Char('f'));
        let fixed = Change::Verdict { id: shown, verdict: Verdict::Fixed, reason: None };
        assert_eq!(effect, Some(Effect::Change(fixed)));
        let (asking, effect) = screen.on_key(Key::Char('r'));
        assert_eq!(
            (asking.mode(), effect),
            (&Mode::Reason { id: shown, input: String::new() }, None)
        );
    }

    #[test]
    fn r_asks_for_a_reason_and_enter_rejects_with_what_was_typed() {
        let fixture = three();
        let id = id_of(&screen(&fixture), 0);
        let typed: Vec<Key> = "Handled in caller".chars().map(Key::Char).collect();

        let (screen, effect) = press(screen(&fixture), &[Key::Char('r')]);
        assert_eq!((screen.mode(), effect), (&Mode::Reason { id, input: String::new() }, None));
        let (screen, _) = press(screen, &typed);
        let (screen, _) = press(screen, &[Key::Char('x'), Key::Backspace]);
        assert_eq!(screen.mode(), &Mode::Reason { id, input: "Handled in caller".to_owned() });
        let (screen, effect) = press(screen, &[Key::Enter]);

        let rejected = Change::Verdict {
            id,
            verdict: Verdict::Rejected,
            reason: Some("Handled in caller".to_owned()),
        };
        assert_eq!(effect, Some(Effect::Change(rejected)));
        assert_eq!(screen.changed("Rejected.".to_owned()).mode(), &Mode::List);
    }

    #[test]
    fn keys_that_act_elsewhere_are_typed_into_the_reason() {
        let fixture = three();
        let id = id_of(&screen(&fixture), 0);

        let keys = [Key::Char('r'), Key::Char('q'), Key::Char('j'), Key::Char('a'), Key::Up];
        let (screen, effect) = press(screen(&fixture), &keys);

        assert_eq!((screen.mode(), effect), (&Mode::Reason { id, input: "qja".to_owned() }, None));
    }

    #[test]
    fn control_characters_are_not_typed_into_the_reason() {
        let fixture = three();
        let id = id_of(&screen(&fixture), 0);

        let keys =
            [Key::Char('r'), Key::Char('\u{1b}'), Key::Char('\t'), Key::Char('o'), Key::Char('k')];
        let (screen, _) = press(screen(&fixture), &keys);

        assert_eq!(screen.mode(), &Mode::Reason { id, input: "ok".to_owned() });
    }

    #[test]
    fn esc_cancels_the_reason_and_records_nothing() {
        let fixture = three();

        let (screen, effect) = press(screen(&fixture), &[Key::Char('r'), Key::Char('n'), Key::Esc]);

        assert_eq!((screen.mode(), effect), (&Mode::List, None));
    }

    #[test]
    fn an_empty_reason_is_sent_for_archer_resolve_s_rules_to_refuse() {
        let fixture = three();
        let id = id_of(&screen(&fixture), 0);

        let (_, effect) = press(screen(&fixture), &[Key::Char('r'), Key::Enter]);

        let rejected =
            Change::Verdict { id, verdict: Verdict::Rejected, reason: Some(String::new()) };
        assert_eq!(effect, Some(Effect::Change(rejected)));
    }

    #[test]
    fn ctrl_c_quits_while_typing_a_reason() {
        let fixture = three();

        let (_, effect) = press(screen(&fixture), &[Key::Char('r'), Key::Interrupt]);

        assert_eq!(effect, Some(Effect::Quit));
    }

    #[test]
    fn tab_means_nothing_here_and_keeps_the_outcome_shown() {
        let fixture = three();
        let screen = screen(&fixture).changed("#2 is fixed, which is final.".to_owned());

        let (screen, effect) = screen.on_key(Key::Tab);

        assert_eq!(effect, None);
        assert_eq!(screen.status().as_deref(), Some("#2 is fixed, which is final."));
        assert_eq!(screen.selected(), Some(0));
    }

    #[test]
    fn question_mark_shows_the_keys_until_the_next_key_but_is_typed_into_a_reason() {
        let fixture = three();
        let id = id_of(&screen(&fixture), 0);

        for before in [&[][..], &[Key::Enter]] {
            let (screen, _) = press(screen(&fixture), before);
            let (help, effect) = press(screen.clone(), &[Key::Char('?')]);
            assert_eq!((help.shows_help(), effect), (true, None));
            for key in [Key::Char('f'), Key::Char('q'), Key::Tab, Key::Esc] {
                let (back, effect) = help.clone().on_key(key);
                assert_eq!(
                    (back.shows_help(), back.mode(), effect),
                    (false, screen.mode(), None),
                    "{key:?} only closes the help"
                );
            }
            assert_eq!(help.on_key(Key::Interrupt).1, Some(Effect::Quit));
        }

        let (typing, _) = press(screen(&fixture), &[Key::Char('r'), Key::Char('?')]);
        assert!(!typing.shows_help());
        assert_eq!(typing.mode(), &Mode::Reason { id, input: "?".to_owned() });
    }

    #[test]
    fn a_change_shows_its_outcome_until_the_next_key() {
        let fixture = three();

        let screen = screen(&fixture).changed("#2 is fixed, which is final.".to_owned());
        assert_eq!(screen.status().as_deref(), Some("#2 is fixed, which is final."));
        let (screen, _) = screen.on_key(Key::Down);
        assert_eq!(screen.status(), None);
    }

    #[test]
    fn reading_again_keeps_the_selected_finding_or_else_its_row() {
        let fixture = three();
        let all = fixture.findings();
        let (screen, _) = press(Screen::new(all.clone(), Timestamp::now()), &[Key::Down]);

        let without_first = screen.reread(all[1..].to_vec(), Timestamp::now());
        assert_eq!(without_first.selected(), Some(0));
        assert_eq!(id_of(&without_first, 0), all[1].id);

        let without_selected =
            without_first.reread(vec![all[0].clone(), all[2].clone()], Timestamp::now());
        assert_eq!(without_selected.selected(), Some(0));

        let (at_end, _) =
            press(Screen::new(all.clone(), Timestamp::now()), &[Key::Down, Key::Down]);
        assert_eq!(at_end.reread(all[..1].to_vec(), Timestamp::now()).selected(), Some(0));
    }

    #[test]
    fn a_finding_shown_in_full_that_leaves_the_list_goes_back_to_it() {
        let fixture = three();
        let all = fixture.findings();
        let (screen, _) = press(Screen::new(all.clone(), Timestamp::now()), &[Key::Enter]);

        let kept = screen.clone().reread(all.clone(), Timestamp::now());
        assert_eq!(kept.mode(), &Mode::Detail { id: all[0].id, scroll: 0 });
        let gone = screen.reread(all[1..].to_vec(), Timestamp::now());
        assert_eq!(gone.mode(), &Mode::List);
        assert_eq!(gone.status().as_deref(), Some("#1 was resolved elsewhere. Now on #2."));
        assert_eq!(gone.on_key(Key::Char('f')).1, None, "it was meant for #1");
    }

    /// The first of three findings was selected when it was resolved elsewhere, which left
    /// the second selected.
    fn resolved_elsewhere(fixture: &Fixture) -> Screen {
        screen(fixture).reread(fixture.findings()[1..].to_vec(), Timestamp::now())
    }

    #[test]
    fn an_action_key_pressed_as_the_selected_finding_is_resolved_elsewhere_acts_on_nothing() {
        let fixture = three();
        let moved = resolved_elsewhere(&fixture);
        assert_eq!(moved.status().as_deref(), Some("#1 was resolved elsewhere. Now on #2."));

        for key in ['a', 'f', 'r', 's', 'S'] {
            let (held, effect) = moved.clone().on_key(Key::Char(key));
            assert_eq!((held.mode(), effect), (&Mode::List, None), "{key}");
            assert_eq!(
                held.status(),
                Some(format!(
                    "#1 was resolved elsewhere. Now on #2: press {key} again to act on it."
                ))
            );
        }

        let (_, effect) = press(moved, &[Key::Char('f'), Key::Char('f')]);
        let id = fixture.findings()[1].id;
        let fixed = Change::Verdict { id, verdict: Verdict::Fixed, reason: None };
        assert_eq!(effect, Some(Effect::Change(fixed)), "pressed again, it is meant for #2");
    }

    #[test]
    fn moving_or_opening_a_finding_after_one_was_resolved_elsewhere_lets_keys_act_again() {
        let fixture = three();
        let all = fixture.findings();

        for (key, acts_on) in
            [(Key::Up, all[1].id), (Key::Down, all[2].id), (Key::Enter, all[1].id)]
        {
            let (_, effect) = press(resolved_elsewhere(&fixture), &[key, Key::Char('a')]);
            let accepted =
                Change::Verdict { id: acts_on, verdict: Verdict::Accepted, reason: None };
            assert_eq!(effect, Some(Effect::Change(accepted)), "{key:?}");
        }
        let (tabbed, _) = press(resolved_elsewhere(&fixture), &[Key::Tab]);
        assert_eq!(tabbed.on_key(Key::Char('f')).1, None);
    }

    #[test]
    fn several_findings_resolved_elsewhere_in_a_row_still_hold_the_next_key() {
        let fixture = three();
        let last = fixture.findings()[2..].to_vec();

        let moved = resolved_elsewhere(&fixture).reread(last, Timestamp::now());

        assert_eq!(moved.status().as_deref(), Some("#2 was resolved elsewhere. Now on #3."));
        assert_eq!(moved.clone().on_key(Key::Char('f')).1, None);
        let none = moved.reread(Vec::new(), Timestamp::now());
        assert_eq!(none.status().as_deref(), Some("#3 was resolved elsewhere."));
    }

    #[test]
    fn your_own_verdict_moves_on_and_the_next_key_acts_at_once() {
        let fixture = three();
        let all = fixture.findings();

        let (screen, _) = press(screen(&fixture), &[Key::Char('f')]);
        let screen =
            screen.changed("Marked #1 as fixed.".to_owned()).reread(all[1..].to_vec(), T_AFTER);
        assert_eq!(screen.status().as_deref(), Some("Marked #1 as fixed."));

        let fixed = Change::Verdict { id: all[1].id, verdict: Verdict::Fixed, reason: None };
        assert_eq!(screen.on_key(Key::Char('f')).1, Some(Effect::Change(fixed)));
    }

    #[test]
    fn a_finding_that_stayed_after_your_change_was_refused_can_still_be_resolved_elsewhere() {
        let fixture = three();
        let all = fixture.findings();
        let (screen, _) = press(screen(&fixture), &[Key::Char('r'), Key::Enter]);
        let refused = screen.changed("Rejecting #1 needs a reason.".to_owned());

        let kept = refused.reread(all.clone(), T_AFTER);
        assert_eq!(kept.status().as_deref(), Some("Rejecting #1 needs a reason."));
        let moved = kept.reread(all[1..].to_vec(), T_AFTER);

        assert_eq!(moved.status().as_deref(), Some("#1 was resolved elsewhere. Now on #2."));
        assert_eq!(moved.on_key(Key::Char('f')).1, None);
    }

    #[test]
    fn a_finding_resolved_elsewhere_while_its_rejection_is_typed_keeps_the_question() {
        let fixture = three();
        let all = fixture.findings();
        let (asking, _) = press(screen(&fixture), &[Key::Char('r'), Key::Char('n')]);

        let asking = asking.reread(all[1..].to_vec(), Timestamp::now());
        assert_eq!(asking.mode(), &Mode::Reason { id: all[0].id, input: "n".to_owned() });
        let (typed, _) = press(asking, &[Key::Char('o')]);

        let (cancelled, _) = typed.clone().on_key(Key::Esc);
        assert_eq!(cancelled.status().as_deref(), Some("#1 was resolved elsewhere. Now on #2."));
        assert_eq!(cancelled.on_key(Key::Char('f')).1, None);
        let (sent, effect) = typed.on_key(Key::Enter);
        assert!(
            matches!(effect, Some(Effect::Change(Change::Verdict { id, .. })) if id == all[0].id)
        );
        let refused = sent.changed("#1 is fixed, which is final.".to_owned());
        assert_eq!(refused.status().as_deref(), Some("#1 is fixed, which is final."));
        assert_eq!(refused.on_key(Key::Char('f')).1, None, "the selection moved unseen");
    }
}
