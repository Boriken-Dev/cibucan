//! An item from a time: a Matroska file sliced at T, the ways a client can have it planned, the first conversion
//! opened on FFmpeg with the output stamped on the item's clock, and what comes out cut into pieces on the
//! two-second clock.
//!
//! `cargo run -p cibucan-examples --example from_a_time -- <file.mkv> <milliseconds> [ffmpeg]`

use core::time::Duration;
use std::io::Read;
use std::process::ExitCode;

use cibucan_ffmpeg::{FfmpegConfig, FfmpegConverter};
use cibucan_kit::{Cutter, slice};
use cibucan_media::limits::{Limits, MAX_HEIGHT};
use cibucan_media::models::Media;
use cibucan_media::plan::first_conversion;
use cibucan_media::{Accept, ByteConverter, Request, Session, StreamSpec, plan, readiness};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(path), Some(at)) = (
        args.first(),
        args.get(1).and_then(|at| at.parse::<u64>().ok()),
    ) else {
        eprintln!("from_a_time <file.mkv> <milliseconds> [ffmpeg]");
        return ExitCode::FAILURE;
    };
    match run(path, at, args.get(2).map_or("ffmpeg", String::as_str)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            ExitCode::FAILURE
        }
    }
}

fn run(path: &str, at_ms: u64, ffmpeg: &str) -> Result<(), String> {
    // The item from the cluster at or before T: its headers, then its frames from there.
    let file = std::fs::File::open(path).map_err(|why| format!("{path}: {why}"))?;
    let mut sliced = slice::open(file, at_ms).map_err(|why| format!("{path}: {why}"))?;
    let begins = sliced.begins_at_ms();
    let mut input = Vec::new();
    sliced
        .read_to_end(&mut input)
        .map_err(|why| why.to_string())?;
    println!(
        "asked for {at_ms} ms, the item is given from {begins} ms: {} bytes",
        input.len()
    );

    // Every way a client that takes H.264 and AAC in a transport stream, at 480 lines, can have it.
    let engine = FfmpegConverter::new(FfmpegConfig {
        ffmpeg: ffmpeg.to_string(),
        ..FfmpegConfig::default()
    });
    let abilities = engine
        .abilities()
        .map_err(|why| why.message().to_string())?;
    if let Some(why) = &abilities.why {
        return Err(format!("FFmpeg can do nothing here: {why}"));
    }
    let request = Request {
        input: Media {
            format: "video/x-matroska; codecs=\"avc1,mp4a.40.2\"".to_string(),
            properties: Limits::new(),
        },
        accepts: vec![Accept {
            format: "video/mp2t; codecs=\"avc1,mp4a.40.2\"".to_string(),
            limits: Limits::new().with(MAX_HEIGHT, 480),
        }],
        limits: Limits::new(),
        engines: vec![abilities],
    };
    let ways = plan(&request).map_err(|why| format!("{why:?}"))?;
    for way in &ways {
        let device = way.device.as_deref().unwrap_or("-");
        println!(
            "{} {} on {device}: {}",
            way.route, way.accepted, way.output.format
        );
    }
    let way = first_conversion(&ways).ok_or("no way converts it")?;
    let mut spec = way.spec.clone().ok_or("the way has nothing to open")?;
    // Stamped on the item's clock from where the slice begins, so its pieces are those of any other conversion.
    spec.stream = Some(StreamSpec {
        keep_clock: Some(true),
        starts_at_ms: Some(begins),
        ..spec.stream.unwrap_or_default()
    });

    let mut session = engine.open(spec).map_err(|why| why.message().to_string())?;
    let output = converted(&mut *session, &input, Duration::from_secs(600))?;
    let mut cutter = Cutter::for_format("video/mp2t").ok_or("a transport stream is cut")?;
    let mut pieces = cutter.push(&output);
    pieces.extend(cutter.finish());
    for piece in pieces {
        let length = piece
            .duration_ms
            .map_or("to the end".to_string(), |ms| format!("{ms} ms"));
        println!(
            "piece {} at {} ms, {length}, {} bytes",
            piece.number,
            piece.time_ms,
            piece.bytes.len()
        );
    }
    Ok(())
}

/// Writes `input` into `session` and reads what comes out until it ends: a host does this on its own loop.
fn converted(session: &mut dyn Session, input: &[u8], within: Duration) -> Result<Vec<u8>, String> {
    let deadline = std::time::Instant::now() + within;
    let (mut written, mut ended) = (0, false);
    let mut output = Vec::new();
    let mut buffer = vec![0u8; 64 * 1024];
    while std::time::Instant::now() < deadline {
        let interest = readiness::READABLE | if ended { 0 } else { readiness::WRITABLE };
        let ready = session
            .poll(interest, 100)
            .map_err(|why| why.message().to_string())?;
        if ready & readiness::WRITABLE != 0 && !ended {
            let took = session
                .write(&input[written..])
                .map_err(|why| why.message().to_string())?;
            written += usize::try_from(took).unwrap_or(0);
            if written == input.len() {
                session
                    .end_input()
                    .map_err(|why| why.message().to_string())?;
                ended = true;
            }
        }
        if ready & readiness::READABLE != 0 {
            let got = session
                .read(&mut buffer)
                .map_err(|why| why.message().to_string())?;
            output.extend_from_slice(&buffer[..usize::try_from(got).unwrap_or(0)]);
        }
        if ready & readiness::ENDED != 0 {
            return Ok(output);
        }
    }
    Err("the conversion took too long".to_string())
}
