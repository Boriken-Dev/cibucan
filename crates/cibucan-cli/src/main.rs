//! `cibucan`: the ways a file can be had with the engines loaded, a conversion of one file into another, and the
//! engines themselves. Engines are plugin libraries beside the program (`cibucan*` libraries) and those named by
//! `--engine`; none is built in but those a feature asks for.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

mod convert;
mod engines;
mod types;

/// cibucan on the command line.
#[derive(Debug, Parser)]
#[command(name = "cibucan", version, about)]
struct Arguments {
    #[command(subcommand)]
    command: Command,
    /// A plugin's own imports (FFmpeg's libraries, say) are also looked for on PATH, after beside it.
    #[arg(long, global = true)]
    imports_on_path: bool,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// The ways FILE can be had with the engines loaded: each type, and the steps it is made through.
    Ways {
        /// The file.
        file: PathBuf,
        /// The file's type, when its name or first bytes do not say it.
        #[arg(long, value_name = "TYPE")]
        input_type: Option<String>,
        /// A plugin library to load as well; again for more.
        #[arg(long = "engine", value_name = "PLUGIN")]
        engines: Vec<PathBuf>,
    },
    /// Converts IN into OUT: written beside OUT under another name, and renamed to it when whole.
    Convert {
        /// The file to convert.
        input: PathBuf,
        /// Where the conversion goes.
        output: PathBuf,
        /// The type to make, when OUT's name does not say it.
        #[arg(long, value_name = "TYPE")]
        to: Option<String>,
        /// Where in IN to begin: seconds, `M:S` or `H:M:S`, each with a fraction (Matroska and MP4).
        #[arg(long, value_name = "TIME")]
        from: Option<String>,
        /// A limit the output holds, a whole number: `max_height=720`; again for more.
        #[arg(long = "limit", value_name = "NAME=VALUE")]
        limits: Vec<String>,
        /// The device to convert on, by the id its engine gives; `software` for none.
        #[arg(long, value_name = "ID")]
        device: Option<String>,
        /// A plugin library to load as well; again for more.
        #[arg(long = "engine", value_name = "PLUGIN")]
        engines: Vec<PathBuf>,
        /// IN's type, when its name or first bytes do not say it.
        #[arg(long, value_name = "TYPE")]
        input_type: Option<String>,
        /// Writes over OUT when it is there.
        #[arg(long)]
        force: bool,
    },
    /// The engines loaded, where each is from, and what each can do here.
    Engines {
        /// A plugin library to load as well; again for more.
        #[arg(long = "engine", value_name = "PLUGIN")]
        engines: Vec<PathBuf>,
    },
}

/// Why the program stopped, in words, and its exit code.
#[derive(Debug)]
struct Failure {
    code: u8,
    words: String,
}

impl Failure {
    /// The conversion or a read or write failed.
    const FAILED: u8 = 1;
    /// What was asked cannot be done: a file, a type, a limit or a time not understood.
    const ASKED: u8 = 2;
    /// No way through the engines loaded.
    const NO_WAY: u8 = 3;
    /// The output is there and `--force` was not given.
    const THERE: u8 = 4;

    fn new(code: u8, words: impl Into<String>) -> Failure {
        Failure {
            code,
            words: words.into(),
        }
    }
}

fn main() -> ExitCode {
    let arguments = Arguments::parse();
    engines::imports_on_path(arguments.imports_on_path);
    let done = match arguments.command {
        Command::Ways {
            file,
            input_type,
            engines,
        } => convert::ways(&file, input_type.as_deref(), &engines),
        Command::Convert {
            input,
            output,
            to,
            from,
            limits,
            device,
            engines,
            input_type,
            force,
        } => convert::convert(&convert::Asked {
            input,
            output,
            to,
            from,
            limits,
            device,
            engines,
            input_type,
            force,
        }),
        Command::Engines { engines } => engines::list(&engines),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            eprintln!("cibucan: {}", failure.words);
            ExitCode::from(failure.code)
        }
    }
}
