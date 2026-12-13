//! Multiline prompt editor. Pasted text is kept verbatim; nothing is truncated or collapsed.
use unicode_width::UnicodeWidthChar;

#[derive(Default)]
pub struct Composer {
    pub buf: Vec<char>,
    pub cur: usize,
    history: Vec<String>,
    hist_pos: Option<usize>,
    stash: String,
}

fn cw(c: char) -> usize {
    c.width().unwrap_or(0)
}

impl Composer {
    pub fn text(&self) -> String {
        self.buf.iter().collect()
    }
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }
    pub fn set(&mut self, s: &str) {
        self.buf = s.chars().collect();
        self.cur = self.buf.len();
    }
    pub fn clear(&mut self) {
        self.buf.clear();
        self.cur = 0;
        self.hist_pos = None;
    }
    pub fn submit(&mut self) -> String {
        let t = self.text();
        if !t.trim().is_empty() && self.history.last() != Some(&t) {
            self.history.push(t.clone());
        }
        self.clear();
        t
    }
    pub fn insert(&mut self, c: char) {
        self.buf.insert(self.cur, c);
        self.cur += 1;
    }
    pub fn paste(&mut self, s: &str) {
        let norm = s.replace("\r\n", "\n").replace('\r', "\n");
        for c in norm.chars() {
            if c == '\t' {
                for _ in 0..4 {
                    self.insert(' ');
                }
            } else if c == '\n' || !c.is_control() {
                self.insert(c);
            }
        }
    }
    pub fn backspace(&mut self) {
        if self.cur > 0 {
            self.cur -= 1;
            self.buf.remove(self.cur);
        }
    }
    pub fn delete(&mut self) {
        if self.cur < self.buf.len() {
            self.buf.remove(self.cur);
        }
    }
    pub fn left(&mut self) {
        self.cur = self.cur.saturating_sub(1);
    }
    pub fn right(&mut self) {
        self.cur = (self.cur + 1).min(self.buf.len());
    }
    fn line_start(&self, at: usize) -> usize {
        self.buf[..at]
            .iter()
            .rposition(|c| *c == '\n')
            .map(|i| i + 1)
            .unwrap_or(0)
    }
    fn line_end(&self, at: usize) -> usize {
        self.buf[at..]
            .iter()
            .position(|c| *c == '\n')
            .map(|i| at + i)
            .unwrap_or(self.buf.len())
    }
    pub fn home(&mut self) {
        self.cur = self.line_start(self.cur);
    }
    pub fn end(&mut self) {
        self.cur = self.line_end(self.cur);
    }
    pub fn kill_to_start(&mut self) {
        let s = self.line_start(self.cur);
        self.buf.drain(s..self.cur);
        self.cur = s;
    }
    pub fn kill_word(&mut self) {
        let mut i = self.cur;
        while i > 0 && self.buf[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !self.buf[i - 1].is_whitespace() {
            i -= 1;
        }
        self.buf.drain(i..self.cur);
        self.cur = i;
    }
    pub fn on_first_line(&self) -> bool {
        !self.buf[..self.cur].contains(&'\n')
    }
    pub fn on_last_line(&self) -> bool {
        !self.buf[self.cur..].contains(&'\n')
    }
    pub fn up(&mut self) {
        let s = self.line_start(self.cur);
        if s == 0 {
            self.cur = 0;
            return;
        }
        let col = self.cur - s;
        let ps = self.line_start(s - 1);
        self.cur = (ps + col).min(s - 1);
    }
    pub fn down(&mut self) {
        let e = self.line_end(self.cur);
        if e >= self.buf.len() {
            self.cur = self.buf.len();
            return;
        }
        let col = self.cur - self.line_start(self.cur);
        let ns = e + 1;
        self.cur = (ns + col).min(self.line_end(ns));
    }
    pub fn history_prev(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let pos = match self.hist_pos {
            None => {
                self.stash = self.text();
                self.history.len() - 1
            }
            Some(p) => p.saturating_sub(1),
        };
        self.hist_pos = Some(pos);
        let h = self.history[pos].clone();
        self.set(&h);
    }
    pub fn history_next(&mut self) {
        if let Some(p) = self.hist_pos {
            if p + 1 < self.history.len() {
                self.hist_pos = Some(p + 1);
                let h = self.history[p + 1].clone();
                self.set(&h);
            } else {
                self.hist_pos = None;
                let s = self.stash.clone();
                self.set(&s);
            }
        }
    }

    /// Wrapped rows and the cursor (row, col) within them.
    pub fn layout(&self, width: usize) -> (Vec<String>, (usize, usize)) {
        let width = width.max(4);
        let mut rows: Vec<String> = Vec::new();
        let mut cursor = (0, 0);
        let mut idx = 0usize;
        let text: Vec<char> = self.buf.clone();
        let mut lines: Vec<&[char]> = text.split(|c| *c == '\n').collect();
        if lines.is_empty() {
            lines.push(&[]);
        }
        for line in lines {
            let mut row = String::new();
            let mut w = 0;
            let start_idx = idx;
            if self.cur == start_idx && line.is_empty() {
                cursor = (rows.len(), 0);
            }
            for (k, c) in line.iter().enumerate() {
                if w + cw(*c) > width {
                    rows.push(std::mem::take(&mut row));
                    w = 0;
                }
                if idx == self.cur {
                    cursor = (rows.len(), w);
                }
                row.push(*c);
                w += cw(*c);
                idx += 1;
                if k + 1 == line.len() && idx == self.cur {
                    cursor = (rows.len(), w.min(width));
                }
            }
            if line.is_empty() {
                idx += 0;
            }
            rows.push(row);
            idx += 1; // the newline
        }
        if self.cur == self.buf.len() && self.buf.last() == Some(&'\n') {
            cursor = (rows.len() - 1, 0);
        }
        (rows, cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_is_verbatim_multiline_and_large() {
        let mut c = Composer::default();
        let big: String = (0..2000).map(|i| format!("line {i}\r\n")).collect();
        c.paste(&big);
        assert_eq!(c.text().lines().count(), 2000);
        assert!(c.text().starts_with("line 0\nline 1\n"));
        assert!(!c.text().contains('\r'));
    }

    #[test]
    fn cursor_navigation_across_lines() {
        let mut c = Composer::default();
        c.paste("abc\nde\nfghij");
        c.up();
        assert_eq!(c.cur, 6); // end of "de"
        c.up();
        assert_eq!(c.cur, 2);
        c.down();
        c.down();
        assert_eq!(c.cur, 9); // column 2 of "fghij"
        c.home();
        assert_eq!(c.cur, 7);
        c.right();
        c.right();
        c.kill_to_start();
        assert_eq!(c.text(), "abc\nde\nhij");
    }

    #[test]
    fn layout_wraps_and_tracks_cursor() {
        let mut c = Composer::default();
        c.paste("0123456789abcdef");
        let (rows, cur) = c.layout(10);
        assert_eq!(rows, vec!["0123456789".to_string(), "abcdef".to_string()]);
        assert_eq!(cur, (1, 6));
        c.paste("\n");
        let (rows, cur) = c.layout(10);
        assert_eq!(rows.len(), 3);
        assert_eq!(cur, (2, 0));
    }

    #[test]
    fn history_round_trip() {
        let mut c = Composer::default();
        c.set("first");
        c.submit();
        c.set("draft");
        c.history_prev();
        assert_eq!(c.text(), "first");
        c.history_next();
        assert_eq!(c.text(), "draft");
    }
}
