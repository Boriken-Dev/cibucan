//! A host that drives a run itself: a feed, one step and a drain, all on the caller's own thread, no thread made.
//! The run never waits; the host waits on the run's signal only when nothing moved, and never on a timer.
//!
//! `cargo run -p cibucan-examples --example on_this_thread`

extern crate alloc;

use alloc::collections::VecDeque;

use cibucan::run::Waker;
use cibucan::unit::{Slots, Unit, unit_of_vec};
use cibucan::{BYTES, Described, Open, RunHandle, Step};
use cibucan_text::{LINES, TextStep};

/// Splits `pieces` of text into lines through the text engine's `lines` step, driven here: answers the lines, and
/// checks on the way that every call to the run was made on this thread.
fn lines(pieces: &[&str]) -> Result<Vec<String>, String> {
    let here = std::thread::current().id();
    let step = TextStep::default();
    let waker = Waker::new();
    let open = Open {
        edges: vec!["lines".to_string()],
        inputs: vec![Described::new(BYTES).with(cibucan::model::bytes::TYPE, "text/plain")],
        ..Open::default()
    };
    let mut run = RunHandle::new(
        step.open(open, waker.signal())
            .map_err(|why| format!("open: {why:?}"))?,
    );
    let mut feed: VecDeque<Unit> = pieces
        .iter()
        .map(|piece| unit_of_vec(piece.as_bytes().to_vec()))
        .collect();
    let (mut into, mut from) = (Slots::new(4), Slots::new(4));
    let mut ended = false;
    let mut lines = Vec::new();
    loop {
        // What woke the run before now is seen: a wake after this line ends the wait below at once.
        let seen = waker.generation();
        while !into.is_full() {
            let Some(unit) = feed.pop_front() else { break };
            let _ = into.put(unit);
        }
        let mut moved = 0;
        if !into.is_empty() {
            moved += run
                .offer(0, &mut into)
                .map_err(|why| format!("offer: {why:?}"))?
                .count;
        } else if !ended {
            run.end(0).map_err(|why| format!("end: {why:?}"))?;
            ended = true;
            moved += 1;
        }
        let pulled = run
            .pull(0, &mut from)
            .map_err(|why| format!("pull: {why:?}"))?;
        moved += pulled.count;
        while let Some(line) = from.take() {
            lines.push(String::from_utf8_lossy(line.bytes(0).unwrap_or(&[])).into_owned());
        }
        assert_eq!(std::thread::current().id(), here);
        if pulled.ended {
            return Ok(lines);
        }
        if moved == 0 {
            waker.wait(seen);
        }
    }
}

fn main() {
    let _ = LINES;
    match lines(&["one\ntw", "o\nthree", "\nfour\n"]) {
        Ok(lines) => {
            for line in lines {
                println!("{line}");
            }
        }
        Err(why) => {
            eprintln!("{why}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_run_is_driven_on_the_callers_own_thread() {
        let lines = super::lines(&["one\ntw", "o\nthree", "\nfour\n"]).expect("ran");
        assert_eq!(lines, ["one", "two", "three", "four"]);
    }
}
