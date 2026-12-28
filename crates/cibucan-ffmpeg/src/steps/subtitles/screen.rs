//! The screens a track's events make: what shows from each time on, lines that overlap gathered into one.

use alloc::vec::Vec;

use cibucan_media::cues::{CueCanvas, CueLine, CuePicture, CueScreen};

/// The most lines a screen holds; the oldest go first.
const LINES: usize = 64;

/// What one event shows.
#[derive(Debug)]
enum Shows {
    Lines(Vec<CueLine>),
    Picture(CuePicture),
}

#[derive(Debug)]
struct Entry {
    shows: Shows,
    from: i64,
    /// When it goes; `None` when nothing says, so it stays until the next event.
    until: Option<i64>,
}

/// A screen and its place.
#[derive(Debug, PartialEq)]
pub(super) struct Placed {
    pub at: i64,
    /// How long it is known to hold; 0 until the next.
    pub length: u64,
    pub screen: CueScreen,
}

/// What shows now.
#[derive(Debug, Default)]
pub(super) struct Screens {
    entries: Vec<Entry>,
    canvas: Option<CueCanvas>,
    time_out: Option<u64>,
    /// What showed was dropped, so the next event gives a screen whatever it holds.
    dropped: bool,
}

impl Screens {
    /// An event of text at `at`: what has no end of its own and began before goes, what ended goes, `lines` join
    /// what stays.
    pub(super) fn text(
        &mut self,
        at: i64,
        until: Option<i64>,
        lines: Vec<CueLine>,
        out: &mut Vec<Placed>,
    ) {
        self.pass(at, out);
        let before = self.entries.len();
        self.entries
            .retain(|entry| entry.until.map_or(entry.from >= at, |until| until > at));
        let mut changed = core::mem::take(&mut self.dropped) || before != self.entries.len();
        if !lines.is_empty() {
            changed = true;
            self.entries.push(Entry {
                shows: Shows::Lines(lines),
                from: at,
                until: until.filter(|until| *until > at),
            });
            let mut held: usize = self.entries.iter().map(Entry::lines).sum();
            while held > LINES && self.entries.len() > 1 {
                held -= self.entries.remove(0).lines();
            }
        }
        if changed {
            out.push(self.screen(at));
        }
    }

    /// An event of pictures at `at`: it is the whole screen, so what showed goes.
    pub(super) fn pictures(
        &mut self,
        at: i64,
        until: Option<i64>,
        canvas: CueCanvas,
        time_out: Option<u64>,
        pictures: Vec<CuePicture>,
        out: &mut Vec<Placed>,
    ) {
        self.pass(at, out);
        self.dropped = false;
        self.entries.clear();
        self.entries
            .extend(pictures.into_iter().map(|picture| Entry {
                shows: Shows::Picture(picture),
                from: at,
                until: until.filter(|until| *until > at),
            }));
        self.canvas = Some(canvas);
        self.time_out = time_out;
        out.push(self.screen(at));
    }

    /// The input ended: every end that is known is said.
    pub(super) fn end(&mut self, out: &mut Vec<Placed>) {
        self.pass(i64::MAX, out);
    }

    /// The input's time went back: what showed is of another time.
    pub(super) fn drop_all(&mut self) {
        self.dropped |= !self.entries.is_empty();
        self.entries.clear();
    }

    /// A screen at each end before `to`.
    fn pass(&mut self, to: i64, out: &mut Vec<Placed>) {
        while let Some(next) = self.next_end().filter(|end| *end < to) {
            self.entries.retain(|entry| entry.until != Some(next));
            out.push(self.screen(next));
        }
    }

    fn next_end(&self) -> Option<i64> {
        self.entries.iter().filter_map(|entry| entry.until).min()
    }

    fn screen(&self, at: i64) -> Placed {
        let mut screen = CueScreen {
            canvas: self.canvas,
            ..CueScreen::default()
        };
        for entry in &self.entries {
            match &entry.shows {
                Shows::Lines(lines) => screen.lines.extend(lines.iter().cloned()),
                Shows::Picture(picture) => screen.pictures.push(picture.clone()),
            }
        }
        if !screen.is_clear() {
            screen.time_out = self.time_out;
        }
        let length = self
            .next_end()
            .and_then(|end| u64::try_from(end.saturating_sub(at)).ok())
            .unwrap_or(0);
        Placed { at, length, screen }
    }
}

impl Entry {
    fn lines(&self) -> usize {
        match &self.shows {
            Shows::Lines(lines) => lines.len(),
            Shows::Picture(_) => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::{String, ToString};
    use alloc::vec;

    use cibucan_media::cues::CueSpan;

    use super::*;

    fn line(text: &str) -> Vec<CueLine> {
        vec![CueLine {
            spans: vec![CueSpan {
                text: text.to_string(),
                italic: false,
            }],
        }]
    }

    fn told(out: &mut Vec<Placed>) -> Vec<(i64, u64, String)> {
        out.drain(..)
            .map(|placed| (placed.at, placed.length, placed.screen.text()))
            .collect()
    }

    #[test]
    fn lines_that_overlap_come_as_screens_in_order() {
        let (mut screens, mut out) = (Screens::default(), Vec::new());
        screens.text(10, Some(50), line("a"), &mut out);
        assert_eq!(told(&mut out), vec![(10, 40, "a".to_string())]);
        screens.text(20, Some(30), line("b"), &mut out);
        assert_eq!(told(&mut out), vec![(20, 10, "a\nb".to_string())]);
        screens.text(70, Some(80), line("c"), &mut out);
        assert_eq!(
            told(&mut out),
            vec![
                (30, 20, "a".to_string()),
                (50, 0, String::new()),
                (70, 10, "c".to_string()),
            ]
        );
        screens.end(&mut out);
        assert_eq!(told(&mut out), vec![(80, 0, String::new())]);
    }

    #[test]
    fn a_line_with_no_end_stays_until_the_next_event() {
        let (mut screens, mut out) = (Screens::default(), Vec::new());
        screens.text(10, None, line("a"), &mut out);
        screens.text(10, None, line("b"), &mut out);
        screens.text(40, None, Vec::new(), &mut out);
        screens.text(50, None, Vec::new(), &mut out);
        assert_eq!(
            told(&mut out),
            vec![
                (10, 0, "a".to_string()),
                (10, 0, "a\nb".to_string()),
                (40, 0, String::new()),
            ]
        );
    }

    #[test]
    fn one_that_ends_where_the_next_begins_clears_nothing_between() {
        let (mut screens, mut out) = (Screens::default(), Vec::new());
        screens.text(10, Some(20), line("a"), &mut out);
        screens.text(20, Some(30), line("b"), &mut out);
        assert_eq!(
            told(&mut out),
            vec![(10, 10, "a".to_string()), (20, 10, "b".to_string())]
        );
    }

    #[test]
    fn a_time_that_goes_back_begins_anew() {
        let (mut screens, mut out) = (Screens::default(), Vec::new());
        screens.text(100, Some(200), line("a"), &mut out);
        screens.drop_all();
        screens.text(5, None, Vec::new(), &mut out);
        screens.end(&mut out);
        assert_eq!(
            told(&mut out),
            vec![(100, 100, "a".to_string()), (5, 0, String::new())]
        );
    }

    #[test]
    fn a_screen_holds_so_many_lines() {
        let (mut screens, mut out) = (Screens::default(), Vec::new());
        for at in 0..1000 {
            screens.text(at, Some(5000), line("x"), &mut out);
        }
        assert_eq!(
            out.last().map(|placed| placed.screen.lines.len()),
            Some(LINES)
        );
    }
}
