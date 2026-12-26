//! A file's type, by its name or its first bytes.

use std::io::Read;
use std::path::Path;

use cibucan_media::formats::known;

/// Each name's ending and the type it says.
const ENDINGS: [(&str, &str); 17] = [
    ("mkv", known::MATROSKA),
    ("mka", known::AUDIO_MATROSKA),
    ("webm", known::WEBM),
    ("mp4", known::MP4),
    ("m4v", known::MP4),
    ("mov", known::MP4),
    ("m4a", known::AUDIO_MP4),
    ("ts", known::MPEG_TS),
    ("m2ts", known::MPEG_TS),
    ("mp3", known::MP3),
    ("aac", known::ADTS),
    ("jpg", known::JPEG),
    ("jpeg", known::JPEG),
    ("png", known::PNG),
    ("webp", known::WEBP),
    ("gif", "image/gif"),
    ("txt", "text/plain"),
];

/// Every type a name says.
pub fn known() -> impl Iterator<Item = &'static str> {
    ENDINGS.iter().map(|(_, kind)| *kind)
}

/// The type `path`'s name says.
pub fn of_name(path: &Path) -> Option<&'static str> {
    let ending = path.extension()?.to_str()?.to_ascii_lowercase();
    ENDINGS
        .iter()
        .find(|(name, _)| *name == ending)
        .map(|(_, kind)| *kind)
}

/// The type a file's first bytes say.
pub fn of_bytes(head: &[u8]) -> Option<&'static str> {
    if head.len() >= 8 && cibucan_kit::mp4::starts_mp4(head) {
        return Some(known::MP4);
    }
    if head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return Some(known::MATROSKA);
    }
    if head.len() >= 189 && head[0] == 0x47 && head[188] == 0x47 {
        return Some(known::MPEG_TS);
    }
    if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(known::JPEG);
    }
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(known::PNG);
    }
    None
}

/// The type of the file at `path`: by its name, else by its first bytes.
pub fn of_file(path: &Path) -> Option<&'static str> {
    if let Some(kind) = of_name(path) {
        return Some(kind);
    }
    let mut head = [0u8; 256];
    let mut file = std::fs::File::open(path).ok()?;
    let mut got = 0;
    while got < head.len() {
        match file.read(&mut head[got..]) {
            Ok(0) | Err(_) => break,
            Ok(read) => got += read,
        }
    }
    of_bytes(&head[..got])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_type_is_read_from_a_name_and_from_first_bytes() {
        assert_eq!(of_name(Path::new("film.MKV")), Some(known::MATROSKA));
        assert_eq!(of_name(Path::new("film")), None);
        let mut ftyp = vec![0, 0, 0, 16];
        ftyp.extend_from_slice(b"ftypisom\0\0\0\0");
        assert_eq!(of_bytes(&ftyp), Some(known::MP4));
        assert_eq!(
            of_bytes(&[0x1A, 0x45, 0xDF, 0xA3, 0]),
            Some(known::MATROSKA)
        );
        assert_eq!(of_bytes(b"plain words"), None);
    }
}
