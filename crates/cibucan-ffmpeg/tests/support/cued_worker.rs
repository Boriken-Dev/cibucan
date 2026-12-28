//! `split` to `cues` in the worker: the run it gives against this process's, and a worker that fails.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cibucan::error;
use cibucan::guatiao::library::ProviderError;
use cibucan::guatiao::{Map, Status, Value};
use cibucan::model::{Described, Open};
use cibucan::run::Waker;
use cibucan::testing::Folder;
use cibucan::unit::{Slots, Unit, unit_of_vec};
use cibucan::{BYTES, RunHandle, Step, into_run};
use cibucan_ffmpeg::steps::WorkerFlow;
use cibucan_ffmpeg::steps::sample::{self, Cue, CueTrack, Sample};
use cibucan_ffmpeg::{FfmpegConfig, FfmpegStep};
use sysinfo::{Pid, ProcessesToUpdate, System};

use super::support::place;
use super::{GREYS, HD, blu_ray, boxed, film, object, packet, pgs, spoken, step, track};

const WORKER: &str = env!("CARGO_BIN_EXE_cibucan-ffmpeg-worker");

fn in_mode(mode: &str, worker: &str) -> FfmpegStep {
    let step = FfmpegStep::try_from(FfmpegConfig {
        mode: Some(mode.to_string()),
        worker: Some(worker.to_string()),
        ..FfmpegConfig::default()
    })
    .expect("a mode this build has");
    assert_eq!(step.converter().mode(), mode);
    step
}

/// Everything a run said.
#[derive(Debug, Default, PartialEq)]
struct Seen {
    /// Each description, with the units given before it.
    said: Vec<(usize, Map)>,
    /// Each unit's place, length, order, flags and part 0.
    units: Vec<(i64, u64, i64, u32, Vec<u8>)>,
    /// The status and words it failed with.
    end: Option<(Status, String)>,
}

fn cued(options: Map) -> Open {
    Open {
        edges: vec!["split".to_string(), "cues".to_string()],
        inputs: vec![Described::new(BYTES)],
        options,
        ..Open::default()
    }
}

fn of_track(track: impl Into<Value>) -> Open {
    let mut options = Map::new();
    options.set("text_track", track.into());
    cued(options)
}

fn chunks(container: &[u8]) -> Vec<Unit> {
    container
        .chunks(16 * 1024)
        .map(|chunk| unit_of_vec(chunk.to_vec()))
        .collect()
}

/// Offers `units` to `run`, ending its input after the last when `ends`, and takes what it gives into `seen`, until it
/// ends or `enough` says so.
fn follow(
    run: &mut RunHandle,
    units: Vec<Unit>,
    ends: bool,
    seen: &mut Seen,
    enough: impl Fn(&Seen) -> bool,
) -> Result<(), ProviderError> {
    let mut units = units.into_iter();
    let mut slots = Slots::new(4);
    let mut out = Slots::new(16);
    let mut ended = false;
    let deadline = Instant::now() + Duration::from_secs(120);
    while !enough(seen) {
        if slots.is_empty() {
            match units.next() {
                Some(unit) => assert!(slots.put(unit).is_ok()),
                None if ends && !ended => {
                    run.end(0)?;
                    ended = true;
                }
                None => {}
            }
        }
        if !slots.is_empty() {
            run.offer(0, &mut slots)?;
        }
        let moved = run.pull(0, &mut out)?;
        if moved.changed {
            seen.said.push((seen.units.len(), run.describe(0)?));
        }
        while let Some(unit) = out.take() {
            seen.units.push((
                unit.start(),
                unit.length(),
                unit.order(),
                unit.flags(),
                unit.bytes(0).unwrap_or(&[]).to_vec(),
            ));
        }
        if moved.ended {
            break;
        }
        assert!(Instant::now() < deadline, "it never ended: {:?}", seen.end);
        std::thread::yield_now();
    }
    Ok(())
}

/// The whole of a run of `open` over `units`.
fn seen(step: &FfmpegStep, open: Open, units: Vec<Unit>) -> Seen {
    let mut seen = Seen::default();
    let waker = Waker::new();
    let went = step
        .open(open, waker.signal())
        .and_then(|run| follow(&mut RunHandle::new(run), units, true, &mut seen, |_| false));
    seen.end = went
        .err()
        .map(|why| (why.status, why.message().to_string()));
    seen
}

/// A film with a track of text, a disc's and a DVD's.
fn three_tracks() -> Vec<u8> {
    let text = [
        (1000, "one"),
        (3000, "three"),
        (5000, "five"),
        (7000, "seven"),
        (9000, "nine"),
    ];
    let shown = pgs::display_set(
        HD,
        0,
        pgs::State::Epoch,
        &GREYS,
        &[object(1, 100, 900, 64, 20, false)],
    );
    let cleared = pgs::display_set(HD, 1, pgs::State::Normal, &GREYS, &[]);
    let disc = CueTrack {
        description: blu_ray(),
        packets: vec![packet(&shown, 3000, 0), packet(&cleared, 4000, 0)],
    };
    let mut dvd = track(
        "dvd_subtitle",
        (720, 576),
        &[2000, 6000].map(|at_ms| Cue {
            at_ms,
            for_ms: 1000,
            drawn: vec![boxed(100, 400, 64, 32, false)],
            ..Cue::default()
        }),
    );
    dvd.description.language = Some("fra".to_string());
    film(
        "video/x-matroska",
        vec![spoken("subrip", "eng", &text), disc, dvd],
    )
}

#[test]
fn a_worker_gives_a_track_as_this_process_does() {
    cibucan::testing::within(600, || {
        let film = three_tracks();
        let (here, there) = (in_mode("library", WORKER), in_mode("worker", WORKER));
        for (track, units) in [(0u64, 5), (1, 2), (2, 2)] {
            let want = seen(&here, of_track(track), chunks(&film));
            assert_eq!(want.end, None, "track {track}");
            assert_eq!(want.said.len(), 1, "track {track}");
            assert!(want.units.len() >= units, "track {track}: {want:?}");
            let got = seen(&there, of_track(track), chunks(&film));
            assert_eq!(got, want, "track {track}");
        }
    });
}

#[test]
fn a_worker_refuses_in_the_words_this_process_does() {
    cibucan::testing::within(600, || {
        let film = three_tracks();
        let (here, there) = (in_mode("library", WORKER), in_mode("worker", WORKER));
        let no_container = b"words, and no container of anything".repeat(100);
        for (what, open, input, status, words) in [
            (
                "a track past the last",
                of_track(3u64),
                &film,
                error::bad_value("").status,
                "no text track 3",
            ),
            (
                "no number",
                of_track("first"),
                &film,
                error::bad_value("").status,
                "`text_track` is a number",
            ),
            (
                "every track",
                cued(Map::new()),
                &film,
                error::unsupported("").status,
                "`cues` reads a subtitle track",
            ),
            (
                "no container",
                of_track(0u64),
                &no_container,
                error::bad_value("").status,
                "could not be read",
            ),
        ] {
            let want = seen(&here, open.clone(), chunks(input));
            let (had, why) = want.end.clone().expect(what);
            assert!(
                had == status && why.contains(words),
                "{what}: {had:?} {why}"
            );
            assert_eq!(seen(&there, open, chunks(input)), want, "{what}");
        }
        // Said while the input goes on, too.
        let waker = Waker::new();
        let why = there
            .open(of_track(3u64), waker.signal())
            .and_then(|run| {
                let mut run = RunHandle::new(run);
                follow(&mut run, chunks(&film), false, &mut Seen::default(), |_| {
                    false
                })
            })
            .expect_err("refused");
        assert!(
            why.message().contains("no text track 3"),
            "{}",
            why.message()
        );
    });
}

#[test]
fn the_ffmpeg_program_gives_no_cues() {
    let step = in_mode("command", WORKER);
    let refused = seen(&step, of_track(0u64), Vec::new());
    let (status, why) = refused.end.expect("refused");
    assert_eq!(status, error::unsupported("").status);
    assert!(why.contains("gives no cues"), "{why}");
}

/// A worker's run of the film's text track, with every byte offered and its input not ended, once it gave a screen.
fn begun(film: &[u8]) -> (u32, RunHandle, Seen) {
    let flow =
        WorkerFlow::start(Path::new(WORKER), &of_track(0u64), Arc::new(|| {})).expect("a worker");
    let id = flow.id();
    let mut run = RunHandle::new(into_run(flow));
    let mut seen = Seen::default();
    follow(&mut run, chunks(film), false, &mut seen, |seen| {
        !seen.units.is_empty()
    })
    .expect("a screen");
    (id, run, seen)
}

fn running(id: u32) -> bool {
    let pid = Pid::from_u32(id);
    let mut system = System::new();
    system.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    system.process(pid).is_some()
}

#[test]
fn a_screen_comes_before_the_input_ends_and_a_dropped_run_leaves_no_worker() {
    cibucan::testing::within(600, || {
        let (id, run, seen) = begun(&three_tracks());
        assert_eq!(seen.said.len(), 1);
        assert!(running(id));
        drop(run);
        assert!(!running(id));
    });
}

#[test]
fn a_worker_that_dies_in_the_middle_is_one_that_failed() {
    cibucan::testing::within(600, || {
        let (id, mut run, mut seen) = begun(&three_tracks());
        let pid = Pid::from_u32(id);
        let mut system = System::new();
        system.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
        assert!(system.process(pid).expect("the worker").kill());
        let why = follow(&mut run, Vec::new(), false, &mut seen, |_| false)
            .err()
            .expect("failed");
        assert_eq!(why.status, error::internal("").status, "{}", why.message());
        assert!(why.message().contains("the worker"), "{}", why.message());
    });
}

#[test]
fn a_frame_that_is_none_fails_the_run_in_words() {
    cibucan::testing::within(600, || {
        let folder = Folder::new("cued-frames");
        let program = folder.join(format!("worker{}", std::env::consts::EXE_SUFFIX));
        place(env!("CARGO_BIN_EXE_cibucan-ffmpeg-standin"), &program);
        for (does, words) in [
            ("cut", "cut short"),
            ("large", "claims a frame of 1073741824 bytes"),
            ("rubbish", "could not be read"),
        ] {
            std::fs::write(folder.join("standin.cfg"), format!("steps={does}\n"))
                .expect("its configuration");
            let step = in_mode("worker", &program.to_string_lossy());
            let got = seen(&step, of_track(0u64), vec![unit_of_vec(vec![0; 1000])]);
            let (status, why) = got.end.expect(does);
            assert_eq!(status, error::internal("").status, "{does}: {why}");
            assert!(why.contains(words), "{does}: {why}");
            assert!(got.units.is_empty(), "{does}");
        }
    });
}

/// What is measured rather than proved, a minute of a text track read each way, the worker's start included:
/// `cargo test --release --test subtitles cued_worker::measures -- --ignored --nocapture`.
#[test]
#[ignore = "prints measures"]
fn measures() {
    cibucan::testing::within(900, || {
        let lines: Vec<(i64, &str)> = (0..30).map(|at| (at * 2000, "a line")).collect();
        let minute = Sample {
            pictures: 1500,
            ..Sample::new("video/x-matroska", 1280, 720)
        };
        let film = sample::make_with(
            step().library(),
            &minute,
            vec![spoken("subrip", "eng", &lines)],
        )
        .expect("a film");
        for mode in ["library", "worker"] {
            let step = in_mode(mode, WORKER);
            let mut took = Vec::new();
            let mut screens = 0;
            for _ in 0..7 {
                let units = chunks(&film);
                let began = Instant::now();
                let got = seen(&step, of_track(0u64), units);
                took.push(began.elapsed());
                assert_eq!(got.end, None);
                screens = got.units.len();
            }
            took.sort();
            eprintln!(
                "a minute of a text track in a Matroska film of {} bytes, mode {mode}: {screens} screens, median \
                 {:?} of 7 ({:?} to {:?})",
                film.len(),
                took[3],
                took[0],
                took[6]
            );
        }
    });
}
