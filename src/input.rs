use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

const BRACKETED_PASTE_START: &[u8] = b"\x1b[200~";
const BRACKETED_PASTE_END: &[u8] = b"\x1b[201~";

pub(crate) fn encode_key(key: KeyEvent, application_cursor: bool) -> Option<Vec<u8>> {
    if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
        return None;
    }

    match key.code {
        KeyCode::Char(character) => Some(encode_character(character, key.modifiers)),
        KeyCode::Enter => Some(alt_prefixed(vec![b'\r'], key.modifiers)),
        KeyCode::Backspace => Some(alt_prefixed(vec![0x7f], key.modifiers)),
        KeyCode::Left => Some(cursor_key(b'D', key.modifiers, application_cursor)),
        KeyCode::Right => Some(cursor_key(b'C', key.modifiers, application_cursor)),
        KeyCode::Up => Some(cursor_key(b'A', key.modifiers, application_cursor)),
        KeyCode::Down => Some(cursor_key(b'B', key.modifiers, application_cursor)),
        KeyCode::Tab => Some(alt_prefixed(vec![b'\t'], key.modifiers)),
        KeyCode::BackTab => Some(back_tab(key.modifiers)),
        KeyCode::Home => Some(cursor_key(b'H', key.modifiers, application_cursor)),
        KeyCode::End => Some(cursor_key(b'F', key.modifiers, application_cursor)),
        KeyCode::PageUp => Some(tilde_key(5, key.modifiers)),
        KeyCode::PageDown => Some(tilde_key(6, key.modifiers)),
        KeyCode::Delete => Some(tilde_key(3, key.modifiers)),
        KeyCode::Insert => Some(tilde_key(2, key.modifiers)),
        KeyCode::Esc => Some(vec![0x1b]),
        KeyCode::F(number @ 1..=4) => Some(function_key(number, key.modifiers)),
        KeyCode::F(number @ 5..=12) => Some(function_key(number, key.modifiers)),
        _ => None,
    }
}

pub(crate) fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    if !bracketed {
        return text.as_bytes().to_vec();
    }

    let mut bytes =
        Vec::with_capacity(BRACKETED_PASTE_START.len() + text.len() + BRACKETED_PASTE_END.len());
    bytes.extend_from_slice(BRACKETED_PASTE_START);
    bytes.extend_from_slice(text.as_bytes());
    bytes.extend_from_slice(BRACKETED_PASTE_END);
    bytes
}

fn encode_character(character: char, modifiers: KeyModifiers) -> Vec<u8> {
    let bytes = if modifiers.contains(KeyModifiers::CONTROL) {
        match character.to_ascii_uppercase() {
            '@' | ' ' | '2' => vec![0],
            '[' | '3' => vec![27],
            '\\' | '4' => vec![28],
            ']' | '5' => vec![29],
            '^' | '6' => vec![30],
            '_' | '-' | '7' => vec![31],
            '?' | '8' => vec![127],
            control @ 'A'..='Z' => vec![control as u8 - b'A' + 1],
            _ => character.to_string().into_bytes(),
        }
    } else {
        character.to_string().into_bytes()
    };

    alt_prefixed(bytes, modifiers)
}

fn cursor_key(final_byte: u8, modifiers: KeyModifiers, application_cursor: bool) -> Vec<u8> {
    if let Some(parameter) = modifier_parameter(modifiers) {
        format!("\x1b[1;{parameter}{}", final_byte as char).into_bytes()
    } else if application_cursor {
        vec![0x1b, b'O', final_byte]
    } else {
        vec![0x1b, b'[', final_byte]
    }
}

fn back_tab(modifiers: KeyModifiers) -> Vec<u8> {
    if modifiers.difference(KeyModifiers::SHIFT).is_empty() {
        b"\x1b[Z".to_vec()
    } else {
        let parameter = modifier_parameter(modifiers).expect("BackTab has at least one modifier");
        format!("\x1b[1;{parameter}Z").into_bytes()
    }
}

fn tilde_key(code: u8, modifiers: KeyModifiers) -> Vec<u8> {
    if let Some(parameter) = modifier_parameter(modifiers) {
        format!("\x1b[{code};{parameter}~").into_bytes()
    } else {
        format!("\x1b[{code}~").into_bytes()
    }
}

fn function_key(number: u8, modifiers: KeyModifiers) -> Vec<u8> {
    if number <= 4 {
        let final_byte = b'P' + number - 1;
        if let Some(parameter) = modifier_parameter(modifiers) {
            format!("\x1b[1;{parameter}{}", final_byte as char).into_bytes()
        } else {
            vec![0x1b, b'O', final_byte]
        }
    } else {
        let code = match number {
            5 => 15,
            6 => 17,
            7 => 18,
            8 => 19,
            9 => 20,
            10 => 21,
            11 => 23,
            12 => 24,
            _ => unreachable!("function key is range-checked by encode_key"),
        };
        tilde_key(code, modifiers)
    }
}

fn modifier_parameter(modifiers: KeyModifiers) -> Option<u8> {
    let mut parameter = 1;
    if modifiers.contains(KeyModifiers::SHIFT) {
        parameter += 1;
    }
    if modifiers.contains(KeyModifiers::ALT) {
        parameter += 2;
    }
    if modifiers.contains(KeyModifiers::CONTROL) {
        parameter += 4;
    }
    (parameter > 1).then_some(parameter)
}

fn alt_prefixed(mut bytes: Vec<u8>, modifiers: KeyModifiers) -> Vec<u8> {
    if modifiers.contains(KeyModifiers::ALT) {
        bytes.insert(0, 0x1b);
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_characters_use_terminal_bytes() {
        let key = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(encode_key(key, false), Some(vec![3]));
    }

    #[test]
    fn unicode_input_stays_utf8() {
        let key = KeyEvent::new(KeyCode::Char('λ'), KeyModifiers::NONE);
        assert_eq!(encode_key(key, false), Some("λ".as_bytes().to_vec()));
    }

    #[test]
    fn alt_characters_are_escape_prefixed() {
        let key = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT);
        assert_eq!(encode_key(key, false), Some(vec![0x1b, b'x']));
    }

    #[test]
    fn application_cursor_mode_uses_ss3_arrows() {
        let key = KeyEvent::new(KeyCode::Left, KeyModifiers::NONE);
        assert_eq!(encode_key(key, true), Some(b"\x1bOD".to_vec()));
    }

    #[test]
    fn modified_navigation_uses_xterm_modifier_parameters() {
        let key = KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL);
        assert_eq!(encode_key(key, true), Some(b"\x1b[1;5D".to_vec()));

        let key = KeyEvent::new(KeyCode::PageDown, KeyModifiers::SHIFT | KeyModifiers::ALT);
        assert_eq!(encode_key(key, false), Some(b"\x1b[6;4~".to_vec()));
    }

    #[test]
    fn modified_function_keys_use_xterm_modifier_parameters() {
        let key = KeyEvent::new(KeyCode::F(2), KeyModifiers::CONTROL);
        assert_eq!(encode_key(key, false), Some(b"\x1b[1;5Q".to_vec()));

        let key = KeyEvent::new(KeyCode::F(5), KeyModifiers::ALT);
        assert_eq!(encode_key(key, false), Some(b"\x1b[15;3~".to_vec()));
    }

    #[test]
    fn modified_back_tab_preserves_extra_modifiers() {
        let key = KeyEvent::new(
            KeyCode::BackTab,
            KeyModifiers::SHIFT | KeyModifiers::CONTROL,
        );
        assert_eq!(encode_key(key, false), Some(b"\x1b[1;6Z".to_vec()));
    }

    #[test]
    fn bracketed_paste_preserves_payload_boundaries() {
        assert_eq!(
            encode_paste("one\ntwo", true),
            b"\x1b[200~one\ntwo\x1b[201~"
        );
        assert_eq!(encode_paste("one\ntwo", false), b"one\ntwo");
    }
}
