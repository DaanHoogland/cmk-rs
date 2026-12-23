//! `~/.cmk/config`: the core options, the server profiles and their API caches.
//!
//! The file is the one Go CloudMonkey reads and writes, so both can share it. Core options sit
//! in the unnamed top section, each profile is a `[section]`, and API caches live in
//! `~/.cmk/profiles/<profile>.cache` as raw `listApis` responses.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use cloudstack_rs::SignatureAlgorithm;

pub const DEFAULT_URL: &str = "http://localhost:8080/client/api";

pub const OUTPUT_FORMATS: &[&str] = &["column", "csv", "json", "table", "text", "default"];
pub const SIGNATURE_ALGORITHMS: &[&str] = &["auto", "HmacSHA1", "HmacSHA512"];

/// Options in the top section of the config file.
#[derive(Debug, Clone, PartialEq)]
pub struct Core {
    pub prompt: String,
    pub asyncblock: bool,
    /// Seconds; bounds both a single HTTP request and waiting for an async job.
    pub timeout: u64,
    pub output: String,
    pub verifycert: bool,
    pub profile: String,
    pub autocomplete: bool,
    pub postrequest: bool,
}

impl Default for Core {
    fn default() -> Self {
        Self {
            prompt: "🐱".into(),
            asyncblock: true,
            timeout: 1800,
            output: "json".into(),
            verifycert: true,
            profile: "localcloud".into(),
            autocomplete: true,
            postrequest: true,
        }
    }
}

/// One `[profile]` section.
#[derive(Debug, Clone, PartialEq)]
pub struct Profile {
    pub url: String,
    pub username: String,
    pub password: String,
    pub domain: String,
    pub apikey: String,
    pub secretkey: String,
    pub signaturealgorithm: String,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            url: DEFAULT_URL.into(),
            username: "admin".into(),
            password: "password".into(),
            domain: "/".into(),
            apikey: String::new(),
            secretkey: String::new(),
            signaturealgorithm: "auto".into(),
        }
    }
}

impl Profile {
    fn from_section(s: &Section) -> Self {
        let d = Profile::default();
        let get = |k: &str, default: String| s.get(k).map(str::to_owned).unwrap_or(default);
        Profile {
            url: get("url", d.url),
            username: get("username", d.username),
            password: get("password", d.password),
            domain: get("domain", d.domain),
            apikey: get("apikey", d.apikey),
            secretkey: get("secretkey", d.secretkey),
            signaturealgorithm: normalize_signature_algorithm(s.get("signaturealgorithm").unwrap_or(""))
                .unwrap_or("auto")
                .to_owned(),
        }
    }

    fn write_to(&self, s: &mut Section) {
        s.set("url", &self.url);
        s.set("username", &self.username);
        s.set("password", &self.password);
        s.set("domain", &self.domain);
        s.set("apikey", &self.apikey);
        s.set("secretkey", &self.secretkey);
        s.set("signaturealgorithm", &self.signaturealgorithm);
    }

    pub fn signature_algorithm(&self) -> SignatureAlgorithm {
        match normalize_signature_algorithm(&self.signaturealgorithm) {
            Some("HmacSHA1") => SignatureAlgorithm::HmacSha1,
            Some("HmacSHA512") => SignatureAlgorithm::HmacSha512,
            _ => SignatureAlgorithm::Auto,
        }
    }
}

/// Which of the profile's stored credentials this session may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CredentialMode {
    /// The keys, falling back to username and password when the server rejects them.
    #[default]
    Any,
    /// Only the keys: `set apikey`/`set secretkey` chose them, so a mistyped key must not
    /// turn into a login as whoever the stored username is.
    Keys,
    /// Only username and password: `set username`/`set domain` chose another user, whom the
    /// stored keys do not belong to.
    Password,
}

impl CredentialMode {
    /// Carries the mode to the `cmk` of a shell pipeline.
    pub const ENV: &str = "CMK_SESSION_CREDENTIALS";

    pub fn as_env(self) -> Option<&'static str> {
        match self {
            CredentialMode::Any => None,
            CredentialMode::Keys => Some("keys"),
            CredentialMode::Password => Some("password"),
        }
    }

    pub fn from_env(value: &str) -> Self {
        match value {
            "keys" => CredentialMode::Keys,
            "password" => CredentialMode::Password,
            _ => CredentialMode::Any,
        }
    }
}

/// `-u`, `-k`, `-s` and `-o` apply to this run only and are never written to the file; so does
/// the credential mode set by changing credentials in the shell.
#[derive(Debug, Clone, Default)]
pub struct Overrides {
    pub url: Option<String>,
    pub apikey: Option<String>,
    pub secretkey: Option<String>,
    pub output: Option<String>,
    pub credentials: CredentialMode,
}

impl Overrides {
    /// `-k` or `-s` (or `CMK_API_KEY`/`CMK_SECRET_KEY`) was given: authenticate with exactly
    /// those keys, never with credentials stored in the profile.
    pub fn credentials_supplied(&self) -> bool {
        self.apikey.is_some() || self.secretkey.is_some()
    }

    /// Drops `-u`, `-k`, `-s` and the credential mode, when another profile is chosen.
    fn clear_connection(&mut self) {
        self.url = None;
        self.apikey = None;
        self.secretkey = None;
        self.credentials = CredentialMode::Any;
    }
}

/// A profile as `show profiles` lists it: no credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileSummary {
    pub name: String,
    pub url: String,
    pub active: bool,
}

pub struct Config {
    pub dir: PathBuf,
    pub file: PathBuf,
    pub history_file: PathBuf,
    pub core: Core,
    /// The active profile as stored in the file.
    pub stored_profile: Profile,
    pub overrides: Overrides,
    profiles: Vec<String>,
}

impl Config {
    /// Loads (and on first use creates) the config file. `file` replaces `~/.cmk/config`, and
    /// must exist; caches and history stay in `~/.cmk` either way, as with Go CloudMonkey.
    pub fn load(file: Option<&Path>) -> Result<Self> {
        let home = dirs::home_dir().context("cannot determine the home directory")?;
        let dir = home.join(".cmk");
        create_private_dir(&dir)?;
        let file = match file {
            Some(f) => {
                let f = std::path::absolute(f)?;
                if !f.is_file() {
                    bail!("config file '{}' doesn't exist", f.display());
                }
                f
            }
            None => dir.join("config"),
        };
        let mut cfg = Config {
            history_file: dir.join("history"),
            dir,
            file,
            core: Core::default(),
            stored_profile: Profile::default(),
            overrides: Overrides::default(),
            profiles: Vec::new(),
        };
        cfg.reload()?;
        Ok(cfg)
    }

    fn read_ini(&self) -> Result<Ini> {
        match fs::read_to_string(&self.file) {
            Ok(text) => Ok(Ini::parse(&text)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Ini::default()),
            Err(e) => Err(e).with_context(|| format!("failed to read config file {}", self.file.display())),
        }
    }

    /// Reads the file, fills in what is missing, and writes it back if that changed anything.
    fn reload(&mut self) -> Result<()> {
        let mut ini = self.read_ini()?;
        let before = ini.clone();
        self.core = core_from_section(ini.section_mut(""));
        write_core(&self.core, ini.section_mut(""));
        let profile = Profile::from_section(ini.section_mut(&self.core.profile));
        profile.write_to(ini.section_mut(&self.core.profile));
        for name in ini.profile_names() {
            let p = Profile::from_section(ini.section_mut(&name));
            ini.section_mut(&name).set("signaturealgorithm", &p.signaturealgorithm);
        }
        self.stored_profile = profile;
        self.profiles = ini.profile_names();
        if ini != before || !self.file.exists() {
            self.write_ini(&ini)?;
        }
        set_private(&self.file);
        Ok(())
    }

    fn write_ini(&self, ini: &Ini) -> Result<()> {
        let tmp = self.file.with_extension(format!("tmp{}", std::process::id()));
        fs::write(&tmp, ini.render())?;
        set_private(&tmp);
        fs::rename(&tmp, &self.file).with_context(|| format!("failed to write {}", self.file.display()))
    }

    /// Writes the core options and the active profile, keeping everything else in the file.
    pub fn save(&mut self) -> Result<()> {
        let mut ini = self.read_ini()?;
        write_core(&self.core, ini.section_mut(""));
        self.stored_profile.write_to(ini.section_mut(&self.core.profile));
        self.write_ini(&ini)?;
        self.reload()
    }

    /// The profile in effect: the stored one with `-u`/`-k`/`-s` and the credential mode applied.
    /// Supplied keys replace all stored credentials, so a missing half is not filled in from the
    /// profile.
    pub fn profile(&self) -> Profile {
        let mut p = self.stored_profile.clone();
        if let Some(url) = &self.overrides.url {
            p.url = url.clone();
        }
        if self.overrides.credentials_supplied() {
            p.apikey = self.overrides.apikey.clone().unwrap_or_default();
            p.secretkey = self.overrides.secretkey.clone().unwrap_or_default();
            p.username.clear();
            p.password.clear();
        }
        match self.overrides.credentials {
            CredentialMode::Any => {}
            CredentialMode::Keys => {
                p.username.clear();
                p.password.clear();
            }
            CredentialMode::Password => {
                p.apikey.clear();
                p.secretkey.clear();
            }
        }
        p
    }

    pub fn output(&self) -> &str {
        self.overrides.output.as_deref().unwrap_or(&self.core.output)
    }

    pub fn profiles(&self) -> &[String] {
        &self.profiles
    }

    /// The profiles in the file, in file order, with the active one marked. Credentials are
    /// never included, not even ones written into a URL.
    pub fn list_profiles(&self) -> Result<Vec<ProfileSummary>> {
        let ini = self.read_ini()?;
        Ok(ini
            .profile_names()
            .into_iter()
            .map(|name| ProfileSummary {
                url: ini
                    .section(&name)
                    .and_then(|s| s.get("url"))
                    .map(without_userinfo)
                    .unwrap_or_default(),
                active: name == self.core.profile,
                name,
            })
            .collect())
    }

    /// Makes an existing profile active for this session (`-p`, `switch profile`), dropping any
    /// `-u`/`-k`/`-s`: they were meant for the profile in use when they were given.
    pub fn load_profile(&mut self, name: &str) -> Result<()> {
        let ini = self.read_ini()?;
        let section = ini
            .section(name)
            .filter(|_| !name.is_empty())
            .with_context(|| format!("unable to load profile '{name}': section does not exist"))?;
        self.stored_profile = Profile::from_section(section);
        self.core.profile = name.to_owned();
        self.overrides.clear_connection();
        Ok(())
    }

    /// `set <key> <value>`, saved to the file. `debug` is session-only and handled by the caller.
    pub fn set(&mut self, key: &str, value: &str) -> Result<()> {
        if matches!(key, "output" | "timeout" | "profile" | "url") && value.is_empty() {
            bail!("value for '{key}' must not be empty");
        }
        let flag = || value == "true";
        let changes = |old: &str| old != value;
        let another_user = match key {
            "username" => changes(&self.stored_profile.username),
            "domain" => changes(&self.stored_profile.domain),
            _ => false,
        };
        match key {
            "prompt" => self.core.prompt = value.into(),
            "asyncblock" => self.core.asyncblock = flag(),
            "output" => {
                self.core.output = value.into();
                self.overrides.output = None;
            }
            "timeout" => self.core.timeout = value.parse().with_context(|| format!("invalid timeout `{value}`"))?,
            "verifycert" => self.core.verifycert = flag(),
            "autocomplete" => self.core.autocomplete = flag(),
            "postrequest" => self.core.postrequest = flag(),
            "profile" => {
                // Unlike `switch`, `set profile` creates the profile when it does not exist.
                self.core.profile = value.into();
                let ini = self.read_ini()?;
                self.stored_profile = ini.section(value).map(Profile::from_section).unwrap_or_default();
            }
            "url" => self.stored_profile.url = value.into(),
            "username" => self.stored_profile.username = value.into(),
            "password" => self.stored_profile.password = value.into(),
            "domain" => self.stored_profile.domain = value.into(),
            "apikey" => self.stored_profile.apikey = value.into(),
            "secretkey" => self.stored_profile.secretkey = value.into(),
            "signaturealgorithm" => {
                self.stored_profile.signaturealgorithm = normalize_signature_algorithm(value)
                    .with_context(|| {
                        format!(
                            "invalid value set for signaturealgorithm. Supported values: {}",
                            SIGNATURE_ALGORITHMS.join(", ")
                        )
                    })?
                    .into()
            }
            _ => bail!("invalid option provided: {key}"),
        }
        match key {
            "profile" => self.overrides.clear_connection(),
            "url" => self.overrides.url = None,
            // Credentials set in the shell replace keys from the command line.
            "apikey" | "secretkey" | "username" | "password" | "domain" => {
                self.overrides.apikey = None;
                self.overrides.secretkey = None;
            }
            _ => {}
        }
        // Changing credentials chooses which kind this session uses (apache/cloudstack-cloudmonkey#188).
        match key {
            "apikey" | "secretkey" => self.overrides.credentials = CredentialMode::Keys,
            _ if another_user => self.overrides.credentials = CredentialMode::Password,
            _ => {}
        }
        self.save()
    }

    /// Where the API cache of the active profile lives.
    pub fn cache_file(&self) -> PathBuf {
        let name = if self.core.profile.is_empty() {
            "cache".to_owned()
        } else {
            format!("{}.cache", self.core.profile)
        };
        self.dir.join("profiles").join(name)
    }

    pub fn write_cache(&self, data: &[u8]) -> Result<()> {
        let path = self.cache_file();
        if let Some(parent) = path.parent() {
            create_private_dir(parent)?;
        }
        fs::write(&path, data).with_context(|| format!("failed to write API cache {}", path.display()))?;
        set_private(&path);
        Ok(())
    }
}

/// `url` without any `user:password@` in its authority.
fn without_userinfo(url: &str) -> String {
    let (scheme, rest) = match url.find("://") {
        Some(i) => url.split_at(i + 3),
        None => ("", url),
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    match rest[..authority_end].rfind('@') {
        Some(at) => format!("{scheme}{}", &rest[at + 1..]),
        None => url.to_owned(),
    }
}

pub fn normalize_signature_algorithm(value: &str) -> Option<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => Some("auto"),
        "hmacsha1" => Some("HmacSHA1"),
        "hmacsha512" => Some("HmacSHA512"),
        _ => None,
    }
}

fn core_from_section(s: &Section) -> Core {
    let d = Core::default();
    let get = |k: &str| s.get(k).map(str::trim);
    let flag = |k: &str, default: bool| get(k).map_or(default, |v| v.eq_ignore_ascii_case("true"));
    Core {
        prompt: get("prompt").map_or(d.prompt, str::to_owned),
        asyncblock: flag("asyncblock", d.asyncblock),
        timeout: get("timeout").and_then(|v| v.parse().ok()).unwrap_or(d.timeout),
        output: get("output")
            .filter(|v| OUTPUT_FORMATS.contains(v))
            .map_or(d.output, str::to_owned),
        verifycert: flag("verifycert", d.verifycert),
        profile: get("profile")
            .filter(|v| !v.is_empty())
            .map_or(d.profile, str::to_owned),
        autocomplete: flag("autocomplete", d.autocomplete),
        postrequest: flag("postrequest", d.postrequest),
    }
}

fn write_core(c: &Core, s: &mut Section) {
    s.set("prompt", &c.prompt);
    s.set("asyncblock", &c.asyncblock.to_string());
    s.set("timeout", &c.timeout.to_string());
    s.set("output", &c.output);
    s.set("verifycert", &c.verifycert.to_string());
    s.set("profile", &c.profile);
    s.set("autocomplete", &c.autocomplete.to_string());
    s.set("postrequest", &c.postrequest.to_string());
}

fn create_private_dir(dir: &Path) -> Result<()> {
    if !dir.is_dir() {
        fs::create_dir_all(dir).with_context(|| format!("failed to create {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
    }
    Ok(())
}

/// The config file and caches hold credentials: keep them readable by the owner only.
pub fn set_private(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if path.is_file() {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

// ---- a go-ini compatible reader/writer ---------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq)]
struct Section {
    name: String,
    entries: Vec<(String, String)>,
}

impl Section {
    fn get(&self, key: &str) -> Option<&str> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    fn set(&mut self, key: &str, value: &str) {
        match self.entries.iter_mut().find(|(k, _)| k == key) {
            Some((_, v)) => *v = value.to_owned(),
            None => self.entries.push((key.to_owned(), value.to_owned())),
        }
    }
}

/// Sections in file order; the first one (named "") holds the keys before any `[header]`.
#[derive(Debug, Clone, PartialEq)]
struct Ini {
    sections: Vec<Section>,
}

impl Default for Ini {
    fn default() -> Self {
        Self {
            sections: vec![Section::default()],
        }
    }
}

impl Ini {
    fn parse(text: &str) -> Self {
        let mut ini = Ini::default();
        let mut current = 0;
        let mut lines = text.lines();
        while let Some(line) = lines.next() {
            let line = line.trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                let name = name.trim();
                // go-ini maps an explicit [DEFAULT] onto the top section.
                let name = if name == "DEFAULT" { "" } else { name };
                ini.section_mut(name);
                current = ini.sections.iter().position(|s| s.name == name).unwrap_or(0);
                continue;
            }
            let Some(idx) = line.find(['=', ':']) else {
                continue;
            };
            let key = line[..idx].trim().to_owned();
            let raw = line[idx + 1..].trim_start();
            let value = if let Some(rest) = raw.strip_prefix(r#"""""#) {
                // Multi-line value: """...""" possibly spanning lines.
                let mut value = rest.to_owned();
                while !value.trim_end().ends_with(r#"""""#) {
                    match lines.next() {
                        Some(next) => {
                            value.push('\n');
                            value.push_str(next);
                        }
                        None => break,
                    }
                }
                value.trim_end().trim_end_matches(r#"""""#).to_owned()
            } else {
                let raw = raw.trim_end();
                unquote(raw, '`')
                    .or_else(|| unquote(raw, '"'))
                    .unwrap_or(raw)
                    .to_owned()
            };
            ini.sections[current].set(&key, &value);
        }
        ini
    }

    fn render(&self) -> String {
        let mut out = String::new();
        for s in &self.sections {
            if !s.name.is_empty() {
                out.push_str(&format!("[{}]\n", s.name));
            } else if s.entries.is_empty() {
                continue;
            }
            for (k, v) in &s.entries {
                let line = format!("{k} = {}", quote(v));
                out.push_str(line.trim_end());
                out.push('\n');
            }
            out.push('\n');
        }
        out
    }

    fn section(&self, name: &str) -> Option<&Section> {
        self.sections.iter().find(|s| s.name == name)
    }

    fn section_mut(&mut self, name: &str) -> &mut Section {
        match self.sections.iter().position(|s| s.name == name) {
            Some(i) => &mut self.sections[i],
            None => {
                self.sections.push(Section {
                    name: name.to_owned(),
                    entries: Vec::new(),
                });
                self.sections.last_mut().unwrap()
            }
        }
    }

    fn profile_names(&self) -> Vec<String> {
        self.sections
            .iter()
            .filter(|s| !s.name.is_empty())
            .map(|s| s.name.clone())
            .collect()
    }
}

fn unquote(s: &str, q: char) -> Option<&str> {
    (s.len() >= 2 && s.starts_with(q) && s.ends_with(q)).then(|| &s[1..s.len() - 1])
}

/// The quoting go-ini applies when it saves a value.
fn quote(v: &str) -> String {
    if v.contains('\n') || v.contains('`') {
        format!(r#""""{v}""""#)
    } else if v.trim() != v {
        format!("\"{v}\"")
    } else {
        v.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GO_CONFIG: &str = r#"prompt       = 🐱
asyncblock   = true
timeout      = 1800
output       = json
verifycert   = true
profile      = prod
autocomplete = true
postrequest  = true

[localcloud]
url                = http://localhost:8080/client/api
username           = admin
password           = password
domain             = /
apikey             =
secretkey          =
signaturealgorithm = auto

[prod]
url                = https://cloud.example.com/client/api
username           = ops
password           = """multi
line"""
domain             = /
apikey             = abc#def;x
secretkey          = " padded "
signaturealgorithm = hmacsha512
"#;

    #[test]
    fn reads_go_written_files() {
        let ini = Ini::parse(GO_CONFIG);
        let core = core_from_section(ini.section("").unwrap());
        assert_eq!(core.profile, "prod");
        assert_eq!(core.prompt, "🐱");
        let prod = Profile::from_section(ini.section("prod").unwrap());
        assert_eq!(prod.password, "multi\nline");
        assert_eq!(prod.apikey, "abc#def;x");
        assert_eq!(prod.secretkey, " padded ");
        assert_eq!(prod.signaturealgorithm, "HmacSHA512");
        assert_eq!(ini.profile_names(), vec!["localcloud", "prod"]);
    }

    #[test]
    fn round_trips() {
        let ini = Ini::parse(GO_CONFIG);
        assert_eq!(Ini::parse(&ini.render()), ini);
    }

    fn config_with(text: &str) -> (tempfile::TempDir, Config) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config");
        fs::write(&file, text).unwrap();
        let mut cfg = Config {
            dir: dir.path().to_owned(),
            history_file: dir.path().join("history"),
            file,
            core: Core::default(),
            stored_profile: Profile::default(),
            overrides: Overrides::default(),
            profiles: Vec::new(),
        };
        cfg.reload().unwrap();
        (dir, cfg)
    }

    #[test]
    fn changing_credentials_picks_which_kind_is_used() {
        let (_dir, mut cfg) = config_with(&GO_CONFIG.replace("apikey             = abc#def;x", "apikey = K"));
        let p = cfg.profile();
        assert_eq!((p.apikey.as_str(), p.username.as_str()), ("K", "ops"));

        // New keys: never fall back to the stored username and password.
        cfg.set("apikey", "K2").unwrap();
        assert_eq!(cfg.overrides.credentials, CredentialMode::Keys);
        let p = cfg.profile();
        assert_eq!(
            (p.apikey.as_str(), p.username.as_str(), p.password.as_str()),
            ("K2", "", "")
        );

        // Another user: the stored keys are not theirs.
        cfg.set("username", "bob").unwrap();
        assert_eq!(cfg.overrides.credentials, CredentialMode::Password);
        let p = cfg.profile();
        assert_eq!(
            (p.apikey.as_str(), p.secretkey.as_str(), p.username.as_str()),
            ("", "", "bob")
        );
        // Nothing is removed from the file.
        let text = fs::read_to_string(&cfg.file).unwrap();
        assert!(text.contains("apikey = K2"), "{text}");

        // The same username or domain again changes nothing; another domain is another user.
        cfg.set("apikey", "K2").unwrap();
        cfg.set("username", "bob").unwrap();
        cfg.set("domain", "/").unwrap();
        assert_eq!(cfg.overrides.credentials, CredentialMode::Keys);
        cfg.set("domain", "/sub").unwrap();
        assert_eq!(cfg.overrides.credentials, CredentialMode::Password);
        // A password alone keeps the mode.
        cfg.set("password", "pw").unwrap();
        assert_eq!(cfg.overrides.credentials, CredentialMode::Password);

        // Another profile starts over.
        cfg.load_profile("localcloud").unwrap();
        assert_eq!(cfg.overrides.credentials, CredentialMode::Any);
        cfg.set("apikey", "L").unwrap();
        cfg.set("profile", "prod").unwrap();
        assert_eq!(cfg.overrides.credentials, CredentialMode::Any);
    }

    #[test]
    fn credential_mode_round_trips_through_the_environment() {
        for mode in [CredentialMode::Keys, CredentialMode::Password] {
            assert_eq!(CredentialMode::from_env(mode.as_env().unwrap()), mode);
        }
        assert_eq!(CredentialMode::Any.as_env(), None);
        assert_eq!(CredentialMode::from_env("bogus"), CredentialMode::Any);
    }

    #[test]
    fn strips_userinfo_from_urls() {
        assert_eq!(
            without_userinfo("https://user:hunter2@cloud.example.com/client/api"),
            "https://cloud.example.com/client/api"
        );
        assert_eq!(
            without_userinfo("http://a@b@host:8080/x?u=c@d"),
            "http://host:8080/x?u=c@d"
        );
        assert_eq!(without_userinfo(DEFAULT_URL), DEFAULT_URL);
        assert_eq!(without_userinfo("/client/api?x=a@b"), "/client/api?x=a@b");
        assert_eq!(without_userinfo(""), "");
    }

    #[test]
    fn lists_profiles_without_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config");
        fs::write(&file, GO_CONFIG.replace("https://cloud", "https://ops:hunter2@cloud")).unwrap();
        let mut cfg = Config {
            dir: dir.path().to_owned(),
            history_file: dir.path().join("history"),
            file,
            core: Core::default(),
            stored_profile: Profile::default(),
            overrides: Overrides::default(),
            profiles: Vec::new(),
        };
        cfg.reload().unwrap();
        let summary = |name: &str, url: &str, active| ProfileSummary {
            name: name.into(),
            url: url.into(),
            active,
        };
        assert_eq!(
            cfg.list_profiles().unwrap(),
            vec![
                summary("localcloud", DEFAULT_URL, false),
                summary("prod", "https://cloud.example.com/client/api", true),
            ]
        );
        cfg.load_profile("localcloud").unwrap();
        assert!(cfg.list_profiles().unwrap()[0].active);
    }

    #[test]
    fn missing_keys_get_defaults() {
        let core = core_from_section(&Section::default());
        assert_eq!(core, Core::default());
        let p = Profile::from_section(&Section::default());
        assert_eq!(p, Profile::default());
    }
}
