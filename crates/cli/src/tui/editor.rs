//! The message box: text, cursor and input history.

use unicode_width::UnicodeWidthChar;

#[derive(Default)]
pub struct Editor {
    text: String,
    /// Byte offset, always on a character boundary.
    cursor: usize,
    history: Vec<String>,
    /// Position in `history` while browsing it.
    browsing: Option<usize>,
    /// What was typed before browsing started.
    draft: String,
}

impl Editor {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn before_cursor(&self) -> &str {
        &self.text[..self.cursor]
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn set(&mut self, text: &str) {
        self.text = text.to_string();
        self.cursor = self.text.len();
        self.browsing = None;
    }

    /// Empty the box, returning what was in it.
    pub fn take(&mut self) -> String {
        self.cursor = 0;
        self.browsing = None;
        std::mem::take(&mut self.text)
    }

    pub fn remember(&mut self, text: &str) {
        if self.history.last().map(String::as_str) != Some(text) {
            self.history.push(text.to_string());
        }
    }

    pub fn insert(&mut self, text: &str) {
        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
        self.browsing = None;
    }

    /// Replace the `len` bytes before the cursor.
    pub fn replace_before(&mut self, len: usize, with: &str) {
        self.remove(self.cursor - len..self.cursor);
        self.insert(with);
    }

    fn remove(&mut self, range: std::ops::Range<usize>) {
        self.cursor = range.start;
        self.text.replace_range(range, "");
        self.browsing = None;
    }

    /// Start of the character before the cursor, with its combining marks.
    fn previous(&self) -> usize {
        self.before_cursor()
            .char_indices()
            .rev()
            .find(|(_, c)| c.width() != Some(0))
            .map_or(0, |(index, _)| index)
    }

    fn next(&self) -> usize {
        let rest = &self.text[self.cursor..];
        rest.char_indices()
            .skip(1)
            .find(|(_, c)| c.width() != Some(0))
            .map_or(self.text.len(), |(index, _)| self.cursor + index)
    }

    fn previous_word(&self) -> usize {
        let trimmed = self.before_cursor().trim_end();
        trimmed
            .char_indices()
            .rev()
            .find(|(_, c)| c.is_whitespace())
            .map_or(0, |(index, c)| index + c.len_utf8())
    }

    fn next_word(&self) -> usize {
        let rest = &self.text[self.cursor..];
        let skipped = rest.len() - rest.trim_start().len();
        rest[skipped..]
            .find(char::is_whitespace)
            .map_or(self.text.len(), |index| self.cursor + skipped + index)
    }

    fn line_start(&self) -> usize {
        self.before_cursor()
            .rfind('\n')
            .map_or(0, |index| index + 1)
    }

    fn line_end(&self) -> usize {
        self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |index| self.cursor + index)
    }

    pub fn left(&mut self) {
        self.cursor = self.previous();
    }
    pub fn right(&mut self) {
        self.cursor = self.next();
    }
    pub fn word_left(&mut self) {
        self.cursor = self.previous_word();
    }
    pub fn word_right(&mut self) {
        self.cursor = self.next_word();
    }
    pub fn home(&mut self) {
        self.cursor = self.line_start();
    }
    pub fn end(&mut self) {
        self.cursor = self.line_end();
    }
    pub fn backspace(&mut self) {
        // One character at a time, so a mark can be removed on its own.
        let start = self
            .before_cursor()
            .char_indices()
            .next_back()
            .map_or(0, |(index, _)| index);
        self.remove(start..self.cursor);
    }
    pub fn delete(&mut self) {
        self.remove(self.cursor..self.next());
    }
    pub fn delete_word(&mut self) {
        self.remove(self.previous_word()..self.cursor);
    }
    pub fn delete_to_start(&mut self) {
        self.remove(self.line_start()..self.cursor);
    }
    pub fn delete_to_end(&mut self) {
        let start = self.cursor;
        self.remove(start..self.line_end());
    }

    /// Up one line, or back through history from the first line.
    pub fn up(&mut self) {
        let start = self.line_start();
        if start > 0 {
            let column = self.text[start..self.cursor].chars().count();
            self.cursor = start - 1;
            self.move_to_column(column);
            return;
        }
        let index = match self.browsing {
            Some(0) => return,
            Some(index) => index - 1,
            None if self.history.is_empty() => return,
            None => {
                self.draft = self.text.clone();
                self.history.len() - 1
            }
        };
        self.browse(index);
    }

    /// Down one line, or forward through history from the last line.
    pub fn down(&mut self) {
        let end = self.line_end();
        if end < self.text.len() {
            let column = self.text[self.line_start()..self.cursor].chars().count();
            self.cursor = end + 1;
            self.move_to_column(column);
            return;
        }
        match self.browsing {
            Some(index) if index + 1 < self.history.len() => self.browse(index + 1),
            Some(_) => {
                let draft = std::mem::take(&mut self.draft);
                self.set(&draft);
            }
            None => {}
        }
    }

    fn browse(&mut self, index: usize) {
        let text = self.history[index].clone();
        self.set(&text);
        self.browsing = Some(index);
    }

    fn move_to_column(&mut self, column: usize) {
        let start = self.line_start();
        let line = &self.text[start..self.line_end()];
        self.cursor = start
            + line
                .char_indices()
                .nth(column)
                .map_or(line.len(), |(index, _)| index);
    }

    /// Text split into rows of at most `width` cells, and the cursor's
    /// (row, column).
    pub fn rows(&self, width: usize) -> (Vec<String>, (usize, usize)) {
        let mut rows = vec![String::new()];
        let mut used = 0;
        let mut cursor = (0, 0);
        for (index, c) in self.text.char_indices() {
            let cells = c.width().unwrap_or(0);
            if c != '\n' && used + cells > width {
                rows.push(String::new());
                used = 0;
            }
            if index == self.cursor {
                cursor = (rows.len() - 1, used);
            }
            if c == '\n' {
                rows.push(String::new());
                used = 0;
            } else {
                rows.last_mut().expect("starts with one row").push(c);
                used += cells;
            }
        }
        if self.cursor == self.text.len() {
            if used >= width {
                rows.push(String::new());
                used = 0;
            }
            cursor = (rows.len() - 1, used);
        }
        (rows, cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(text: &str) -> Editor {
        let mut editor = Editor::default();
        editor.insert(text);
        editor
    }

    #[test]
    fn edits_happen_at_the_cursor() {
        let mut editor = typed("fix the bug");
        editor.word_left();
        editor.insert("big ");
        assert_eq!(editor.text(), "fix the big bug");
        editor.delete_word();
        editor.home();
        editor.delete();
        assert_eq!(editor.text(), "ix the bug");
        editor.end();
        editor.backspace();
        editor.left();
        editor.delete_to_end();
        assert_eq!(editor.text(), "ix the b");
    }

    #[test]
    fn vietnamese_text_moves_by_whole_letters() {
        // The last letter is written as a base letter plus a combining mark.
        let mut editor = typed("sửa lo\u{302}");
        editor.left();
        assert_eq!(editor.before_cursor(), "sửa l");
        editor.right();
        assert_eq!(editor.before_cursor(), "sửa lo\u{302}");
        editor.home();
        editor.right();
        editor.right();
        editor.backspace();
        assert_eq!(editor.text(), "sa lo\u{302}");
    }

    #[test]
    fn arrows_move_between_lines_then_through_history() {
        let mut editor = typed("");
        editor.remember("first");
        editor.remember("second");
        editor.insert("one\ntwo");
        editor.up();
        assert_eq!(editor.before_cursor(), "one");
        editor.up();
        assert_eq!(editor.text(), "second");
        editor.up();
        editor.up();
        assert_eq!(editor.text(), "first");
        editor.down();
        editor.down();
        assert_eq!(editor.text(), "one\ntwo");
    }

    #[test]
    fn rows_wrap_and_track_the_cursor() {
        assert_eq!(
            typed("abcdef").rows(4),
            (vec!["abcd".into(), "ef".into()], (1, 2))
        );
        assert_eq!(typed("abcd").rows(4).1, (1, 0));
        let mut editor = typed("ab\ncd");
        editor.up();
        assert_eq!(editor.rows(10), (vec!["ab".into(), "cd".into()], (0, 2)));
    }
}
