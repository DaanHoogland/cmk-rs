//! Terminal bits: spinner, prompt, colours, debug logging and reading answers from the user.

use std::io::{self, BufRead, IsTerminal, Write};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use indicatif::{ProgressBar, ProgressStyle};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::reload;
use tracing_subscriber::util::SubscriberInitExt;

const NAME: &str = "Apache CloudStack 🐵 CloudMonkey";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn name() -> String {
    format!("{NAME} (Rust)")
}

pub fn print_header() {
    println!("{} {VERSION}", name());
    println!("Report issues: https://github.com/apache/cloudstack-cloudmonkey/issues");
    println!();
}

// ---- debug logging -----------------------------------------------------------------------------

type FilterHandle = reload::Handle<EnvFilter, tracing_subscriber::Registry>;
static FILTER: OnceLock<FilterHandle> = OnceLock::new();

const QUIET: &str = "warn";
const DEBUG: &str = "cmk=debug,cloudstack_rs=debug,warn";

/// Sends `tracing` output (ours and cloudstack-rs's) to stderr. `-d` / `set debug` raise the level.
pub fn init_logging(debug: bool) {
    let (filter, handle) = reload::Layer::new(EnvFilter::new(if debug { DEBUG } else { QUIET }));
    let fmt = tracing_subscriber::fmt::layer()
        .with_writer(io::stderr)
        .without_time()
        .with_target(false);
    if tracing_subscriber::registry().with(filter).with(fmt).try_init().is_ok() {
        let _ = FILTER.set(handle);
    }
}

pub fn set_debug(on: bool) {
    if let Some(h) = FILTER.get() {
        let _ = h.modify(|f| *f = EnvFilter::new(if on { DEBUG } else { QUIET }));
    }
}

// ---- spinner -----------------------------------------------------------------------------------

static SPINNER: Mutex<Option<ProgressBar>> = Mutex::new(None);

/// A spinner on stderr while something slow runs; only in the interactive shell.
pub struct Spinner(Option<ProgressBar>);

impl Spinner {
    pub fn start(enabled: bool, message: &str) -> Self {
        if !enabled || !io::stderr().is_terminal() {
            return Spinner(None);
        }
        let frames: &[&str] = if cfg!(windows) {
            &["|", "/", "-", "\\", ""]
        } else {
            &["⣷ 😸", "⣯ 😹", "⣟ 😺", "⡿ 😻", "⢿ 😼", "⣻ 😽", "⣽ 😾", "⣾ 😻", ""]
        };
        let pb = ProgressBar::new_spinner();
        pb.set_style(
            ProgressStyle::with_template("{spinner} {msg}")
                .unwrap()
                .tick_strings(frames),
        );
        pb.set_message(message.to_owned());
        pb.enable_steady_tick(Duration::from_millis(200));
        *SPINNER.lock().unwrap() = Some(pb.clone());
        Spinner(Some(pb))
    }
}

impl Drop for Spinner {
    fn drop(&mut self) {
        if let Some(pb) = self.0.take() {
            pb.finish_and_clear();
            SPINNER.lock().unwrap().take();
        }
    }
}

/// Runs `f` with any active spinner hidden, e.g. to ask for input.
pub fn suspend<R>(f: impl FnOnce() -> R) -> R {
    let pb = SPINNER.lock().unwrap().clone();
    match pb {
        Some(pb) => pb.suspend(f),
        None => f(),
    }
}

/// Asks a question on the terminal and returns the trimmed answer.
pub fn ask(question: &str) -> io::Result<String> {
    suspend(|| {
        eprint!("{question}");
        io::stderr().flush()?;
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        Ok(line.trim().to_owned())
    })
}

pub fn interactive() -> bool {
    io::stdin().is_terminal()
}

// ---- prompt & colours --------------------------------------------------------------------------

const EMOJIS: &str = "🐶 🐹 🐰 🐻 🐼 🐨 🐯 🦁 🐷 🐙 🙈 🙉 🙊 🐒 🐔 🐧 🐦 🐤 🐣 🐥 🐺 🐗 🐴 🦄 🐝 🐛 🐌 🐞 🐜 🕷 🦂 🦀 🐍 🐢 🐠 🐟 🐡 🐬 🐳 🐋 🐅 🐃 🐂 🐄 🐘 🐐 🐑 🐎 🐖 🐀 🐓 🦃 🕊 🐕 🐩 🐈 🐇 🐿 🐲 🌵 🦍 🦊 🦌 🦏 🦇 🦅 🦆 🦉 🦈 🦐 🦑 🦋 🌴 🍀 🍂 🍁 🍄 🌍 ⛅️";

pub fn prompt(profile: &str, fips: bool, prompt: &str) -> String {
    let symbol = if cfg!(windows) {
        "cmk".to_owned()
    } else if prompt == "random" {
        let emojis: Vec<&str> = EMOJIS.split(' ').collect();
        emojis[rand::random_range(0..emojis.len())].to_owned()
    } else {
        prompt.to_owned()
    };
    format!("({profile}{}) {symbol} > ", if fips { "-fips" } else { "" })
}

/// ANSI colour, only when stdout is a terminal.
pub fn paint(code: &str, text: &str) -> String {
    if io::stdout().is_terminal() {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_owned()
    }
}
