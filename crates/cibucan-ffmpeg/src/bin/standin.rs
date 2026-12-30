//! What the tests run in place of the `ffmpeg` program. It answers what a build is asked (`-version`, `-hwaccels`,
//! `-encoders`, `-decoders`), proves or fails a device, and copies a stream from standard input to standard output.
//!
//! What it says it has is in `standin.cfg` beside it as it was run, one `name=value` a line: `hwaccels`, `encoders` and `fails`
//! (devices whose proof fails, by API) as lists split by commas, and `breaks_after`, the bytes a conversion on a
//! device copies before the device fails.
//!
//! A run given any word of the list `hangs` never answers, whatever it was asked. With `broken=yes` no run starts: it
//! says why on standard error and ends, as a program whose libraries are not there.
//!
//! In place of the engine's worker: given `prove` words it answers `yes`, except for a candidate named in the list
//! `refuses`, for which it answers `no`, or in the list `silent`, for which it never answers, or in the list
//! `breaks`, at which it sets `broken=yes` and ends without answering; given `steps` words it reads its input and never writes, as a worker whose device stopped answering, or with `steps=finishes` copies
//! it, says it finished as the worker does, and never exits, as a worker whose driver hangs while the process ends,
//! or with `steps=ends` reads some of its input, says the line of `says` on standard error, if any, and ends as failed,
//! or with `steps=cut`, `large` or `rubbish` writes a frame cut short, too large or unreadable; given a conversion's
//! words that name a device it does as `device` says: `silent`, it reads its input and never
//! writes, or `fails`, it says so and ends. Any other conversion it copies. Each run's arguments are added to
//! `standin.log` beside it, one run a line, split by tabs.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

/// What the worker says last on standard error when a chain finished, before the bytes it wrote: the same words as
/// `steps::FINISHED`.
const FINISHED: &str = "the chain finished, bytes written:";

/// The codec each encoder a stand-in may list codes, where its name does not say.
const CODECS: [(&str, &str); 6] = [
    ("libx264", "h264"),
    ("libx265", "hevc"),
    ("libsvtav1", "av1"),
    ("libmp3lame", "mp3"),
    ("libopus", "opus"),
    ("h264_mf", "h264"),
];

/// A file beside the stand-in as it was run: by its first argument, which is the link a test made to it, where the
/// running program's own path would be the program linked to.
fn beside(name: &str) -> Option<PathBuf> {
    let run_as = PathBuf::from(std::env::args_os().next()?);
    Some(run_as.parent()?.join(name))
}

fn config() -> HashMap<String, String> {
    let text = beside("standin.cfg")
        .and_then(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_default();
    text.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
        .collect()
}

fn list(config: &HashMap<String, String>, name: &str) -> Vec<String> {
    let value = config.get(name).map(String::as_str).unwrap_or_default();
    value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

fn listing(config: &HashMap<String, String>, name: &str, heading: &str) -> String {
    let mut said = format!("{heading}:\n V..... = Video\n A..... = Audio\n ------\n");
    for encoder in list(config, name) {
        let audio =
            ["aac", "ac3", "eac3", "mp2", "libmp3lame", "libopus"].contains(&encoder.as_str());
        let kind = if audio { 'A' } else { 'V' };
        let note = CODECS
            .iter()
            .find(|(named, _)| *named == encoder)
            .map(|(_, codec)| format!(" (codec {codec})"))
            .unwrap_or_default();
        said.push_str(&format!(" {kind}..... {encoder:<20} a stand-in{note}\n"));
    }
    said
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let config = config();
    if let Some(log) = beside("standin.log")
        && let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
    {
        // A log the tests read; nothing is lost but what it says when it cannot be written. One write a line: runs
        // beside each other share the file.
        let line = format!("{}\n", args.join("\t"));
        let _ = file.write_all(line.as_bytes());
    }
    if config.get("broken").map(String::as_str) == Some("yes") {
        eprintln!("error while loading shared libraries: libavcodec.so.61");
        return ExitCode::from(127);
    }
    // A program that hangs: asked for any of these words, it never answers.
    let hangs = list(&config, "hangs");
    if args.iter().any(|arg| hangs.contains(arg)) {
        loop {
            std::thread::park();
        }
    }
    match args.first().map(String::as_str) {
        Some("prove") => {
            if args.iter().any(|arg| list(&config, "silent").contains(arg)) {
                loop {
                    std::thread::park();
                }
            }
            // As a worker whose libraries went away under it.
            if args.iter().any(|arg| list(&config, "breaks").contains(arg))
                && let Some(path) = beside("standin.cfg")
            {
                let _ = std::fs::write(path, "broken=yes\n");
                return ExitCode::FAILURE;
            }
            if args
                .iter()
                .any(|arg| list(&config, "refuses").contains(arg))
            {
                println!("no it refuses");
                return ExitCode::FAILURE;
            }
            println!("yes");
            return ExitCode::SUCCESS;
        }
        Some("steps") => {
            // Frames that are none, as a worker that answers a subtitle track's run gone wrong.
            let broken: Option<(&[u8], bool)> = match config.get("steps").map(String::as_str) {
                // A unit of 100 bytes, three of them written, and an end that says all went well.
                Some("cut") => Some((&[2, 100, 0, 0, 0, 1, 2, 3], true)),
                // A unit of 1 GiB.
                Some("large") => Some((&[2, 0, 0, 0, 0x40], false)),
                // A unit of four bytes that are no value.
                Some("rubbish") => Some((&[2, 4, 0, 0, 0, 0xde, 0xad, 0xbe, 0xef], false)),
                _ => None,
            };
            if let Some((frame, ends)) = broken {
                let mut out = std::io::stdout().lock();
                let _ = out.write_all(frame).and_then(|()| out.flush());
                if ends {
                    return ExitCode::SUCCESS;
                }
            } else if config.get("steps").map(String::as_str) == Some("finishes") {
                // All of it copied and said finished, as the worker says it, and then no end.
                let mut out = std::io::stdout().lock();
                let copied = std::io::copy(&mut std::io::stdin().lock(), &mut out).unwrap_or(0);
                let _ = out.flush();
                eprintln!("{FINISHED} {copied}");
            } else if config.get("steps").map(String::as_str) == Some("ends") {
                let _ = std::io::stdin().lock().read(&mut [0; 1024]);
                if let Some(says) = config.get("says") {
                    eprintln!("{says}");
                }
                return ExitCode::FAILURE;
            } else {
                let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
            }
            loop {
                std::thread::park();
            }
        }
        Some(first)
            if first.starts_with("to=") && args.iter().any(|arg| arg.starts_with("device=")) =>
        {
            match config.get("device").map(String::as_str) {
                Some("silent") => {
                    let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
                    loop {
                        std::thread::park();
                    }
                }
                Some("fails") => {
                    eprintln!("the device is gone");
                    return ExitCode::FAILURE;
                }
                _ => {}
            }
        }
        _ => {}
    }
    let has = |word: &str| args.iter().any(|arg| arg == word);
    let mut out = std::io::stdout().lock();
    let said = if has("-version") {
        Some("ffmpeg version 7.1-standin Copyright (c) the FFmpeg developers\nconfiguration: --enable-gpl\n".to_string())
    } else if has("-hwaccels") {
        Some(format!(
            "Hardware acceleration methods:\n{}\n\n",
            list(&config, "hwaccels").join("\n")
        ))
    } else if has("-encoders") {
        Some(listing(&config, "encoders", "Encoders"))
    } else if has("-decoders") {
        Some(listing(&config, "decoders", "Decoders"))
    } else {
        None
    };
    if let Some(said) = said {
        return match out.write_all(said.as_bytes()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
    }
    let device = args
        .iter()
        .position(|arg| arg == "-init_hw_device")
        .and_then(|at| args.get(at + 1))
        .and_then(|init| init.split_once('='))
        .map(|(api, _)| api.to_string());
    if args.windows(2).any(|pair| pair == ["-f", "null"]) {
        // A proof: it fails on a device said to.
        if let Some(api) = &device
            && list(&config, "fails").contains(api)
        {
            eprintln!("Device creation failed: -12.");
            return ExitCode::FAILURE;
        }
        return ExitCode::SUCCESS;
    }
    let breaks_after = device
        .as_ref()
        .and_then(|_| config.get("breaks_after"))
        .and_then(|bytes| bytes.parse::<usize>().ok());
    let mut input = std::io::stdin().lock();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut copied = 0usize;
    loop {
        let got = match input.read(&mut buffer) {
            Ok(0) => return ExitCode::SUCCESS,
            Ok(got) => got,
            Err(_) => return ExitCode::FAILURE,
        };
        let room = breaks_after.map_or(got, |after| got.min(after.saturating_sub(copied)));
        if out
            .write_all(&buffer[..room])
            .and_then(|()| out.flush())
            .is_err()
        {
            return ExitCode::FAILURE;
        }
        copied += room;
        if breaks_after.is_some_and(|after| copied >= after) {
            eprintln!("the device ran out of memory");
            return ExitCode::FAILURE;
        }
    }
}
