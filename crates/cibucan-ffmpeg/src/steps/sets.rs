//! The parameter sets of H.264 put with the pictures a decoder can begin at.
//!
//! MP4 and Matroska say them once, in the setup; a transport stream says them again wherever it can be joined. The
//! libraries write them there only for a picture that forgets all before it (an IDR picture). Many films begin their
//! groups with one that does not, marked by its container as a place to begin at all the same.

use alloc::vec::Vec;

const PICTURES: core::ops::RangeInclusive<u8> = 1..=4;
const IDR_PICTURE: u8 = 5;
const SEQUENCE_SET: u8 = 7;
const DELIMITER: u8 = 9;

/// The kind of a NAL unit of H.264, by its first byte.
fn kind_of(nal: &[u8]) -> Option<u8> {
    nal.first().map(|first| first & 0x1f)
}

/// `packet`, a picture framed by the lengths `setup` (an `avcC`) states, with that setup's parameter sets before it.
/// `None` when it needs none: it has its own, the libraries give an IDR picture its, or `setup` is not an `avcC`.
pub(super) fn with_sets(setup: &[u8], packet: &[u8]) -> Option<Vec<u8>> {
    if setup.first() != Some(&1) {
        return None;
    }
    let size = usize::from(setup.get(4)? & 3) + 1;
    // After its delimiter, which is always first.
    let mut place = 0;
    let mut at = 0;
    loop {
        let nal = framed(packet, at, size)?;
        match kind_of(nal)? {
            SEQUENCE_SET | IDR_PICTURE => return None,
            DELIMITER if at == 0 => place = size + nal.len(),
            kind if PICTURES.contains(&kind) => break,
            _ => {}
        }
        at += size + nal.len();
    }
    let sets = sets_of(setup, size)?;
    let mut made = Vec::with_capacity(packet.len() + sets.len());
    made.extend_from_slice(&packet[..place]);
    made.extend_from_slice(&sets);
    made.extend_from_slice(&packet[place..]);
    Some(made)
}

/// The NAL unit at `at`, whose length is stated in `size` bytes.
fn framed(packet: &[u8], at: usize, size: usize) -> Option<&[u8]> {
    let begins = at.checked_add(size)?;
    let length = packet
        .get(at..begins)?
        .iter()
        .fold(0, |length, byte| length << 8 | usize::from(*byte));
    packet.get(begins..begins.checked_add(length)?)
}

/// Every parameter set of an `avcC`, each after its length in `size` bytes.
fn sets_of(setup: &[u8], size: usize) -> Option<Vec<u8>> {
    let mut sets = Vec::new();
    let mut at = 5;
    for mask in [0x1f, 0xff] {
        let count = setup.get(at)? & mask;
        at += 1;
        for _ in 0..count {
            let set = framed(setup, at, 2)?;
            at += 2 + set.len();
            let length = (set.len() as u64).to_be_bytes();
            let (over, stated) = length.split_at(length.len() - size);
            if over.iter().any(|byte| *byte != 0) {
                return None;
            }
            sets.extend_from_slice(stated);
            sets.extend_from_slice(set);
        }
    }
    (!sets.is_empty()).then_some(sets)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One sequence set, one picture set, and lengths of four bytes.
    const SETUP: [u8; 17] = [
        1, 0x64, 0, 0x1f, 0xff, 0xe1, 0, 4, 0x67, 0x64, 0, 0x1f, 1, 0, 2, 0x68, 0xee,
    ];
    const SETS: [u8; 14] = [0, 0, 0, 4, 0x67, 0x64, 0, 0x1f, 0, 0, 0, 2, 0x68, 0xee];

    fn packet(nals: &[&[u8]]) -> Vec<u8> {
        let mut packet = Vec::new();
        for nal in nals {
            packet.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            packet.extend_from_slice(nal);
        }
        packet
    }

    #[test]
    fn a_picture_that_is_not_idr_is_given_the_sets_after_its_delimiter() {
        let (delimiter, message, picture) = (&[9u8, 0xf0][..], &[6u8, 6, 1][..], &[0x61u8, 1][..]);
        let given = with_sets(&SETUP, &packet(&[delimiter, message, picture])).expect("given");
        let mut expected = packet(&[delimiter]);
        expected.extend_from_slice(&SETS);
        expected.extend(packet(&[message, picture]));
        assert_eq!(given, expected);
        let given = with_sets(&SETUP, &packet(&[picture])).expect("given");
        assert_eq!(given, [&SETS[..], &packet(&[picture])].concat());
    }

    #[test]
    fn what_has_its_own_or_is_given_them_by_the_libraries_or_cannot_be_read_is_left_as_it_is() {
        let picture = &[0x61u8, 1][..];
        assert_eq!(with_sets(&SETUP, &packet(&[&[0x67, 0x64], picture])), None);
        assert_eq!(with_sets(&SETUP, &packet(&[&[0x65, 1]])), None);
        assert_eq!(with_sets(&[0, 0, 0, 1, 0x67], &packet(&[picture])), None);
        assert_eq!(with_sets(&[], &packet(&[picture])), None);
        assert_eq!(with_sets(&SETUP, &[]), None);
        assert_eq!(with_sets(&SETUP, &[0, 0, 0, 9, 0x61]), None, "cut short");
        for length in 0..SETUP.len() {
            assert_eq!(with_sets(&SETUP[..length], &packet(&[picture])), None);
        }
    }
}
