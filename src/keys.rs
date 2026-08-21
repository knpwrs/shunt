use std::{collections::BTreeSet, fmt};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use serde::{Deserialize, Serialize};

/// Something the server does in response to a key. Every one of these is decided next to the code
/// that draws its result, so the server owns them.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum Action {
    NewShell,
    NewTab,
    TabPrevious,
    TabNext,
    MoveTabLeft,
    MoveTabRight,
    RailNext,
    RailPrevious,
    FocusDrawer,
    FocusMain,
    ToggleDrawer,
    RenameTab,
}

/// A bound command. Detaching is resolved by the client so that it still works when the server has
/// stopped answering; everything else is the server's.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum Command {
    Detach,
    Server(Action),
}

/// One key, as written in the configuration file. `Char` codes are stored lowercased so that a
/// binding matches however the terminal reports the shifted spelling.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub(crate) struct KeySpec {
    /// Whether the prefix has to be pressed first.
    pub(crate) prefixed: bool,
    /// Modifiers other than shift, which is tracked separately because terminals disagree about
    /// whether a shifted key reports the modifier, the uppercase spelling, or both.
    modifiers: KeyModifiers,
    shift: bool,
    code: KeyCode,
}

#[derive(Debug)]
pub(crate) struct KeySpecError {
    spec: String,
    reason: &'static str,
}

impl fmt::Display for KeySpecError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "'{}' is not a key: {}", self.spec, self.reason)
    }
}

pub(crate) fn parse_modifier(token: &str) -> Option<KeyModifiers> {
    match token.to_ascii_lowercase().as_str() {
        "opt" | "option" | "alt" | "meta" => Some(KeyModifiers::ALT),
        "ctrl" | "control" => Some(KeyModifiers::CONTROL),
        "shift" => Some(KeyModifiers::SHIFT),
        "cmd" | "command" | "super" | "win" => Some(KeyModifiers::SUPER),
        _ => None,
    }
}

fn parse_code(name: &str) -> Option<KeyCode> {
    let mut characters = name.chars();
    if let (Some(character), None) = (characters.next(), characters.next()) {
        return Some(KeyCode::Char(character.to_ascii_lowercase()));
    }
    if let Some(number) = name
        .strip_prefix(['f', 'F'])
        .and_then(|digits| digits.parse::<u8>().ok())
        .filter(|number| (1..=12).contains(number))
    {
        return Some(KeyCode::F(number));
    }
    match name.to_ascii_lowercase().as_str() {
        "left" => Some(KeyCode::Left),
        "right" => Some(KeyCode::Right),
        "up" => Some(KeyCode::Up),
        "down" => Some(KeyCode::Down),
        "enter" | "return" => Some(KeyCode::Enter),
        "esc" | "escape" => Some(KeyCode::Esc),
        "tab" => Some(KeyCode::Tab),
        "backspace" => Some(KeyCode::Backspace),
        "space" => Some(KeyCode::Char(' ')),
        "home" => Some(KeyCode::Home),
        "end" => Some(KeyCode::End),
        "pageup" => Some(KeyCode::PageUp),
        "pagedown" => Some(KeyCode::PageDown),
        "delete" | "del" => Some(KeyCode::Delete),
        "insert" | "ins" => Some(KeyCode::Insert),
        _ => None,
    }
}

impl KeySpec {
    /// Parses `opt-shift-n`, `prefix-d`, `ctrl-g`, `alt+,` and the like. Modifiers are stripped from
    /// the front one at a time so that punctuation keys, `-` included, still work as the key.
    pub(crate) fn parse(spec: &str) -> Result<Self, KeySpecError> {
        let error = |reason| KeySpecError {
            spec: spec.to_owned(),
            reason,
        };
        let mut rest = spec.trim();
        if rest.is_empty() {
            return Err(error("it is empty"));
        }
        let mut prefixed = false;
        let mut modifiers = KeyModifiers::NONE;
        let mut shift = false;

        while let Some(boundary) = rest.find(['-', '+']) {
            // A separator at the front, or one that leaves nothing behind, is the key itself.
            if boundary == 0 || boundary + 1 >= rest.len() {
                break;
            }
            let (token, remainder) = (&rest[..boundary], &rest[boundary + 1..]);
            if token.eq_ignore_ascii_case("prefix") {
                if prefixed {
                    return Err(error("the prefix is named twice"));
                }
                prefixed = true;
            } else if let Some(modifier) = parse_modifier(token) {
                if modifier == KeyModifiers::SHIFT {
                    shift = true;
                } else if modifiers.contains(modifier) {
                    return Err(error("a modifier is named twice"));
                } else {
                    modifiers |= modifier;
                }
            } else {
                break;
            }
            rest = remainder;
        }

        // An uppercase letter written directly is the same request as naming shift. This has to be
        // read from the text, because parsing lowercases the code.
        let mut characters = rest.chars();
        if let (Some(character), None) = (characters.next(), characters.next())
            && character.is_ascii_uppercase()
        {
            shift = true;
        }
        let code = parse_code(rest).ok_or_else(|| error("the key is not recognised"))?;
        Ok(Self {
            prefixed,
            modifiers,
            shift,
            code,
        })
    }

    #[cfg(test)]
    pub(crate) const fn plain(modifiers: KeyModifiers, code: KeyCode) -> Self {
        Self {
            prefixed: false,
            modifiers,
            shift: false,
            code,
        }
    }

    /// The letter this binding takes out of the rail alphabet, if any. A binding that asks for shift
    /// takes nothing, because the unshifted press is still free to select a shell.
    fn claimed_letter(&self, select_modifier: KeyModifiers) -> Option<char> {
        if self.prefixed || self.shift || self.modifiers != select_modifier {
            return None;
        }
        match self.code {
            KeyCode::Char(character) if character.is_ascii_lowercase() => Some(character),
            _ => None,
        }
    }

    fn code_matches(&self, key: &KeyEvent) -> bool {
        match (self.code, key.code) {
            (KeyCode::Char(wanted), KeyCode::Char(seen)) => seen.to_ascii_lowercase() == wanted,
            (wanted, seen) => wanted == seen,
        }
    }

    fn modifiers_match(&self, key: &KeyEvent) -> bool {
        key.modifiers.difference(KeyModifiers::SHIFT) == self.modifiers
    }

    pub(crate) fn matches(&self, key: &KeyEvent) -> bool {
        (self.code_matches(key) && self.modifiers_match(key) && shift_held(key) == self.shift)
            || self.matches_control_byte(key)
    }

    /// A terminal that ignores the keyboard enhancement flags reports Ctrl and a letter as the bare
    /// C0 control byte, with no modifier attached.
    fn matches_control_byte(&self, key: &KeyEvent) -> bool {
        if self.shift || self.modifiers != KeyModifiers::CONTROL {
            return false;
        }
        let KeyCode::Char(letter) = self.code else {
            return false;
        };
        if !letter.is_ascii_lowercase() {
            return false;
        }
        let control = char::from(letter as u8 - b'a' + 1);
        key.code == KeyCode::Char(control)
            && key.modifiers.difference(KeyModifiers::SHIFT) == KeyModifiers::NONE
    }

    /// Rebuilds the key event this binding describes, for sending the prefix itself to a shell.
    pub(crate) fn as_key_event(self) -> KeyEvent {
        let mut modifiers = self.modifiers;
        if self.shift {
            modifiers |= KeyModifiers::SHIFT;
        }
        KeyEvent::new_with_kind(self.code, modifiers, KeyEventKind::Press)
    }

    /// Both passes at once, for the client, which holds too few bindings for one to shadow another.
    pub(crate) fn matches_relaxed(&self, key: &KeyEvent) -> bool {
        self.matches(key) || self.matches_unshifted(key)
    }

    /// The second lookup pass: a binding written without shift still answers a shifted press when
    /// nothing shift-specific claims it. The reverse is never true, because a binding that asks for
    /// shift must not fire without it.
    fn matches_unshifted(&self, key: &KeyEvent) -> bool {
        !self.shift && self.code_matches(key) && self.modifiers_match(key)
    }
}

fn shift_held(key: &KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::SHIFT)
        || matches!(key.code, KeyCode::Char(character) if character.is_ascii_uppercase())
}

/// Everything the client needs in order to run the half of the prefix it owns. It is sent on attach
/// rather than read from disk twice, so the two processes cannot disagree.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct ClientKeys {
    pub(crate) prefix: KeySpec,
    pub(crate) detach: Vec<KeySpec>,
}

impl ClientKeys {
    pub(crate) fn is_prefix(&self, key: &KeyEvent) -> bool {
        self.prefix.matches_relaxed(key)
    }

    pub(crate) fn is_detach(&self, key: &KeyEvent) -> bool {
        self.detach.iter().any(|spec| spec.matches_relaxed(key))
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Bindings {
    prefix: KeySpec,
    entries: Vec<(KeySpec, Command)>,
    select_modifier: KeyModifiers,
}

impl Bindings {
    pub(crate) const fn new(
        prefix: KeySpec,
        entries: Vec<(KeySpec, Command)>,
        select_modifier: KeyModifiers,
    ) -> Self {
        Self {
            prefix,
            entries,
            select_modifier,
        }
    }

    #[cfg(test)]
    pub(crate) const fn prefix(&self) -> KeySpec {
        self.prefix
    }

    pub(crate) const fn select_modifier(&self) -> KeyModifiers {
        self.select_modifier
    }

    /// Looks a key up, preferring a binding that names shift explicitly over one that does not.
    pub(crate) fn resolve(&self, key: &KeyEvent, prefixed: bool) -> Option<Command> {
        let candidates = || {
            self.entries
                .iter()
                .filter(move |(spec, _)| spec.prefixed == prefixed)
        };
        candidates()
            .find(|(spec, _)| spec.matches(key))
            .or_else(|| candidates().find(|(spec, _)| spec.matches_unshifted(key)))
            .map(|(_, command)| *command)
    }

    pub(crate) fn client_keys(&self) -> ClientKeys {
        ClientKeys {
            prefix: self.prefix,
            detach: self
                .entries
                .iter()
                .filter(|(spec, command)| spec.prefixed && *command == Command::Detach)
                .map(|(spec, _)| *spec)
                .collect(),
        }
    }

    /// The rail letters, which are whatever the bindings did not take. Deriving this rather than
    /// listing it keeps a new binding from silently shadowing a shell selector.
    pub(crate) fn rail_alphabet(&self) -> Vec<char> {
        let claimed: BTreeSet<char> = self
            .entries
            .iter()
            .filter_map(|(spec, _)| spec.claimed_letter(self.select_modifier))
            .collect();
        ('a'..='z')
            .filter(|letter| !claimed.contains(letter))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::KeyEventKind;

    fn press(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new_with_kind(code, modifiers, KeyEventKind::Press)
    }

    #[test]
    fn modifiers_and_keys_parse_in_the_spellings_people_write() {
        for (spec, expected) in [
            (
                "opt-n",
                KeySpec::plain(KeyModifiers::ALT, KeyCode::Char('n')),
            ),
            (
                "alt+n",
                KeySpec::plain(KeyModifiers::ALT, KeyCode::Char('n')),
            ),
            (
                "OPTION-N",
                KeySpec {
                    prefixed: false,
                    modifiers: KeyModifiers::ALT,
                    shift: true,
                    code: KeyCode::Char('n'),
                },
            ),
            (
                "ctrl-g",
                KeySpec::plain(KeyModifiers::CONTROL, KeyCode::Char('g')),
            ),
            ("opt-left", KeySpec::plain(KeyModifiers::ALT, KeyCode::Left)),
            ("opt-f4", KeySpec::plain(KeyModifiers::ALT, KeyCode::F(4))),
            (
                "opt-space",
                KeySpec::plain(KeyModifiers::ALT, KeyCode::Char(' ')),
            ),
        ] {
            assert_eq!(KeySpec::parse(spec).expect(spec), expected, "{spec}");
        }
    }

    // Writing the uppercase letter is the same request as naming shift.
    #[test]
    fn an_uppercase_letter_implies_shift() {
        assert_eq!(
            KeySpec::parse("opt-N").expect("opt-N"),
            KeySpec::parse("opt-shift-n").expect("opt-shift-n")
        );
    }

    // Punctuation has to survive being the key, including the character used as the separator.
    #[test]
    fn punctuation_keys_parse() {
        for (spec, expected) in [
            ("opt-,", KeyCode::Char(',')),
            ("opt-[", KeyCode::Char('[')),
            ("opt-{", KeyCode::Char('{')),
            ("opt--", KeyCode::Char('-')),
            ("opt-+", KeyCode::Char('+')),
        ] {
            let parsed = KeySpec::parse(spec).expect(spec);
            assert_eq!(parsed.code, expected, "{spec}");
            assert_eq!(parsed.modifiers, KeyModifiers::ALT, "{spec}");
        }
    }

    #[test]
    fn the_prefix_is_a_token_of_its_own() {
        let parsed = KeySpec::parse("prefix-d").expect("prefix-d");

        assert!(parsed.prefixed);
        assert_eq!(parsed.modifiers, KeyModifiers::NONE);
        assert_eq!(parsed.code, KeyCode::Char('d'));
    }

    #[test]
    fn nonsense_specs_are_refused_with_the_text_that_failed() {
        for spec in ["", "opt-nope", "opt-f13", "prefix-prefix-d", "opt-alt-n"] {
            let error = KeySpec::parse(spec).expect_err(spec);
            assert!(error.to_string().contains(spec), "{spec}");
        }
    }

    #[test]
    fn a_binding_matches_however_the_terminal_spells_shift() {
        let spec = KeySpec::parse("opt-shift-n").expect("parse");

        assert!(spec.matches(&press(
            KeyCode::Char('N'),
            KeyModifiers::ALT | KeyModifiers::SHIFT
        )));
        assert!(spec.matches(&press(KeyCode::Char('N'), KeyModifiers::ALT)));
        assert!(spec.matches(&press(
            KeyCode::Char('n'),
            KeyModifiers::ALT | KeyModifiers::SHIFT
        )));
        assert!(!spec.matches(&press(KeyCode::Char('n'), KeyModifiers::ALT)));
    }

    // Ctrl-G arrives as 0x07 from terminals that ignore the enhancement flags, and the binding has
    // to answer both spellings.
    #[test]
    fn a_control_binding_matches_the_bare_control_byte() {
        let spec = KeySpec::parse("ctrl-g").expect("parse");

        assert!(spec.matches(&press(KeyCode::Char('g'), KeyModifiers::CONTROL)));
        assert!(spec.matches(&press(KeyCode::Char('\u{7}'), KeyModifiers::NONE)));
        assert!(!spec.matches(&press(KeyCode::Char('\u{2}'), KeyModifiers::NONE)));
    }

    #[test]
    fn a_spec_round_trips_into_the_event_it_describes() {
        let event = KeySpec::parse("ctrl-g").expect("parse").as_key_event();

        assert_eq!(event.code, KeyCode::Char('g'));
        assert_eq!(event.modifiers, KeyModifiers::CONTROL);
        assert_eq!(crate::input::encode_key(event, false), Some(vec![0x07]));
    }

    #[test]
    fn an_unrelated_modifier_does_not_match() {
        let spec = KeySpec::parse("opt-n").expect("parse");

        assert!(!spec.matches(&press(
            KeyCode::Char('n'),
            KeyModifiers::ALT | KeyModifiers::CONTROL
        )));
        assert!(!spec.matches(&press(KeyCode::Char('n'), KeyModifiers::NONE)));
    }

    fn test_bindings() -> Bindings {
        let entries = vec![
            (
                KeySpec::parse("opt-n").unwrap(),
                Command::Server(Action::NewShell),
            ),
            (
                KeySpec::parse("opt-shift-n").unwrap(),
                Command::Server(Action::NewTab),
            ),
            (
                KeySpec::parse("opt-t").unwrap(),
                Command::Server(Action::ToggleDrawer),
            ),
            (KeySpec::parse("prefix-d").unwrap(), Command::Detach),
            (
                KeySpec::parse("prefix-,").unwrap(),
                Command::Server(Action::RenameTab),
            ),
        ];
        Bindings::new(
            KeySpec::parse("ctrl-g").unwrap(),
            entries,
            KeyModifiers::ALT,
        )
    }

    // The shift-specific binding has to win even though the plain one also matches when shift is
    // ignored, or Option-Shift-N would open a shell instead of a tab.
    #[test]
    fn an_explicit_shift_binding_beats_the_plain_one() {
        let bindings = test_bindings();

        assert_eq!(
            bindings.resolve(
                &press(KeyCode::Char('N'), KeyModifiers::ALT | KeyModifiers::SHIFT),
                false
            ),
            Some(Command::Server(Action::NewTab))
        );
        assert_eq!(
            bindings.resolve(&press(KeyCode::Char('n'), KeyModifiers::ALT), false),
            Some(Command::Server(Action::NewShell))
        );
    }

    // Option-Shift-T toggled the drawer before bindings were configurable, and still should.
    #[test]
    fn a_shifted_press_falls_back_to_the_unshifted_binding() {
        let bindings = test_bindings();

        assert_eq!(
            bindings.resolve(
                &press(KeyCode::Char('T'), KeyModifiers::ALT | KeyModifiers::SHIFT),
                false
            ),
            Some(Command::Server(Action::ToggleDrawer))
        );
    }

    // The fallback runs one way only: an unshifted press must not fire a binding that asked for
    // shift, or removing `opt-n` would silently make Option-n open a tab.
    #[test]
    fn an_unshifted_press_never_matches_a_shift_binding() {
        let bindings = Bindings::new(
            KeySpec::parse("ctrl-g").unwrap(),
            vec![(
                KeySpec::parse("opt-shift-n").unwrap(),
                Command::Server(Action::NewTab),
            )],
            KeyModifiers::ALT,
        );

        assert_eq!(
            bindings.resolve(&press(KeyCode::Char('n'), KeyModifiers::ALT), false),
            None
        );
        assert_eq!(
            bindings.resolve(
                &press(KeyCode::Char('N'), KeyModifiers::ALT | KeyModifiers::SHIFT),
                false
            ),
            Some(Command::Server(Action::NewTab))
        );
    }

    #[test]
    fn prefixed_and_direct_bindings_do_not_answer_each_other() {
        let bindings = test_bindings();
        let d = press(KeyCode::Char('d'), KeyModifiers::NONE);

        assert_eq!(bindings.resolve(&d, true), Some(Command::Detach));
        assert_eq!(bindings.resolve(&d, false), None);
    }

    #[test]
    fn the_rail_alphabet_is_whatever_the_bindings_left() {
        let bindings = test_bindings();

        let alphabet = bindings.rail_alphabet();

        // `n` and `t` are bound with the select modifier; `d` and `,` are prefixed, so they are not.
        assert!(!alphabet.contains(&'n'));
        assert!(!alphabet.contains(&'t'));
        assert!(alphabet.contains(&'d'));
        assert_eq!(alphabet.len(), 24);
    }

    // Option-Shift-N opens a tab, and Option-n is still free to select the rail's `n` shell.
    #[test]
    fn a_shift_binding_leaves_its_letter_in_the_rail_alphabet() {
        let bindings = Bindings::new(
            KeySpec::parse("ctrl-g").unwrap(),
            vec![(
                KeySpec::parse("opt-shift-x").unwrap(),
                Command::Server(Action::NewTab),
            )],
            KeyModifiers::ALT,
        );

        assert!(bindings.rail_alphabet().contains(&'x'));
    }

    #[test]
    fn the_client_is_told_the_prefix_and_only_the_keys_it_owns() {
        let keys = test_bindings().client_keys();

        assert_eq!(keys.prefix, KeySpec::parse("ctrl-g").unwrap());
        assert_eq!(keys.detach, vec![KeySpec::parse("prefix-d").unwrap()]);
    }
}
