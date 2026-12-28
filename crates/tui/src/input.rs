//! The box to write in.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_width::UnicodeWidthChar;

#[derive(Debug, Default, Clone)]
pub struct Input {
    text: String,
    /// In bytes, always between two characters.
    cursor: usize,
}

impl Input {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn set(&mut self, text: &str) {
        text.clone_into(&mut self.text);
        self.cursor = self.text.len();
    }

    pub fn take(&mut self) -> String {
        self.cursor = 0;
        std::mem::take(&mut self.text)
    }

    pub fn insert(&mut self, text: &str) {
        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
    }

    /// Returns whether the key was one for writing.
    pub fn key(&mut self, key: KeyEvent) -> bool {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            // Windows reports AltGr, needed for characters such as @, as both.
            KeyCode::Char(c) if control == alt => self.insert(c.encode_utf8(&mut [0; 4])),
            KeyCode::Char('j') if control => self.insert("\n"),
            KeyCode::Char('a') if control => self.cursor = self.line_start(),
            KeyCode::Char('e') if control => self.cursor = self.line_end(),
            KeyCode::Char('w') if control => self.remove(self.word_start(), self.cursor),
            KeyCode::Char('u') if control => self.remove(self.line_start(), self.cursor),
            KeyCode::Char('k') if control => self.remove(self.cursor, self.line_end()),
            KeyCode::Char('b') if alt => self.cursor = self.word_start(),
            KeyCode::Char('f') if alt => self.cursor = self.word_end(),
            KeyCode::Backspace if alt || control => self.remove(self.word_start(), self.cursor),
            KeyCode::Backspace => self.remove(self.before(), self.cursor),
            KeyCode::Delete => self.remove(self.cursor, self.after()),
            KeyCode::Left if alt || control => self.cursor = self.word_start(),
            KeyCode::Right if alt || control => self.cursor = self.word_end(),
            KeyCode::Left => self.cursor = self.before(),
            KeyCode::Right => self.cursor = self.after(),
            KeyCode::Home => self.cursor = self.line_start(),
            KeyCode::End => self.cursor = self.line_end(),
            KeyCode::Up if self.text[..self.cursor].contains('\n') => self.vertical(true),
            KeyCode::Down if self.text[self.cursor..].contains('\n') => self.vertical(false),
            _ => return false,
        }
        true
    }

    fn remove(&mut self, from: usize, to: usize) {
        self.text.replace_range(from..to, "");
        self.cursor = from;
    }

    fn before(&self) -> usize {
        let previous = self.text[..self.cursor].chars().next_back();
        self.cursor - previous.map_or(0, char::len_utf8)
    }

    fn after(&self) -> usize {
        let next = self.text[self.cursor..].chars().next();
        self.cursor + next.map_or(0, char::len_utf8)
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor].rfind('\n').map_or(0, |at| at + 1)
    }

    fn line_end(&self) -> usize {
        self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |at| self.cursor + at)
    }

    fn word_start(&self) -> usize {
        let before = self.text[..self.cursor].trim_end();
        before
            .char_indices()
            .rfind(|(_, c)| c.is_whitespace())
            .map_or(0, |(at, c)| at + c.len_utf8())
    }

    fn word_end(&self) -> usize {
        let after = &self.text[self.cursor..];
        let spaces = after.len() - after.trim_start().len();
        after[spaces..]
            .find(char::is_whitespace)
            .map_or(self.text.len(), |at| self.cursor + spaces + at)
    }

    fn vertical(&mut self, up: bool) {
        let column = self.text[self.line_start()..self.cursor].chars().count();
        self.cursor = if up {
            self.line_start() - 1
        } else {
            self.line_end() + 1
        };
        let start = self.line_start();
        let line = &self.text[start..self.line_end()];
        self.cursor = start
            + line
                .char_indices()
                .nth(column)
                .map_or(line.len(), |(at, _)| at);
    }

    /// The text cut in rows of `width` columns, and where the cursor is, as
    /// row and column.
    pub fn rows(&self, width: usize) -> (Vec<String>, (usize, usize)) {
        let mut rows = vec![String::new()];
        let mut column = 0;
        let mut cursor = (0, 0);
        for (at, c) in self.text.char_indices() {
            let wide = c.width().unwrap_or(0);
            if c != '\n' && column + wide > width.max(2) {
                rows.push(String::new());
                column = 0;
            }
            if at == self.cursor {
                cursor = (rows.len() - 1, column);
            }
            if c == '\n' {
                rows.push(String::new());
                column = 0;
            } else {
                rows.last_mut().expect("there is a row").push(c);
                column += wide;
            }
        }
        if self.cursor == self.text.len() {
            cursor = (rows.len() - 1, column);
        }
        (rows, cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(input: &mut Input, code: KeyCode, modifiers: KeyModifiers) {
        assert!(input.key(KeyEvent::new(code, modifiers)));
    }

    #[test]
    fn editing_respects_characters_and_words() {
        let mut input = Input::default();
        input.insert("perché no");
        press(&mut input, KeyCode::Left, KeyModifiers::ALT);
        press(&mut input, KeyCode::Left, KeyModifiers::NONE);
        press(&mut input, KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(input.text(), "perch no");
        press(&mut input, KeyCode::Right, KeyModifiers::ALT);
        press(&mut input, KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert_eq!(input.text(), "perch ");
        press(
            &mut input,
            KeyCode::Char('@'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        );
        assert_eq!(input.text(), "perch @");
    }

    #[test]
    fn the_cursor_moves_between_lines() {
        let mut input = Input::default();
        input.insert("long line\nab\nanother");
        press(&mut input, KeyCode::Up, KeyModifiers::NONE);
        press(&mut input, KeyCode::Char('!'), KeyModifiers::NONE);
        assert_eq!(input.text(), "long line\nab!\nanother");
        assert_eq!(input.rows(4).1, (3, 3));
        press(&mut input, KeyCode::Up, KeyModifiers::NONE);
        // On the first line the key is for whoever is around the box.
        assert!(!input.key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)));
    }

    #[test]
    fn rows_follow_the_width() {
        let mut input = Input::default();
        input.insert("abcdef\ng");
        let (rows, cursor) = input.rows(4);
        assert_eq!(rows, ["abcd", "ef", "g"]);
        assert_eq!(cursor, (2, 1));
    }
}
