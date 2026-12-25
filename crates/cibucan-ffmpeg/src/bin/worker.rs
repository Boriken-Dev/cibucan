//! FFmpeg's libraries as a program: its standard input converted to its standard output, as its arguments say. With
//! `steps` first, the arguments name a whole chain of steps; otherwise one conversion. A decoder that crashes on a
//! damaged stream ends that run and nothing else.

#![forbid(unsafe_code)]

fn main() -> std::process::ExitCode {
    let words: Vec<String> = std::env::args().skip(1).collect();
    if words.first().map(String::as_str) == Some(cibucan_ffmpeg::steps::WORDS) {
        return cibucan_ffmpeg::steps::work_steps(&words);
    }
    cibucan_ffmpeg::library::work(words)
}
