//! The line being typed in an attached terminal: cursor movement, editing and a history of the
//! lines sent. No terminal here, so it can be tested; `attach` draws it.

#[derive(Default)]
pub struct Editor {
    buf: Vec<char>,
    cursor: usize,
    history: Vec<String>,
    /// The history entry shown instead of the line being typed, and that line while it is away.
    shown: Option<usize>,
    draft: String,
}

impl Editor {
    pub fn text(&self) -> String {
        self.buf.iter().collect()
    }

    /// Cursor position in characters.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    fn set(&mut self, text: &str) {
        self.buf = text.chars().collect();
        self.cursor = self.buf.len();
    }

    /// A history entry that is shown becomes the line being edited.
    fn settle(&mut self) {
        self.shown = None;
    }

    pub fn insert(&mut self, c: char) {
        self.settle();
        self.buf.insert(self.cursor, c);
        self.cursor += 1;
    }

    pub fn insert_str(&mut self, text: &str) {
        text.chars().filter(|c| !c.is_control()).for_each(|c| self.insert(c));
    }

    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            self.settle();
            self.cursor -= 1;
            self.buf.remove(self.cursor);
        }
    }

    pub fn delete(&mut self) {
        if self.cursor < self.buf.len() {
            self.settle();
            self.buf.remove(self.cursor);
        }
    }

    pub fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.buf.len());
    }

    pub fn home(&mut self) {
        self.cursor = 0;
    }

    pub fn end(&mut self) {
        self.cursor = self.buf.len();
    }

    pub fn word_left(&mut self) {
        while self.cursor > 0 && self.buf[self.cursor - 1] == ' ' {
            self.cursor -= 1;
        }
        while self.cursor > 0 && self.buf[self.cursor - 1] != ' ' {
            self.cursor -= 1;
        }
    }

    pub fn word_right(&mut self) {
        while self.cursor < self.buf.len() && self.buf[self.cursor] == ' ' {
            self.cursor += 1;
        }
        while self.cursor < self.buf.len() && self.buf[self.cursor] != ' ' {
            self.cursor += 1;
        }
    }

    /// Deletes the word before the cursor.
    pub fn delete_word(&mut self) {
        let end = self.cursor;
        self.word_left();
        self.settle();
        self.buf.drain(self.cursor..end);
    }

    pub fn kill_to_start(&mut self) {
        self.settle();
        self.buf.drain(..self.cursor);
        self.cursor = 0;
    }

    pub fn kill_to_end(&mut self) {
        self.settle();
        self.buf.truncate(self.cursor);
    }

    /// The previous line of the history.
    pub fn up(&mut self) {
        let next = match self.shown {
            None if self.history.is_empty() => return,
            None => {
                self.draft = self.text();
                self.history.len() - 1
            }
            Some(0) => return,
            Some(i) => i - 1,
        };
        self.shown = Some(next);
        let text = self.history[next].clone();
        self.set(&text);
    }

    /// The next line of the history, and at its end the line that was being typed.
    pub fn down(&mut self) {
        let Some(i) = self.shown else { return };
        if i + 1 < self.history.len() {
            self.shown = Some(i + 1);
            let text = self.history[i + 1].clone();
            self.set(&text);
        } else {
            self.shown = None;
            let draft = std::mem::take(&mut self.draft);
            self.set(&draft);
        }
    }

    /// The line is done: it goes to the history (unless empty or the same as the last) and the
    /// editor is empty again.
    pub fn submit(&mut self) -> String {
        let line = self.text();
        if !line.trim().is_empty() && self.history.last() != Some(&line) {
            self.history.push(line.clone());
        }
        self.buf.clear();
        self.cursor = 0;
        self.shown = None;
        self.draft.clear();
        line
    }

    /// Pasted text: its lines are done as they end, except the last, which stays to be edited
    /// (a single line copied with its line break is therefore not sent). Returns the lines done.
    pub fn paste(&mut self, text: &str) -> Vec<String> {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let text = text.strip_suffix('\n').unwrap_or(&text);
        let mut done = Vec::new();
        let mut parts = text.split('\n').peekable();
        while let Some(part) = parts.next() {
            self.insert_str(part);
            if parts.peek().is_some() {
                done.push(self.submit());
            }
        }
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(ed: &mut Editor, text: &str) {
        text.chars().for_each(|c| ed.insert(c));
    }

    #[test]
    fn edits_in_the_middle() {
        let mut ed = Editor::default();
        typed(&mut ed, "page=1");
        ed.left();
        ed.left();
        ed.insert('X');
        assert_eq!((ed.text().as_str(), ed.cursor()), ("pageX=1", 5));
        ed.backspace();
        ed.delete();
        assert_eq!(ed.text(), "page1");
        ed.home();
        ed.kill_to_end();
        assert!(ed.is_empty());
    }

    #[test]
    fn words() {
        let mut ed = Editor::default();
        typed(&mut ed, "xml= a  bc");
        ed.delete_word();
        assert_eq!(ed.text(), "xml= a  ");
        ed.word_left();
        assert_eq!(ed.cursor(), 5);
        ed.word_right();
        assert_eq!(ed.cursor(), 6);
        ed.kill_to_start();
        assert_eq!(ed.text(), "  ");
    }

    #[test]
    fn history_up_and_down() {
        let mut ed = Editor::default();
        typed(&mut ed, "one");
        ed.submit();
        typed(&mut ed, "two");
        ed.submit();
        typed(&mut ed, "two");
        ed.submit();
        typed(&mut ed, "draft");
        ed.up();
        assert_eq!(ed.text(), "two");
        ed.down();
        assert_eq!(ed.text(), "draft");
        ed.up();
        ed.up();
        assert_eq!(ed.text(), "one", "the repeated line is there once");
        ed.up();
        assert_eq!(ed.text(), "one");
        // a line of the history is edited, not replaced
        ed.insert('!');
        assert_eq!(ed.text(), "one!");
        ed.up();
        ed.down();
        assert_eq!(ed.text(), "one!", "going back down returns to what was being typed");
        ed.down();
        assert_eq!(ed.text(), "one!");
    }

    #[test]
    fn paste_keeps_the_last_line_to_edit() {
        let mut ed = Editor::default();
        assert!(ed.paste("page=1\r\n").is_empty());
        assert_eq!(ed.text(), "page=1");
        assert_eq!(ed.paste("\nvm.run=2\npage=3\n"), vec!["page=1", "vm.run=2"]);
        assert_eq!(ed.text(), "page=3");
        ed.insert_str("a\tb");
        assert_eq!(ed.text(), "page=3ab", "control characters are dropped");
    }
}
