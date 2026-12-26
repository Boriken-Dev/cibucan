//! The lists read by a real player. Ignored unless asked for: it needs `ffmpeg`, with its `hls` and `dash` demuxers
//! and an H.264 encoder, named by `CIBUCAN_TEST_FFMPEG`:
//!
//! ```text
//! CIBUCAN_TEST_FFMPEG=/usr/bin/ffmpeg cargo test -p cibucan-proofs --test real_players -- --ignored
//! ```
//!
//! That FFmpeg makes a short film and its sound and cuts them into pieces of uneven length; a host in this test hands
//! them out over HTTP on 127.0.0.1 as the loaded outlets name them, and FFmpeg reads each list whole.

extern crate alloc;

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::Arc;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

use cibucan::error;
use cibucan::guatiao::Map;
use cibucan::guatiao::library::ProviderError;
use cibucan::outlet::{Answer, Asked, Item, Listing, Outlet, Piece, Pieces, Rendition, Track};
use cibucan::testing::{Folder, within};
use cibucan_media::facts::{self, kind};
use cibucan_proofs::{load, outlet};

/// Seconds of the film, at 25 pictures and 48000 samples of sound a second.
const SECONDS: u64 = 12;
/// What every name is asked for with: a `$`, which begins a name in a template, and a space.
const QUERY: &str = "t=a$b&u=x y";

/// A query with the two escapes it may come back with undone, as a host undoes them.
fn decoded(query: &str) -> String {
    query.replace("%20", " ").replace("%24", "$")
}

fn ffmpeg() -> String {
    std::env::var("CIBUCAN_TEST_FFMPEG").expect("CIBUCAN_TEST_FFMPEG names ffmpeg")
}

fn run(arguments: &[&str], folder: &Path) -> (String, String, bool) {
    let out = Command::new(ffmpeg())
        .args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y"])
        .args(arguments)
        .current_dir(folder)
        .stdin(Stdio::null())
        .output()
        .expect("ffmpeg runs");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.success(),
    )
}

fn h264() -> &'static str {
    let listed = Command::new(ffmpeg())
        .args(["-hide_banner", "-encoders"])
        .output()
        .expect("ffmpeg runs");
    let listed = String::from_utf8_lossy(&listed.stdout);
    ["libx264", "libopenh264"]
        .into_iter()
        .find(|name| listed.contains(name))
        .expect("an H.264 encoder")
}

/// One way the film was cut: the folder of its pieces, and how long each is.
#[derive(Clone)]
struct Cut {
    folder: PathBuf,
    extension: &'static str,
    pieces: Pieces,
}

/// Cuts the film into `folder/name`, taking `streams`, in pieces of at least `time` seconds.
fn cut(folder: &Path, name: &str, streams: &[&str], time: &str, mp4: bool) -> Cut {
    let into = folder.join(name);
    std::fs::create_dir_all(&into).expect("a folder");
    let extension = if mp4 { "m4s" } else { "ts" };
    let pattern = format!("%d.{extension}");
    let mut arguments = vec!["-i", "../film.mp4"];
    arguments.extend_from_slice(streams);
    arguments.extend([
        "-c",
        "copy",
        "-f",
        "hls",
        "-hls_time",
        time,
        "-hls_list_size",
        "0",
        "-hls_segment_filename",
        &pattern,
    ]);
    if mp4 {
        arguments.extend([
            "-hls_segment_type",
            "fmp4",
            "-hls_fmp4_init_filename",
            "init.mp4",
        ]);
    }
    arguments.push("made.m3u8");
    let (_, errors, ok) = run(&arguments, &into);
    assert!(ok, "{errors}");
    let made = std::fs::read_to_string(into.join("made.m3u8")).expect("a list");
    let mut start_ms = 0;
    let pieces: Vec<Piece> = made
        .lines()
        .filter_map(|line| line.strip_prefix("#EXTINF:"))
        .zip(0..)
        .map(|(line, number)| {
            let seconds: f64 = line.trim_end_matches(',').parse().expect("a length");
            let length_ms = (seconds * 1000.0).round() as u64;
            let piece = Piece {
                number,
                start_ms,
                length_ms,
                ..Piece::default()
            };
            start_ms += length_ms;
            piece
        })
        .collect();
    assert!(pieces.len() > 2, "{made}");
    Cut {
        folder: into,
        extension,
        pieces: Pieces {
            pieces,
            ..Pieces::default()
        },
    }
}

/// An item and the pieces of each of its renditions.
#[derive(Clone)]
struct Lent {
    item: Item,
    cuts: BTreeMap<String, Cut>,
}

impl Listing for Lent {
    fn item(&mut self) -> Result<Item, ProviderError> {
        Ok(self.item.clone())
    }

    fn pieces(&mut self, rendition: &str) -> Result<Pieces, ProviderError> {
        self.cuts
            .get(rendition)
            .map(|cut| cut.pieces.clone())
            .ok_or_else(|| error::not_found("no such rendition"))
    }
}

fn rendition(id: &str, format: &str, tracks: &[&str], beside: &[&str]) -> Rendition {
    let tracks = tracks
        .iter()
        .map(|of| {
            let mut facts = Map::new();
            if *of == kind::PICTURE {
                facts.set(facts::WIDTH, 320u64);
                facts.set(facts::HEIGHT, 180u64);
                facts.set(facts::FRAME_RATE, 25_000u64);
            } else {
                facts.set(facts::SAMPLE_RATE, 48_000u64);
                facts.set(facts::CHANNELS, 2u64);
            }
            Track {
                kind: (*of).to_string(),
                facts,
            }
        })
        .collect();
    let mut facts = Map::new();
    facts.set(facts::PEAK_BIT_RATE, 1_000_000u64);
    Rendition {
        id: id.to_string(),
        format: format.to_string(),
        facts,
        tracks,
        beside: beside.iter().map(|id| (*id).to_string()).collect(),
        ..Rendition::default()
    }
}

fn lent(renditions: Vec<(Rendition, &Cut)>) -> Lent {
    let cuts = renditions
        .iter()
        .map(|(r, cut)| (r.id.clone(), (*cut).clone()))
        .collect();
    Lent {
        item: Item {
            renditions: renditions.into_iter().map(|(r, _)| r).collect(),
            length_ms: Some(SECONDS * 1000),
            query: Some(QUERY.to_string()),
            ..Item::default()
        },
        cuts,
    }
}

/// What was asked of the host: each name, and what was wrong with any request.
#[derive(Default)]
struct Heard {
    pieces: BTreeSet<(String, u64)>,
    wrong: Vec<String>,
}

/// One request: the outlet says what the name is, and the host sends it.
fn serve(mut stream: TcpStream, outlet: &dyn Outlet, lent: &Lent, heard: &Mutex<Heard>) {
    let mut lines = BufReader::new(stream.try_clone().expect("a stream")).lines();
    let Some(Ok(request)) = lines.next() else {
        return;
    };
    let mut from = 0;
    for line in lines {
        let Ok(line) = line else { return };
        if line.is_empty() {
            break;
        }
        let range = line
            .to_ascii_lowercase()
            .strip_prefix("range: bytes=")
            .and_then(|range| range.split('-').next()?.parse::<usize>().ok());
        from = range.unwrap_or(from);
    }
    let target = request.split_whitespace().nth(1).unwrap_or_default();
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let name = path.trim_start_matches('/');
    let asked = Asked {
        name: name.to_string(),
        query: Some(query.to_string()),
        options: Map::new(),
    };
    let answer = outlet.answer(lent.clone().into_object(), asked);
    let file = |id: &str, name: String| std::fs::read(lent.cuts[id].folder.join(name)).ok();
    let found = match &answer {
        Ok(Answer::Text { format, body, .. }) => Some((format.clone(), body.clone().into_bytes())),
        Ok(Answer::Start { rendition }) => {
            file(rendition, "init.mp4".to_string()).map(|bytes| ("video/mp4".to_string(), bytes))
        }
        Ok(Answer::Piece {
            rendition,
            piece,
            part: None,
        }) => {
            let extension = lent.cuts[rendition].extension;
            heard
                .lock()
                .expect("heard")
                .pieces
                .insert((rendition.clone(), *piece));
            file(rendition, format!("{piece}.{extension}"))
                .map(|bytes| ("application/octet-stream".to_string(), bytes))
        }
        _ => None,
    };
    if decoded(query) != QUERY || found.is_none() {
        let wrong = format!("{target}: {answer:?}");
        heard.lock().expect("heard").wrong.push(wrong);
    }
    let (status, format, body) = match found {
        Some((format, body)) if from > 0 && from < body.len() => {
            let range = format!(
                "206 Partial Content\r\nContent-Range: bytes {from}-{}/{}",
                body.len() - 1,
                body.len()
            );
            (range, format, body[from..].to_vec())
        }
        Some((format, body)) => ("200 OK".to_string(), format, body),
        None => (
            "404 Not Found".to_string(),
            "text/plain".to_string(),
            Vec::new(),
        ),
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {format}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    // A reader that has what it wanted may leave before the rest is sent.
    let _ = stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(&body));
}

/// Serves `lent` through `outlet` on a port of this machine alone; the address of the entry.
fn host(outlet: Arc<dyn Outlet>, lent: Lent, heard: Arc<Mutex<Heard>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let address = listener.local_addr().expect("an address");
    let entry = outlet.describe().expect("described").entry;
    std::thread::spawn(move || {
        for stream in listener.incoming().filter_map(Result::ok) {
            let (outlet, lent, heard) = (outlet.clone(), lent.clone(), heard.clone());
            std::thread::spawn(move || serve(stream, &*outlet, &lent, &heard));
        }
    });
    format!("http://{address}/{entry}?t=a$b&u=x%20y")
}

/// The pictures and the samples of sound FFmpeg decodes from `url`, reading the streams `maps` names.
fn decoded_from(url: &str, maps: &[&str], folder: &Path) -> (u64, u64, String, bool) {
    let mut arguments = vec!["-i", url];
    for map in maps {
        arguments.extend(["-map", map]);
    }
    arguments.extend([
        "-c:v",
        "rawvideo",
        "-c:a",
        "pcm_s16le",
        "-f",
        "framecrc",
        "-",
    ]);
    let (frames, errors, ok) = run(&arguments, folder);
    let video = frames
        .lines()
        .any(|line| line.starts_with("#media_type 0: video"));
    let (mut pictures, mut samples) = (0u64, 0u64);
    for line in frames.lines().filter(|line| !line.starts_with('#')) {
        let fields: Vec<&str> = line.split(',').map(str::trim).collect();
        if video && fields[0] == "0" {
            pictures += 1;
        } else {
            samples += fields[3].parse::<u64>().expect("a length");
        }
    }
    (pictures, samples, errors, ok)
}

/// Reads the list at `url` whole, decoding it, and holds what came to the film: every picture, the sound's length, no
/// request but for what was listed, and every piece of `read` asked for.
fn read_whole(
    label: &str,
    url: &str,
    heard: &Mutex<Heard>,
    lent: &Lent,
    (read, runs): (&[&str], &[&[&str]]),
    folder: &Path,
) {
    let (mut pictures, mut samples) = (0, 0);
    for maps in runs.iter().copied() {
        let (seen, heard_samples, errors, ok) = decoded_from(url, maps, folder);
        let heard = heard.lock().expect("heard");
        assert!(ok, "{label}: {errors}\nwrong: {:?}", heard.wrong);
        assert_eq!(heard.wrong, Vec::<String>::new(), "{label}: {errors}");
        pictures += seen;
        samples += heard_samples;
    }
    println!("{label}: {pictures} pictures, {samples} samples");
    assert_eq!(pictures, SECONDS * 25, "{label}");
    // AAC begins and ends on a frame of its own, up to a few past the film's.
    assert!(
        samples.abs_diff(SECONDS * 48_000) <= 4096,
        "{label}: {samples} samples"
    );
    let heard = heard.lock().expect("heard");
    for id in read {
        for piece in &lent.cuts[*id].pieces.pieces {
            assert!(
                heard.pieces.contains(&(id.to_string(), piece.number)),
                "{label}: {id} {} was never asked for",
                piece.number
            );
        }
    }
}

#[test]
#[ignore = "needs a real ffmpeg: CIBUCAN_TEST_FFMPEG"]
fn ffmpeg_reads_a_film_whole_through_both_outlets() {
    let folder = Folder::new("players");
    let registry = load(&["cibucan_hls_plugin", "cibucan_dash_plugin"]);
    let (hls, dash) = (
        outlet(&registry, "cibucan_hls"),
        outlet(&registry, "cibucan_dash"),
    );
    let at = folder.to_path_buf();
    within(240, move || {
        let at = at.as_path();
        let film = format!("testsrc2=size=320x180:rate=25:duration={SECONDS}");
        let tone = format!("sine=frequency=440:sample_rate=48000:duration={SECONDS}");
        // Key pictures at uneven times, and nowhere else: the pieces are cut at them.
        let (_, errors, ok) = run(
            &[
                "-f",
                "lavfi",
                "-i",
                &film,
                "-f",
                "lavfi",
                "-i",
                &tone,
                "-c:v",
                h264(),
                "-pix_fmt",
                "yuv420p",
                "-g",
                "1000",
                "-force_key_frames",
                "0,2,5,9",
                "-c:a",
                "aac",
                "-ac",
                "2",
                "film.mp4",
            ],
            at,
        );
        assert!(ok, "{errors}");
        let both = ["-map", "0:v:0", "-map", "0:a:0"];
        let ts = cut(at, "ts", &both, "1", false);
        let pictures = cut(at, "pictures", &["-map", "0:v:0"], "1", true);
        let sound = cut(at, "sound", &["-map", "0:a:0"], "2.5", true);
        let lengths = |cut: &Cut| -> BTreeSet<u64> {
            cut.pieces.pieces.iter().map(|p| p.length_ms).collect()
        };
        assert!(lengths(&ts).len() > 1, "pieces of one length");

        let tracks = [kind::PICTURE, kind::SOUND];
        let ts_of = |id| rendition(id, "video/mp2t", &tracks, &[]);
        let split = || {
            lent(vec![
                (
                    rendition(
                        "v",
                        "video/mp4;codecs=\"avc1.42C01E\"",
                        &[kind::PICTURE],
                        &["a"],
                    ),
                    &pictures,
                ),
                (
                    rendition("a", "audio/mp4;codecs=\"mp4a.40.2\"", &[kind::SOUND], &[]),
                    &sound,
                ),
            ])
        };
        let cases: [(&str, &str, Lent, &[&str]); 4] = [
            (
                "HLS, one stream of transport stream",
                "cibucan_hls",
                lent(vec![(ts_of("main"), &ts)]),
                &["main"],
            ),
            (
                "HLS, a master of two",
                "cibucan_hls",
                lent(vec![(ts_of("hi"), &ts), (ts_of("lo"), &ts)]),
                &["hi"],
            ),
            (
                "HLS, sound beside fragmented MP4",
                "cibucan_hls",
                split(),
                &["v", "a"],
            ),
            (
                "DASH, sound beside fragmented MP4",
                "cibucan_dash",
                split(),
                &["v", "a"],
            ),
        ];
        for (label, id, lent, read) in cases {
            let outlet = if id == "cibucan_hls" {
                hls.clone()
            } else {
                dash.clone()
            };
            let heard = Arc::new(Mutex::new(Heard::default()));
            let url = host(outlet, lent.clone(), heard.clone());
            // FFmpeg's DASH demuxer ends its input when the first representation it reads ends, so of two the other
            // loses its last packets: they are read each by itself.
            let runs: &[&[&str]] = if id == "cibucan_dash" {
                &[&["0:v:0"], &["0:a:0"]]
            } else {
                &[&["0:v:0", "0:a:0"]]
            };
            read_whole(label, &url, &heard, &lent, (read, runs), at);
        }
    });
}
