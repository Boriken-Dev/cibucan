//! The manifest: plain functions over an item and its pieces.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write as _;

use cibucan::error;
use cibucan::guatiao::library::ProviderError;
use cibucan::outlet::{Item, Making, Part, Piece, Pieces, Rendition};
use cibucan_media::facts::{self, kind};
use cibucan_media::formats::family_of;
use cibucan_media::outlets::{
    self, Cuts, File, Offered, SAME_MS, codecs, cut_alike, essence, folder, making_jumped, moment,
    rates, since_jump,
};

use crate::TAKES;

/// The renditions a manifest offers, each main one with what plays beside it.
///
/// A representation holds pictures or sound, not both: dash.js refuses one that holds both. A rendition whose tracks do
/// is left out, and with it what only it names beside it.
fn chosen(item: &Item) -> Result<Vec<Offered<'_>>, ProviderError> {
    let mut offered = outlets::offered(item, &TAKES);
    if offered.is_empty() {
        return Err(error::unsupported(
            "no rendition of this item is in a format DASH takes",
        ));
    }
    let holds = |one: &Offered<'_>, of| outlets::holds(one.rendition, of);
    let taken = offered.len();
    offered.retain(|one| !(holds(one, kind::PICTURE) && holds(one, kind::SOUND)));
    let mixed = offered.len() < taken;
    // Sound alone is no choice beside pictures, nor what is left of an item whose pictures cannot be listed.
    if item
        .renditions
        .iter()
        .any(|rendition| outlets::holds(rendition, kind::PICTURE))
    {
        offered.retain(|one| holds(one, kind::PICTURE));
    }
    if offered.is_empty() {
        return Err(error::unsupported(if mixed {
            "DASH lists pictures and sound apart, and each rendition of this item's pictures that it takes holds both \
             in one"
        } else {
            "no rendition of this item's pictures is in a format DASH takes"
        }));
    }
    Ok(offered)
}

/// The renditions a manifest names, or why there are none.
pub(crate) fn named(item: &Item) -> Result<Vec<&Rendition>, ProviderError> {
    chosen(item).map(|offered| outlets::renditions(&offered))
}

/// The renditions of `item` the manifest names: those a player chooses among first, then those beside them. A manifest
/// is written from the pieces of all of them. None of an item it cannot list.
pub fn listed(item: &Item) -> Vec<&Rendition> {
    named(item).unwrap_or_default()
}

/// A text inside an attribute or an element. A control character has no place in either.
fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// A length of time as ISO 8601 writes it: `PT4S`, `PT1.500S`.
fn duration(ms: u64) -> String {
    match ms % 1000 {
        0 => format!("PT{}S", ms / 1000),
        _ => format!("PT{}S", outlets::seconds(ms)),
    }
}

/// Thousandths of a picture a second as the fraction a manifest writes: `30`, `2997/100`.
fn fraction(thousandths: u64) -> String {
    let (mut a, mut b) = (thousandths, 1000);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    match 1000 / a {
        1 => format!("{}", thousandths / a),
        under => format!("{}/{under}", thousandths / a),
    }
}

fn end_of(piece: &Piece) -> u64 {
    piece.start_ms.saturating_add(piece.length_ms)
}

/// The middle length of these pieces; 0 of none. One piece cut short does not stand for the rest.
fn usual<'a>(pieces: impl Iterator<Item = &'a Piece>) -> u64 {
    let mut lengths: Vec<u64> = pieces.map(|piece| piece.length_ms).collect();
    lengths.sort_unstable();
    lengths.get(lengths.len() / 2).copied().unwrap_or(0)
}

/// The piece being made and those after it as the host says them, where each begins and how long it is, for a list that
/// is to be in parts: where it says no length, none.
fn said_ahead(cut: &Pieces, making: Option<&Making>) -> Vec<(u64, u64)> {
    let Some((making, length)) = making
        .filter(|_| cut.part_ms.is_some())
        .and_then(|making| Some((making, making.length_ms?)))
    else {
        return Vec::new();
    };
    let after = cut.ahead_ms.iter().flatten().copied();
    let mut start = making.start_ms;
    core::iter::once(length)
        .chain(after)
        .map(|length| {
            let at = start;
            start = start.saturating_add(length);
            (at, length)
        })
        .collect()
}

/// How long a piece usually is: as the host says of those to come, else the middle length of these.
fn usual_of(cut: &Pieces, pieces: &[Piece]) -> u64 {
    let said = cut.making.as_ref().and_then(|making| {
        let length = making.length_ms?;
        let next = cut.ahead_ms.as_ref().and_then(|ahead| ahead.first());
        next.copied().or(pieces.is_empty().then_some(length))
    });
    said.unwrap_or_else(|| usual(pieces.iter()))
}

/// An adaptation set: renditions a player changes among as it goes.
struct Set<'a> {
    of: &'static str,
    /// What its renditions have in common.
    key: Vec<String>,
    renditions: Vec<&'a Rendition>,
}

/// The sets of an item: pictures first, then sound, a set a language and way of coding it, then text.
fn sets<'a>(offered: &[Offered<'a>]) -> Vec<Set<'a>> {
    let mut sets: Vec<Set<'a>> = Vec::new();
    let mains = offered.iter().map(|one| one.rendition);
    let sound = offered.iter().flat_map(|one| one.sound.iter().copied());
    let text = offered.iter().flat_map(|one| one.text.iter().copied());
    let mut seen: Vec<&str> = Vec::new();
    for rendition in mains.chain(sound).chain(text) {
        if seen.contains(&rendition.id.as_str()) {
            continue;
        }
        seen.push(&rendition.id);
        let of = if outlets::holds(rendition, kind::PICTURE) {
            kind::PICTURE
        } else if outlets::holds(rendition, kind::SOUND) {
            kind::SOUND
        } else {
            kind::TEXT
        };
        let said = |name| {
            outlets::text_of(rendition, of, name)
                .unwrap_or_default()
                .to_string()
        };
        let coded = codecs(&rendition.format).unwrap_or_default();
        let mut key = vec![essence(&rendition.format), said(facts::TITLE)];
        match of {
            kind::PICTURE => {
                let families: Vec<String> = coded.split(',').map(family_of).collect();
                key.push(families.join(","));
            }
            kind::SOUND => {
                let channels = outlets::number_of(rendition, of, facts::CHANNELS);
                key.push(said(facts::LANGUAGE));
                key.push(coded);
                key.push(channels.unwrap_or(0).to_string());
            }
            _ => key.push(said(facts::LANGUAGE)),
        }
        match sets.iter_mut().find(|set| set.of == of && set.key == key) {
            Some(set) => set.renditions.push(rendition),
            None => sets.push(Set {
                of,
                key,
                renditions: vec![rendition],
            }),
        }
    }
    let order = [kind::PICTURE, kind::SOUND, kind::TEXT];
    sets.sort_by_key(|set| order.iter().position(|of| *of == set.of));
    sets
}

/// How the pieces of one rendition stand in one period.
struct Track<'a> {
    pieces: &'a [Piece],
    how: Addressing,
    /// Whether a client can begin at every piece it may ask for.
    begins: bool,
}

/// Whether a client can begin at the piece of these parts: it can unless the first says not.
fn begins(parts: &[Part]) -> bool {
    parts.first().is_none_or(|part| part.begins)
}

/// How a player is told where the pieces are.
enum Addressing {
    /// Each with its time, and those not yet listed that a player may ask for ahead: the first of all is numbered
    /// `first`.
    Timeline { first: u64, ahead: Vec<(u64, u64)> },
    /// By number alone, each `every` long: the one numbered `number` begins at `at`.
    Counted { number: u64, at: u64, every: u64 },
}

/// A timeline of these pieces and no other.
fn listed_alone(pieces: &[Piece]) -> Addressing {
    Addressing::Timeline {
        first: pieces.first().map_or(0, |piece| piece.number),
        ahead: Vec::new(),
    }
}

/// The first number and time of a count by `every`, where the pieces and the one being made are on it: each piece has
/// that length, and one follows another.
fn counted(pieces: &[Piece], making: Option<&Making>, every: u64) -> Option<Addressing> {
    let (number, start) = match (pieces.first(), making) {
        (Some(first), _) => (first.number, first.start_ms),
        (None, Some(making)) => (making.number, making.start_ms),
        (None, None) => return None,
    };
    let at = |n: u64| {
        n.checked_sub(number)?
            .checked_mul(every)?
            .checked_add(start)
    };
    let even = pieces
        .iter()
        .all(|piece| piece.length_ms == every && at(piece.number) == Some(piece.start_ms));
    let next = making.is_none_or(|making| {
        at(making.number).is_some_and(|at| at.abs_diff(making.start_ms) <= SAME_MS)
    });
    // Counted from as near the clock's 0 as the number allows, so that the same answer comes of a later window.
    let back = number.min(start / every);
    (even && next).then_some(Addressing::Counted {
        number: number - back,
        at: start - back * every,
        every,
    })
}

/// Moves a count to begin at `from`, the time the period does. `None` where `from` is not on it.
fn counted_from(number: u64, at: u64, every: u64, from: u64) -> Option<(u64, u64)> {
    let apart = at.abs_diff(from);
    if !apart.is_multiple_of(every) {
        return None;
    }
    let steps = apart / every;
    let number = if from >= at {
        number.checked_add(steps)?
    } else {
        number.checked_sub(steps)?
    };
    Some((number, from))
}

/// What a `SegmentTemplate` says besides its names.
#[derive(Default)]
struct Timing {
    /// The media time the period begins at.
    offset: u64,
    /// How long before it is whole a piece may be asked for, in milliseconds.
    early: Option<u64>,
}

/// What is written of one period.
struct Period<'a, 'b> {
    item: &'b Item,
    sets: &'b [Set<'a>],
    tracks: &'b [(&'a str, Track<'a>)],
    timing: &'b [(&'a str, Timing)],
}

impl Period<'_, '_> {
    fn track(&self, id: &str) -> Option<(&Track<'_>, &Timing)> {
        let track = self.tracks.iter().find(|(have, _)| *have == id)?;
        let timing = self.timing.iter().find(|(have, _)| *have == id)?;
        Some((&track.1, &timing.1))
    }

    fn write(&self, text: &mut String) -> Result<(), ProviderError> {
        // Which sound a player begins with: the one that says so, else the first.
        let default = |set: &Set<'_>| {
            set.renditions
                .iter()
                .any(|r| outlets::yes_of(r, set.of, facts::DEFAULT))
        };
        let written = |set: &&Set<'_>| set.renditions.iter().any(|r| self.track(&r.id).is_some());
        let sound: Vec<&Set<'_>> = self
            .sets
            .iter()
            .filter(|set| set.of == kind::SOUND)
            .filter(written)
            .collect();
        let main = sound
            .iter()
            .position(|set| default(set))
            .unwrap_or_default();
        let main = (sound.len() > 1).then(|| sound[main].key.clone());
        let mut id = 0;
        for set in self.sets {
            let here: Vec<&Rendition> = set
                .renditions
                .iter()
                .copied()
                .filter(|r| self.track(&r.id).is_some())
                .collect();
            let Some(first) = here.first() else {
                continue;
            };
            let pieces = |r: &Rendition| self.track(&r.id).map_or(&[][..], |(t, _)| t.pieces);
            let aligned = here
                .iter()
                .all(|r| r.id == first.id || cut_alike(pieces(first), pieces(r)));
            let begins = here.iter().all(|r| {
                outlets::whole_start(r) && self.track(&r.id).is_none_or(|(t, _)| t.begins)
            });
            let content = match set.of {
                kind::PICTURE => "video",
                kind::SOUND => "audio",
                _ => "text",
            };
            let _ = write!(
                text,
                "    <AdaptationSet id=\"{id}\" contentType=\"{content}\" mimeType=\"{}\"",
                escaped(&essence(&first.format))
            );
            id += 1;
            let language = outlets::text_of(first, set.of, facts::LANGUAGE);
            if let Some(language) = language.filter(|_| set.of != kind::PICTURE) {
                let _ = write!(text, " lang=\"{}\"", escaped(language));
            }
            if aligned {
                text.push_str(" segmentAlignment=\"true\"");
            }
            if begins {
                text.push_str(" startWithSAP=\"1\"");
            }
            text.push_str(">\n");
            if let Some(title) = outlets::text_of(first, set.of, facts::TITLE) {
                let _ = writeln!(text, "      <Label>{}</Label>", escaped(title));
            }
            let mut role = |value: &str| {
                let _ = writeln!(
                    text,
                    "      <Role schemeIdUri=\"urn:mpeg:dash:role:2011\" value=\"{value}\"/>"
                );
            };
            let chosen = main.as_ref().map_or(default(set), |main| *main == set.key);
            if chosen && set.of != kind::PICTURE {
                role("main");
            }
            if set.of == kind::TEXT {
                role("subtitle");
            }
            for rendition in here {
                self.representation(text, set.of, rendition)?;
            }
            text.push_str("    </AdaptationSet>\n");
        }
        Ok(())
    }

    fn representation(
        &self,
        text: &mut String,
        of: &str,
        rendition: &Rendition,
    ) -> Result<(), ProviderError> {
        let Some((track, timing)) = self.track(&rendition.id) else {
            return Ok(());
        };
        let rates = rates(rendition);
        let Some(bandwidth) = rates.peak.or(rates.average) else {
            return Err(error::unsupported(
                "a rendition of this item says no bit rate, which a manifest must say of each",
            ));
        };
        let codecs = codecs(&rendition.format);
        // dash.js plays nothing of a manifest that leaves them out, and says only that there are no streams.
        if codecs.is_none() && of != kind::TEXT {
            return Err(error::unsupported(&format!(
                "the format of the rendition `{}` says no codecs, which a player of a manifest goes by",
                rendition.id
            )));
        }
        let _ = write!(
            text,
            "      <Representation id=\"{}\" bandwidth=\"{bandwidth}\"",
            folder(&rendition.id)
        );
        if let Some(codecs) = codecs {
            let _ = write!(text, " codecs=\"{}\"", escaped(&codecs));
        }
        let number = |name| outlets::number_of(rendition, of, name).filter(|n| *n > 0);
        if of == kind::PICTURE {
            if let Some(width) = number(facts::WIDTH) {
                let _ = write!(text, " width=\"{width}\"");
            }
            if let Some(height) = number(facts::HEIGHT) {
                let _ = write!(text, " height=\"{height}\"");
            }
            if let Some(rate) = number(facts::FRAME_RATE) {
                let _ = write!(text, " frameRate=\"{}\"", fraction(rate));
            }
        }
        if let Some(rate) = number(facts::SAMPLE_RATE).filter(|_| of == kind::SOUND) {
            let _ = write!(text, " audioSamplingRate=\"{rate}\"");
        }
        text.push_str(">\n");
        if let Some(channels) = number(facts::CHANNELS).filter(|_| of == kind::SOUND) {
            let _ = writeln!(
                text,
                "        <AudioChannelConfiguration \
                 schemeIdUri=\"urn:mpeg:dash:23003:3:audio_channel_configuration:2011\" value=\"{channels}\"/>"
            );
        }
        self.template(text, rendition, track, timing);
        text.push_str("      </Representation>\n");
        Ok(())
    }

    fn template(
        &self,
        text: &mut String,
        rendition: &Rendition,
        track: &Track<'_>,
        timing: &Timing,
    ) {
        let Some(extension) = outlets::extension(&essence(&rendition.format)) else {
            return;
        };
        let asked = outlets::query(self.item.query.as_deref(), rendition.query.as_deref());
        // A bare `$` would begin a name a player fills in. The template's own `$$` is not undone by every reader in every
        // attribute, so it is escaped as a URL's byte instead.
        let asked = escaped(&asked.replace('$', "%24"));
        let _ = write!(
            text,
            "        <SegmentTemplate timescale=\"1000\" media=\"$RepresentationID$/seg-$Number$.{extension}{asked}\""
        );
        if outlets::has_start(extension) {
            let name = outlets::file_name(File::Start, extension);
            let _ = write!(text, " initialization=\"$RepresentationID$/{name}{asked}\"");
        }
        if timing.offset > 0 {
            let _ = write!(text, " presentationTimeOffset=\"{}\"", timing.offset);
        }
        if let Some(early) = timing.early {
            let _ = write!(
                text,
                " availabilityTimeOffset=\"{}\" availabilityTimeComplete=\"false\"",
                outlets::seconds(early)
            );
        }
        match &track.how {
            Addressing::Counted { number, every, .. } => {
                let _ = writeln!(text, " startNumber=\"{number}\" duration=\"{every}\"/>");
            }
            Addressing::Timeline { first, ahead } => {
                let _ = writeln!(
                    text,
                    " startNumber=\"{first}\">\n          <SegmentTimeline>"
                );
                let listed = track.pieces.iter().map(|p| (p.start_ms, p.length_ms));
                for (start, length) in listed.chain(ahead.iter().copied()) {
                    let _ = writeln!(text, "            <S t=\"{start}\" d=\"{length}\"/>");
                }
                text.push_str("          </SegmentTimeline>\n        </SegmentTemplate>\n");
            }
        }
    }
}

const HEAD: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                    <MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\" \
                    profiles=\"urn:mpeg:dash:profile:isoff-live:2011\"";

/// The manifest of an item that is whole. Where its clock began again, each stretch of it is a period of its own.
fn whole(item: &Item, sets: &[Set<'_>], cuts: &Cuts) -> Result<String, ProviderError> {
    let renditions: Vec<&Rendition> = sets.iter().flat_map(|s| s.renditions.clone()).collect();
    let stretches: Vec<(&str, Vec<&[Piece]>)> = renditions
        .iter()
        .filter_map(|rendition| {
            let pieces = &cuts.get(&rendition.id)?.pieces;
            let parts = pieces.chunk_by(|_, next| !next.jumped).collect();
            Some((rendition.id.as_str(), parts))
        })
        .collect();
    let periods = stretches.iter().map(|(_, s)| s.len()).max().unwrap_or(0);
    let mut lengths: Vec<u64> = (0..periods)
        .map(|at| {
            stretches
                .iter()
                .filter_map(|(_, s)| {
                    let pieces = s.get(at)?;
                    Some(end_of(pieces.last()?).saturating_sub(pieces.first()?.start_ms))
                })
                .max()
                .unwrap_or(0)
        })
        .collect();
    if let ([only], Some(length)) = (&mut lengths[..], item.length_ms) {
        *only = length;
    }
    let total = lengths.iter().fold(0u64, |sum, l| sum.saturating_add(*l));
    let total = if periods == 0 {
        item.length_ms.unwrap_or(0)
    } else {
        total
    };
    let buffer = usual(cuts.values().flat_map(|c| &c.pieces)).saturating_mul(2);

    let mut text = format!(
        "{HEAD} type=\"static\" mediaPresentationDuration=\"{}\" minBufferTime=\"{}\">\n",
        duration(total),
        duration(buffer)
    );
    let mut start = 0u64;
    for at in 0..periods.max(1) {
        let tracks: Vec<(&str, Track<'_>)> = stretches
            .iter()
            .filter_map(|(id, s)| {
                let pieces = s.get(at)?;
                let track = Track {
                    pieces,
                    how: listed_alone(pieces),
                    begins: pieces.iter().all(|piece| begins(&piece.parts)),
                };
                Some((*id, track))
            })
            .collect();
        let timing: Vec<(&str, Timing)> = tracks
            .iter()
            .map(|(id, track)| {
                let offset = track.pieces.first().map_or(0, |piece| piece.start_ms);
                (
                    *id,
                    Timing {
                        offset,
                        early: None,
                    },
                )
            })
            .collect();
        let _ = write!(text, "  <Period id=\"p{at}\" start=\"{}\"", duration(start));
        let length = lengths.get(at).copied().unwrap_or(total);
        if periods > 1 {
            let _ = write!(text, " duration=\"{}\"", duration(length));
        }
        text.push_str(">\n");
        Period {
            item,
            sets,
            tracks: &tracks,
            timing: &timing,
        }
        .write(&mut text)?;
        text.push_str("  </Period>\n");
        start = start.saturating_add(length);
    }
    text.push_str("</MPD>\n");
    Ok(text)
}

/// The manifest of a live item: one period from the last time its clock began again.
fn live(item: &Item, sets: &[Set<'_>], cuts: &Cuts) -> Result<String, ProviderError> {
    let now = item.now_unix_ms.ok_or_else(|| {
        error::unsupported("a live item needs the host's clock, which this one does not give")
    })?;
    let now = i64::try_from(now).unwrap_or(i64::MAX);
    let renditions = sets.iter().flat_map(|s| s.renditions.iter().copied());
    // The pieces of each on the newest clock, and the one being made.
    let mut had: Vec<(&str, &Pieces, &[Piece], Option<&Making>)> = renditions
        .filter_map(|rendition| {
            let cut = cuts.get(&rendition.id)?;
            let jumped = making_jumped(cut);
            let pieces = if jumped {
                &[][..]
            } else {
                since_jump(&cut.pieces)
            };
            let making = cut.making.as_ref().filter(|_| !cut.ended);
            (!pieces.is_empty() || making.is_some()).then_some((
                rendition.id.as_str(),
                cut,
                pieces,
                making,
            ))
        })
        .collect();
    // The newest zero dates the manifest, of those with something to list: a count says where its pieces will be
    // before there is one, a timeline only where the host says how long the first will be.
    let mut newest = None;
    let mut any = None;
    for (_, cut, pieces, making) in &had {
        let own = cut.zero_unix_ms.ok_or_else(|| {
            error::unsupported(
                "a live item needs the time of its clock's 0, which this one does not give",
            )
        })?;
        any = any.max(Some(own));
        let counts = cut.even_ms.is_some_and(|every| every > 0);
        if !pieces.is_empty() || counts || !said_ahead(cut, *making).is_empty() {
            newest = newest.max(Some(own));
        }
    }
    let zero = newest.or(any).unwrap_or(now);
    let ended = !had.is_empty() && had.iter().all(|(_, cut, ..)| cut.ended);
    // One whose clock has not begun again as the newest has would be placed by the wrong zero, so it waits until its
    // own has. Zeros no further apart than its usual piece differ by how each was measured.
    had.retain(|(_, cut, ..)| {
        let every = cut.even_ms.unwrap_or_else(|| usual_of(cut, &cut.pieces));
        let every = i64::try_from(every).unwrap_or(i64::MAX);
        cut.zero_unix_ms
            .is_some_and(|own| zero.saturating_sub(own) <= every)
    });
    let part = had.iter().filter_map(|(_, cut, ..)| cut.part_ms).max();
    let part = part.filter(|_| !ended);
    // What a client plans by is the length a piece is to have, not that of a long one: it keeps the delay it began with.
    let length = had
        .iter()
        .map(|(_, cut, pieces, _)| {
            let said = cut.even_ms.or(cut.aim_ms);
            said.unwrap_or_else(|| usual(pieces.iter()))
        })
        .max()
        .unwrap_or(0)
        .max(1000);
    let longest = had
        .iter()
        .flat_map(|(_, _, pieces, _)| pieces.iter().map(|piece| piece.length_ms))
        .max()
        .unwrap_or(0);

    let mut tracks: Vec<(&str, Track<'_>)> = had
        .iter()
        .map(|&(id, cut, pieces, making)| {
            let how = cut
                .even_ms
                .filter(|every| *every > 0)
                .and_then(|every| counted(pieces, making, every))
                .unwrap_or_else(|| {
                    let mut ahead = said_ahead(cut, making);
                    let first = pieces.first().map(|piece| piece.number);
                    if !ahead.is_empty() {
                        let first = first.or(making.map(|making| making.number));
                        let first = first.unwrap_or(0);
                        return Addressing::Timeline { first, ahead };
                    }
                    // With parts, a player asks for a piece before it is whole, so it is in the timeline already.
                    let follows = pieces.last().is_some_and(|last| {
                        making.is_some_and(|m| m.start_ms.abs_diff(end_of(last)) <= SAME_MS)
                    });
                    if let Some(making) = making.filter(|_| follows && cut.part_ms.is_some()) {
                        let every = usual(pieces.iter());
                        ahead.push((making.start_ms, every));
                        ahead.push((making.start_ms.saturating_add(every), every));
                    }
                    let first = first.unwrap_or(0);
                    Addressing::Timeline { first, ahead }
                });
            let begins = pieces.iter().all(|piece| begins(&piece.parts))
                && making.is_none_or(|making| begins(&making.parts));
            let track = Track {
                pieces,
                how,
                begins,
            };
            (id, track)
        })
        .collect();

    // The period begins at one time for all: where the first count does, or the clock's 0.
    let from = tracks
        .iter()
        .find_map(|(_, track)| match track.how {
            Addressing::Counted { at, .. } => Some(at),
            Addressing::Timeline { .. } => None,
        })
        .unwrap_or(0);
    for (_, track) in &mut tracks {
        if let Addressing::Counted {
            number, at, every, ..
        } = &mut track.how
        {
            match counted_from(*number, *at, *every, from) {
                Some(moved) => (*number, *at) = moved,
                // Its count does not pass through the period's beginning: it is told piece by piece.
                None => track.how = listed_alone(track.pieces),
            }
        }
    }
    // A timeline of no piece is none: such a rendition is left out until it has one.
    tracks.retain(|(_, track)| match &track.how {
        Addressing::Counted { .. } => true,
        Addressing::Timeline { ahead, .. } => !(track.pieces.is_empty() && ahead.is_empty()),
    });
    let timing: Vec<(&str, Timing)> = tracks
        .iter()
        .map(|(id, track)| {
            let cut = cuts.get(*id);
            let part = cut.and_then(|cut| cut.part_ms).filter(|_| !ended);
            let each = match track.how {
                Addressing::Counted { every, .. } => every,
                Addressing::Timeline { .. } => cut.map_or(0, |cut| usual_of(cut, track.pieces)),
            };
            let early = part
                .map(|part| each.saturating_sub(part))
                .filter(|e| *e > 0);
            (
                *id,
                Timing {
                    offset: from,
                    early,
                },
            )
        })
        .collect();

    let counted_all = !tracks.is_empty()
        && tracks
            .iter()
            .all(|(_, t)| matches!(t.how, Addressing::Counted { .. }));
    // How long what the host names past the piece being made lasts, where it names any: the least of any rendition.
    let named = had
        .iter()
        .map(|(_, cut, _, making)| {
            let said = said_ahead(cut, *making);
            said.iter().skip(1).map(|(_, length)| length).sum::<u64>()
        })
        .min()
        .unwrap_or(0);
    // A count goes on by itself; a timeline is asked for again as each piece, or part, comes. Where the host names more
    // than one piece ahead, once half of those past the first are used: an answer may then be as late as the rest last.
    let update = if counted_all {
        length.saturating_mul(8)
    } else {
        part.unwrap_or(length).max(named.saturating_sub(length) / 2)
    };
    let buffer = if part.is_some() {
        1000
    } else {
        length.saturating_mul(2)
    };
    // A piece is there once it is whole, so a client has to have as much as the longest takes.
    let delay = match part {
        Some(part) => part.saturating_mul(3),
        None => (length.saturating_mul(3)).max(longest.saturating_add(length)),
    };
    let window = had
        .iter()
        .filter_map(|(_, _, pieces, _)| {
            Some(end_of(pieces.last()?).saturating_sub(pieces.first()?.start_ms))
        })
        .max()
        .unwrap_or(0)
        .max(length)
        // What is named ahead is had before the manifest is read again, and stays in reach until then.
        .max(named);

    let begins = zero.saturating_add_unsigned(from);
    let mut text = format!(
        "{HEAD} type=\"dynamic\" availabilityStartTime=\"{}\" publishTime=\"{}\"",
        moment(begins),
        moment(now)
    );
    if ended {
        let end = had
            .iter()
            .filter_map(|(_, _, pieces, _)| pieces.last().map(end_of))
            .max()
            .unwrap_or(from);
        let _ = write!(
            text,
            " mediaPresentationDuration=\"{}\"",
            duration(end.saturating_sub(from))
        );
    } else {
        let _ = write!(text, " minimumUpdatePeriod=\"{}\"", duration(update));
    }
    let _ = writeln!(
        text,
        " minBufferTime=\"{}\" timeShiftBufferDepth=\"PT{}S\" suggestedPresentationDelay=\"{}\">",
        duration(buffer),
        window.div_ceil(1000),
        duration(delay)
    );
    if let Some(part) = part {
        let _ = writeln!(
            text,
            "  <ServiceDescription id=\"0\">\n    <Latency target=\"{}\"/>\n  </ServiceDescription>",
            part.saturating_mul(3)
        );
    }
    // Another zero is another clock, and another period.
    let _ = writeln!(text, "  <Period id=\"p{zero}\" start=\"PT0S\">");
    Period {
        item,
        sets,
        tracks: &tracks,
        timing: &timing,
    }
    .write(&mut text)?;
    text.push_str("  </Period>\n");
    if let Some(clock) = &item.clock {
        let _ = writeln!(
            text,
            "  <UTCTiming schemeIdUri=\"urn:mpeg:dash:utc:http-iso:2014\" value=\"{}\"/>",
            escaped(clock)
        );
    }
    text.push_str("</MPD>\n");
    Ok(text)
}

/// The manifest of `item`. `cuts` holds the pieces of every rendition [`listed`].
///
/// # Errors
///
/// Unsupported when no rendition is in a format DASH takes here, the item has pictures and none of them can be listed
/// apart from sound, one listed says no bit rate or (but for text) no codecs, or a live item lacks the host's clock or the time of its own.
pub fn manifest(item: &Item, cuts: &Cuts) -> Result<String, ProviderError> {
    let sets = sets(&chosen(item)?);
    if item.live {
        live(item, &sets, cuts)
    } else {
        whole(item, &sets, cuts)
    }
}
