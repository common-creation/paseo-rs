//! The bytes that a named key sends (upstream `terminal-key-input.ts`).

/// What the running program asked of the keyboard.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct KeyMode {
    pub(super) application_cursor: bool,
    pub(super) enter: ModifiedEnter,
}

/// How Enter tells its modifiers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ModifiedEnter {
    #[default]
    Plain,
    Kitty,
    Win32,
}

/// Upstream `resolveTerminalKeyToken`: a key such as `Enter` or `C-M-Left`, or else the text as it
/// is.
pub(crate) fn resolve(input: &str, mode: KeyMode) -> String {
    if input.contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
        return input.to_owned();
    }
    let mut key = Key::default();
    let mut token = input;
    while let Some((prefix, rest)) = token.split_at_checked(2).filter(|(_, r)| !r.is_empty()) {
        match prefix {
            "C-" => key.ctrl = true,
            "M-" => key.alt = true,
            "S-" => key.shift = true,
            _ => break,
        }
        token = rest;
    }
    key.encode(token, mode).unwrap_or_else(|| input.to_owned())
}

#[derive(Default)]
struct Key {
    ctrl: bool,
    alt: bool,
    shift: bool,
}

impl Key {
    /// None for what is no key.
    fn encode(&self, token: &str, mode: KeyMode) -> Option<String> {
        let mut chars = token.chars();
        if let (Some(char), None) = (chars.next(), chars.next()) {
            return Some(self.printable(char));
        }
        let arrow = |last| match (mode.application_cursor, self.modifiers()) {
            (true, 1) => format!("\x1bO{last}"),
            _ => self.csi(last),
        };
        let function = |last| match self.modifiers() {
            1 => format!("\x1bO{last}"),
            _ => self.csi(last),
        };
        Some(match token {
            "Enter" => match (mode.enter, self.modifiers()) {
                (_, 1) | (ModifiedEnter::Plain, _) => "\r".to_owned(),
                (ModifiedEnter::Kitty, modifiers) => format!("\x1b[13;{modifiers}u"),
                (ModifiedEnter::Win32, _) => {
                    let state = 0x10 * u8::from(self.shift)
                        + 0x08 * u8::from(self.ctrl)
                        + 0x02 * u8::from(self.alt);
                    format!("\x1b[13;28;13;1;{state};1_")
                }
            },
            "Tab" if self.shift && !self.ctrl && !self.alt => "\x1b[Z".to_owned(),
            "Tab" => self.after_alt("\t"),
            "Backspace" | "BSpace" => self.after_alt("\x7f"),
            "Escape" => "\x1b".to_owned(),
            "Space" => self.printable(' '),
            "Up" | "ArrowUp" => arrow('A'),
            "Down" | "ArrowDown" => arrow('B'),
            "Right" | "ArrowRight" => arrow('C'),
            "Left" | "ArrowLeft" => arrow('D'),
            "Home" => self.csi('H'),
            "End" => self.csi('F'),
            "Insert" => self.tilde(2),
            "Delete" => self.tilde(3),
            "PageUp" => self.tilde(5),
            "PageDown" => self.tilde(6),
            "F1" => function('P'),
            "F2" => function('Q'),
            "F3" => function('R'),
            "F4" => function('S'),
            "F5" => self.tilde(15),
            "F6" => self.tilde(17),
            "F7" => self.tilde(18),
            "F8" => self.tilde(19),
            "F9" => self.tilde(20),
            "F10" => self.tilde(21),
            "F11" => self.tilde(23),
            "F12" => self.tilde(24),
            _ => return None,
        })
    }

    fn modifiers(&self) -> u8 {
        1 + u8::from(self.shift) + 2 * u8::from(self.alt) + 4 * u8::from(self.ctrl)
    }

    fn csi(&self, last: char) -> String {
        match self.modifiers() {
            1 => format!("\x1b[{last}"),
            modifiers => format!("\x1b[1;{modifiers}{last}"),
        }
    }

    fn tilde(&self, number: u8) -> String {
        match self.modifiers() {
            1 => format!("\x1b[{number}~"),
            modifiers => format!("\x1b[{number};{modifiers}~"),
        }
    }

    fn after_alt(&self, sequence: &str) -> String {
        let alt = if self.alt { "\x1b" } else { "" };
        format!("{alt}{sequence}")
    }

    fn printable(&self, char: char) -> String {
        if !self.ctrl {
            let text = if self.shift {
                char.to_uppercase().collect()
            } else {
                char.to_string()
            };
            return self.after_alt(&text);
        }
        let control = match char.to_ascii_uppercase() {
            letter @ 'A'..='Z' => letter as u8 - 64,
            ' ' | '@' | '2' => 0x00,
            '[' | '3' => 0x1b,
            '\\' | '4' => 0x1c,
            ']' | '5' => 0x1d,
            '^' | '6' => 0x1e,
            '_' | '/' | '7' => 0x1f,
            '8' | '?' => 0x7f,
            other => other as u8 & 0x1f,
        };
        self.after_alt(&char::from(control).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_their_modifiers() {
        for (input, sent) in [
            ("Enter", "\r"),
            ("S-Enter", "\r"),
            ("Tab", "\t"),
            ("S-Tab", "\x1b[Z"),
            ("Escape", "\x1b"),
            ("Space", " "),
            ("C-Space", "\x00"),
            ("BSpace", "\x7f"),
            ("M-BSpace", "\x1b\x7f"),
            ("C-r", "\x12"),
            ("C-M-r", "\x1b\x12"),
            ("C-[", "\x1b"),
            ("S-a", "A"),
            ("M-x", "\x1bx"),
            ("Up", "\x1b[A"),
            ("C-M-Left", "\x1b[1;7D"),
            ("Home", "\x1b[H"),
            ("Delete", "\x1b[3~"),
            ("S-F5", "\x1b[15;2~"),
            ("F1", "\x1bOP"),
            ("C-F1", "\x1b[1;5P"),
        ] {
            assert_eq!(resolve(input, KeyMode::default()), sent, "{input}");
        }
        let cursor = KeyMode {
            application_cursor: true,
            ..KeyMode::default()
        };
        assert_eq!(resolve("Up", cursor), "\x1bOA");
        assert_eq!(resolve("S-Up", cursor), "\x1b[1;2A");
        for (enter, sent) in [
            (ModifiedEnter::Kitty, "\x1b[13;2u"),
            (ModifiedEnter::Win32, "\x1b[13;28;13;1;16;1_"),
        ] {
            let mode = KeyMode {
                enter,
                ..KeyMode::default()
            };
            assert_eq!(resolve("S-Enter", mode), sent);
            assert_eq!(resolve("Enter", mode), "\r");
        }
    }

    #[test]
    fn anything_else_is_text() {
        for text in ["", "echo hi", "C-", "C-Nope", "ls\n", "日本語", "é"] {
            assert_eq!(resolve(text, KeyMode::default()), text);
        }
    }
}
