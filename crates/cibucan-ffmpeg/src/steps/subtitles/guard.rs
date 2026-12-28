//! What a packet of pictures claims of their sizes, held to bounds before the decoder is given it: the decoder of
//! Blu-ray (`hdmv_pgs_subtitle`) sets aside whatever length an object claims, up to 16 MiB each, and the broadcast
//! one (`dvb_subtitle`) every region at its size. Nothing else is read here.

use alloc::vec::Vec;

use crate::raw::subtitles::SIDE;

/// The composition segment: the canvas, and whether it begins anew.
const COMPOSITION: u8 = 0x16;
/// An object's definition: its size and its coded pixels.
const OBJECT: u8 = 0x15;
/// The objects or regions counted: every region a broadcast can name, and more than a disc's decoder keeps.
const OBJECTS: usize = 256;

/// What begins each segment of a broadcast's packet (ETSI EN 300 743).
const SYNC: u8 = 0x0f;
/// A page's composition: whether it begins anew.
const PAGE: u8 = 0x10;
/// A region's composition: its size.
const REGION: u8 = 0x11;

/// The pixels each object or region since the last new beginning claimed.
#[derive(Debug, Default)]
pub(super) struct Claims {
    canvas: u64,
    objects: Vec<(u16, u64)>,
}

fn word(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}

impl Claims {
    /// Whether `packet`, its segments as they are, may be given to the decoder.
    ///
    /// # Errors
    ///
    /// What it claims too much of.
    pub(super) fn take(&mut self, packet: &[u8]) -> Result<(), &'static str> {
        let mut rest = packet;
        while let [kind, high, low, after @ ..] = rest {
            let length = usize::from(u16::from_be_bytes([*high, *low]));
            let Some(segment) = after.get(..length) else {
                break;
            };
            rest = &after[length..];
            match *kind {
                COMPOSITION if segment.len() >= 8 => {
                    let (width, height) = (word(segment, 0), word(segment, 2));
                    self.canvas = u64::from(width) * u64::from(height);
                    if segment[7] & 0xc0 != 0 {
                        self.objects.clear();
                    }
                }
                OBJECT if segment.len() >= 11 && segment[3] & 0x80 != 0 => {
                    let coded =
                        u64::from(u32::from_be_bytes([0, segment[4], segment[5], segment[6]]));
                    let (width, height) = (word(segment, 7), word(segment, 9));
                    let side = |of: u16| (1..=SIDE).contains(&u32::from(of));
                    if !side(width) || !side(height) {
                        return Err("a picture of no size, or too large");
                    }
                    let area = u64::from(width) * u64::from(height);
                    // Three bytes a pixel and four a line are more than any coding of runs needs.
                    if coded > 3 * area + 4 * u64::from(height) + 4 {
                        return Err("a picture claims more bytes than its size can take");
                    }
                    self.claim(word(segment, 0), area)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// As [`Claims::take`], of a broadcast's packet: its regions are held, in all, to one canvas of the largest
    /// size.
    ///
    /// # Errors
    ///
    /// What it claims too much of.
    pub(super) fn take_regions(&mut self, packet: &[u8]) -> Result<(), &'static str> {
        let mut rest = packet;
        while let [SYNC, kind, _, _, high, low, after @ ..] = rest {
            let length = usize::from(u16::from_be_bytes([*high, *low]));
            let Some(segment) = after.get(..length) else {
                break;
            };
            rest = &after[length..];
            match *kind {
                PAGE if segment.len() >= 2 && matches!((segment[1] >> 2) & 3, 1 | 2) => {
                    self.objects.clear();
                }
                REGION if segment.len() >= 6 => {
                    let area = u64::from(word(segment, 2)) * u64::from(word(segment, 4));
                    self.claim(u16::from(segment[0]), area)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn claim(&mut self, object: u16, area: u64) -> Result<(), &'static str> {
        match self.objects.iter().position(|(id, _)| *id == object) {
            Some(at) => self.objects[at].1 = self.objects[at].1.max(area),
            None if self.objects.len() < OBJECTS => self.objects.push((object, area)),
            None => return Ok(()),
        }
        let most = match self.canvas {
            0 => u64::from(SIDE) * u64::from(SIDE),
            canvas => canvas
                .saturating_mul(4)
                .min(u64::from(SIDE) * u64::from(SIDE)),
        };
        if self.objects.iter().map(|(_, area)| area).sum::<u64>() > most {
            self.objects.retain(|(id, _)| *id != object);
            return Err("its pictures are more than its canvas holds");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(kind: u8, payload: &[u8]) -> Vec<u8> {
        let mut made = alloc::vec![kind];
        made.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        made.extend_from_slice(payload);
        made
    }

    fn object(id: u16, coded: u32, width: u16, height: u16) -> Vec<u8> {
        let mut payload = id.to_be_bytes().to_vec();
        payload.extend_from_slice(&[0, 0xc0]);
        payload.extend_from_slice(&coded.to_be_bytes()[1..]);
        payload.extend_from_slice(&width.to_be_bytes());
        payload.extend_from_slice(&height.to_be_bytes());
        segment(OBJECT, &payload)
    }

    #[test]
    fn what_a_picture_claims_is_held_to_its_size_and_the_canvas() {
        let mut claims = Claims::default();
        let canvas = segment(COMPOSITION, &[0, 100, 0, 100, 0x10, 0, 0, 0x80, 0, 0, 0]);
        assert_eq!(claims.take(&canvas), Ok(()));
        assert_eq!(claims.take(&object(0, 500, 100, 50)), Ok(()));
        assert!(claims.take(&object(1, 0xff_ffff, 10, 10)).is_err());
        assert!(claims.take(&object(1, 8, 0, 10)).is_err());
        for id in 1..8 {
            assert_eq!(claims.take(&object(id, 500, 100, 50)), Ok(()));
        }
        assert!(claims.take(&object(9, 500, 100, 50)).is_err());
        // A new beginning lets them go.
        assert_eq!(claims.take(&canvas), Ok(()));
        assert_eq!(claims.take(&object(9, 500, 100, 50)), Ok(()));
        // Cut anywhere, it is read without fault.
        let whole = [canvas, object(0, 500, 100, 50)].concat();
        for end in 0..whole.len() {
            let _ = Claims::default().take(&whole[..end]);
        }
    }

    fn part(kind: u8, payload: &[u8]) -> Vec<u8> {
        let mut made = alloc::vec![SYNC, kind, 0, 1];
        made.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        made.extend_from_slice(payload);
        made
    }

    fn region(id: u8, width: u16, height: u16) -> Vec<u8> {
        let mut payload = alloc::vec![id, 0];
        payload.extend_from_slice(&width.to_be_bytes());
        payload.extend_from_slice(&height.to_be_bytes());
        part(REGION, &payload)
    }

    #[test]
    fn the_regions_of_a_broadcast_are_held_in_all() {
        let mut claims = Claims::default();
        assert_eq!(claims.take_regions(&region(0, 8192, 4096)), Ok(()));
        assert_eq!(claims.take_regions(&region(1, 8192, 4096)), Ok(()));
        assert!(claims.take_regions(&region(2, 1, 1)).is_err());
        // A page that begins anew lets them go.
        let anew = part(PAGE, &[30, 0b0000_1000]);
        assert_eq!(claims.take_regions(&anew), Ok(()));
        assert_eq!(claims.take_regions(&region(2, 720, 576)), Ok(()));
        let whole = [anew, region(3, 720, 576)].concat();
        for end in 0..whole.len() {
            let _ = Claims::default().take_regions(&whole[..end]);
        }
    }
}
