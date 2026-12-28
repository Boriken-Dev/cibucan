//! A writer of Blu-ray subtitle packets (`hdmv_pgs_subtitle`) from their published layout, for tests: a display set
//! as a container such as Matroska carries it, segment after segment. Colours are greys, which come back exactly.

/// One picture object, and where it is shown.
pub struct Object {
    pub id: u16,
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    /// A palette entry a pixel, row after row.
    pub indices: Vec<u8>,
    pub forced: bool,
}

/// A palette entry: its number, its grey as luma (16 black, 235 white) and its alpha.
pub type Entry = (u8, u8, u8);

/// Whether a display set begins anew, with all it needs, or goes on from what came before.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum State {
    Normal,
    Epoch,
}

fn segment(out: &mut Vec<u8>, kind: u8, payload: &[u8]) {
    out.push(kind);
    out.extend_from_slice(
        &u16::try_from(payload.len())
            .expect("a segment")
            .to_be_bytes(),
    );
    out.extend_from_slice(payload);
}

/// The runs of each row: a colour alone is itself; else `00`, the length in 6 or 14 bits and, unless it is colour 0,
/// the colour; `00 00` ends a row.
fn runs(width: usize, indices: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for row in indices.chunks(width) {
        let mut at = 0;
        while at < row.len() {
            let colour = row[at];
            let length = row[at..]
                .iter()
                .take_while(|&&c| c == colour)
                .count()
                .min(16_383);
            at += length;
            if colour != 0 && length == 1 {
                out.push(colour);
                continue;
            }
            let coloured = if colour != 0 { 0x80 } else { 0 };
            out.push(0);
            if length < 64 {
                out.push(coloured | length as u8);
            } else {
                out.push(coloured | 0x40 | (length >> 8) as u8);
                out.push(length as u8);
            }
            if colour != 0 {
                out.push(colour);
            }
        }
        out.extend_from_slice(&[0, 0]);
    }
    out
}

fn composition(canvas: (u16, u16), number: u16, state: State, objects: &[Object]) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&canvas.0.to_be_bytes());
    payload.extend_from_slice(&canvas.1.to_be_bytes());
    payload.push(0x10);
    payload.extend_from_slice(&number.to_be_bytes());
    payload.push(if state == State::Epoch { 0x80 } else { 0 });
    payload.extend_from_slice(&[0, 0, objects.len() as u8]);
    for (window, object) in objects.iter().enumerate() {
        payload.extend_from_slice(&object.id.to_be_bytes());
        payload.push(window as u8);
        payload.push(if object.forced { 0x40 } else { 0 });
        payload.extend_from_slice(&object.x.to_be_bytes());
        payload.extend_from_slice(&object.y.to_be_bytes());
    }
    payload
}

/// A display set showing `objects`: an epoch carries the palette and the objects themselves, a normal one only says
/// where to show what was sent before. With no objects it clears the screen.
pub fn display_set(
    canvas: (u16, u16),
    number: u16,
    state: State,
    palette: &[Entry],
    objects: &[Object],
) -> Vec<u8> {
    let mut out = Vec::new();
    segment(&mut out, 0x16, &composition(canvas, number, state, objects));
    let mut windows = vec![objects.len() as u8];
    for (window, object) in objects.iter().enumerate() {
        windows.push(window as u8);
        for of in [object.x, object.y, object.width, object.height] {
            windows.extend_from_slice(&of.to_be_bytes());
        }
    }
    segment(&mut out, 0x17, &windows);
    if state == State::Epoch {
        let mut entries = vec![0, 0];
        for &(number, luma, alpha) in palette {
            entries.extend_from_slice(&[number, luma, 128, 128, alpha]);
        }
        segment(&mut out, 0x14, &entries);
        for object in objects {
            let coded = runs(usize::from(object.width), &object.indices);
            let mut payload = object.id.to_be_bytes().to_vec();
            payload.extend_from_slice(&[0, 0xc0]);
            payload.extend_from_slice(&(coded.len() as u32 + 4).to_be_bytes()[1..]);
            payload.extend_from_slice(&object.width.to_be_bytes());
            payload.extend_from_slice(&object.height.to_be_bytes());
            payload.extend_from_slice(&coded);
            segment(&mut out, 0x15, &payload);
        }
    }
    segment(&mut out, 0x80, &[]);
    out
}
