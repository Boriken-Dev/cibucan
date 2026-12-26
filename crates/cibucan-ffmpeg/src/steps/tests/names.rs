//! Codecs by the names the media crate gives them, looked up in the libraries.

use cibucan_media::formats::codec as known;

use super::super::parts::id_of;

#[test]
fn every_codec_the_media_crate_names_is_the_one_the_libraries_mean() {
    // PCM is a family of codecs there, `pcm_s16le` and its like, so it has no one codec to find.
    for name in [
        known::H264,
        known::HEVC,
        known::AV1,
        known::VP8,
        known::VP9,
        known::MPEG1,
        known::MPEG2,
        known::MPEG4,
        known::VC1,
        known::AAC,
        known::AC3,
        known::EAC3,
        known::MP2,
        known::MP3,
        known::OPUS,
        known::FLAC,
        known::DTS,
        known::TRUEHD,
        known::VORBIS,
    ] {
        let found = id_of(name).unwrap_or_else(|| panic!("`{name}` is known"));
        assert_eq!(found.name(), name);
    }
    assert_eq!(id_of("no such codec"), None);
}
