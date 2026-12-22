//! The `pii-guard` command.

mod check;
mod doctor;
mod phrases;
mod run;

use std::{
    error::Error,
    io::{self, IsTerminal, Read, Write},
    panic,
    path::PathBuf,
    process::ExitCode,
};

use anstyle::{AnsiColor, Style};
use clap::{
    Parser, Subcommand,
    error::{ContextKind, ErrorKind},
};
use pii_guard_core::{Config, Detector};

const GOOD: Style = AnsiColor::Green.on_default();
const WARNING: Style = AnsiColor::Yellow.on_default();
const BAD: Style = AnsiColor::Red.on_default();

/// The help of each command says what its exit codes mean. Scripts rely on them.
const YES: u8 = 0;
const NO: u8 = 1;
const FAILED: u8 = 2;

/// The most text a command reads from standard input.
const MAX_INPUT: usize = 1024 * 1024;

type Outcome = Result<u8, Box<dyn Error>>;

/// Hides private text while you share your screen.
#[derive(Parser)]
#[command(name = "pii-guard", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Look for private text, such as email addresses and API keys
    #[command(after_help = check::HELP, override_usage = check::USAGE)]
    Check {
        /// The text to check. It stays in your shell's history, so use --stdin for real secrets
        #[arg(required_unless_present = "stdin", conflicts_with = "stdin")]
        text: Vec<String>,
        /// Read the text from standard input, up to 1 MiB (recommended)
        #[arg(long)]
        stdin: bool,
        /// Print the result as JSON
        #[arg(long)]
        json: bool,
    },
    /// Manage your own words and phrases to hide
    #[command(subcommand)]
    Phrases(Phrases),
    /// Find out whether PII Guard can work on this computer
    ///
    /// Checks the permissions, the displays, and whether the text of each open app can be read.
    /// The report names your apps, but never shows window titles or text from your screen.
    #[command(after_help = doctor::HELP)]
    Doctor {
        /// Open the system's dialog for any permission that is missing
        #[arg(long)]
        ask_permission: bool,
    },
    /// Protect a display without opening a window, until you press Ctrl+C
    #[command(after_help = run::HELP)]
    Run {
        /// Which display to protect, by its ID from `pii-guard doctor`. The main one if left out
        #[arg(long, value_name = "ID")]
        display: Option<String>,
        /// Save the protected picture as an MP4 video
        #[arg(long, value_name = "FILE")]
        record: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum Phrases {
    /// Show your phrases, one per line
    List,
    /// Add a phrase to hide
    Add {
        /// The phrase. Leave it out to type or pipe it in, one phrase per line, which keeps it
        /// out of your shell's history
        phrase: Option<String>,
    },
    /// Stop hiding a phrase
    Remove {
        /// The phrase. Leave it out to type or pipe it in, one phrase per line
        phrase: Option<String>,
    },
}

fn main() -> ExitCode {
    // The standard message can quote the text that was being searched.
    panic::set_hook(Box::new(|info| {
        let place = info.location().map(ToString::to_string).unwrap_or_default();
        let _ = writeln!(
            anstream::stderr(),
            "{BAD}error:{BAD:#} PII Guard has a bug at {place}. Please report it."
        );
    }));

    let code = panic::catch_unwind(|| {
        let outcome = match Cli::try_parse() {
            Ok(cli) => dispatch(cli.command),
            Err(e) if is_help(&e) => e.exit(),
            Err(e) => Err(explain(&e).into()),
        };
        outcome.unwrap_or_else(|e| {
            let _ = writeln!(anstream::stderr(), "{BAD}error:{BAD:#} {e}");
            FAILED
        })
    });
    ExitCode::from(code.unwrap_or(FAILED))
}

fn dispatch(command: Command) -> Outcome {
    match command {
        Command::Check { text, stdin, json } => check::check(&text.join(" "), stdin, json),
        Command::Phrases(Phrases::List) => phrases::list(),
        Command::Phrases(Phrases::Add { phrase }) => phrases::add(phrase),
        Command::Phrases(Phrases::Remove { phrase }) => phrases::remove(phrase),
        Command::Doctor { ask_permission } => doctor::doctor(ask_permission),
        Command::Run { display, record } => run::run(config()?, display, record.as_deref()),
    }
}

fn is_help(error: &clap::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::DisplayHelp
            | ErrorKind::DisplayVersion
            | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
    )
}

/// clap's own messages repeat the word they didn't understand, which may be the secret.
fn explain(error: &clap::Error) -> String {
    let problem = match error.kind() {
        ErrorKind::InvalidSubcommand => "There is no such command.",
        ErrorKind::MissingRequiredArgument => "Something is missing from this command.",
        ErrorKind::ArgumentConflict => "These options can't be used together.",
        ErrorKind::InvalidUtf8 => "The text isn't valid UTF-8.",
        _ => {
            "There is an unknown option or an extra word. Put quotes around text with spaces. \
             If the text starts with a dash, pipe it in instead."
        }
    };
    let usage = error
        .get(ContextKind::Usage)
        .map(|usage| format!("\n\n{usage}"))
        .unwrap_or_default();
    format!("{problem}{usage}\n\nTo see what you can do, run: pii-guard --help")
}

fn config() -> Result<Config, String> {
    Config::load().map_err(|e| format!("Your settings can't be read: {e}"))
}

fn save(config: &Config) -> Result<(), String> {
    config
        .save()
        .map_err(|e| format!("Your settings can't be saved: {e}"))
}

/// Writes to standard output. A pipe that was closed early, as `head` does, is not a failure.
fn print(text: &str) -> io::Result<()> {
    let mut out = anstream::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Err(e) if e.kind() != io::ErrorKind::BrokenPipe => Err(io::Error::other(format!(
            "The result can't be written: {e}"
        ))),
        _ => Ok(()),
    }
}

fn read_stdin() -> Result<String, Box<dyn Error>> {
    if io::stdin().is_terminal() {
        let end = if cfg!(windows) {
            "Ctrl+Z and Enter"
        } else {
            "Ctrl+D"
        };
        eprintln!("Type or paste the text, press Enter, then press {end}.");
    }
    let mut bytes = Vec::new();
    io::stdin()
        .lock()
        .take(MAX_INPUT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("The text can't be read: {e}"))?;
    if bytes.len() > MAX_INPUT {
        return Err("The text is longer than 1 MiB, so none of it was used.".into());
    }
    String::from_utf8(bytes).map_err(|_| "The text isn't valid UTF-8.".into())
}

/// An app's name, made safe to print. Apps choose their own names, so a name can hold terminal
/// commands or the very thing the user wants to hide.
fn app_name(name: &str, detector: &Detector) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    if name.trim().is_empty() {
        "An app without a name".into()
    } else if detector.find(&name).is_empty() {
        name
    } else {
        "An app whose name is private".into()
    }
}
