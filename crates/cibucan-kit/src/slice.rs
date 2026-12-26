//! An input that begins in the middle: a file read as a valid stream from a time on.
//!
//! **Matroska and WebM** ([`matroska`]): given the file (`Read + Seek`) and a time, a reader of a valid Matroska
//! stream: its EBML header, its segment (of unknown size, as a stream's is), its `Info` and `Tracks` as they are, then
//! its clusters from the one the cue at or before that time points at, to the end of the segment. With it, the time on
//! the item's clock that first cluster begins at: what a conversion is told its input begins at. The clusters keep
//! their own times, so the stream says the item's clock by itself as well. Without cues, a cluster is found by looking
//! forward from an estimate made by the duration, halving the stretch looked in, a bounded number of times; and the
//! last cluster at or before the time whose first picture a decoder can begin at is taken where one is seen.
//!
//! **MP4** ([`mp4`]): its samples are found through tables in one box that covers the whole file, so a stream from
//! the middle is a fragmented MP4 rewritten from them: `ftyp`, a `moov` with the tracks as they are and `mvex`, then
//! `moof` and `mdat` of about two seconds each, from the last picture a decoder can begin at, at or before the time.
//! The samples keep their times on the item's clock, edit lists counted in. A file already fragmented is copied from
//! the fragment at or before the time.
//!
//! `matroska-demuxer` reads the tracks, the scale of the clock and the duration; where the elements lie in the file,
//! which it does not say, is read here by walking them.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;
use std::io::{self, Cursor, Read, Seek, SeekFrom};

use matroska_demuxer::{MatroskaFile, TrackType};

mod mp4;

const EBML: u32 = 0x1A45_DFA3;
const SEGMENT: u32 = 0x1853_8067;
const SEEK_HEAD: u32 = 0x114D_9B74;
const SEEK: u32 = 0x4DBB;
const SEEK_ID: u32 = 0x53AB;
const SEEK_POSITION: u32 = 0x53AC;
const INFO: u32 = 0x1549_A966;
const TRACKS: u32 = 0x1654_AE6B;
const CUES: u32 = 0x1C53_BB6B;
const CUE_POINT: u32 = 0xBB;
const CUE_TIME: u32 = 0xB3;
const CUE_TRACK_POSITIONS: u32 = 0xB7;
const CUE_TRACK: u32 = 0xF7;
const CUE_CLUSTER_POSITION: u32 = 0xF1;
const CLUSTER: u32 = 0x1F43_B675;
const TIMESTAMP: u32 = 0xE7;
const SIMPLE_BLOCK: u32 = 0xA3;
const BLOCK_GROUP: u32 = 0xA0;
const BLOCK: u32 = 0xA1;
const REFERENCE_BLOCK: u32 = 0xFB;

/// A size that says "unknown": the element runs until something that cannot be in it.
const UNKNOWN_SIZE: u64 = (1 << 56) - 1;
/// The most read of an element kept whole (`Info`, `Tracks`, `Cues`, `SeekHead`).
const KEPT_BYTES: u64 = 64 * 1024 * 1024;
/// How far forward a cluster is looked for from a guess, in bytes.
const LOOK_BYTES: u64 = 8 * 1024 * 1024;
/// How many guesses a file without cues is given.
const GUESSES: u32 = 48;
/// How many clusters are walked forward from the last guess.
const WALKED: u32 = 4096;

/// Why a file is not sliced.
#[derive(Debug)]
#[non_exhaustive]
pub enum SliceError {
    /// The file could not be read.
    Io(io::Error),
    /// It is not a Matroska file this reads: what is wrong, in words.
    NotMatroska(String),
    /// It is not an MP4 this reads: what is wrong, in words.
    NotMp4(String),
    /// No cluster was found at or before the time, within the bounds of looking.
    NoCluster,
}

impl fmt::Display for SliceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SliceError::Io(why) => write!(f, "the file could not be read: {why}"),
            SliceError::NotMatroska(why) => write!(f, "not a Matroska file this reads: {why}"),
            SliceError::NotMp4(why) => write!(f, "not an MP4 file this reads: {why}"),
            SliceError::NoCluster => f.write_str("no cluster was found at or before the time"),
        }
    }
}

impl core::error::Error for SliceError {}

impl From<io::Error> for SliceError {
    fn from(why: io::Error) -> SliceError {
        SliceError::Io(why)
    }
}

/// A file read as a stream from a time on.
#[derive(Debug)]
pub struct Slice<R> {
    begins_at_ms: u64,
    body: Body<R>,
}

/// What a slice reads: bytes made first, then the file's own; or fragments made from an MP4's tables.
#[derive(Debug)]
enum Body<R> {
    Copy {
        prologue: Cursor<Vec<u8>>,
        rest: io::Take<R>,
    },
    Fragments(alloc::boxed::Box<mp4::Fragments<R>>),
}

impl<R> Slice<R> {
    /// Where on the item's clock the stream begins, in milliseconds: the time of its first cluster.
    pub fn begins_at_ms(&self) -> u64 {
        self.begins_at_ms
    }
}

impl<R: Read + Seek> Read for Slice<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match &mut self.body {
            Body::Copy { prologue, rest } => {
                let read = prologue.read(buffer)?;
                if read > 0 {
                    return Ok(read);
                }
                rest.read(buffer)
            }
            Body::Fragments(fragments) => fragments.read(buffer),
        }
    }
}

/// Opens `file` as a stream from `at_ms` on, whatever it is: an MP4 by its boxes, else Matroska.
///
/// # Errors
///
/// [`SliceError`].
pub fn open<R: Read + Seek>(mut file: R, at_ms: u64) -> Result<Slice<R>, SliceError> {
    let mut head = [0u8; 12];
    file.seek(SeekFrom::Start(0))?;
    let got = read_up_to(&mut file, &mut head)?;
    if mp4::looks_like(&head[..got]) {
        return self::mp4(file, at_ms);
    }
    matroska(file, at_ms)
}

/// Whether `file` is an MP4 whose `moov` comes after its media (`mdat`): read as a stream, nothing in it can be
/// placed until its end, so it is read through [`open`] at 0. The file is left at its beginning.
///
/// # Errors
///
/// [`SliceError::Io`], or [`SliceError::NotMp4`] for boxes that do not hold together.
pub fn moov_last<R: Read + Seek>(file: &mut R) -> Result<bool, SliceError> {
    let mut head = [0u8; 12];
    file.seek(SeekFrom::Start(0))?;
    let got = read_up_to(file, &mut head)?;
    let last = mp4::looks_like(&head[..got]) && mp4::moov_after_media(file)?;
    file.seek(SeekFrom::Start(0))?;
    Ok(last)
}

/// Opens an MP4 `file` as a fragmented MP4 from the last sync picture at or before `at_ms`.
///
/// # Errors
///
/// [`SliceError`].
pub fn mp4<R: Read + Seek>(file: R, at_ms: u64) -> Result<Slice<R>, SliceError> {
    let (begins_at_ms, body) = mp4::open(file, at_ms)?;
    Ok(Slice { begins_at_ms, body })
}

/// Opens a Matroska `file` as a stream from the cluster at or before `at_ms`.
///
/// # Errors
///
/// [`SliceError`].
pub fn matroska<R: Read + Seek>(mut file: R, at_ms: u64) -> Result<Slice<R>, SliceError> {
    file.seek(SeekFrom::Start(0))?;
    let (scale, duration, picture) = {
        let read = MatroskaFile::open(&mut file)
            .map_err(|why| SliceError::NotMatroska(alloc::format!("{why}")))?;
        let picture = read
            .tracks()
            .iter()
            .find(|track| track.track_type() == TrackType::Video)
            .map(|track| track.track_number().get());
        (
            read.info().timestamp_scale().get(),
            read.info().duration(),
            picture,
        )
    };
    let length = file.seek(SeekFrom::End(0))?;
    let mut walk = Walk {
        file: &mut file,
        length,
    };

    let mut prologue = Vec::new();
    let ebml = walk.element(0)?;
    if ebml.id != EBML {
        return Err(SliceError::NotMatroska(
            "it does not begin with an EBML header".into(),
        ));
    }
    prologue.extend(walk.bytes(0, ebml.end())?);
    let segment = walk.element(ebml.end())?;
    if segment.id != SEGMENT {
        return Err(SliceError::NotMatroska(
            "no segment follows its header".into(),
        ));
    }
    let data = segment.data;
    let segment_end = if segment.size == UNKNOWN_SIZE {
        length
    } else {
        (data + segment.size).min(length)
    };
    prologue.extend(id_bytes(SEGMENT));
    prologue.extend(UNKNOWN_SIZE_BYTES);

    let mut cues_at = None;
    let mut cues = None;
    let mut first_cluster = None;
    let mut at = data;
    while at < segment_end {
        let element = walk.element(at)?;
        match element.id {
            INFO | TRACKS => prologue.extend(walk.bytes(at, element.end())?),
            SEEK_HEAD => {
                cues_at = cues_at.or(walk
                    .cues_position(&element)?
                    .map(|relative| data + relative))
            }
            CUES => cues = Some(walk.cues(&element)?),
            CLUSTER => {
                first_cluster = Some(at);
                break;
            }
            _ => {}
        }
        if element.size == UNKNOWN_SIZE {
            return Err(SliceError::NotMatroska(
                "an element before the clusters has no size".into(),
            ));
        }
        at = element.end();
    }
    let first_cluster = first_cluster.ok_or(SliceError::NoCluster)?;
    if cues.is_none()
        && let Some(position) = cues_at
        && position < segment_end
    {
        let element = walk.element(position)?;
        if element.id == CUES {
            cues = Some(walk.cues(&element)?);
        }
    }

    let target = at_ms.saturating_mul(1_000_000) / scale;
    let chosen = match cues.filter(|points| !points.is_empty()) {
        Some(points) => {
            let of_picture: Vec<&CuePoint> = points
                .iter()
                .filter(|point| picture.is_none_or(|track| point.track == track))
                .collect();
            let usable = if of_picture.is_empty() {
                points.iter().collect()
            } else {
                of_picture
            };
            let point = usable
                .iter()
                .rev()
                .find(|point| point.time <= target)
                .or(usable.first());
            match point {
                Some(point) => data + point.cluster,
                None => first_cluster,
            }
        }
        None => {
            let duration = duration.map(|units| units as u64);
            walk.search(first_cluster, segment_end, target, duration, picture)?
        }
    };
    let cluster = walk.element(chosen)?;
    if cluster.id != CLUSTER {
        return Err(SliceError::NotMatroska(
            "a cue does not point at a cluster".into(),
        ));
    }
    let time = walk.cluster_time(&cluster)?.ok_or(SliceError::NoCluster)?;
    let begins_at_ms = (u128::from(time) * u128::from(scale) / 1_000_000) as u64;
    file.seek(SeekFrom::Start(chosen))?;
    Ok(Slice {
        begins_at_ms,
        body: Body::Copy {
            prologue: Cursor::new(prologue),
            rest: file.take(segment_end - chosen),
        },
    })
}

/// A segment of unknown size's size field.
const UNKNOWN_SIZE_BYTES: [u8; 8] = [0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];

/// An element's id as it is written.
fn id_bytes(id: u32) -> Vec<u8> {
    let bytes = id.to_be_bytes();
    let skip = bytes.iter().take_while(|byte| **byte == 0).count();
    bytes[skip..].to_vec()
}

fn read_up_to<R: Read>(file: &mut R, buffer: &mut [u8]) -> io::Result<usize> {
    let mut got = 0;
    while got < buffer.len() {
        match file.read(&mut buffer[got..])? {
            0 => break,
            read => got += read,
        }
    }
    Ok(got)
}

/// One element's header: its id, where its data begins and how long it is.
#[derive(Debug, Clone, Copy)]
struct Element {
    id: u32,
    start: u64,
    data: u64,
    size: u64,
}

impl Element {
    fn end(&self) -> u64 {
        self.data.saturating_add(self.size)
    }
}

#[derive(Debug, Clone, Copy)]
struct CuePoint {
    time: u64,
    track: u64,
    /// Relative to the segment's data.
    cluster: u64,
}

struct Walk<'a, R> {
    file: &'a mut R,
    length: u64,
}

impl<R: Read + Seek> Walk<'_, R> {
    /// Reads a variable-length number at the reader's place: an id keeps its marker, a size loses it.
    fn vint(&mut self, keep_marker: bool) -> Result<(u64, u64), SliceError> {
        let mut first = [0u8; 1];
        self.file.read_exact(&mut first)?;
        let length = first[0].leading_zeros() as u64 + 1;
        if length > 8 || (keep_marker && length > 4) {
            return Err(SliceError::NotMatroska(
                "a number longer than it can be".into(),
            ));
        }
        let mask = 0xFFu8.checked_shr(length as u32).unwrap_or(0);
        let mut value = u64::from(if keep_marker {
            first[0]
        } else {
            first[0] & mask
        });
        let mut all_ones = value == u64::from(mask);
        for _ in 1..length {
            let mut next = [0u8; 1];
            self.file.read_exact(&mut next)?;
            all_ones &= next[0] == 0xFF;
            value = (value << 8) | u64::from(next[0]);
        }
        if !keep_marker && all_ones {
            return Ok((UNKNOWN_SIZE, length));
        }
        Ok((value, length))
    }

    fn element(&mut self, at: u64) -> Result<Element, SliceError> {
        if at >= self.length {
            return Err(SliceError::NotMatroska(
                "an element past the end of the file".into(),
            ));
        }
        self.file.seek(SeekFrom::Start(at))?;
        let (id, id_length) = self.vint(true)?;
        let (size, size_length) = self.vint(false)?;
        Ok(Element {
            id: id as u32,
            start: at,
            data: at + id_length + size_length,
            size,
        })
    }

    fn bytes(&mut self, from: u64, to: u64) -> Result<Vec<u8>, SliceError> {
        if to < from || to - from > KEPT_BYTES || to > self.length {
            return Err(SliceError::NotMatroska(
                "an element too long to keep".into(),
            ));
        }
        self.file.seek(SeekFrom::Start(from))?;
        let mut bytes = alloc::vec![0u8; (to - from) as usize];
        self.file.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    fn unsigned(&mut self, element: &Element) -> Result<u64, SliceError> {
        if element.size > 8 {
            return Err(SliceError::NotMatroska(
                "a number of more than eight bytes".into(),
            ));
        }
        let bytes = self.bytes(element.data, element.end())?;
        Ok(bytes
            .iter()
            .fold(0, |value, byte| (value << 8) | u64::from(*byte)))
    }

    /// The children of `parent`, in order.
    fn children(&mut self, parent: &Element) -> Result<Vec<Element>, SliceError> {
        if parent.size == UNKNOWN_SIZE || parent.size > KEPT_BYTES {
            return Err(SliceError::NotMatroska("a list without a size".into()));
        }
        let mut found = Vec::new();
        let mut at = parent.data;
        while at < parent.end() {
            let child = self.element(at)?;
            if child.size == UNKNOWN_SIZE {
                break;
            }
            at = child.end();
            found.push(child);
        }
        Ok(found)
    }

    /// Where a seek head says the cues are, relative to the segment's data.
    fn cues_position(&mut self, head: &Element) -> Result<Option<u64>, SliceError> {
        for seek in self.children(head)? {
            if seek.id != SEEK {
                continue;
            }
            let (mut id, mut position) = (None, None);
            for field in self.children(&seek)? {
                match field.id {
                    SEEK_ID => id = Some(self.bytes(field.data, field.end())?),
                    SEEK_POSITION => position = Some(self.unsigned(&field)?),
                    _ => {}
                }
            }
            if id.as_deref() == Some(id_bytes(CUES).as_slice()) {
                return Ok(position);
            }
        }
        Ok(None)
    }

    fn cues(&mut self, cues: &Element) -> Result<Vec<CuePoint>, SliceError> {
        let mut points = Vec::new();
        for point in self.children(cues)? {
            if point.id != CUE_POINT {
                continue;
            }
            let mut time = None;
            let mut positions = Vec::new();
            for field in self.children(&point)? {
                match field.id {
                    CUE_TIME => time = Some(self.unsigned(&field)?),
                    CUE_TRACK_POSITIONS => positions.push(field),
                    _ => {}
                }
            }
            let Some(time) = time else { continue };
            for position in positions {
                let (mut track, mut cluster) = (None, None);
                for field in self.children(&position)? {
                    match field.id {
                        CUE_TRACK => track = Some(self.unsigned(&field)?),
                        CUE_CLUSTER_POSITION => cluster = Some(self.unsigned(&field)?),
                        _ => {}
                    }
                }
                if let (Some(track), Some(cluster)) = (track, cluster) {
                    points.push(CuePoint {
                        time,
                        track,
                        cluster,
                    });
                }
            }
        }
        points.sort_by_key(|point| point.time);
        Ok(points)
    }

    /// A cluster's time, from its `Timestamp`, which comes before its blocks.
    fn cluster_time(&mut self, cluster: &Element) -> Result<Option<u64>, SliceError> {
        let mut at = cluster.data;
        for _ in 0..8 {
            let child = self.element(at)?;
            match child.id {
                TIMESTAMP => return self.unsigned(&child).map(Some),
                SIMPLE_BLOCK | BLOCK_GROUP => return Ok(None),
                _ if child.size == UNKNOWN_SIZE => return Ok(None),
                _ => at = child.end(),
            }
        }
        Ok(None)
    }

    /// Whether the first block of `track` in a cluster is one a decoder can begin at; `None` when it cannot be told
    /// within the cluster's first elements.
    fn begins_with_key(
        &mut self,
        cluster: &Element,
        track: u64,
    ) -> Result<Option<bool>, SliceError> {
        let mut at = cluster.data;
        for _ in 0..64 {
            if cluster.size != UNKNOWN_SIZE && at >= cluster.end() {
                return Ok(None);
            }
            let child = self.element(at)?;
            match child.id {
                SIMPLE_BLOCK => {
                    self.file.seek(SeekFrom::Start(child.data))?;
                    let (number, length) = self.vint(false)?;
                    if number == track {
                        self.file.seek(SeekFrom::Start(child.data + length + 2))?;
                        let mut flags = [0u8; 1];
                        self.file.read_exact(&mut flags)?;
                        return Ok(Some(flags[0] & 0x80 != 0));
                    }
                }
                BLOCK_GROUP => {
                    let fields = self.children(&child)?;
                    if let Some(block) = fields.iter().find(|field| field.id == BLOCK) {
                        self.file.seek(SeekFrom::Start(block.data))?;
                        let (number, _) = self.vint(false)?;
                        if number == track {
                            return Ok(Some(
                                !fields.iter().any(|field| field.id == REFERENCE_BLOCK),
                            ));
                        }
                    }
                }
                CLUSTER => return Ok(None),
                _ => {}
            }
            if child.size == UNKNOWN_SIZE {
                return Ok(None);
            }
            at = child.end();
        }
        Ok(None)
    }

    /// The first cluster at or after `from`, within [`LOOK_BYTES`], with its time: one whose id is followed by a
    /// size and a `Timestamp` that read.
    fn cluster_after(&mut self, from: u64, end: u64) -> Result<Option<(Element, u64)>, SliceError> {
        let stop = from.saturating_add(LOOK_BYTES).min(end);
        let marker = id_bytes(CLUSTER);
        let mut at = from;
        let mut window = alloc::vec![0u8; 64 * 1024];
        while at < stop {
            self.file.seek(SeekFrom::Start(at))?;
            let got = read_up_to(self.file, &mut window)?;
            if got < marker.len() {
                return Ok(None);
            }
            let found = window[..got]
                .windows(marker.len())
                .position(|bytes| bytes == marker.as_slice());
            match found {
                Some(offset) => {
                    let candidate = at + offset as u64;
                    if let Ok(cluster) = self.element(candidate)
                        && cluster.id == CLUSTER
                        && let Ok(Some(time)) = self.cluster_time(&cluster)
                    {
                        return Ok(Some((cluster, time)));
                    }
                    at = candidate + 1;
                }
                None => at += (got - (marker.len() - 1)) as u64,
            }
        }
        Ok(None)
    }

    /// The cluster to begin at for `target` in a segment without cues: found from an estimate, then walked forward.
    fn search(
        &mut self,
        first: u64,
        end: u64,
        target: u64,
        duration: Option<u64>,
        picture: Option<u64>,
    ) -> Result<u64, SliceError> {
        let first_element = self.element(first)?;
        let first_time = self.cluster_time(&first_element)?.unwrap_or(0);
        if target <= first_time {
            return Ok(first);
        }
        // The last cluster known to begin at or before the target, and a place known to be past it.
        let (mut low, mut high) = (first, end);
        let mut guess = match duration.filter(|units| *units > 0) {
            Some(units) => {
                first
                    + ((end - first) as u128 * u128::from(target.min(units)) / u128::from(units))
                        as u64
            }
            None => first + (end - first) / 2,
        };
        for _ in 0..GUESSES {
            if high - low <= LOOK_BYTES {
                break;
            }
            match self.cluster_after(guess, high)? {
                Some((cluster, time)) if time <= target => low = cluster.start,
                _ => high = guess,
            }
            guess = low + (high - low) / 2;
        }
        // Forward, cluster by cluster, to the last at or before the target; of those the last a decoder can begin
        // with.
        let mut chosen = low;
        let mut keyed = None;
        let mut at = low;
        for _ in 0..WALKED {
            let cluster = match self.element(at) {
                Ok(cluster) if cluster.id == CLUSTER => cluster,
                _ => match self.cluster_after(at, end)? {
                    Some((cluster, _)) => cluster,
                    None => break,
                },
            };
            let start = cluster.start;
            let Some(time) = self.cluster_time(&cluster)? else {
                break;
            };
            if time > target {
                break;
            }
            chosen = start;
            if let Some(track) = picture
                && self.begins_with_key(&cluster, track)? == Some(true)
            {
                keyed = Some(start);
            }
            if cluster.size == UNKNOWN_SIZE {
                match self.cluster_after(cluster.data, end)? {
                    Some((next, _)) => at = next.start,
                    None => break,
                }
            } else {
                at = cluster.end();
            }
            if at >= end {
                break;
            }
        }
        Ok(keyed.unwrap_or(chosen))
    }
}
