//! A run driven by hand, its pictures read as they come.

extern crate alloc;

use alloc::sync::Arc;
use core::time::Duration;
use std::sync::{Condvar, Mutex};
use std::time::Instant;

use cibucan::guatiao::library::ProviderError;
use cibucan::kinds::Step;
use cibucan::model::{Described, Open};
use cibucan::unit::{Slots, buffer, flags};
use cibucan::{Pool, RunHandle, Unit, readiness};
use cibucan_media::{PacketDescription, PictureDescription, PictureLayout};
use cibucan_mf::{HARDWARE, HARDWARE_D3D11, MfStep, SOFTWARE};

use super::{described, exact, surface};

pub const EDGES: [&str; 3] = [HARDWARE, HARDWARE_D3D11, SOFTWARE];

/// The edges that decode `codec` on this machine; says on the test's output what is not tried.
pub fn edges(step: &MfStep, codec: &str) -> Vec<&'static str> {
    let has = |hardware| {
        let decoder = step
            .decoders()
            .iter()
            .find(|decoder| decoder.codec == codec && decoder.hardware == hardware)
            .expect("each is looked for");
        if let Some(why) = &decoder.why {
            println!("NOT TRIED: {codec}, hardware {hardware}: {why}");
        }
        decoder.why.is_none()
    };
    let (hardware, software) = (has(true), has(false));
    EDGES
        .into_iter()
        .filter(|edge| {
            if *edge == SOFTWARE {
                software
            } else {
                hardware
            }
        })
        .collect()
}

/// A picture as it came out: its samples, the part shown alone.
#[derive(Debug, Clone)]
pub struct Shown {
    pub start: i64,
    pub length: u64,
    pub flags: u32,
    pub description: PictureDescription,
    pub samples: Vec<u16>,
}

/// Reads a picture by its description, wherever it is.
pub fn read(unit: &Unit, description: &PictureDescription) -> Vec<u16> {
    let ten = description.layout == "p010";
    let coded = (description.width, description.height);
    let whole = if unit.buffer() == buffer::SURFACE {
        assert_eq!(description.surface.as_deref(), Some("d3d11"));
        assert_eq!(unit.ready(), 1);
        surface::read(unit, coded.0, coded.1, ten)
    } else {
        assert_eq!(description.surface, None);
        let layout = PictureLayout::of(&description.to_map()).expect("a layout this can view");
        let view = layout.view(unit).expect("planes as described");
        let view = view.expect("memory");
        let mut out = Vec::new();
        for (plane, rows) in [(0, coded.1), (1, coded.1.div_ceil(2))] {
            for row in 0..rows as usize {
                super::samples(view.row(plane, row).expect("a row"), ten, &mut out);
            }
        }
        out
    };
    match description.visible {
        Some(part) => exact::cut(
            &whole,
            coded,
            (part.left, part.top, part.width, part.height),
        ),
        None => whole,
    }
}

/// Wakes counted, so a caller sleeps until the next.
#[derive(Default)]
struct Wakes {
    count: Mutex<u64>,
    more: Condvar,
}

impl Wakes {
    fn seen(&self) -> u64 {
        *self.count.lock().expect("not poisoned")
    }

    /// Whether there was one after `seen` within `most`.
    fn wait(&self, seen: u64, most: Duration) -> bool {
        let count = self.count.lock().expect("not poisoned");
        let (_count, late) = self
            .more
            .wait_timeout_while(count, most, |now| *now == seen)
            .expect("not poisoned");
        !late.timed_out()
    }
}

/// The longest a slot of a run may keep its caller: far above what a lock takes, below what a driver may.
const AT_ONCE: Duration = Duration::from_millis(250);

pub struct Drive {
    pub run: RunHandle,
    wakes: Arc<Wakes>,
    pub description: Option<PictureDescription>,
    pub out: Vec<Shown>,
    /// The units themselves, when they are kept.
    pub kept: Option<Vec<Unit>>,
    /// The units alone, when none is to be read as it comes.
    pub late: Option<Vec<(Unit, PictureDescription)>>,
    pub ended: bool,
    pub asked: Vec<String>,
}

impl Drive {
    pub fn open(
        step: &MfStep,
        edge: &str,
        packets: &PacketDescription,
    ) -> Result<Drive, ProviderError> {
        Drive::of(step, edge, described(packets))
    }

    pub fn of(step: &MfStep, edge: &str, input: Described) -> Result<Drive, ProviderError> {
        let wakes = Arc::new(Wakes::default());
        let told = Arc::clone(&wakes);
        let signal = cibucan::flow::signal(move || {
            *told.count.lock().expect("not poisoned") += 1;
            told.more.notify_all();
        });
        let run = step.open(
            Open {
                edges: vec![edge.to_string()],
                inputs: vec![input],
                ..Open::default()
            },
            signal,
        )?;
        Ok(Drive {
            run: RunHandle::new(run),
            wakes,
            description: None,
            out: Vec::new(),
            kept: None,
            late: None,
            ended: false,
            asked: Vec::new(),
        })
    }

    /// Takes what there is, and whether there was anything.
    pub fn pull(&mut self) -> Result<bool, ProviderError> {
        let mut slots = Slots::new(3);
        let since = Instant::now();
        let moved = self.run.pull(0, &mut slots)?;
        assert!(since.elapsed() < AT_ONCE, "pull kept its caller");
        if moved.asks {
            let asks = self.run.asking()?;
            self.asked.extend(asks.into_iter().map(|ask| ask.name));
        }
        if moved.changed {
            let map = self.run.describe(0)?;
            self.description = Some(PictureDescription::of(&map).expect("a picture's description"));
        }
        while let Some(unit) = slots.take() {
            let description = self.description.clone().expect("described first");
            if let Some(late) = &mut self.late {
                late.push((unit, description));
                continue;
            }
            self.out.push(Shown {
                start: unit.start(),
                length: unit.length(),
                flags: unit.flags(),
                samples: read(&unit, &description),
                description,
            });
            if let Some(kept) = &mut self.kept {
                kept.push(unit);
            }
        }
        self.ended = moved.ended;
        Ok(moved.count > 0 || moved.ended)
    }

    /// Offers every one of `units`, taking what comes out meanwhile.
    pub fn send(&mut self, units: Vec<Unit>) -> Result<(), ProviderError> {
        for unit in units {
            let mut slot = Slots::new(1);
            let _ = slot.put(unit);
            loop {
                let seen = self.wakes.seen();
                let since = Instant::now();
                self.run.offer(0, &mut slot)?;
                assert!(since.elapsed() < AT_ONCE, "offer kept its caller");
                let moved = self.pull()?;
                if slot.is_empty() {
                    break;
                }
                if !moved {
                    assert!(
                        self.wakes.wait(seen, Duration::from_secs(20)),
                        "it took nothing, gave nothing and woke nobody"
                    );
                }
            }
        }
        Ok(())
    }

    /// Takes pictures until `enough`, or nothing woke it for `most`: whether it was enough.
    pub fn until(
        &mut self,
        most: Duration,
        enough: impl Fn(&Drive) -> bool,
    ) -> Result<bool, ProviderError> {
        loop {
            let seen = self.wakes.seen();
            let moved = self.pull()?;
            if enough(self) {
                return Ok(true);
            }
            if !moved && !self.wakes.wait(seen, most) {
                return Ok(false);
            }
        }
    }

    /// Ends the input and takes the rest.
    pub fn finish(&mut self) -> Result<(), ProviderError> {
        self.run.end(0)?;
        let ended = self.until(Duration::from_secs(20), |drive| drive.ended)?;
        assert!(ended, "it never ended");
        assert_eq!(self.run.poll()? & readiness::ENDED, readiness::ENDED);
        Ok(())
    }
}

/// `slots` slots lent to a run, with a buffer of `lenders` in each.
pub fn lent(lenders: &Pool, slots: usize) -> Slots {
    let mut out = Slots::new(slots);
    for _ in 0..slots {
        let mut raw = lenders.take().expect("a buffer").into_raw();
        raw.flags |= flags::LENT;
        // SAFETY: the record is the pool's unit just let go.
        let unit = unsafe { Unit::from_raw(raw) }.expect("filled");
        out.put(unit).expect("room");
    }
    out
}

/// Every picture of `units`, decoded by `edge`.
pub fn decode(
    step: &MfStep,
    edge: &str,
    packets: &PacketDescription,
    units: Vec<Unit>,
) -> Result<Vec<Shown>, ProviderError> {
    let mut drive = Drive::open(step, edge, packets)?;
    drive.send(units)?;
    drive.finish()?;
    for shown in &drive.out {
        assert_ne!(shown.flags & flags::BEGINS, 0, "a picture stands alone");
    }
    Ok(drive.out)
}

/// The mean difference of the samples of two pictures.
pub fn difference(one: &[u16], other: &[u16]) -> f64 {
    assert_eq!(one.len(), other.len(), "pictures of one size");
    let sum: u64 = one
        .iter()
        .zip(other)
        .map(|(a, b)| u64::from(a.abs_diff(*b)))
        .sum();
    sum as f64 / one.len() as f64
}
