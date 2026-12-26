//! Proofs of the candidates that are not FFmpeg's own code on the processor: the system's and vendors' encoders, and
//! devices. A call into one of them can block inside the libraries for good (a device's encoder that stops
//! answering), so each is proved apart under a deadline: in the worker program, one candidate a process, ended when
//! the deadline passes; with no worker, on a thread of its own, left behind when the deadline passes. A candidate
//! that does not answer in time is left out, and said in `Found::failed`.
//!
//! The worker's words for one proof begin with [`PROVE`]; it answers one line on standard output, `yes`, or `no`
//! and why.

use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::time::Duration;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{RecvTimeoutError, channel};

use cibucan::unit::Unit;

use super::parts::{Asked, Encode, surface_of};
use super::{run_part, test_description, test_picture, watch};
use crate::raw;

/// The first word of the worker's arguments for one proof.
pub const PROVE: &str = "prove";

/// How long one candidate may take to prove itself, from its start: a proof here takes well under a second.
pub const DEADLINE: Duration = Duration::from_secs(10);

/// One candidate to prove.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Candidate {
    /// An encoder of the system's or a vendor's: 12 test pictures, or a second of sound, give packets.
    Encodes { name: String, picture: bool },
    /// A device of kind `kind` opens.
    Opens { kind: String },
    /// A device decodes a stream of `family` that `maker` (one of FFmpeg's own encoders) made, onto its surfaces.
    Decodes {
        kind: String,
        family: String,
        maker: String,
    },
    /// A device's encoder takes the surfaces of a device of kind `kind` (decoded from a stream `maker` made).
    Takes {
        kind: String,
        maker: String,
        encoder: String,
    },
    /// A test's candidate that never answers.
    #[cfg(test)]
    Silent,
}

impl Candidate {
    /// The worker's words for its proof.
    pub(crate) fn words(&self) -> Vec<String> {
        let mut words = alloc::vec![PROVE.to_string()];
        match self {
            Candidate::Encodes { name, picture } => words.extend([
                "encodes".to_string(),
                name.clone(),
                if *picture { "picture" } else { "sound" }.to_string(),
            ]),
            Candidate::Opens { kind } => words.extend(["opens".to_string(), kind.clone()]),
            Candidate::Decodes {
                kind,
                family,
                maker,
            } => words.extend([
                "decodes".to_string(),
                kind.clone(),
                family.clone(),
                maker.clone(),
            ]),
            Candidate::Takes {
                kind,
                maker,
                encoder,
            } => words.extend([
                "takes".to_string(),
                kind.clone(),
                maker.clone(),
                encoder.clone(),
            ]),
            #[cfg(test)]
            Candidate::Silent => words.push("silent".to_string()),
        }
        words
    }

    /// The candidate the words after [`PROVE`] name.
    pub(crate) fn of_words(words: &[String]) -> Result<Candidate, String> {
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        Ok(match words.as_slice() {
            ["encodes", name, medium @ ("picture" | "sound")] => Candidate::Encodes {
                name: (*name).to_string(),
                picture: *medium == "picture",
            },
            ["opens", kind] => Candidate::Opens {
                kind: (*kind).to_string(),
            },
            ["decodes", kind, family, maker] => Candidate::Decodes {
                kind: (*kind).to_string(),
                family: (*family).to_string(),
                maker: (*maker).to_string(),
            },
            ["takes", kind, maker, encoder] => Candidate::Takes {
                kind: (*kind).to_string(),
                maker: (*maker).to_string(),
                encoder: (*encoder).to_string(),
            },
            #[cfg(test)]
            ["silent"] => Candidate::Silent,
            _ => return Err(format!("no proof is `{}`", words.join(" "))),
        })
    }

    /// The devices its proof runs on, by the libraries' names for their kinds: what two proofs at once must not
    /// share. An encoder's is what its name says it wraps.
    pub(crate) fn devices(&self) -> Vec<String> {
        fn of_encoder(name: &str) -> String {
            let wraps = name.rsplit_once('_').map_or(name, |(_, wraps)| wraps);
            match wraps {
                "nvenc" => "cuda",
                other => other,
            }
            .to_string()
        }
        match self {
            Candidate::Encodes { name, .. } => alloc::vec![of_encoder(name)],
            Candidate::Opens { kind } | Candidate::Decodes { kind, .. } => {
                alloc::vec![kind.clone()]
            }
            Candidate::Takes { kind, encoder, .. } => {
                alloc::vec![kind.clone(), of_encoder(encoder)]
            }
            #[cfg(test)]
            Candidate::Silent => alloc::vec!["silent".to_string()],
        }
    }

    /// The candidate, for a person.
    pub(crate) fn what(&self) -> String {
        match self {
            Candidate::Encodes { name, .. } => format!("`{name}`"),
            Candidate::Opens { kind } => format!("`{kind}`"),
            Candidate::Decodes { kind, family, .. } => format!("`{kind}` decoding `{family}`"),
            Candidate::Takes { kind, encoder, .. } => {
                format!("`{encoder}` from `{}` surfaces", surface_of(kind))
            }
            #[cfg(test)]
            Candidate::Silent => "a silent stand-in".to_string(),
        }
    }
}

/// What a proof came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Proof {
    /// It worked.
    Yes,
    /// It did not, and why.
    No(String),
}

/// Proves `candidate`: in `worker` when given, else on a thread of its own, within `deadline`.
pub(crate) fn prove(candidate: &Candidate, worker: Option<&Path>, deadline: Duration) -> Proof {
    let _doing = watch::doing(|| format!("proving {}", candidate.what()));
    match worker {
        Some(worker) => apart(worker, candidate, deadline),
        None => on_a_thread(candidate, deadline),
    }
}

/// How many proofs run at once, at most.
pub(crate) const BESIDE: usize = 4;

/// Proves `candidates`, each as [`prove`] does, up to [`BESIDE`] at once and never two that share a device, each
/// started as soon as it can be in their order. Answers each one's proof, in their order. Waits on a channel.
pub(crate) fn prove_beside(
    candidates: &[Candidate],
    worker: Option<&Path>,
    deadline: Duration,
) -> Vec<Proof> {
    beside(candidates, |candidate| prove(candidate, worker, deadline))
}

/// Runs `prove` on `candidates` as [`prove_beside`] says.
fn beside(candidates: &[Candidate], prove: impl Fn(&Candidate) -> Proof + Sync) -> Vec<Proof> {
    let mut proofs: Vec<Option<Proof>> = alloc::vec![None; candidates.len()];
    let mut started = alloc::vec![false; candidates.len()];
    let mut busy: Vec<String> = Vec::new();
    let (done, finished) = channel::<(usize, Proof)>();
    std::thread::scope(|scope| {
        let mut running = 0;
        loop {
            for (at, candidate) in candidates.iter().enumerate() {
                if running >= BESIDE {
                    break;
                }
                let devices = candidate.devices();
                if started[at] || devices.iter().any(|device| busy.contains(device)) {
                    continue;
                }
                started[at] = true;
                busy.extend(devices);
                running += 1;
                let done = done.clone();
                let prove = &prove;
                let proving = std::thread::Builder::new()
                    .name("cibucan FFmpeg proving".to_string())
                    .spawn_scoped(scope, move || {
                        let _ = done.send((at, prove(candidate)));
                    });
                if let Err(why) = proving {
                    running -= 1;
                    proofs[at] = Some(Proof::No(format!("no thread to prove it on: {why}")));
                    let devices = candidate.devices();
                    busy.retain(|device| !devices.contains(device));
                }
            }
            if running == 0 {
                break;
            }
            let Ok((at, proof)) = finished.recv() else {
                break;
            };
            running -= 1;
            let devices = candidates[at].devices();
            busy.retain(|device| !devices.contains(device));
            proofs[at] = Some(proof);
        }
    });
    proofs
        .into_iter()
        .map(|proof| proof.unwrap_or_else(|| Proof::No("it was not proved".to_string())))
        .collect()
}

/// What a proof that did not answer in time is said as.
fn silent(deadline: Duration) -> Proof {
    Proof::No(format!(
        "it did not answer in {} s and was left out",
        deadline.as_secs()
    ))
}

/// The proof in a process of its own: ended when the deadline passes.
fn apart(worker: &Path, candidate: &Candidate, deadline: Duration) -> Proof {
    let started = Command::new(worker)
        .args(candidate.words())
        // SVT-AV1 says what it is doing on standard error unless told errors only.
        .env("SVT_LOG", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match started {
        Ok(child) => child,
        Err(why) => return Proof::No(format!("the worker did not start: {why}")),
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Proof::No("the worker's output could not be read".to_string());
    };
    let (said, heard) = channel();
    let reader = std::thread::Builder::new()
        .name("cibucan FFmpeg proof".to_string())
        .spawn(move || {
            let mut line = String::new();
            let _ = BufReader::new(stdout).read_line(&mut line);
            let _ = said.send(line);
        });
    let answer = match heard.recv_timeout(deadline) {
        Ok(line) => answer_of(&line),
        Err(RecvTimeoutError::Timeout) => silent(deadline),
        Err(RecvTimeoutError::Disconnected) => {
            Proof::No("the worker ended without answering".to_string())
        }
    };
    // Answered or not, the process is done with: what is still running is ended.
    let _ = child.kill();
    let _ = child.wait();
    if let Ok(reader) = reader {
        let _ = reader.join();
    }
    answer
}

/// The proof on a thread of this process: left behind, still blocked, when the deadline passes.
fn on_a_thread(candidate: &Candidate, deadline: Duration) -> Proof {
    let (said, heard) = channel();
    let proving = candidate.clone();
    let thread = std::thread::Builder::new()
        .name(format!("cibucan FFmpeg proof of {}", candidate.what()))
        .spawn(move || {
            let _ = said.send(run(&proving));
        });
    if let Err(why) = thread {
        return Proof::No(format!("a thread could not be started: {why}"));
    }
    match heard.recv_timeout(deadline) {
        Ok(proof) => proof,
        Err(RecvTimeoutError::Timeout) => silent(deadline),
        Err(RecvTimeoutError::Disconnected) => Proof::No("the proof gave up".to_string()),
    }
}

/// The line a proof answers with.
fn line_of(proof: &Proof) -> String {
    match proof {
        Proof::Yes => "yes".to_string(),
        Proof::No(why) => format!("no {}", why.replace(['\r', '\n'], " ")),
    }
}

fn answer_of(line: &str) -> Proof {
    let line = line.trim_end();
    if line == "yes" {
        return Proof::Yes;
    }
    match line.strip_prefix("no ") {
        Some(why) => Proof::No(why.to_string()),
        None if line.is_empty() => Proof::No("the worker ended without answering".to_string()),
        None => Proof::No(format!("the worker answered `{line}`")),
    }
}

/// What the worker program does with words that begin with [`PROVE`]: the one proof, answered on standard output.
pub fn work_proof(words: &[String]) -> std::process::ExitCode {
    let proof = match super::started()
        .and_then(|()| Candidate::of_words(words.get(1..).unwrap_or_default()))
    {
        Ok(candidate) => run(&candidate),
        Err(why) => Proof::No(why),
    };
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", line_of(&proof));
    let _ = out.flush();
    match proof {
        Proof::Yes => std::process::ExitCode::SUCCESS,
        Proof::No(_) => std::process::ExitCode::FAILURE,
    }
}

/// The proof itself, in this process.
pub(crate) fn run(candidate: &Candidate) -> Proof {
    let proved = match candidate {
        Candidate::Encodes {
            name,
            picture: true,
        } => encodes_pictures(name),
        Candidate::Encodes {
            name,
            picture: false,
        } => super::prove_sound(name),
        Candidate::Opens { kind } => raw::Device::open(kind, None).map(drop),
        Candidate::Decodes { kind, maker, .. } => raw::Device::open(kind, None)
            .and_then(|device| super::prove_device(kind, &Arc::new(device), maker))
            .map(drop),
        Candidate::Takes {
            kind,
            maker,
            encoder,
        } => takes_surfaces(kind, maker, encoder),
        #[cfg(test)]
        Candidate::Silent => loop {
            std::thread::park();
        },
    };
    match proved {
        Ok(()) => Proof::Yes,
        Err(why) => Proof::No(why),
    }
}

fn encodes_pictures(name: &str) -> Result<(), String> {
    let pictures: Vec<Unit> = (0..12)
        .filter_map(|at| test_picture(320, 240, at))
        .collect();
    let mut part = Encode::new(name, true, Asked::default());
    let (packets, _) = run_part(&mut part, &test_description(320, 240), pictures)?;
    if packets.is_empty() {
        return Err("it gave nothing".to_string());
    }
    Ok(())
}

fn takes_surfaces(kind: &str, maker: &str, encoder: &str) -> Result<(), String> {
    let device = Arc::new(raw::Device::open(kind, None)?);
    let (surfaces, description) = super::prove_device(kind, &device, maker)?;
    let mut part = Encode::new(encoder, true, Asked::default());
    let (packets, _) = run_part(&mut part, &description, surfaces)?;
    if packets.is_empty() {
        return Err("it gave nothing".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_candidate_is_read_back_from_its_words() {
        let candidates = [
            Candidate::Encodes {
                name: "h264_mf".to_string(),
                picture: true,
            },
            Candidate::Encodes {
                name: "aac_mf".to_string(),
                picture: false,
            },
            Candidate::Opens {
                kind: "d3d11va".to_string(),
            },
            Candidate::Decodes {
                kind: "d3d11va".to_string(),
                family: "h264".to_string(),
                maker: "libopenh264".to_string(),
            },
            Candidate::Takes {
                kind: "d3d11va".to_string(),
                maker: "libopenh264".to_string(),
                encoder: "h264_mf".to_string(),
            },
        ];
        for candidate in candidates {
            let words = candidate.words();
            assert_eq!(words[0], PROVE);
            assert_eq!(Candidate::of_words(&words[1..]), Ok(candidate));
        }
        assert!(Candidate::of_words(&["melts".to_string()]).is_err());
    }

    #[test]
    fn a_candidate_on_a_thread_that_never_answers_is_left_out_and_the_others_are_found() {
        cibucan::testing::within(300, || {
            let library = crate::steps::Library {
                own: Some(std::sync::OnceLock::new()),
                prover: crate::steps::Prover::Threads,
                deadline: Some(Duration::from_secs(1)),
                apart: Some(alloc::vec![Candidate::Silent]),
            };
            let found = library.found().expect("found");
            assert!(
                found.failed.iter().any(|failed| failed
                    == "a silent stand-in: it did not answer in 1 s and was left out"),
                "{:?}",
                found.failed
            );
            assert!(found.encoders.iter().any(|proven| !proven.picture));
            assert!(found.encoders.iter().any(|proven| proven.picture));
        });
    }

    #[test]
    fn two_libraries_at_once_find_once_for_the_process() {
        cibucan::testing::within(600, || {
            let looking: Vec<_> = (0..2)
                .map(|_| {
                    std::thread::spawn(|| {
                        let library = crate::steps::Library::default();
                        let found: *const crate::steps::Found = library.found().expect("found");
                        found as usize
                    })
                })
                .collect();
            let seen: Vec<usize> = looking
                .into_iter()
                .map(|thread| thread.join().expect("found"))
                .collect();
            assert_eq!(seen[0], seen[1], "one finding, the process's");
        });
    }

    #[test]
    fn an_answer_is_read_back_from_its_line() {
        for proof in [Proof::Yes, Proof::No("it gave\nnothing".to_string())] {
            let read = answer_of(&format!("{}\n", line_of(&proof)));
            assert_eq!(
                read,
                match proof {
                    Proof::Yes => Proof::Yes,
                    Proof::No(_) => Proof::No("it gave nothing".to_string()),
                }
            );
        }
        assert!(matches!(answer_of(""), Proof::No(_)));
    }
}

#[cfg(test)]
mod side_by_side {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn proofs_run_side_by_side_four_at_most_never_two_on_one_device_and_answer_in_order() {
        let mut candidates: Vec<Candidate> =
            ["d3d11va", "cuda", "vaapi", "qsv", "vulkan", "d3d12va"]
                .iter()
                .map(|kind| Candidate::Opens {
                    kind: (*kind).to_string(),
                })
                .collect();
        candidates.push(Candidate::Encodes {
            name: "h264_nvenc".to_string(),
            picture: true,
        });
        candidates.push(Candidate::Takes {
            kind: "d3d11va".to_string(),
            maker: "libx264".to_string(),
            encoder: "h264_mf".to_string(),
        });
        // Which devices are in use now, how many proofs run, and the most at once.
        let using: Mutex<(Vec<String>, usize, usize)> = Mutex::default();
        let (gate, opened) = std::sync::mpsc::channel::<()>();
        let opened = Mutex::new(opened);
        let proofs = beside(&candidates, |candidate| {
            {
                let mut using = using.lock().unwrap();
                for device in candidate.devices() {
                    assert!(!using.0.contains(&device), "two proofs on {device}");
                    using.0.push(device);
                }
                using.1 += 1;
                using.2 = using.2.max(using.1);
            }
            // Each waits a little for the others to start, then ends.
            let _ = opened
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_millis(50));
            let mut using = using.lock().unwrap();
            for device in candidate.devices() {
                using.0.retain(|held| *held != device);
            }
            using.1 -= 1;
            Proof::No(candidate.what())
        });
        drop(gate);
        let answered: Vec<String> = proofs
            .into_iter()
            .map(|proof| match proof {
                Proof::No(what) => what,
                Proof::Yes => String::new(),
            })
            .collect();
        let asked: Vec<String> = candidates.iter().map(Candidate::what).collect();
        assert_eq!(answered, asked, "in their order");
        let most = using.lock().unwrap().2;
        assert!((2..=BESIDE).contains(&most), "{most} at once");
    }
}
