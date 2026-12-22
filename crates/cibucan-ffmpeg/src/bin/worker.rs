//! One conversion on FFmpeg's libraries, as a program: its standard input converted to its standard output, as its
//! arguments say. The provider starts one for each conversion, so a decoder that crashes on a damaged stream ends
//! that conversion and nothing else.

#![forbid(unsafe_code)]

fn main() -> std::process::ExitCode {
    cibucan_ffmpeg::library::work(std::env::args().skip(1))
}
