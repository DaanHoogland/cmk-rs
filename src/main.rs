//! cmk: CloudMonkey, the Apache CloudStack command line interface, on top of cloudstack-rs.
//!
//! `cmk list zones` runs one API and exits; `cmk` alone starts the interactive shell.

mod app;
mod args;
mod completer;
mod config;
mod output;
mod ui;
mod upload;

use std::cell::RefCell;
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;

use anyhow::{Result, bail};
use clap::Parser;
use rustyline::error::ReadlineError;
use rustyline::{CompletionType, Editor};

use app::{App, Flow};
use completer::CmkHelper;
use config::{Config, CredentialMode, OUTPUT_FORMATS};

/// Flags as in Go CloudMonkey; each can also come from its environment variable.
#[derive(Parser, Debug)]
#[command(
    name = "cmk",
    disable_help_flag = true,
    disable_version_flag = true,
    args_override_self = true
)]
struct Cli {
    /// API response output format
    #[arg(short = 'o', long = "output", env = "CMK_OUTPUT")]
    output: Option<String>,
    #[arg(short = 'v', long = "version")]
    version: bool,
    #[arg(short = 'd', long = "debug", env = "CMK_DEBUG", value_parser = clap::builder::BoolishValueParser::new())]
    debug: bool,
    #[arg(short = 'p', long = "profile", env = "CMK_PROFILE")]
    profile: Option<String>,
    #[arg(short = 'c', long = "config", env = "CMK_CONFIG")]
    config: Option<PathBuf>,
    #[arg(short = 'u', long = "url", env = "CMK_URL")]
    url: Option<String>,
    #[arg(short = 'k', long = "apikey", env = "CMK_API_KEY")]
    api_key: Option<String>,
    #[arg(short = 's', long = "secretkey", env = "CMK_SECRET_KEY")]
    secret_key: Option<String>,
    #[arg(short = 'h', long = "help")]
    help: bool,
    /// A command or API with its arguments; none starts the shell.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    args: Vec<String>,
}

fn main() -> ExitCode {
    // Die quietly on a closed pipe (`cmk list zones | head`) like other command line tools,
    // instead of panicking in println!.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            let _ = e.print();
            app::print_usage();
            return ExitCode::from(2);
        }
    };
    if cli.help {
        app::print_usage();
        return ExitCode::SUCCESS;
    }
    if cli.version {
        println!("{} {}", ui::name(), ui::VERSION);
        return ExitCode::SUCCESS;
    }
    ui::init_logging(cli.debug);
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("🙈 Error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    let mut config = Config::load(cli.config.as_deref())?;
    if let Some(output) = cli.output.filter(|o| !o.is_empty()) {
        if !OUTPUT_FORMATS.contains(&output.as_str()) {
            bail!(
                "invalid value set for output format. Supported values: {}",
                OUTPUT_FORMATS.join(",")
            );
        }
        config.overrides.output = Some(output);
    }
    // The profile first: `-u`, `-k` and `-s` apply on top of it.
    if let Some(profile) = cli.profile.filter(|p| !p.is_empty()) {
        config.load_profile(&profile)?;
    }
    config.overrides.url = cli.url.filter(|u| !u.is_empty());
    config.overrides.apikey = cli.api_key.filter(|k| !k.is_empty());
    config.overrides.secretkey = cli.secret_key.filter(|s| !s.is_empty());
    // Set by the shell for the `cmk` of a `|` pipeline.
    if let Ok(mode) = std::env::var(CredentialMode::ENV) {
        config.overrides.credentials = CredentialMode::from_env(&mode);
    }
    tracing::debug!(args = ?std::env::args().collect::<Vec<_>>(), "command line");

    let runtime = tokio::runtime::Runtime::new()?;
    if !cli.args.is_empty() {
        let mut app = App::new(config, false);
        runtime.block_on(app.exec(&cli.args))?;
        return Ok(());
    }
    shell(App::new(config, true), runtime)
}

fn shell(app: App, runtime: tokio::runtime::Runtime) -> Result<()> {
    let history = app.config.history_file.clone();
    let no_cache = app.catalog().is_none();
    let app = Rc::new(RefCell::new(app));

    let rl_config = rustyline::Config::builder()
        .completion_type(CompletionType::List)
        .history_ignore_dups(true)?
        .max_history_size(10_000)?
        .build();
    let mut editor: Editor<CmkHelper, rustyline::history::DefaultHistory> = Editor::with_config(rl_config)?;
    editor.set_helper(Some(CmkHelper {
        app: app.clone(),
        runtime: runtime.handle().clone(),
    }));
    let _ = editor.load_history(&history);

    ui::print_header();
    if no_cache {
        println!("No API cache for this profile yet: run 'sync' to discover APIs (or just run one).\n");
    }
    loop {
        let prompt = app.borrow().prompt();
        let line = match editor.readline(&prompt) {
            Ok(line) => line,
            Err(ReadlineError::Interrupted) => continue,
            Err(ReadlineError::Eof) => break,
            Err(e) => return Err(e.into()),
        };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let _ = editor.add_history_entry(line);
        // The completer borrows `app` only inside `readline`, never while a command runs.
        #[allow(clippy::await_holding_refcell_ref)]
        let result = runtime.block_on(async { app.borrow_mut().exec_line(line).await });
        match result {
            Ok(Flow::Exit) => break,
            Ok(Flow::Continue) => {}
            Err(e) => println!("🙈 Error: {e:#}"),
        }
    }
    if editor.save_history(&history).is_ok() {
        config::set_private(&history);
    }
    Ok(())
}
