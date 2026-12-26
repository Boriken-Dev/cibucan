//! Prints the captions of a transport stream read from standard input,
//! each with the time it appears at and the service it is of:
//!
//! ```bash
//! curl -s http://tuner.lan:5004/auto/v4.1 | cargo run -p cibucan-captions --example captions
//! ```

use std::io::Read;

use cibucan_captions::{Caption, Captions};

fn print(changes: Vec<Caption>) {
    for caption in changes {
        let seconds = caption.time_ms as f64 / 1000.0;
        let service = caption.service.to_string();
        println!("{seconds:10.3}  {service:5}  {}", caption.lines.join(" | "));
    }
}

fn main() -> std::io::Result<()> {
    let mut captions = Captions::new();
    let mut input = std::io::stdin().lock();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let read = input.read(&mut chunk)?;
        if read == 0 {
            print(captions.finish());
            return Ok(());
        }
        print(captions.push(&chunk[..read]));
    }
}
