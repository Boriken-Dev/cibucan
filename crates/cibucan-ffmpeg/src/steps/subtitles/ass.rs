//! An ASS event as plain lines with italics. FFmpeg's decoders of text give every format so: their own tags become
//! override blocks, and every other style and drawing is taken off here.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use cibucan_media::cues::{CueLine, CueSpan};

/// The most bytes of text one event gives.
const BYTES: usize = 16 * 1024;
/// The most lines one event gives.
pub(super) const LINES: usize = 32;
/// The most styles of a header that are kept.
const STYLES: usize = 256;

/// What a track's header says that the text of its events depends on.
#[derive(Debug, Default)]
pub(super) struct Styles {
    /// Each style's name and whether it is in italics.
    italic: Vec<(String, bool)>,
    /// `\n` breaks a line (`WrapStyle: 2`); else it is a space.
    soft_breaks: bool,
}

impl Styles {
    pub(super) fn of(header: &[u8]) -> Styles {
        let mut styles = Styles::default();
        let mut columns: Option<(usize, usize)> = None;
        let mut in_styles = false;
        for line in String::from_utf8_lossy(header).lines() {
            let line = line.trim_start_matches('\u{feff}').trim();
            if line.starts_with('[') {
                in_styles = line.ends_with("Styles]");
            } else if let Some(wrap) = line.strip_prefix("WrapStyle:") {
                styles.soft_breaks = wrap.trim() == "2";
            } else if in_styles && let Some(format) = line.strip_prefix("Format:") {
                let named = |name: &str| {
                    format
                        .split(',')
                        .position(|column| column.trim().eq_ignore_ascii_case(name))
                };
                columns = named("Name").zip(named("Italic"));
            } else if in_styles
                && let Some(style) = line.strip_prefix("Style:")
                && let Some((name, italic)) = columns
                && styles.italic.len() < STYLES
            {
                let values: Vec<&str> = style.split(',').map(str::trim).collect();
                if let (Some(name), Some(italic)) = (values.get(name), values.get(italic)) {
                    styles
                        .italic
                        .push((plain_name(name).to_string(), *italic != "0"));
                }
            }
        }
        styles
    }

    fn italic(&self, name: &str) -> bool {
        let named = |name: &str| {
            self.italic
                .iter()
                .find(|(style, _)| style == name)
                .map(|(_, italic)| *italic)
        };
        named(plain_name(name))
            .or_else(|| named("Default"))
            .unwrap_or(false)
    }
}

/// A style's name without the mark some writers put before it.
fn plain_name(name: &str) -> &str {
    name.trim().trim_start_matches('*')
}

/// The lines being made.
#[derive(Default)]
struct Made {
    lines: Vec<CueLine>,
    line: CueLine,
    bytes: usize,
}

impl Made {
    fn push(&mut self, mut character: char, italic: bool) {
        if character == '\t' {
            character = ' ';
        }
        if character.is_control() || self.bytes + character.len_utf8() > BYTES {
            return;
        }
        self.bytes += character.len_utf8();
        match self.line.spans.last_mut() {
            Some(span) if span.italic == italic => span.text.push(character),
            _ => self.line.spans.push(CueSpan {
                text: character.to_string(),
                italic,
            }),
        }
    }

    /// Ends the line: spaces at its ends go, and a line of nothing but white is not one.
    fn end_line(&mut self) {
        let mut line = core::mem::take(&mut self.line);
        if let Some(first) = line.spans.first_mut() {
            first.text = first.text.trim_start_matches(' ').to_string();
        }
        if let Some(last) = line.spans.last_mut() {
            last.text.truncate(last.text.trim_end_matches(' ').len());
        }
        line.spans.retain(|span| !span.text.is_empty());
        let white = line
            .spans
            .iter()
            .all(|span| span.text.chars().all(char::is_whitespace));
        if !white && self.lines.len() < LINES {
            self.lines.push(line);
        }
    }
}

/// Whether text is set in italics or drawn, as override tags leave it.
struct Set {
    italic: bool,
    drawing: bool,
}

/// What the tags of an override block change. Tags within another's parentheses (`\t(...)`) are of a time to come.
fn overrides(block: &str, styles: &Styles, style: &str, set: &mut Set) {
    let mut depth = 0u32;
    let mut tags = Vec::new();
    let mut from = None;
    for (at, character) in block.char_indices() {
        match character {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            '\\' if depth == 0 => {
                if let Some(from) = from {
                    tags.push(&block[from..at]);
                }
                from = Some(at + 1);
            }
            _ => {}
        }
    }
    if let Some(from) = from {
        tags.push(&block[from..]);
    }
    for tag in tags {
        let tag = tag.trim();
        let number = |rest: &str| rest.chars().all(|digit| digit.is_ascii_digit());
        if let Some(rest) = tag.strip_prefix('i').filter(|rest| number(rest)) {
            set.italic = match rest {
                "" => styles.italic(style),
                _ => rest.bytes().any(|digit| digit != b'0'),
            };
        } else if let Some(rest) = tag
            .strip_prefix('p')
            .filter(|rest| !rest.is_empty() && number(rest))
        {
            set.drawing = rest.bytes().any(|digit| digit != b'0');
        } else if let Some(name) = tag.strip_prefix('r') {
            set.italic = styles.italic(if name.is_empty() { style } else { name });
        }
    }
}

/// The lines of `event` (`ReadOrder,Layer,Style,Name,MarginL,MarginR,MarginV,Effect,Text`). Of an ASS track
/// (`native`) every `{...}` is an override; of the others only `{\...}`, which their decoders write, so braces of the
/// text stay.
pub(super) fn lines(event: &str, styles: &Styles, native: bool) -> Vec<CueLine> {
    let mut fields = event.splitn(9, ',');
    let style = fields.nth(2).unwrap_or_default();
    let Some(text) = fields.nth(5) else {
        return Vec::new();
    };
    let mut made = Made::default();
    let mut set = Set {
        italic: styles.italic(style),
        drawing: false,
    };
    // Once no `}` is left, none is looked for again.
    let mut closes = true;
    let mut rest = text;
    while let Some(character) = rest.chars().next() {
        rest = &rest[character.len_utf8()..];
        match character {
            '{' if closes && (native || rest.starts_with('\\')) => {
                if let Some(end) = rest.find('}') {
                    overrides(&rest[..end], styles, style, &mut set);
                    rest = &rest[end + 1..];
                    continue;
                }
                closes = false;
            }
            '\\' => {
                let next = rest.chars().next();
                let (put, taken) = match next {
                    Some('N') => ('\n', 1),
                    Some('n') => (if styles.soft_breaks { '\n' } else { ' ' }, 1),
                    Some('h') => ('\u{a0}', 1),
                    Some(brace @ ('{' | '}')) => (brace, 1),
                    // How FFmpeg writes a backslash of the text: with a mark of no width after it.
                    Some('\u{2060}') => ('\\', '\u{2060}'.len_utf8()),
                    _ => ('\\', 0),
                };
                rest = &rest[taken..];
                if !set.drawing {
                    match put {
                        '\n' => made.end_line(),
                        put => made.push(put, set.italic),
                    }
                }
                continue;
            }
            _ => {}
        }
        if set.drawing {
            continue;
        }
        match character {
            '\n' | '\u{2028}' | '\u{2029}' => made.end_line(),
            character => made.push(character, set.italic),
        }
    }
    made.end_line();
    made.lines
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;

    fn event(text: &str) -> String {
        alloc::format!("0,0,Default,,0,0,0,,{text}")
    }

    fn read(text: &str, native: bool) -> Vec<Vec<(String, bool)>> {
        lines(&event(text), &Styles::default(), native)
            .into_iter()
            .map(|line| {
                line.spans
                    .into_iter()
                    .map(|span| (span.text, span.italic))
                    .collect()
            })
            .collect()
    }

    fn plain(text: &str) -> Vec<(String, bool)> {
        vec![(text.to_string(), false)]
    }

    #[test]
    fn styles_and_drawings_are_taken_off_and_italics_kept() {
        assert_eq!(
            read(r"{\b1\pos(10,20)}One {\i1}two{\i0}, three\Nfour", true),
            vec![
                vec![
                    ("One ".to_string(), false),
                    ("two".to_string(), true),
                    (", three".to_string(), false),
                ],
                plain("four"),
            ]
        );
        assert_eq!(
            read(r"{\p1}m 0 0 l 1 1{\p0}seen{\iclip(1,2,3,4)\pbo3}", true),
            vec![plain("seen")]
        );
        assert_eq!(
            read(r"{\t(0,5,\i1)}upright{a comment}", true),
            vec![plain("upright")]
        );
    }

    #[test]
    fn what_the_text_itself_holds_stays() {
        assert_eq!(
            read(r"a {b} <i> & c\{d\}", false),
            vec![plain("a {b} <i> & c{d}")]
        );
        assert_eq!(
            read("back\\\u{2060}slash", false),
            vec![plain(r"back\slash")]
        );
        assert_eq!(read(r"open {\i1", false), vec![plain(r"open {\i1")]);
        assert_eq!(read("tab\there\u{7}\u{1b}", false), vec![plain("tab here")]);
        assert_eq!(
            read(r"  \N \h \N  ", false),
            Vec::<Vec<(String, bool)>>::new()
        );
    }

    #[test]
    fn a_style_of_the_header_sets_italics() {
        let header = b"[Script Info]\r\nWrapStyle: 2\r\n[V4+ Styles]\r\n\
            Format: Name, Fontname, Italic\r\nStyle: Default,Arial,0\r\nStyle: *Aside,Arial,-1\r\n";
        let styles = Styles::of(header);
        let of = |style: &str, text: &str| {
            lines(&alloc::format!("0,0,{style},,0,0,0,,{text}"), &styles, true)
        };
        assert!(of("Aside", "x")[0].spans[0].italic);
        assert!(!of("Unknown", "x")[0].spans[0].italic);
        assert!(of("Default", r"{\rAside}x")[0].spans[0].italic);
        assert!(!of("Aside", r"{\i0}x")[0].spans[0].italic);
        assert_eq!(of("Default", r"a\nb").len(), 2);
    }

    #[test]
    fn a_long_event_is_held_to_its_bounds() {
        let long = "word ".repeat(100_000);
        assert!(read(&long, false)[0][0].0.len() <= BYTES);
        assert_eq!(read(&r"x\N".repeat(1000), false).len(), LINES);
        assert_eq!(read(&"{".repeat(60_000), true)[0][0].0.len(), BYTES);
    }
}
