//! CEA-608: what a run of byte pairs puts on a screen.
//!
//! A caption decoder is a screen of fifteen rows of thirty-two characters
//! and a second one out of sight. Pairs either put characters at a cursor
//! or are commands: where the cursor goes, which of three ways captions
//! are written (built out of sight and swapped in, rolled up a line at a
//! time, or painted straight on), and when a screen is cleared. A command
//! is sent twice, and counts once.

const ROWS: usize = 15;
const COLUMNS: usize = 32;

type Grid = [[Option<char>; COLUMNS]; ROWS];

const EMPTY: Grid = [[None; COLUMNS]; ROWS];

/// How captions are being written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Onto the screen out of sight, shown when the two are swapped.
    PopOn,
    /// Onto the bottom row of this many, which roll up at a new line.
    RollUp(usize),
    /// Straight onto the screen.
    PaintOn,
    /// Not captions: a page of text nobody shows.
    Text,
}

/// The screen of one caption service, and what is being built behind
/// it. A field carries two services, told apart by a bit of every
/// command: a screen reads one of them.
#[derive(Debug, Clone)]
pub struct Screen {
    /// Whether it reads the second channel of its field.
    second: bool,
    shown: Grid,
    hidden: Grid,
    mode: Mode,
    row: usize,
    column: usize,
    /// The command last taken, which is ignored when it comes again at
    /// once.
    last: Option<(u8, u8)>,
    /// Whether what arrives is for this screen's channel of the field:
    /// a command says, and characters follow the last command.
    ours: bool,
}

impl Default for Screen {
    fn default() -> Screen {
        Screen::of(false)
    }
}

impl Screen {
    /// The screen of the first channel of a field, or of its second.
    pub fn of(second: bool) -> Screen {
        Screen {
            second,
            shown: EMPTY,
            hidden: EMPTY,
            mode: Mode::PopOn,
            row: ROWS - 1,
            column: 0,
            last: None,
            ours: !second,
        }
    }
}

/// Whether a byte has the odd number of ones every byte of a pair is
/// sent with: one that has not was damaged on the way.
fn whole(byte: u8) -> bool {
    byte.count_ones() % 2 == 1
}

/// A character of the basic set, which is ASCII but for ten places.
fn basic(code: u8) -> char {
    match code {
        0x2a => 'á',
        0x5c => 'é',
        0x5e => 'í',
        0x5f => 'ó',
        0x60 => 'ú',
        0x7b => 'ç',
        0x7c => '÷',
        0x7d => 'Ñ',
        0x7e => 'ñ',
        0x7f => '█',
        other => other as char,
    }
}

const SPECIAL: [char; 16] = [
    '®', '°', '½', '¿', '™', '¢', '£', '♪', 'à', ' ', 'è', 'â', 'ê', 'î', 'ô', 'û',
];

/// Spanish, French and what both lack in the basic set.
const EXTENDED_ONE: [char; 32] = [
    'Á', 'É', 'Ó', 'Ú', 'Ü', 'ü', '‘', '¡', '*', '\'', '—', '©', '℠', '•', '“', '”', 'À', 'Â', 'Ç',
    'È', 'Ê', 'Ë', 'ë', 'Î', 'Ï', 'ï', 'Ô', 'Ù', 'ù', 'Û', '«', '»',
];

/// Portuguese, German and Danish.
const EXTENDED_TWO: [char; 32] = [
    'Ã', 'ã', 'Í', 'Ì', 'ì', 'Ò', 'ò', 'Õ', 'õ', '{', '}', '\\', '^', '_', '|', '~', 'Ä', 'ä', 'Ö',
    'ö', 'ß', '¥', '¤', '│', 'Å', 'å', 'Ø', 'ø', '┌', '┐', '└', '┘',
];

impl Screen {
    /// Takes one pair as it was sent, parity and all. Answers whether
    /// what is shown may have changed.
    pub fn take(&mut self, first: u8, second: u8) -> bool {
        if !whole(first) || !whole(second) {
            return false;
        }
        let (first, second) = (first & 0x7f, second & 0x7f);
        if first == 0 && second == 0 {
            return false;
        }
        if (0x10..=0x1f).contains(&first) {
            // A command is sent twice so that one may be lost.
            if self.last == Some((first, second)) {
                self.last = None;
                return false;
            }
            self.last = Some((first, second));
            // The other channel of the field is another service.
            self.ours = (first & 0x08 != 0) == self.second;
            let first = match ((first & 0x07) | 0x10, second) {
                // What the first field says with 0x14 the second says
                // with 0x15.
                (0x15, 0x20..=0x2f) => 0x14,
                (first, _) => first,
            };
            return self.ours && self.command(first, second);
        }
        self.last = None;
        if first < 0x10 {
            // Data about the programme, which the second field carries
            // between its captions: what follows is its own, until a
            // command says whose turn it is.
            self.ours = false;
            return false;
        }
        if first < 0x20 || !self.ours || self.mode == Mode::Text {
            return false;
        }
        self.write(basic(first));
        if second >= 0x20 {
            self.write(basic(second));
        }
        self.direct()
    }

    /// The rows that have anything, top to bottom, without the room
    /// left around them.
    pub fn lines(&self) -> Vec<String> {
        let row = |row: &[Option<char>; COLUMNS]| -> Option<String> {
            let text: String = row.iter().map(|cell| cell.unwrap_or(' ')).collect();
            let text = text.trim();
            (!text.is_empty()).then(|| text.to_string())
        };
        self.shown.iter().filter_map(row).collect()
    }

    /// Whether characters go straight onto what is shown.
    fn direct(&self) -> bool {
        matches!(self.mode, Mode::RollUp(_) | Mode::PaintOn)
    }

    fn grid(&mut self) -> &mut Grid {
        match self.mode {
            Mode::PopOn => &mut self.hidden,
            _ => &mut self.shown,
        }
    }

    fn write(&mut self, character: char) {
        let (row, column) = (self.row, self.column);
        self.grid()[row][column] = Some(character);
        self.column = (column + 1).min(COLUMNS - 1);
    }

    /// Takes a command of the first channel. Answers whether what is
    /// shown may have changed.
    fn command(&mut self, first: u8, second: u8) -> bool {
        match (first, second) {
            // Where the cursor goes: a row, and an indent or a style.
            (_, 0x40..=0x7f) => {
                let lower = second & 0x20 != 0;
                let row = match (first, lower) {
                    (0x11, false) => 1,
                    (0x11, true) => 2,
                    (0x12, false) => 3,
                    (0x12, true) => 4,
                    (0x15, false) => 5,
                    (0x15, true) => 6,
                    (0x16, false) => 7,
                    (0x16, true) => 8,
                    (0x17, false) => 9,
                    (0x17, true) => 10,
                    (0x10, _) => 11,
                    (0x13, false) => 12,
                    (0x13, true) => 13,
                    (0x14, false) => 14,
                    _ => 15,
                };
                let moved = self.place(row - 1);
                self.column = match second & 0x10 != 0 {
                    true => usize::from((second & 0x0e) >> 1) * 4,
                    false => 0,
                };
                moved
            }
            // A change of style in the middle of a row takes one place.
            (0x11, 0x20..=0x2f) => {
                self.write(' ');
                self.direct()
            }
            (0x11, 0x30..=0x3f) => {
                self.write(SPECIAL[usize::from(second - 0x30)]);
                self.direct()
            }
            // A character of the wider sets is sent after one of the
            // basic set that stands in for it, and takes its place.
            (0x12 | 0x13, 0x20..=0x3f) => {
                let set = match first {
                    0x12 => &EXTENDED_ONE,
                    _ => &EXTENDED_TWO,
                };
                self.back();
                self.write(set[usize::from(second - 0x20)]);
                self.direct()
            }
            (0x14, 0x20) => {
                self.mode = Mode::PopOn;
                false
            }
            (0x14, 0x21) => {
                self.back();
                self.direct()
            }
            (0x14, 0x24) => {
                let (row, from) = (self.row, self.column);
                self.grid()[row][from..].fill(None);
                self.direct()
            }
            (0x14, 0x25..=0x27) => {
                // Rolling up begins with nothing left of another way.
                if !matches!(self.mode, Mode::RollUp(_)) {
                    self.shown = EMPTY;
                    self.hidden = EMPTY;
                    self.row = ROWS - 1;
                    self.column = 0;
                }
                self.mode = Mode::RollUp(usize::from(second - 0x23));
                true
            }
            (0x14, 0x29) => {
                self.mode = Mode::PaintOn;
                false
            }
            (0x14, 0x2a | 0x2b) => {
                self.mode = Mode::Text;
                false
            }
            (0x14, 0x2c) => {
                self.shown = EMPTY;
                true
            }
            (0x14, 0x2d) => {
                let Mode::RollUp(rows) = self.mode else {
                    return false;
                };
                let top = (self.row + 1).saturating_sub(rows);
                // Everything above the rows that roll goes, and they
                // move up one.
                self.shown[..top].fill([None; COLUMNS]);
                self.shown.copy_within(top + 1..=self.row, top);
                self.shown[self.row] = [None; COLUMNS];
                self.column = 0;
                true
            }
            (0x14, 0x2e) => {
                self.hidden = EMPTY;
                false
            }
            (0x14, 0x2f) => {
                core::mem::swap(&mut self.shown, &mut self.hidden);
                self.mode = Mode::PopOn;
                true
            }
            // Tabs: one to three places on.
            (0x17, 0x21..=0x23) => {
                self.column = (self.column + usize::from(second - 0x20)).min(COLUMNS - 1);
                false
            }
            _ => false,
        }
    }

    /// Takes the last character back.
    fn back(&mut self) {
        if self.column > 0 {
            self.column -= 1;
            let (row, column) = (self.row, self.column);
            self.grid()[row][column] = None;
        }
    }

    /// Puts the cursor on `row`. Rows that roll up go there with it.
    /// Answers whether what is shown changed.
    fn place(&mut self, row: usize) -> bool {
        let from = self.row;
        self.row = row;
        let Mode::RollUp(rows) = self.mode else {
            return false;
        };
        if from == row {
            return false;
        }
        let rolling: Vec<[Option<char>; COLUMNS]> = (0..rows)
            .map(|back| match from.checked_sub(back) {
                Some(at) => self.shown[at],
                None => [None; COLUMNS],
            })
            .collect();
        self.shown = EMPTY;
        for (back, kept) in rolling.into_iter().enumerate() {
            if let Some(at) = row.checked_sub(back) {
                self.shown[at] = kept;
            }
        }
        true
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A byte as it is sent: with the bit that makes its ones odd.
    pub(crate) fn sent(byte: u8) -> u8 {
        match byte.count_ones() % 2 {
            1 => byte,
            _ => byte | 0x80,
        }
    }

    /// The pairs that spell `text`, two characters to a pair.
    pub(crate) fn spelled(text: &str) -> Vec<(u8, u8)> {
        let bytes = text.as_bytes();
        let pair = |pair: &[u8]| (sent(pair[0]), sent(*pair.get(1).unwrap_or(&0)));
        bytes.chunks(2).map(pair).collect()
    }

    /// A command, sent twice as commands are.
    pub(crate) fn twice(first: u8, second: u8) -> Vec<(u8, u8)> {
        vec![(sent(first), sent(second)); 2]
    }

    fn feed(screen: &mut Screen, pairs: &[(u8, u8)]) -> bool {
        let mut changed = false;
        for (first, second) in pairs {
            changed |= screen.take(*first, *second);
        }
        changed
    }

    #[test]
    fn a_caption_built_out_of_sight_is_shown_when_it_is_swapped_in() {
        let mut screen = Screen::default();
        // Load out of sight, clear what is there, row 14 then row 15.
        let mut pairs = twice(0x14, 0x20);
        pairs.extend(twice(0x14, 0x2e));
        pairs.extend(twice(0x14, 0x40));
        pairs.extend(spelled("HELLO"));
        pairs.extend(twice(0x14, 0x70));
        pairs.extend(spelled("THERE."));
        assert!(!feed(&mut screen, &pairs), "nothing is shown yet");
        assert!(screen.lines().is_empty());
        assert!(feed(&mut screen, &twice(0x14, 0x2f)));
        assert_eq!(screen.lines(), ["HELLO", "THERE."]);
        // The next one replaces it, and a clear leaves nothing.
        let mut next = twice(0x14, 0x20);
        next.extend(twice(0x14, 0x2e));
        next.extend(twice(0x14, 0x70));
        next.extend(spelled("BYE"));
        next.extend(twice(0x14, 0x2f));
        feed(&mut screen, &next);
        assert_eq!(screen.lines(), ["BYE"]);
        assert!(feed(&mut screen, &twice(0x14, 0x2c)));
        assert!(screen.lines().is_empty());
    }

    #[test]
    fn captions_that_roll_up_grow_on_the_bottom_row_and_keep_so_many() {
        let mut screen = Screen::default();
        // Two rows that roll, on the bottom row.
        let mut pairs = twice(0x14, 0x25);
        pairs.extend(twice(0x14, 0x2d));
        pairs.extend(twice(0x14, 0x70));
        pairs.extend(spelled("ONE"));
        assert!(feed(&mut screen, &pairs));
        assert_eq!(screen.lines(), ["ONE"]);
        let mut second = twice(0x14, 0x2d);
        second.extend(spelled("TWO"));
        feed(&mut screen, &second);
        assert_eq!(screen.lines(), ["ONE", "TWO"]);
        let mut third = twice(0x14, 0x2d);
        third.extend(spelled("THREE"));
        feed(&mut screen, &third);
        assert_eq!(screen.lines(), ["TWO", "THREE"]);
        // Moved to another row, the rows that roll go with the cursor.
        assert!(feed(&mut screen, &twice(0x13, 0x40)));
        assert_eq!(screen.lines(), ["TWO", "THREE"]);
        assert_eq!(screen.row, 11);
    }

    #[test]
    fn a_command_counts_once_and_a_damaged_pair_not_at_all() {
        let mut screen = Screen::default();
        let mut pairs = twice(0x14, 0x25);
        pairs.extend(spelled("AB"));
        // A new line sent once, twice, and then twice again: two lines.
        pairs.push((sent(0x14), sent(0x2d)));
        pairs.extend(spelled("CD"));
        pairs.extend(twice(0x14, 0x2d));
        pairs.extend(spelled("EF"));
        feed(&mut screen, &pairs);
        assert_eq!(screen.lines(), ["CD", "EF"]);
        // Even ones: not what was sent.
        assert!(!screen.take(b'G', sent(b'H')));
        assert_eq!(screen.lines(), ["CD", "EF"]);
    }

    #[test]
    fn the_wider_sets_take_the_place_of_what_stood_in_for_them() {
        let mut screen = Screen::default();
        let mut pairs = twice(0x14, 0x29);
        pairs.extend(twice(0x14, 0x70));
        // "¿QUE?" as it is sent for Spanish: the opening mark is of the
        // special set, and É comes after an E that stands in for it.
        pairs.extend(twice(0x11, 0x33));
        pairs.extend(spelled("QUE"));
        pairs.extend(twice(0x12, 0x21));
        pairs.extend(spelled("? "));
        // The basic set's own: ñ, and á where ASCII has an asterisk.
        pairs.push((sent(0x7e), sent(0x2a)));
        feed(&mut screen, &pairs);
        assert_eq!(screen.lines(), ["¿QUÉ? ñá"]);
        // A backspace, and the rest of the row deleted from a place.
        feed(&mut screen, &twice(0x14, 0x21));
        assert_eq!(screen.lines(), ["¿QUÉ? ñ"]);
    }

    #[test]
    fn another_channels_captions_and_a_page_of_text_are_left_alone() {
        let mut screen = Screen::default();
        let mut pairs = twice(0x14, 0x25);
        pairs.extend(spelled("OURS"));
        // The second channel rolls up its own, and writes.
        pairs.extend(twice(0x1c, 0x25));
        pairs.extend(spelled("THEIRS"));
        // Ours again; then a page of text, which is not captions.
        pairs.extend(twice(0x14, 0x25));
        pairs.extend(spelled("!"));
        pairs.extend(twice(0x14, 0x2a));
        pairs.extend(spelled("STOCKS"));
        feed(&mut screen, &pairs);
        assert_eq!(screen.lines(), ["OURS!"]);
    }

    #[test]
    fn the_second_channel_has_a_screen_of_its_own_and_programme_data_is_not_words() {
        let mut theirs = Screen::of(true);
        let mut pairs = twice(0x14, 0x25);
        pairs.extend(spelled("FIRST"));
        pairs.extend(twice(0x1c, 0x25));
        pairs.extend(spelled("SEGUNDO"));
        // The programme's name, as the second field says it: it begins
        // with a byte below every command, and ends with one.
        pairs.push((sent(0x01), sent(0x03)));
        pairs.extend(spelled("NEWS"));
        pairs.push((sent(0x0f), sent(0x1d)));
        pairs.extend(twice(0x1c, 0x25));
        pairs.extend(spelled("!"));
        feed(&mut theirs, &pairs);
        assert_eq!(theirs.lines(), ["SEGUNDO!"]);
    }
}
