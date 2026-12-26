//! The newer captions of digital television, CEA-708.
//!
//! They arrive two bytes at a time like the older ones, as packets: a
//! packet is blocks, each for one of up to sixty-three services, and a
//! service's blocks end to end are a stream of characters and commands.
//! The commands make windows, show and hide them, and put a pen
//! somewhere in one; characters go where the pen is.
//!
//! What is kept of a window is its words and where it stands. Colours,
//! fonts, edges and the timing of fades are passed over by their length.

use alloc::collections::BTreeMap;

/// How many windows a service has.
const WINDOWS: usize = 8;

/// The most rows and columns a window is given.
const ROWS: usize = 15;
const COLUMNS: usize = 42;

/// A packet being put together from the pairs it arrives in.
#[derive(Debug, Default)]
pub struct Packets {
    /// The packet so far, its first byte the one that says how long it
    /// is. Empty between packets.
    packet: Vec<u8>,
    services: BTreeMap<u8, Service>,
}

impl Packets {
    /// Takes the first two bytes of a packet. Answers the services whose
    /// words the packet before it changed.
    pub fn start(&mut self, first: u8, second: u8) -> Vec<u8> {
        let changed = self.finish();
        self.packet = vec![first, second];
        changed
    }

    /// Takes two more bytes of the packet begun. Answers the services
    /// whose words it changed, when these were its last.
    pub fn more(&mut self, first: u8, second: u8) -> Vec<u8> {
        if self.packet.is_empty() {
            return Vec::new();
        }
        self.packet.extend([first, second]);
        match self.packet.len() > Self::length(self.packet[0]) {
            true => self.finish(),
            false => Vec::new(),
        }
    }

    /// What a service has on the screen: the rows of its visible
    /// windows, top to bottom.
    pub fn lines(&self, service: u8) -> Vec<String> {
        self.services
            .get(&service)
            .map(Service::lines)
            .unwrap_or_default()
    }

    /// How many bytes follow a packet's first, which says so in its low
    /// six bits.
    fn length(first: u8) -> usize {
        match usize::from(first & 0x3f) {
            0 => 127,
            code => code * 2 - 1,
        }
    }

    /// Reads the packet put together, when it is whole.
    fn finish(&mut self) -> Vec<u8> {
        let packet = core::mem::take(&mut self.packet);
        let Some((&first, rest)) = packet.split_first() else {
            return Vec::new();
        };
        let Some(mut blocks) = rest.get(..Self::length(first)) else {
            // Cut short: the rest of it was lost.
            return Vec::new();
        };
        let mut changed = Vec::new();
        while let Some((&head, rest)) = blocks.split_first() {
            let (mut number, size) = (head >> 5, usize::from(head & 0x1f));
            blocks = rest;
            if number == 7 {
                // A service past the sixth is named in a byte of its own.
                let Some((&named, rest)) = blocks.split_first() else {
                    break;
                };
                number = named & 0x3f;
                blocks = rest;
            }
            // Nothing for nobody: what is left of the packet is room.
            if number == 0 || size == 0 {
                break;
            }
            let Some(block) = blocks.get(..size) else {
                break;
            };
            blocks = &blocks[size..];
            let service = self.services.entry(number).or_default();
            let before = service.lines();
            service.take(block);
            if service.lines() != before && !changed.contains(&number) {
                changed.push(number);
            }
        }
        changed
    }
}

/// One window: where it stands, and the words in it.
#[derive(Debug, Clone, Default)]
struct Window {
    visible: bool,
    /// How far down the screen it is anchored: what orders windows.
    down: u8,
    rows: usize,
    text: Vec<Vec<char>>,
    row: usize,
    column: usize,
}

impl Window {
    fn clear(&mut self) {
        self.text.clear();
        (self.row, self.column) = (0, 0);
    }

    fn write(&mut self, character: char) {
        if self.column >= COLUMNS {
            return;
        }
        if self.text.len() <= self.row {
            self.text.resize(self.row + 1, Vec::new());
        }
        let row = &mut self.text[self.row];
        if row.len() <= self.column {
            row.resize(self.column + 1, ' ');
        }
        row[self.column] = character;
        self.column += 1;
    }

    /// The pen to the start of the next row; past the last, the rows
    /// move up one and the first is gone.
    fn next_row(&mut self) {
        self.column = 0;
        if self.row + 1 < self.rows.max(1) {
            self.row += 1;
        } else if !self.text.is_empty() {
            self.text.remove(0);
        }
    }
}

/// One service: its windows, and what of its stream has not made a
/// whole command yet.
#[derive(Debug, Default)]
struct Service {
    windows: [Option<Window>; WINDOWS],
    current: usize,
    pending: Vec<u8>,
}

impl Service {
    fn lines(&self) -> Vec<String> {
        let mut shown: Vec<(u8, usize, &Window)> = self
            .windows
            .iter()
            .enumerate()
            .filter_map(|(id, window)| Some((window.as_ref()?, id)))
            .filter(|(window, _)| window.visible)
            .map(|(window, id)| (window.down, id, window))
            .collect();
        shown.sort_by_key(|(down, id, _)| (*down, *id));
        let rows = shown.iter().flat_map(|(_, _, window)| &window.text);
        rows.map(|row| row.iter().collect::<String>().trim().to_string())
            .filter(|row| !row.is_empty())
            .collect()
    }

    /// Takes the next bytes of the service's stream, and does every
    /// command they complete.
    fn take(&mut self, block: &[u8]) {
        self.pending.extend_from_slice(block);
        let mut at = 0;
        while let Some(used) = self.one(at) {
            at += used;
        }
        self.pending.drain(..at);
    }

    /// Does the command or character at `at`. Answers how many bytes it
    /// was, or `None` when not all of it is here yet.
    fn one(&mut self, at: usize) -> Option<usize> {
        let rest = self.pending.get(at..)?;
        let &code = rest.first()?;
        let length = match code {
            // One more byte says which of the less used it is.
            0x10 => {
                let &second = rest.get(1)?;
                2 + match second {
                    0x00..=0x07 => 0,
                    0x08..=0x0f => 1,
                    0x10..=0x17 => 2,
                    0x18..=0x1f => 3,
                    0x80..=0x87 => 4,
                    0x88..=0x8f => 5,
                    // One that says its own length.
                    0x90..=0x9f => 1 + usize::from(rest.get(2)? & 0x1f),
                    _ => 0,
                }
            }
            0x11..=0x17 => 2,
            0x18..=0x1f => 3,
            0x88..=0x8d => 2,
            0x90 | 0x92 => 3,
            0x91 => 4,
            0x97 => 5,
            0x98..=0x9f => 7,
            _ => 1,
        };
        let command: Vec<u8> = rest.get(..length)?.to_vec();
        self.act(&command);
        Some(length)
    }

    fn pen(&mut self) -> Option<&mut Window> {
        self.windows[self.current].as_mut()
    }

    /// The windows a byte names, a bit to a window.
    fn each(&mut self, named: u8, mut act: impl FnMut(&mut Option<Window>)) {
        for (id, window) in self.windows.iter_mut().enumerate() {
            if named & (1 << id) != 0 {
                act(window);
            }
        }
    }

    fn act(&mut self, command: &[u8]) {
        let code = command[0];
        let argument = |n: usize| command.get(n).copied().unwrap_or_default();
        match code {
            // Backspace.
            0x08 => {
                if let Some(window) = self.pen() {
                    window.column = window.column.saturating_sub(1);
                    let (row, column) = (window.row, window.column);
                    if let Some(written) = window.text.get_mut(row) {
                        written.truncate(column);
                    }
                }
            }
            // The window emptied, and the pen at its start.
            0x0c => {
                if let Some(window) = self.pen() {
                    window.clear();
                }
            }
            0x0d => {
                if let Some(window) = self.pen() {
                    window.next_row();
                }
            }
            // The row emptied, and the pen at its start.
            0x0e => {
                if let Some(window) = self.pen() {
                    let row = window.row;
                    if let Some(written) = window.text.get_mut(row) {
                        written.clear();
                    }
                    window.column = 0;
                }
            }
            0x10 => {
                let character = match argument(1) {
                    0x20 | 0x21 => Some(' '),
                    0x25 => Some('…'),
                    0x2a => Some('Š'),
                    0x2c => Some('Œ'),
                    0x30 => Some('█'),
                    0x31 => Some('‘'),
                    0x32 => Some('’'),
                    0x33 => Some('“'),
                    0x34 => Some('”'),
                    0x35 => Some('•'),
                    0x39 => Some('™'),
                    0x3a => Some('š'),
                    0x3c => Some('œ'),
                    0x3d => Some('℠'),
                    0x3f => Some('Ÿ'),
                    0x76 => Some('⅛'),
                    0x77 => Some('⅜'),
                    0x78 => Some('⅝'),
                    0x79 => Some('⅞'),
                    // Any other that is a character: one this does not
                    // know the look of.
                    0x22..=0x7f | 0xa0..=0xff => Some('_'),
                    _ => None,
                };
                if let (Some(character), Some(window)) = (character, self.pen()) {
                    window.write(character);
                }
            }
            0x20..=0x7e => self.write(char::from(code)),
            0x7f => self.write('♪'),
            0x80..=0x87 => self.current = usize::from(code - 0x80),
            0x88 => self.each(argument(1), |window| {
                if let Some(window) = window {
                    window.clear();
                }
            }),
            0x89 => self.each(argument(1), |window| {
                if let Some(window) = window {
                    window.visible = true;
                }
            }),
            0x8a => self.each(argument(1), |window| {
                if let Some(window) = window {
                    window.visible = false;
                }
            }),
            0x8b => self.each(argument(1), |window| {
                if let Some(window) = window {
                    window.visible = !window.visible;
                }
            }),
            0x8c => self.each(argument(1), |window| *window = None),
            0x8f => {
                self.windows = Default::default();
                self.current = 0;
            }
            // Where the pen goes: a row, and a column.
            0x92 => {
                let (row, column) = (argument(1) & 0x0f, argument(2) & 0x3f);
                if let Some(window) = self.pen() {
                    window.row = usize::from(row).min(ROWS - 1);
                    window.column = usize::from(column);
                }
            }
            // A window made, or made over: whether it shows, how far
            // down it is anchored, and how many rows it has.
            0x98..=0x9f => {
                let id = usize::from(code - 0x98);
                let window = self.windows[id].get_or_insert_with(Window::default);
                window.visible = argument(1) & 0x20 != 0;
                window.down = argument(2) & 0x7f;
                window.rows = (usize::from(argument(4) & 0x0f) + 1).min(ROWS);
                window.text.truncate(window.rows);
                window.row = window.row.min(window.rows - 1);
                self.current = id;
            }
            // The upper half of Latin-1, as it is.
            0xa0..=0xff => self.write(char::from(code)),
            _ => {}
        }
    }

    fn write(&mut self, character: char) {
        if let Some(window) = self.pen() {
            window.write(character);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// One packet holding these bytes for one service, as the pairs it
    /// is sent in: whether each begins the packet, and its two bytes.
    pub(crate) fn packet(service: u8, bytes: &[u8]) -> Vec<(bool, u8, u8)> {
        let mut data = Vec::new();
        for block in bytes.chunks(31) {
            data.push(service << 5 | block.len() as u8);
            data.extend_from_slice(block);
        }
        // A packet is an odd number of bytes after its first.
        if data.len() % 2 == 0 {
            data.push(0);
        }
        let mut whole = vec![data.len().div_ceil(2) as u8];
        whole.extend(data);
        let pairs = whole.chunks(2).enumerate();
        pairs.map(|(n, pair)| (n == 0, pair[0], pair[1])).collect()
    }

    fn feed(packets: &mut Packets, pairs: &[(bool, u8, u8)]) -> Vec<u8> {
        let mut changed = Vec::new();
        for (begins, first, second) in pairs {
            changed.extend(match begins {
                true => packets.start(*first, *second),
                false => packets.more(*first, *second),
            });
        }
        changed
    }

    /// A window made: its number, whether it shows, how far down, and
    /// how many rows.
    pub(crate) fn window(id: u8, visible: bool, down: u8, rows: u8) -> Vec<u8> {
        let shows = if visible { 0x20 } else { 0x00 };
        vec![0x98 + id, shows, down, 0x00, rows - 1, 31, 0x00]
    }

    #[test]
    fn words_written_in_a_window_are_on_the_screen_once_it_shows() {
        let mut packets = Packets::default();
        // Made hidden, written in, then shown: the way of captions that
        // appear whole.
        let mut bytes = window(0, false, 60, 2);
        bytes.extend(b"HELLO");
        bytes.push(0x0d);
        bytes.extend(b"THERE \x7f");
        assert_eq!(feed(&mut packets, &packet(1, &bytes)), [] as [u8; 0]);
        assert!(packets.lines(1).is_empty());
        assert_eq!(feed(&mut packets, &packet(1, &[0x89, 0x01])), [1]);
        assert_eq!(packets.lines(1), ["HELLO", "THERE ♪"]);
        // Hidden again, and another service never had anything.
        assert_eq!(feed(&mut packets, &packet(1, &[0x8a, 0x01])), [1]);
        assert!(packets.lines(1).is_empty());
        assert!(packets.lines(2).is_empty());
    }

    #[test]
    fn rows_roll_up_and_windows_are_read_from_the_top_of_the_screen_down() {
        let mut packets = Packets::default();
        let mut bytes = window(1, true, 70, 2);
        bytes.extend(b"ONE\rTWO\rTHREE");
        // A second window higher up, made after.
        bytes.extend(window(2, true, 10, 1));
        bytes.extend(b"ABOVE");
        feed(&mut packets, &packet(2, &bytes));
        assert_eq!(packets.lines(2), ["ABOVE", "TWO", "THREE"]);
        // The pen sent somewhere, a backspace, and a window deleted.
        let mut more = vec![0x81, 0x92, 0x00, 0x04];
        more.extend(b"!?");
        more.push(0x08);
        more.extend([0x8c, 0x04]);
        feed(&mut packets, &packet(2, &more));
        assert_eq!(packets.lines(2), ["TWO !", "THREE"]);
    }

    #[test]
    fn what_is_not_words_is_passed_over_by_its_length_however_it_is_cut() {
        let mut packets = Packets::default();
        let mut bytes = window(0, true, 0, 1);
        // Pen colour, pen attributes, window attributes, a delay, and
        // two of the less used with bytes of their own.
        bytes.extend([0x91, 0x2a, 0x00, 0x00]);
        bytes.extend([0x90, 0x05, 0x00]);
        bytes.extend([0x97, 0x00, 0x00, 0x00, 0x00]);
        bytes.extend([0x8d, 0x0a]);
        bytes.extend([0x10, 0x08, b'X']);
        bytes.extend([0x10, 0x25]);
        bytes.extend(b"A\xe9");
        // In one packet, and a byte to a packet: a command in pieces.
        feed(&mut packets, &packet(1, &bytes));
        assert_eq!(packets.lines(1), ["…Aé"]);
        let mut apart = Packets::default();
        for byte in &bytes {
            feed(&mut apart, &packet(1, &[*byte]));
        }
        assert_eq!(apart.lines(1), ["…Aé"]);
    }

    #[test]
    fn a_packet_cut_short_or_never_begun_is_nothing() {
        let mut packets = Packets::default();
        // The rest of a packet whose start was lost.
        assert!(packets.more(b'H', b'I').is_empty());
        // One that says it is longer than what came before the next.
        let mut pairs = packet(1, &window(0, true, 0, 1));
        pairs.truncate(2);
        feed(&mut packets, &pairs);
        let mut bytes = window(0, true, 0, 1);
        bytes.extend(b"WHOLE");
        feed(&mut packets, &packet(1, &bytes));
        assert_eq!(packets.lines(1), ["WHOLE"]);
    }
}
