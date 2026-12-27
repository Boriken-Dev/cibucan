//! A broadcast whose pictures carry captions, and what a conversion of one still says.

// Each test uses its own part of this.
#![allow(dead_code)]

use alloc::collections::BTreeMap;

use cibucan_media::Spec;

use crate::broadcast;
use crate::runs::{X264, engine, made_by, made_codecs, mapped};

/// Puts an ATSC A/53 block of caption pairs into an MPEG-2 picture, as user data before its first slice.
pub fn captioned(picture: &mut Vec<u8>, triples: &[[u8; 3]]) {
    let slice = picture
        .windows(4)
        .position(|found| found[..3] == [0, 0, 1] && (0x01..=0xaf).contains(&found[3]))
        .expect("a picture has slices");
    let mut block = vec![0, 0, 1, 0xb2, b'G', b'A', b'9', b'4', 0x03];
    block.extend([0x40 | triples.len() as u8, 0xff]);
    block.extend(triples.iter().flatten());
    block.push(0xff);
    picture.splice(slice..slice, block);
}

/// The pairs of the older captions that roll two lines up and then clear them, one to a picture.
fn older_captions() -> Vec<(u8, u8)> {
    // Seven bits and odd parity, as they are sent.
    let sent = |byte: u8| match byte.count_ones() % 2 {
        0 => byte | 0x80,
        _ => byte,
    };
    let twice = |first, second| [(sent(first), sent(second)); 2];
    let spelled = |text: &str| -> Vec<(u8, u8)> {
        let pairs = text.as_bytes().chunks(2);
        pairs
            .map(|pair| (sent(pair[0]), sent(*pair.get(1).unwrap_or(&0))))
            .collect()
    };
    let mut pairs = Vec::new();
    pairs.extend(twice(0x14, 0x25));
    pairs.extend(twice(0x14, 0x70));
    pairs.extend(spelled("HELLO WORLD"));
    pairs.extend(twice(0x14, 0x2d));
    pairs.extend(spelled("SECOND LINE"));
    pairs.extend(vec![(0x80, 0x80); 10]);
    pairs.extend(twice(0x14, 0x2c));
    pairs
}

/// The pairs of one packet of the newer captions: a window made and shown for the first service, with words in it.
fn newer_captions() -> Vec<[u8; 3]> {
    let mut words = vec![0x98, 0x20, 60, 0x00, 0x01, 31, 0x00];
    words.extend(b"NEWER WORDS\rAND MORE");
    // One block for service 1, and the packet an odd length after its head.
    let mut data = vec![1 << 5 | words.len() as u8];
    data.extend(&words);
    if data.len() % 2 == 0 {
        data.push(0);
    }
    let mut packet = vec![data.len().div_ceil(2) as u8];
    packet.extend(data);
    let pairs = packet.chunks(2).enumerate();
    pairs
        .map(|(n, pair)| [if n == 0 { 0xff } else { 0xfe }, pair[0], pair[1]])
        .collect()
}

/// What each service of a transport stream's captions showed, in order.
type Words = Vec<(String, Vec<Vec<String>>)>;

fn words(stream: &[u8]) -> Words {
    let mut captions = cibucan_captions::Captions::new();
    let mut changes = captions.push(stream);
    changes.extend(captions.finish());
    let mut said = BTreeMap::<String, Vec<Vec<String>>>::new();
    for caption in changes {
        said.entry(caption.service.to_string())
            .or_default()
            .push(caption.lines);
    }
    said.into_iter().collect()
}

/// Three seconds of a broadcast whose pictures carry both kinds of captions.
pub fn captioned_broadcast(interlaced: bool) -> Vec<u8> {
    let (older, newer) = (older_captions(), newer_captions());
    let mut units = broadcast::pictures(broadcast::Pictures {
        interlaced,
        ..broadcast::Pictures::mpeg2(0, 90)
    });
    for unit in &mut units {
        // Captions go with the picture that is shown, whenever it is sent.
        let shown = ((unit.pts - broadcast::BEGINS_90K) / broadcast::PICTURE_90K) as usize;
        let (first, second) = older.get(shown).copied().unwrap_or((0x80, 0x80));
        let packet = newer.get(shown).copied().unwrap_or([0xfa, 0, 0]);
        captioned(&mut unit.data, &[[0xfc, first, second], packet]);
    }
    units.extend(broadcast::sound("ac3", broadcast::SOUND_PID, 0, 90));
    broadcast::transport(
        &[(0, mapped(broadcast::MPEG2_TYPE, broadcast::AC3_TYPE))],
        &units,
    )
}

/// The words [`captioned_broadcast`] was given.
fn put_in() -> Words {
    let put_in = words(&captioned_broadcast(false));
    assert_eq!(put_in, words(&captioned_broadcast(true)));
    let shown = |of: &str| {
        let service = put_in.iter().find(|(service, _)| service == of);
        service.expect("it said something").1.clone()
    };
    assert_eq!(
        shown("cc1")[shown("cc1").len() - 2..],
        [
            vec!["HELLO WORLD".to_string(), "SECOND LINE".to_string()],
            vec![]
        ]
    );
    assert_eq!(
        shown("dtv1").last().expect("shown"),
        &["NEWER WORDS", "AND MORE"]
    );
    put_in
}

/// One conversion of a captioned broadcast: what it is called, what is asked for each codec, and what is given.
pub type Captioned<'a> = (&'a str, &'a dyn Fn(&str) -> Spec, Vec<u8>);

/// Converts each of `cases` each of `ways`, and says where the words read back are not the ones put in.
pub fn read_back(ways: &[&str], cases: &[Captioned<'_>]) -> Vec<String> {
    let put_in = put_in();
    let mut wrong = Vec::new();
    for way in ways.iter().copied() {
        let engine = engine(way, |_| {});
        for codec in made_codecs(way, X264) {
            for (what, spec, input) in cases {
                let what = format!("{way}: {codec}, {what}");
                match made_by(&engine, spec(codec), input) {
                    Err(why) => wrong.push(format!("{what}: {why}")),
                    Ok((made, read)) => {
                        let made_in = &read.video.as_ref().expect("a picture").codec;
                        if made_in != codec {
                            wrong.push(format!("{what}: made {made_in}"));
                        }
                        let came = words(&made);
                        if came != put_in {
                            wrong.push(format!("{what}: read back {came:?}"));
                        }
                    }
                }
            }
        }
    }
    wrong
}
