//! Live transcript lines of the Run page.

use std::collections::{BTreeMap, VecDeque};

use lt_engine::api::TranscriptKind;

/// Lines kept per list (heard or said of one direction).
pub const MAX_LINES: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    Text(String),
    /// Events were missed here.
    Skipped,
}

/// One list, newest line last; the last line grows while it is open.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lines {
    pub lines: VecDeque<Line>,
    open: bool,
}

impl Lines {
    fn append(&mut self, text: &str) {
        match self.lines.back_mut() {
            Some(Line::Text(line)) if self.open => line.push_str(text),
            _ => {
                self.push(Line::Text(text.to_owned()));
                self.open = true;
            }
        }
    }

    fn push(&mut self, line: Line) {
        if self.lines.len() == MAX_LINES {
            self.lines.pop_front();
        }
        self.lines.push_back(line);
    }

    fn close(&mut self) {
        self.open = false;
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DirectionLines {
    pub heard: Lines,
    pub said: Lines,
}

/// Heard and said lines per direction label.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Transcripts(pub BTreeMap<char, DirectionLines>);

impl Transcripts {
    /// A fragment goes to the open line of its direction and kind, without waiting for the
    /// end of the turn.
    pub fn fragment(&mut self, direction: char, kind: TranscriptKind, text: &str) {
        let lines = self.0.entry(direction).or_default();
        match kind {
            TranscriptKind::Heard => lines.heard.append(text),
            TranscriptKind::Said => lines.said.append(text),
        }
    }

    pub fn turn_end(&mut self, direction: char) {
        if let Some(lines) = self.0.get_mut(&direction) {
            lines.heard.close();
            lines.said.close();
        }
    }

    /// Ensures a known direction has an entry so a gap marks even empty lists.
    pub fn ensure(&mut self, direction: char) {
        self.0.entry(direction).or_default();
    }

    /// After missed events: open lines end and a marker follows every list.
    pub fn gap(&mut self) {
        for lines in self.0.values_mut() {
            for list in [&mut lines.heard, &mut lines.said] {
                list.close();
                list.push(Line::Skipped);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(lines: &Lines) -> Vec<String> {
        lines
            .lines
            .iter()
            .map(|l| match l {
                Line::Text(t) => t.clone(),
                Line::Skipped => "~".into(),
            })
            .collect()
    }

    #[test]
    fn a_line_grows_until_turn_end_and_lists_keep_fifty() {
        let mut t = Transcripts::default();
        t.fragment('A', TranscriptKind::Heard, "Hal");
        t.fragment('A', TranscriptKind::Said, "Pri");
        t.fragment('A', TranscriptKind::Heard, "lo");
        assert_eq!(texts(&t.0[&'A'].heard), ["Hallo"]);
        t.turn_end('A');
        t.fragment('A', TranscriptKind::Said, "vet");
        assert_eq!(texts(&t.0[&'A'].said), ["Pri", "vet"]);

        for i in 0..60 {
            t.fragment('B', TranscriptKind::Heard, &i.to_string());
            t.turn_end('B');
        }
        let heard = texts(&t.0[&'B'].heard);
        assert_eq!(heard.len(), MAX_LINES);
        assert_eq!((heard[0].as_str(), heard[49].as_str()), ("10", "59"));
    }

    #[test]
    fn a_gap_closes_open_lines_and_marks_them() {
        let mut t = Transcripts::default();
        t.fragment('A', TranscriptKind::Heard, "one");
        t.gap();
        t.fragment('A', TranscriptKind::Heard, "two");
        assert_eq!(texts(&t.0[&'A'].heard), ["one", "~", "two"]);
        assert_eq!(texts(&t.0[&'A'].said), ["~"]);
    }
}
