//! The commands (`set`, `sync`, `help`, ...) and running APIs.

use std::future::Future;
use std::io::{self, Write};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use cloudstack_rs::{
    ApiCatalog, ApiInfo, Client, DEFAULT_PAGE_SIZE, Discovery, Error, HttpMethod, ParamProblem, ParamValue, Params,
    Validation,
};
use serde_json::Value;

use crate::args::{self, is_upload_api};
use crate::config::{Config, CredentialMode, OUTPUT_FORMATS, ProfileSummary, SIGNATURE_ALGORITHMS};
use crate::output;
use crate::ui::{self, Spinner};

/// Built-in commands and their help, in the order `cmk -h` lists them.
pub const COMMANDS: &[(&str, &str)] = &[
    ("api", "Runs a provided API"),
    ("exit", "Exits"),
    ("help", "Help"),
    ("set", "Configures options for cmk"),
    ("shell", "Runs a local shell command (or prefix with '!')"),
    ("show", "Shows local cmk settings, such as the configured profiles"),
    ("switch", "Switches profile"),
    ("sync", "Discovers and updates APIs"),
    ("version", "Version info"),
];

/// `set` options and the values offered for them (empty: anything goes).
pub fn set_options() -> Vec<(&'static str, Vec<&'static str>)> {
    let bools = || vec!["true", "false"];
    vec![
        ("apikey", vec![]),
        ("asyncblock", bools()),
        ("autocomplete", bools()),
        ("debug", bools()),
        ("domain", vec![]),
        ("output", OUTPUT_FORMATS.to_vec()),
        ("password", vec![]),
        ("postrequest", bools()),
        ("profile", vec![]),
        ("prompt", vec!["🐵", "🐱", "random"]),
        ("secretkey", vec![]),
        ("signaturealgorithm", SIGNATURE_ALGORITHMS.to_vec()),
        ("timeout", vec!["600", "1800", "3600"]),
        ("url", vec![]),
        ("username", vec![]),
        ("verifycert", bools()),
    ]
}

pub fn print_usage() {
    let mut commands = String::new();
    for (name, help) in COMMANDS {
        commands.push_str(&format!("  {name:<8}  {help}\n"));
    }
    print!(
        "usage: cmk [flags] [commands|apis] [-h]

CloudMonkey (cmk) 🐵 is a command line interface for Apache CloudStack.

Allowed flags:
  -h        Show this help message or API doc when specified after an API
  -v        Print version
  -o        API response output format: json, text, table, column, csv (env: CMK_OUTPUT)
  -p        Server profile (env: CMK_PROFILE)
  -d        Enable debug mode (env: CMK_DEBUG)
  -c        Different config file path (env: CMK_CONFIG)
  -u        CloudStack's API endpoint URL (env: CMK_URL)
  -s        CloudStack user's secret key (env: CMK_SECRET_KEY)
  -k        CloudStack user's API key (env: CMK_API_KEY)

CLI flags take precedence over their environment variables.

Default commands:
{commands}
"
    );
}

/// What the shell should do after a command.
#[derive(Debug, PartialEq, Eq)]
pub enum Flow {
    Continue,
    Exit,
}

pub struct App {
    pub config: Config,
    /// Running the interactive shell (enables spinners, prompts and Ctrl-C handling).
    pub shell: bool,
    catalog: Option<Arc<ApiCatalog>>,
    client: Option<Client>,
    /// The profile's API keys were rejected: log in with its username and password instead.
    password_login: bool,
}

impl App {
    pub fn new(config: Config, shell: bool) -> Self {
        let mut app = App {
            config,
            shell,
            catalog: None,
            client: None,
            password_login: false,
        };
        app.load_catalog();
        app
    }

    /// Reads the active profile's API cache, if there is one.
    fn load_catalog(&mut self) {
        let path = self.config.cache_file();
        self.reset_client();
        self.catalog = match std::fs::read_to_string(&path) {
            Ok(json) => match ApiCatalog::from_list_apis_json(&json) {
                Ok(c) if !c.is_empty() => Some(Arc::new(c)),
                Ok(_) => None,
                Err(e) => {
                    eprintln!(
                        "Ignoring unreadable API cache {}: {e}. Please run 'sync'.",
                        path.display()
                    );
                    None
                }
            },
            Err(_) => None,
        };
        tracing::debug!(path = %path.display(), apis = self.catalog.as_ref().map(|c| c.len()), "API cache");
    }

    pub fn catalog(&self) -> Option<Arc<ApiCatalog>> {
        self.catalog.clone()
    }

    pub fn prompt(&self) -> String {
        let fips = self.config.profile().signaturealgorithm == "HmacSHA512";
        ui::prompt(&self.config.core.profile, fips, &self.config.core.prompt)
    }

    /// The API client for the active profile, built on first use.
    pub fn client(&mut self) -> Result<Client> {
        if let Some(c) = &self.client {
            return Ok(c.clone());
        }
        let client = self.build_client(self.catalog.as_deref().cloned())?;
        self.client = Some(client.clone());
        Ok(client)
    }

    /// Forgets the client and any switch to password login, when the profile or its credentials
    /// change.
    fn reset_client(&mut self) {
        self.client = None;
        self.password_login = false;
    }

    /// After `error`, whether to try again with the profile's username and password: the
    /// profile's own keys (not ones from `-k`/`-s`) were rejected, and it has a password to log
    /// in with. Switches the session to password login if so, as Go CloudMonkey does.
    fn fall_back_to_password(&mut self, error: &Error) -> bool {
        let p = self.config.profile();
        let possible = error.is_auth_failure()
            && !self.password_login
            && !self.config.overrides.credentials_supplied()
            && !p.apikey.is_empty()
            && !p.secretkey.is_empty()
            && !p.username.is_empty()
            && !p.password.is_empty();
        if possible {
            tracing::debug!(%error, "API keys rejected, falling back to username/password login");
            self.client = None;
            self.password_login = true;
        }
        possible
    }

    fn build_client(&self, catalog: Option<ApiCatalog>) -> Result<Client> {
        let p = self.config.profile();
        let core = &self.config.core;
        let mut b = Client::builder(&p.url);
        if self.config.overrides.credentials_supplied() && (p.apikey.is_empty() || p.secretkey.is_empty()) {
            bail!("both apikey and secretkey must be provided when authenticating with keys");
        }
        if !self.password_login && !p.apikey.is_empty() && !p.secretkey.is_empty() {
            b = b.api_key(&p.apikey, &p.secretkey);
        } else if !p.username.is_empty() && !p.password.is_empty() {
            b = b.password(
                &p.username,
                &p.password,
                Some(p.domain.clone()).filter(|d| !d.is_empty()),
            );
        } else {
            bail!("please provide either apikey/secretkey or username/password to make an API call");
        }
        let timeout = Duration::from_secs(core.timeout.max(1));
        b = b
            .signature_algorithm(p.signature_algorithm())
            .http_method(if core.postrequest {
                HttpMethod::Post
            } else {
                HttpMethod::Auto
            })
            .timeout(timeout)
            .async_timeout(timeout)
            .accept_invalid_certs(!core.verifycert)
            .user_agent(format!("cmk-rs/{}", ui::VERSION))
            // Names are resolved and parameters checked here, against the profile's cache.
            .discovery(Discovery::Disabled)
            .validation(Validation::Off);
        if ui::interactive() {
            b = b.two_factor_provider(|| async {
                tokio::task::spawn_blocking(|| ui::ask("Enter 2FA code: "))
                    .await
                    .map_err(|e| cloudstack_rs::Error::Config(e.to_string()))?
                    .map_err(cloudstack_rs::Error::Io)
            });
        }
        if let Some(c) = catalog {
            b = b.catalog(c);
        }
        Ok(b.build()?)
    }

    /// Runs `f`; in the shell, Ctrl-C abandons it.
    async fn interruptible<T>(&self, f: impl Future<Output = T>) -> Result<T> {
        if !self.shell {
            return Ok(f.await);
        }
        tokio::select! {
            r = f => Ok(r),
            _ = tokio::signal::ctrl_c() => bail!("interrupted"),
        }
    }

    // ---- dispatch ------------------------------------------------------------------------------

    /// Runs one shell line.
    pub async fn exec_line(&mut self, line: &str) -> Result<Flow> {
        tracing::debug!(line, "exec");
        // `!cmd` and `shell cmd` hand the raw rest of the line to the system shell, so quoting,
        // globs, pipes and redirections work as they would there.
        if let Some(command) = shell_command(line) {
            // A bare `!` does nothing; a bare `shell` asks for a command.
            if !(command.is_empty() && line.trim() == "!") {
                self.run_shell(command).await?;
            }
            return Ok(Flow::Continue);
        }
        let words = shlex::split(line).context("invalid quoting")?;
        if !cfg!(windows) && words.iter().any(|w| w == "|") {
            self.exec_piped(line)?;
            return Ok(Flow::Continue);
        }
        self.exec(&words).await
    }

    /// `list zones | jq ...`: hand the whole line to bash, with cmk itself on the left.
    /// The session's profile and overrides go along as they are now, not as they were given at
    /// start-up: `-u`/`-k`/`-s`/`-o` through the environment (keeping keys off the command
    /// line), so ones dropped since (by `switch profile`, `set apikey`, ...) stay dropped.
    fn exec_piped(&self, line: &str) -> Result<()> {
        let exe = std::env::current_exe()?.display().to_string();
        let mut argv: Vec<String> = vec![exe];
        argv.extend(without_session_flags(std::env::args().skip(1)));
        argv.extend(["-p".to_owned(), self.config.core.profile.clone()]);
        let head = shlex::try_join(argv.iter().map(String::as_str))?;
        let mut command = std::process::Command::new("bash");
        command
            .arg("-c")
            .arg(format!("{head} {line}"))
            .env_remove("CMK_PROFILE");
        let o = &self.config.overrides;
        for (var, value) in [
            ("CMK_URL", &o.url),
            ("CMK_API_KEY", &o.apikey),
            ("CMK_SECRET_KEY", &o.secretkey),
            ("CMK_OUTPUT", &o.output),
        ] {
            match value {
                Some(v) => command.env(var, v),
                None => command.env_remove(var),
            };
        }
        match o.credentials.as_env() {
            Some(mode) => command.env(CredentialMode::ENV, mode),
            None => command.env_remove(CredentialMode::ENV),
        };
        let status = command.status().context("failed to run bash")?;
        if !status.success() {
            bail!("pipeline exited with {status}");
        }
        Ok(())
    }

    /// Runs a command or an API given as words.
    pub async fn exec(&mut self, words: &[String]) -> Result<Flow> {
        let Some(first) = words.first() else {
            return Ok(Flow::Continue);
        };
        let rest = &words[1..];
        match first.as_str() {
            "exit" | "quit" => return Ok(Flow::Exit),
            "help" => self.help(rest).await?,
            "set" => self.set(rest)?,
            "switch" => self.switch(rest)?,
            "show" => self.show(rest)?,
            "version" => println!("{} {}", ui::name(), ui::VERSION),
            "shell" => self.run_shell(&rest.join(" ")).await?,
            // `sync` with arguments is an API (e.g. `sync storagepool`).
            "sync" if rest.is_empty() => {
                let n = self.sync().await?;
                println!("Discovered {n} APIs");
            }
            "api" => self.run_api(rest).await?,
            _ => self.run_api(words).await?,
        }
        Ok(Flow::Continue)
    }

    // ---- APIs ----------------------------------------------------------------------------------

    /// Fetches the API list (`listApis`) and stores it as the profile's cache.
    pub async fn sync(&mut self) -> Result<usize> {
        let resp = {
            let _spinner = Spinner::start(self.shell, "discovering APIs, please wait...");
            loop {
                // A client without the old catalog, which might not know this account's listApis.
                let client = self.build_client(None)?;
                match self.interruptible(client.request("listApis").send()).await? {
                    Err(e) if self.fall_back_to_password(&e) => continue,
                    result => break result?,
                }
            }
        };
        let catalog = ApiCatalog::from_list_apis(resp.value())?;
        if catalog.is_empty() {
            bail!("empty API list received, sync failed. Existing API cache is kept.");
        }
        self.config.write_cache(&serde_json::to_vec(resp.value())?)?;
        let n = catalog.len();
        self.catalog = Some(Arc::new(catalog));
        self.client = None;
        Ok(n)
    }

    /// The catalog, discovering it when the profile has no cache yet.
    async fn ensure_catalog(&mut self) -> Result<Arc<ApiCatalog>> {
        if let Some(c) = &self.catalog {
            return Ok(c.clone());
        }
        eprintln!(
            "No API cache for profile '{}' yet, discovering APIs...",
            self.config.core.profile
        );
        let n = self
            .sync()
            .await
            .context("API discovery failed; check the profile and run 'sync'")?;
        eprintln!("Discovered {n} APIs");
        Ok(self.catalog.clone().expect("sync sets the catalog"))
    }

    /// Finds the API named by the first one or two words; returns it and the remaining words.
    fn find_api<'a>(catalog: &ApiCatalog, words: &'a [String]) -> Result<(ApiInfo, &'a [String])> {
        if let Some(api) = catalog.get(&words[0]) {
            return Ok((api.clone(), &words[1..]));
        }
        if words.len() > 1 {
            if let Some(api) = catalog.get(&format!("{}{}", words[0], words[1])) {
                return Ok((api.clone(), &words[2..]));
            }
            return Err(catalog.resolve(&words[..2].join(" ")).unwrap_err().into());
        }
        Err(catalog.resolve(&words[0]).unwrap_err().into())
    }

    async fn run_api(&mut self, words: &[String]) -> Result<()> {
        if words.is_empty() {
            bail!("please provide an API to execute");
        }
        let catalog = self.ensure_catalog().await?;
        let (api, rest) = Self::find_api(&catalog, words)?;
        if rest.iter().any(|w| w == "-h") {
            print_api_help(&api);
            return Ok(());
        }
        let upload = is_upload_api(&api.name);
        let parsed = args::parse(rest, upload)?;
        for word in &parsed.ignored {
            eprintln!("Ignoring `{word}`: arguments are name=value");
        }

        let problems = api.validate(&parsed.params);
        let missing: Vec<&str> = problems
            .iter()
            .filter_map(|p| match p {
                ParamProblem::Missing { name } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        if !missing.is_empty() {
            bail!("missing required parameters: {}", missing.join(", "));
        }
        for p in &problems {
            eprintln!("Warning: {p}");
        }

        if parsed.all_pages && api.param(args::PAGE).is_none() {
            bail!("page=all: {} has no page parameter", api.name);
        }

        tracing::debug!(api = %api.name, params = %redacted(&parsed.params), "request");
        let wait = self.config.core.asyncblock;
        let result = {
            let _spinner = if parsed.all_pages {
                Spinner::start(self.shell, "fetching all pages")
            } else {
                Spinner::start(self.shell && api.is_async && wait, "polling for async API result")
            };
            loop {
                let client = self.client()?;
                let attempt = if parsed.all_pages {
                    self.interruptible(fetch_all_pages(&client, &api.name, parsed.params.clone()))
                        .await?
                } else {
                    let mut request = client.request(&api.name).params(parsed.params.clone());
                    if api.is_async && !wait {
                        request = request.no_wait();
                    }
                    self.interruptible(request.send()).await?.map(|r| r.into_value())
                };
                // A rejected signature means the server did not run the API: sending it again
                // with a session is safe.
                match attempt {
                    Err(e) if self.fall_back_to_password(&e) => continue,
                    result => break result,
                }
            }
        };

        let format = self.config.output().to_owned();
        let mut stdout = io::stdout().lock();
        match result {
            Ok(value) => {
                tracing::debug!(response = %value, "response");
                let Value::Object(map) = value else {
                    writeln!(stdout, "{value}")?;
                    return Ok(());
                };
                if !map.is_empty() {
                    output::print(&mut stdout, &format, &map, &parsed.filter, &parsed.exclude)?;
                }
                drop(stdout);
                if upload {
                    self.upload(&map, parsed.files).await?;
                }
                Ok(())
            }
            Err(Error::JobFailed { job_id, error, result }) => {
                if let Value::Object(map) = &result {
                    output::print(&mut stdout, &format, map, &[], &[])?;
                }
                bail!("async API failed for job {job_id}: {error}")
            }
            Err(e) => Err(e.into()),
        }
    }

    async fn upload(
        &self,
        response: &serde_json::Map<String, Value>,
        files: Option<Vec<std::path::PathBuf>>,
    ) -> Result<()> {
        let files = match files {
            Some(f) => f,
            None if self.shell => {
                let answer = tokio::task::spawn_blocking(|| {
                    ui::ask("Enter path of the file(s) to upload (comma-separated), leave empty to skip: ")
                })
                .await??;
                if answer.is_empty() {
                    return Ok(());
                }
                args::file_list(&answer)?
            }
            None => return Ok(()),
        };
        self.interruptible(crate::upload::upload_files(
            response,
            &files,
            self.config.core.verifycert,
        ))
        .await?
    }

    // ---- built-in commands ---------------------------------------------------------------------

    async fn help(&mut self, words: &[String]) -> Result<()> {
        if words.is_empty() || words[0] == "-h" {
            print_usage();
            return Ok(());
        }
        let catalog = self.ensure_catalog().await?;
        let (api, _) = Self::find_api(&catalog, words)?;
        print_api_help(&api);
        Ok(())
    }

    /// Runs `command` with the user's shell (`$SHELL -c`, else `sh -c`; `cmd /C` on Windows),
    /// on the terminal cmk itself uses.
    async fn run_shell(&self, command: &str) -> Result<()> {
        let command = command.trim();
        if command.is_empty() {
            bail!("please provide a shell command to execute");
        }
        if command == "-h" {
            println!("Usage: shell <command> or !<command>");
            return Ok(());
        }
        let mut cmd = if cfg!(windows) {
            let mut c = std::process::Command::new("cmd");
            c.arg("/C");
            c
        } else {
            let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty());
            let mut c = std::process::Command::new(shell.as_deref().unwrap_or("sh"));
            c.arg("-c");
            c
        };
        let mut child = cmd.arg(command).spawn().context("failed to start the shell")?;
        let wait = tokio::task::spawn_blocking(move || child.wait());
        tokio::pin!(wait);
        let status = loop {
            tokio::select! {
                r = &mut wait => break r??,
                // Ctrl-C is the command's to handle; in the shell, cmk keeps running and waits.
                _ = tokio::signal::ctrl_c(), if self.shell => {}
            }
        };
        if !status.success() {
            bail!("shell command exited with {status}");
        }
        Ok(())
    }

    fn set(&mut self, words: &[String]) -> Result<()> {
        let options = set_options();
        if words.is_empty() {
            let names: Vec<&str> = options.iter().map(|(n, _)| *n).collect();
            println!("Please provide one of the sub-commands: {}", names.join(", "));
            return Ok(());
        }
        if words.last().is_some_and(|w| w == "-h") {
            println!("Usage: set <subcommand> <option>. Press tab-tab to see available subcommands and options.");
            return Ok(());
        }
        let key = if words[0] == "display" {
            "output"
        } else {
            words[0].as_str()
        };
        let value = words[1..].join(" ").trim().to_owned();
        let Some((_, valid)) = options.iter().find(|(n, _)| *n == key) else {
            bail!("invalid option provided: {key}");
        };
        if !valid.is_empty() && !matches!(key, "timeout" | "signaturealgorithm") && !valid.contains(&value.as_str()) {
            bail!("Invalid value set for {key}. Supported values: {}", valid.join(", "));
        }
        if key == "debug" {
            ui::set_debug(value == "true" || value == "on");
            return Ok(());
        }
        self.config.set(key, &value)?;
        self.reset_client();
        if key == "profile" {
            self.load_catalog();
            if self.shell {
                self.print_profile();
            }
        }
        Ok(())
    }

    fn switch(&mut self, words: &[String]) -> Result<()> {
        if words.is_empty() {
            println!("Please provide one of the sub-commands: profile");
            return Ok(());
        }
        if words.last().is_some_and(|w| w == "-h") {
            println!(
                "Usage: switch <subcommand> <option>. Press tab-tab to see available subcommands and options. \
                 Run \"switch profile\" without a name to list the configured profiles."
            );
            return Ok(());
        }
        if words[0] != "profile" {
            bail!("Invalid value for switch. Supported values: profile");
        }
        let name = words[1..].join(" ").trim().to_owned();
        if name.is_empty() {
            return self.print_profiles();
        }
        self.config.load_profile(&name)?;
        self.load_catalog();
        if self.shell {
            self.print_profile();
        }
        Ok(())
    }

    fn show(&self, words: &[String]) -> Result<()> {
        if words.is_empty() || words.last().is_some_and(|w| w == "-h") {
            println!(
                "Usage: show <subcommand>. Supported sub-commands: {}",
                SHOW_SUBCOMMANDS.join(", ")
            );
            return Ok(());
        }
        match words[0].as_str() {
            "profiles" => self.print_profiles(),
            other => bail!(
                "Invalid sub-command for show: {other}. Supported sub-commands: {}",
                SHOW_SUBCOMMANDS.join(", ")
            ),
        }
    }

    /// The configured profiles, in the configured output format.
    fn print_profiles(&self) -> Result<()> {
        let response = profiles_response(&self.config.list_profiles()?);
        output::print(&mut io::stdout().lock(), self.config.output(), &response, &[], &[])?;
        Ok(())
    }

    fn print_profile(&self) {
        let p = self.config.profile();
        println!("Loaded server profile: {}", self.config.core.profile);
        println!("Url:         {}", p.url);
        println!("Username:    {}", p.username);
        println!("Domain:      {}", p.domain);
        println!("API Key:     {}", p.apikey);
        println!("Total APIs:  {}", self.catalog.as_ref().map_or(0, |c| c.len()));
        println!();
    }
}

/// `show` sub-commands.
pub const SHOW_SUBCOMMANDS: &[&str] = &["profiles"];

/// The profiles as an API-like response, so every output format can print them.
fn profiles_response(profiles: &[ProfileSummary]) -> serde_json::Map<String, Value> {
    let rows: Vec<Value> = profiles
        .iter()
        .map(|p| serde_json::json!({"name": p.name, "url": p.url, "active": p.active}))
        .collect();
    let mut response = serde_json::Map::new();
    response.insert("count".into(), rows.len().into());
    response.insert("profile".into(), rows.into());
    response
}

pub fn print_api_help(api: &ApiInfo) {
    println!("{}: {}", ui::paint("34", &api.name), api.description);
    if api.is_async {
        println!("This API is {}.", ui::paint("35", "asynchronous"));
    }
    let required: Vec<&str> = api.required_params().map(|p| p.name.as_str()).collect();
    if !required.is_empty() {
        println!("Required params: {}", required.join(", "));
    }
    if api.params.is_empty() {
        return;
    }
    println!("{:<24} {:<8} Description", "API Params", "Type");
    println!("{:<24} {:<8} ===========", "==========", "====");
    let mut params: Vec<_> = api.params.iter().collect();
    params.sort_by(|a, b| a.name.cmp(&b.name));
    for p in params {
        let lines = wrap(&p.description, 60);
        println!(
            "{} {} {}",
            ui::paint("36", &format!("{:<24}", p.name)),
            ui::paint("32", &format!("{:<8}", p.kind.as_str())),
            lines.first().map_or("", String::as_str)
        );
        for line in lines.iter().skip(1) {
            println!("{:34}{line}", "");
        }
    }
}

/// Every page of a list API, as one response: `count` and all items under the usual key.
/// Pages hold `pagesize` items (when given) or [`DEFAULT_PAGE_SIZE`]; fetching stops when
/// `count` items arrived or a page comes back empty.
async fn fetch_all_pages(client: &Client, api: &str, params: Params) -> cloudstack_rs::Result<Value> {
    let page_size = match params.get("pagesize") {
        Some(ParamValue::Value(v)) => v.trim().parse().unwrap_or(DEFAULT_PAGE_SIZE),
        _ => DEFAULT_PAGE_SIZE,
    };
    let mut key = None;
    let mut items = Vec::new();
    for page in 1u32.. {
        let response = client
            .request(api)
            .params(params.clone())
            .param("page", page)
            .param("pagesize", page_size)
            .send()
            .await?;
        let total = response.count();
        if key.is_none() {
            key = response.items_key().map(str::to_owned);
        }
        let got = response.into_items();
        tracing::debug!(page, items = got.len(), ?total, "fetched page");
        let done = got.is_empty()
            || match total {
                Some(total) => (items.len() + got.len()) as u64 >= total,
                // Without a count, a short page is the last one.
                None => got.len() < page_size as usize,
            };
        items.extend(got);
        if done {
            break;
        }
    }
    let mut response = serde_json::Map::new();
    if let Some(key) = key {
        response.insert("count".into(), items.len().into());
        response.insert(key, items.into());
    }
    Ok(Value::Object(response))
}

/// Command-line arguments without `-p`, `-u`, `-k`, `-s` and `-o` (in any of their spellings)
/// and their values.
fn without_session_flags(args: impl IntoIterator<Item = String>) -> Vec<String> {
    const SHORT: &[&str] = &["-p", "-u", "-k", "-s", "-o"];
    const LONG: &[&str] = &["--profile", "--url", "--apikey", "--secretkey", "--output"];
    let mut out = Vec::new();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if SHORT.contains(&arg.as_str()) || LONG.contains(&arg.as_str()) {
            args.next();
        } else if !(SHORT.iter().any(|f| arg.starts_with(f))
            || LONG
                .iter()
                .any(|f| arg.strip_prefix(f).is_some_and(|rest| rest.starts_with('='))))
        {
            out.push(arg);
        }
    }
    out
}

/// The command of a `!cmd` or `shell cmd` line, as typed.
fn shell_command(line: &str) -> Option<&str> {
    let line = line.trim();
    if let Some(rest) = line.strip_prefix('!') {
        return Some(rest.trim());
    }
    let rest = line.strip_prefix("shell")?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim())
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in text.split_whitespace() {
        let line = lines.last_mut().unwrap();
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
            lines.push(word.to_owned());
        } else {
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
    }
    lines
}

/// Parameters for debug output, with secrets masked.
fn redacted(params: &cloudstack_rs::Params) -> String {
    const SENSITIVE: &[&str] = &["password", "secret", "privatekey", "userdata", "certificate", "key"];
    params
        .iter()
        .map(|(k, v)| {
            let lk = k.to_ascii_lowercase();
            let shown = if SENSITIVE.iter().any(|s| lk.contains(s)) {
                "***".to_owned()
            } else {
                match v {
                    ParamValue::Value(s) => s.clone(),
                    ParamValue::List(l) => l.join(","),
                    ParamValue::Map(m) => format!("{m:?}"),
                }
            };
            format!("{k}={shown}")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_on_words() {
        assert_eq!(wrap("aaa bbb ccc", 7), vec!["aaa bbb", "ccc"]);
        assert_eq!(wrap("", 7), vec![""]);
    }

    #[test]
    fn recognises_shell_lines() {
        assert_eq!(shell_command("!ls -lR /etc"), Some("ls -lR /etc"));
        assert_eq!(shell_command("  ! echo 'a b' | wc -l "), Some("echo 'a b' | wc -l"));
        assert_eq!(shell_command("shell ls  *.rs"), Some("ls  *.rs"));
        assert_eq!(shell_command("shell"), Some(""));
        assert_eq!(shell_command("!"), Some(""));
        assert_eq!(shell_command("shellfish"), None);
        assert_eq!(shell_command("list zones"), None);
    }

    #[test]
    fn piped_commands_get_no_session_flags() {
        let args = [
            "-d",
            "-k",
            "KEY",
            "-sSECRET",
            "--url=http://x",
            "--output",
            "csv",
            "-p",
            "prod",
            "-c",
            "/tmp/cfg",
        ];
        assert_eq!(
            without_session_flags(args.iter().map(|a| a.to_string())),
            vec!["-d", "-c", "/tmp/cfg"]
        );
    }

    #[test]
    fn profiles_response_has_no_credentials() {
        let response = profiles_response(&[
            ProfileSummary {
                name: "localcloud".into(),
                url: "http://localhost:8080/client/api".into(),
                active: true,
            },
            ProfileSummary {
                name: "prod".into(),
                url: "https://cloud.example.com/client/api".into(),
                active: false,
            },
        ]);
        assert_eq!(
            Value::Object(response),
            serde_json::json!({
                "count": 2,
                "profile": [
                    {"name": "localcloud", "url": "http://localhost:8080/client/api", "active": true},
                    {"name": "prod", "url": "https://cloud.example.com/client/api", "active": false},
                ]
            })
        );
        assert_eq!(
            Value::Object(profiles_response(&[])),
            serde_json::json!({"count": 0, "profile": []})
        );
    }

    #[test]
    fn redacts_secrets() {
        let p = cloudstack_rs::Params::new()
            .with("name", "x")
            .with("password", "hunter2");
        assert_eq!(redacted(&p), "name=x password=***");
    }
}
