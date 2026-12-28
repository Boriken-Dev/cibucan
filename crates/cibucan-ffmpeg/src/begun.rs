//! The command for an output stamped on a clock it is told, whose words differ where the input is already on that
//! time: a transport stream says so at its head, read as it is written, and the program is started once it has.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::time::Duration;
use std::time::Instant;

use cibucan_kit::ProcessSession;
use cibucan_kit::mpegts::sync::find_sync;
use cibucan_kit::mpegts::{TsTracker, shown_at};
use cibucan_media::guatiao::library::{Object, ProviderError};
use cibucan_media::{Session, SessionInfo, readiness};

/// The most of an input held while its first picture is looked for; past it the input is taken not to be on the told
/// time.
const HEAD_BYTES: usize = 4 << 20;
/// The longest it is looked for, from the first of the input; the time is looked at as more comes.
const HEAD_WAIT: Duration = Duration::from_millis(500);
/// How far from the told time a time the stream says may be, in 90 kHz ticks, and its first picture still be on it:
/// more than any stream has between the two. A stream further off is started on at once.
const NEAR_TICKS: u64 = 30 * 90_000;
/// How much is taken of one write before the program is started.
const TAKEN_BYTES: usize = 64 << 10;
/// How much shows there are no packets in an input.
const TELLING_BYTES: usize = 1 << 10;
/// How long at most the output is waited for while the program has not taken all of the head.
const FEEDING_MS: u32 = 10;

/// Starts the program, told the time of the input's first picture in 90 kHz ticks where it may be on the told one.
pub(crate) type Start =
    Box<dyn FnOnce(Option<u64>) -> Result<ProcessSession, ProviderError> + Send>;

/// A session whose program is not started until the head of its input has been seen.
pub(crate) struct Begun {
    info: SessionInfo,
    start: Option<Start>,
    process: Option<ProcessSession>,
    tracker: TsTracker,
    /// The told time, and the first time the stream said, both in 90 kHz ticks.
    told: u64,
    first: Option<u64>,
    /// What was written before the program was started, and how much of it the program has taken.
    head: Vec<u8>,
    fed: usize,
    ended: bool,
    signal: Option<Object<dyn cibucan::kinds::Signal>>,
    /// When the first of the input came, and how long after it the picture is still looked for.
    since: Option<Instant>,
    wait: Duration,
}

impl Begun {
    /// A session whose output is told to begin at `starts_at_ms`.
    pub(crate) fn new(info: SessionInfo, starts_at_ms: u64, start: Start) -> Begun {
        Begun {
            info,
            start: Some(start),
            process: None,
            tracker: TsTracker::new(),
            told: starts_at_ms.saturating_mul(90),
            first: None,
            head: Vec::new(),
            fed: 0,
            ended: false,
            signal: None,
            since: None,
            wait: HEAD_WAIT,
        }
    }

    /// Takes `bytes` of the head. Answers once it can tell, with what the program is started with: the time of the
    /// first picture a decoder can begin at (with no picture, of the first sound), or nothing for a stream that says
    /// a time no picture on the told one could follow.
    fn look(&mut self, bytes: &[u8]) -> Option<Option<u64>> {
        let (packets, _) = self.tracker.push(bytes);
        let mut cuts = self.tracker.cuts().iter();
        if let Some(picture) = cuts.find_map(|&(at, _)| shown_at(packets.get(at..)?)) {
            return Some(Some(picture));
        }
        let size = self.tracker.packet_size()?;
        for time in packets.chunks_exact(size).filter_map(shown_at) {
            if time.abs_diff(self.told) > NEAR_TICKS {
                return Some(None);
            }
            self.first.get_or_insert(time);
        }
        // A program of sound alone: any of it begins a decoder, so its first time is all there is to read.
        let sound_alone = matches!(self.tracker.carried(), (None, Some(_)));
        self.first.filter(|_| sound_alone).map(Some)
    }

    /// Starts the program where the head has been looked for as long as it may be.
    fn give_up(&mut self) -> Result<(), ProviderError> {
        if self.since.is_some_and(|since| since.elapsed() >= self.wait) {
            self.start(None)?;
            self.feed()?;
        }
        Ok(())
    }

    fn start(&mut self, picture: Option<u64>) -> Result<(), ProviderError> {
        let Some(start) = self.start.take() else {
            return Ok(());
        };
        let mut process = start(picture)?;
        if let Some(signal) = self.signal.take() {
            process.signal(signal)?;
        }
        self.process = Some(process);
        Ok(())
    }

    /// A program that did not start is not tried again: what it was to do has failed.
    fn failed(&self) -> Result<(), ProviderError> {
        if self.start.is_none() && self.process.is_none() {
            return Err(cibucan::error::internal("the program did not start"));
        }
        Ok(())
    }

    /// Gives the program what is left of the head, as much as it takes now, and ends its input after it when the
    /// input ended. Answers whether it has it all.
    fn feed(&mut self) -> Result<bool, ProviderError> {
        let Some(process) = self.process.as_mut() else {
            return Ok(false);
        };
        if self.head.is_empty() {
            return Ok(true);
        }
        while self.fed < self.head.len() {
            let took = process.write(&self.head[self.fed..])?;
            if took <= 0 {
                return Ok(false);
            }
            self.fed += usize::try_from(took).unwrap_or(0);
        }
        self.head = Vec::new();
        if self.ended {
            process.end_input()?;
        }
        Ok(true)
    }
}

impl Session for Begun {
    fn signal(
        &mut self,
        signal: Object<dyn cibucan::kinds::Signal>,
    ) -> Result<bool, ProviderError> {
        match self.process.as_mut() {
            Some(process) => process.signal(signal),
            None => {
                self.signal = Some(signal);
                Ok(true)
            }
        }
    }

    fn poll(&mut self, interest: u32, timeout_ms: u32) -> Result<u32, ProviderError> {
        self.failed()?;
        if self.process.is_none() {
            self.give_up()?;
        }
        if self.process.is_none() {
            // Nothing is waited for but what the caller writes.
            let ready = interest & readiness::WRITABLE;
            if ready == 0 {
                std::thread::sleep(Duration::from_millis(u64::from(timeout_ms)));
            }
            return Ok(ready);
        }
        let all = self.feed()?;
        let Some(process) = self.process.as_mut() else {
            return Ok(0);
        };
        if all {
            return process.poll(interest, timeout_ms);
        }
        let state = process.poll(interest & !readiness::WRITABLE, timeout_ms.min(FEEDING_MS))?;
        Ok(state & !readiness::WRITABLE)
    }

    fn read(&mut self, dst: &mut [u8]) -> Result<i64, ProviderError> {
        match self.process.as_mut() {
            Some(process) => process.read(dst),
            None => Ok(0),
        }
    }

    fn write(&mut self, src: &[u8]) -> Result<i64, ProviderError> {
        self.failed()?;
        if self.ended {
            return Ok(0);
        }
        if self.process.is_some() {
            if !self.feed()? {
                return Ok(0);
            }
            return match self.process.as_mut() {
                Some(process) => process.write(src),
                None => Ok(0),
            };
        }
        let taken = &src[..src.len().min(TAKEN_BYTES)];
        let before = self.head.len();
        self.head.extend_from_slice(taken);
        let told = self.look(taken);
        // Asked once, when there is enough of it to tell by.
        let no_packets = before < TELLING_BYTES
            && self.head.len() >= TELLING_BYTES
            && find_sync(&self.head[..TELLING_BYTES]).is_none_or(|sync| sync.packets < 3);
        self.since.get_or_insert_with(Instant::now);
        if told.is_some() || no_packets || self.head.len() >= HEAD_BYTES {
            self.start(told.flatten())?;
            self.feed()?;
        } else {
            self.give_up()?;
        }
        Ok(i64::try_from(taken.len()).unwrap_or(i64::MAX))
    }

    fn info(&mut self) -> Result<SessionInfo, ProviderError> {
        Ok(self.info.clone())
    }

    fn end_input(&mut self) -> Result<(), ProviderError> {
        self.failed()?;
        if self.ended {
            return Ok(());
        }
        self.ended = true;
        self.start(None)?;
        let fed = self.head.is_empty();
        if fed {
            return match self.process.as_mut() {
                Some(process) => process.end_input(),
                None => Ok(()),
            };
        }
        self.feed().map(|_| ())
    }

    fn close(&mut self) -> Result<(), ProviderError> {
        self.ended = true;
        self.start = None;
        self.head = Vec::new();
        match self.process.as_mut() {
            Some(process) => process.close(),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::sync::Arc;
    use std::sync::Mutex;

    type Told = Arc<Mutex<Vec<Option<u64>>>>;

    /// The time the sessions here are told, 600 s on a stream's clock.
    const AT: u64 = 600_000 * 90;

    /// A session whose start says what it was told and fails, so that nothing is run.
    fn looked(wait: Duration) -> (Begun, Told) {
        let told = Told::default();
        let kept = told.clone();
        let mut begun = Begun::new(
            SessionInfo::default(),
            600_000,
            Box::new(move |picture| {
                kept.lock().expect("kept").push(picture);
                Err(cibucan::error::internal("not run"))
            }),
        );
        begun.wait = wait;
        (begun, told)
    }

    fn packet(pid: u16, starts: bool, payload: &[u8]) -> Vec<u8> {
        let high = (u8::from(starts) << 6) | (pid >> 8) as u8;
        let mut packet = vec![0x47, high, pid as u8, 0x10];
        packet.extend_from_slice(payload);
        packet.resize(188, 0xff);
        packet
    }

    /// Packets of a stream that lists no table and says no time.
    fn packets(count: usize) -> Vec<u8> {
        packet(0x100, false, &[]).repeat(count)
    }

    /// The tables of one program, whose map is these streams' type and descriptor bytes, on PIDs from 0x100 up.
    fn tables(streams: &[(u8, &[u8])]) -> Vec<u8> {
        let section = |table: u8, body: &[u8]| {
            let length = 5 + body.len() + 4;
            let mut bytes = vec![0, table, 0xb0, length as u8, 0, 1, 0xc1, 0, 0];
            bytes.extend_from_slice(body);
            bytes.extend_from_slice(&[0; 4]);
            bytes
        };
        let mut map = vec![0xe1, 0x00, 0xf0, 0x00];
        for (number, (kind, described)) in streams.iter().enumerate() {
            map.extend_from_slice(&[*kind, 0xe1, number as u8, 0xf0, described.len() as u8]);
            map.extend_from_slice(described);
        }
        let mut both = packet(0, true, &section(0, &[0, 1, 0xf0, 0x00]));
        both.extend(packet(0x1000, true, &section(2, &map)));
        both
    }

    /// The packet a frame begins in, shown at `ticks`, holding `unit`.
    fn frame(pid: u16, ticks: u64, unit: &[u8]) -> Vec<u8> {
        let mut payload = vec![0, 0, 1, 0xe0, 0, 0, 0x80, 0x80, 5];
        payload.extend_from_slice(&[
            0x21 | ((ticks >> 30) as u8 & 0x07) << 1,
            (ticks >> 22) as u8,
            ((ticks >> 15) as u8 & 0x7f) << 1 | 1,
            (ticks >> 7) as u8,
            (ticks as u8 & 0x7f) << 1 | 1,
        ]);
        payload.extend_from_slice(unit);
        packet(pid, true, &payload)
    }

    /// An AC-3 sound as DVB lists one, and an MPEG-2 picture.
    const AC3: (u8, &[u8]) = (0x06, &[0x6a, 0x01, 0x00]);
    const PICTURE: (u8, &[u8]) = (0x02, &[]);

    #[test]
    fn a_stream_whose_first_time_is_not_the_told_one_is_started_on_at_once() {
        // Sound alone, a picture whose first time is a sound's, and a codec that is not known: none is held.
        for streams in [&[AC3][..], &[PICTURE, AC3], &[(0x42, &[][..])]] {
            let (mut begun, told) = looked(HEAD_WAIT);
            let mut head = tables(streams);
            head.extend(frame(0x101, AT + 31 * 90_000, &[]));
            assert!(begun.write(&head).is_err(), "{streams:?}");
            assert_eq!(*told.lock().expect("told"), [None], "{streams:?}");
        }
    }

    #[test]
    fn sound_alone_is_started_on_at_its_first_time() {
        let (mut begun, told) = looked(HEAD_WAIT);
        let mut head = tables(&[AC3]);
        head.extend(frame(0x100, AT, &[]));
        head.extend(frame(0x100, AT + 2_880, &[]));
        assert!(begun.write(&head).is_err());
        assert_eq!(*told.lock().expect("told"), [Some(AT)]);
    }

    #[test]
    fn a_picture_that_may_be_on_the_told_time_is_waited_for() {
        let (mut begun, told) = looked(HEAD_WAIT);
        let mut head = tables(&[PICTURE, AC3]);
        head.extend(frame(0x101, AT - 27_000, &[]));
        // A picture no decoder can begin at.
        head.extend(frame(0x100, AT - 3_000, &[0, 0, 1, 0x00]));
        assert!(begun.write(&head).is_ok());
        assert!(told.lock().expect("told").is_empty());
        assert!(begun.write(&frame(0x100, AT, &[0, 0, 1, 0xb3])).is_err());
        assert_eq!(*told.lock().expect("told"), [Some(AT)]);
    }

    #[test]
    fn the_program_is_started_without_a_picture_as_soon_as_there_are_no_packets() {
        let (mut begun, told) = looked(HEAD_WAIT);
        let other = [0_u8; TELLING_BYTES - 1];
        assert!(begun.write(&other).is_ok());
        assert!(told.lock().expect("told").is_empty());
        assert!(begun.write(&other).is_err());
        assert_eq!(*told.lock().expect("told"), [None]);
    }

    #[test]
    fn a_picture_that_is_not_found_is_waited_for_no_longer_than_its_time() {
        let (mut begun, told) = looked(HEAD_WAIT);
        assert!(begun.write(&packets(100)).is_ok());
        assert!(begun.write(&packets(100)).is_ok());
        assert!(told.lock().expect("told").is_empty());
        begun.wait = Duration::ZERO;
        assert!(begun.write(&packets(1)).is_err());
        assert_eq!(*told.lock().expect("told"), [None]);
    }

    #[test]
    fn a_session_that_is_only_polled_is_given_up_on_as_well() {
        let (mut begun, told) = looked(HEAD_WAIT);
        assert!(begun.write(&packets(100)).is_ok());
        begun.wait = Duration::ZERO;
        assert!(begun.poll(readiness::WRITABLE, 0).is_err());
        assert_eq!(*told.lock().expect("told"), [None]);
    }

    #[test]
    fn a_program_that_did_not_start_fails_the_session_from_then_on() {
        let (mut begun, told) = looked(Duration::ZERO);
        assert!(begun.write(&packets(100)).is_err());
        assert!(begun.write(&packets(100)).is_err());
        assert!(begun.poll(readiness::WRITABLE, 0).is_err());
        assert!(begun.end_input().is_err());
        assert_eq!(told.lock().expect("told").len(), 1);
    }
}
