//! FFmpeg's libraries as a program: its standard input converted to its standard output, as its arguments say. With
//! `steps` first, the arguments name a chain of steps, a whole one or `split` to `cues`; with `prove` first, one
//! candidate to prove, answered on standard output; otherwise one conversion. A decoder that crashes on a damaged
//! stream, or a device that stops answering, ends that run and nothing else.

#![forbid(unsafe_code)]

fn main() -> std::process::ExitCode {
    let words: Vec<String> = std::env::args().skip(1).collect();
    if words.first().map(String::as_str) == Some(cibucan_ffmpeg::steps::WORDS) {
        return cibucan_ffmpeg::steps::work_steps(&words);
    }
    if words.first().map(String::as_str) == Some(cibucan_ffmpeg::steps::PROVE) {
        return cibucan_ffmpeg::steps::work_proof(&words);
    }
    cibucan_ffmpeg::library::work(words)
}
