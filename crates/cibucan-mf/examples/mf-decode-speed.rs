//! How fast this machine decodes: pictures a second, and how long one takes from its packet being taken to its
//! picture coming out, the median and the 95th percentile, for each codec, size, content and edge.
//!
//! ```text
//! cargo run --release --example mf-decode-speed [-- <pictures in each stream, 90 when absent>]
//! ```
//!
//! The streams are made first, by the system's own encoders. The caller here takes each picture and lets it go, so
//! what is measured is the engine, and pictures left on the device are never read. Several pictures are in flight
//! at once: the time of one is not the inverse of the rate.

#[cfg(windows)]
#[allow(missing_docs)]
#[path = "../tests/support/mod.rs"]
mod support;

#[cfg(windows)]
mod speed {
    extern crate alloc;

    use alloc::collections::BTreeMap;
    use core::error::Error;
    use core::time::Duration;
    use std::time::Instant;

    use cibucan::kinds::Step;
    use cibucan::model::Open;
    use cibucan::{RunHandle, Slots, Unit};
    use cibucan_mf::MfStep;

    use super::support::{Content, Make, Stream, drive, encode};

    struct Measured {
        rate: f64,
        median: Duration,
        late: Duration,
    }

    fn measure(step: &MfStep, edge: &str, stream: &Stream) -> Result<Measured, Box<dyn Error>> {
        let caller = std::thread::current();
        let run = step
            .open(
                Open {
                    edges: vec![edge.to_string()],
                    inputs: vec![stream.described()],
                    ..Open::default()
                },
                cibucan::flow::signal(move || caller.unpark()),
            )
            .map_err(|why| why.message().to_string())?;
        let mut run = RunHandle::new(run);
        let mut units = stream.units().into_iter().peekable();
        let mut waiting = Slots::new(4);
        let mut slots = Slots::new(8);
        let mut taken: BTreeMap<i64, Instant> = BTreeMap::new();
        let mut times = Vec::new();
        let mut ended = false;
        let since = Instant::now();
        loop {
            let mut offered = Vec::new();
            while !waiting.is_full()
                && let Some(unit) = units.next()
            {
                offered.push(unit.start());
                let _ = waiting.put(unit);
            }
            let now = Instant::now();
            taken.extend(offered.into_iter().map(|start| (start, now)));
            if !waiting.is_empty() {
                run.offer(0, &mut waiting)?;
            } else if units.peek().is_none() && !ended {
                run.end(0)?;
                ended = true;
            }
            let moved = run.pull(0, &mut slots)?;
            if moved.changed {
                run.describe(0)?;
            }
            while let Some(unit) = slots.take() {
                let unit: Unit = unit;
                times.extend(taken.remove(&unit.start()).map(|at| at.elapsed()));
            }
            if moved.ended {
                break;
            }
            if moved.count == 0 {
                std::thread::park_timeout(Duration::from_secs(1));
            }
        }
        let all = since.elapsed().as_secs_f64();
        if times.is_empty() {
            return Err("no picture came out".into());
        }
        times.sort();
        let at = |part: f64| times[((times.len() - 1) as f64 * part).round() as usize];
        Ok(Measured {
            rate: times.len() as f64 / all,
            median: at(0.5),
            late: at(0.95),
        })
    }

    pub fn main() -> Result<(), Box<dyn Error>> {
        let pictures = match std::env::args().nth(1) {
            Some(said) => said.parse()?,
            None => 90,
        };
        let step = MfStep::default();
        for codec in ["h264", "hevc", "av1"] {
            for (width, height) in [(1920, 1080), (3840, 2160)] {
                for content in [Content::Busy, Content::Still] {
                    let what = format!("{codec} {width}x{height} {content:?}").to_lowercase();
                    let stream = match encode(Make {
                        content,
                        ..Make::new(codec, width, height, pictures)
                    }) {
                        Ok(stream) => stream,
                        Err(why) => {
                            println!("{what}: no stream could be made: {why}");
                            continue;
                        }
                    };
                    for edge in drive::edges(&step, codec) {
                        match measure(&step, edge, &stream) {
                            Ok(Measured { rate, median, late }) => println!(
                                "{what} by {edge}: {rate:.0} pictures a second, median {:.1} ms, 95th percentile {:.1} ms",
                                median.as_secs_f64() * 1e3,
                                late.as_secs_f64() * 1e3
                            ),
                            Err(why) => println!("{what} by {edge}: {why}"),
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
fn main() -> Result<(), Box<dyn core::error::Error>> {
    speed::main()
}

#[cfg(not(windows))]
fn main() {
    println!(
        "Media Foundation is a component of Windows, and this is not Windows: there is nothing to measure."
    );
}
