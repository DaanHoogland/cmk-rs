//! End-to-end tests: the `cmk` binary against a mock management server, with `HOME` pointing at
//! a temporary directory so `~/.cmk` is isolated.

use std::path::Path;
use std::process::Output;

use serde_json::{Value, json};
use wiremock::matchers::{body_string_contains, method};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct Env {
    home: tempfile::TempDir,
    server: MockServer,
}

impl Env {
    async fn new() -> Self {
        let server = MockServer::start().await;
        let home = tempfile::tempdir().unwrap();
        let cmk = home.path().join(".cmk");
        std::fs::create_dir_all(&cmk).unwrap();
        std::fs::write(
            cmk.join("config"),
            format!(
                "prompt = 🐱\nasyncblock = true\ntimeout = 30\noutput = json\nverifycert = true\nprofile = test\n\
                 autocomplete = true\npostrequest = true\n\n[test]\nurl = {}/client/api\nusername =\npassword =\n\
                 domain = /\napikey = KEY\nsecretkey = SECRET\nsignaturealgorithm = HmacSHA1\n",
                server.uri()
            ),
        )
        .unwrap();
        Env { home, server }
    }

    fn cache(&self) -> std::path::PathBuf {
        self.home.path().join(".cmk/profiles/test.cache")
    }

    fn write_cache(&self) {
        std::fs::create_dir_all(self.cache().parent().unwrap()).unwrap();
        std::fs::write(self.cache(), list_apis()["listapisresponse"].to_string()).unwrap();
    }

    /// Adds profile `other` (same server, its own keys and a password) with an API cache.
    fn add_other_profile(&self) {
        let config = self.home.path().join(".cmk/config");
        let mut text = std::fs::read_to_string(&config).unwrap();
        text.push_str(&format!(
            "\n[other]\nurl = {}/client/api\nusername = admin\npassword = password\ndomain = /\n\
             apikey = OTHERKEY\nsecretkey = OTHERSECRET\nsignaturealgorithm = HmacSHA1\n",
            self.server.uri()
        ));
        std::fs::write(&config, text).unwrap();
        std::fs::write(
            self.home.path().join(".cmk/profiles/other.cache"),
            list_apis()["listapisresponse"].to_string(),
        )
        .unwrap();
    }

    /// The `apiKey` of each request received so far, in order.
    async fn api_keys(&self) -> Vec<String> {
        self.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|r| {
                let body = String::from_utf8_lossy(&r.body).into_owned();
                body.split('&')
                    .find_map(|kv| kv.strip_prefix("apiKey=").map(str::to_owned))
                    .unwrap_or_default()
            })
            .collect()
    }

    /// Runs the interactive shell with `input` on stdin.
    async fn shell(&self, args: &[&str], input: &str) -> Output {
        let home = self.home.path().to_owned();
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let input = input.to_owned();
        tokio::task::spawn_blocking(move || {
            use std::io::Write;
            let mut child = command(&home, &args)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
            child.wait_with_output().unwrap()
        })
        .await
        .unwrap()
    }

    async fn on(&self, command: &str, body: Value) {
        Mock::given(method("POST"))
            .and(body_string_contains(format!("command={command}&")))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&self.server)
            .await;
    }

    async fn requests_for(&self, command: &str) -> usize {
        let needle = format!("command={command}&");
        self.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| String::from_utf8_lossy(&r.body).contains(&needle))
            .count()
    }

    async fn cmk(&self, args: &[&str]) -> Output {
        let home = self.home.path().to_owned();
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        tokio::task::spawn_blocking(move || run(&home, &args)).await.unwrap()
    }
}

fn run(home: &Path, args: &[String]) -> Output {
    command(home, args).output().unwrap()
}

fn command(home: &Path, args: &[String]) -> std::process::Command {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_cmk"));
    command
        .args(args)
        .env("HOME", home)
        .env_remove("CMK_PROFILE")
        .env_remove("CMK_OUTPUT")
        .env_remove("CMK_CONFIG")
        .env_remove("CMK_URL")
        .env_remove("CMK_API_KEY")
        .env_remove("CMK_SECRET_KEY")
        .env_remove("CMK_DEBUG")
        .env_remove("CMK_SESSION_CREDENTIALS");
    command
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn list_apis() -> Value {
    json!({"listapisresponse": {"count": 3, "api": [
        {"name": "listZones", "isasync": false, "description": "Lists zones", "related": "",
         "params": [
            {"name": "id", "type": "uuid", "required": false, "description": "the ID of the zone"},
            {"name": "available", "type": "boolean", "required": false, "description": "available only"},
            {"name": "page", "type": "integer", "required": false, "description": "page"},
            {"name": "pagesize", "type": "integer", "required": false, "description": "page size"}
         ],
         "response": [{"name": "id", "description": "zone id"}, {"name": "name", "description": "zone name"}]},
        {"name": "deployVirtualMachine", "isasync": true, "description": "Creates and deploys a VM",
         "params": [
            {"name": "zoneid", "type": "uuid", "required": true, "description": "zone", "related": "listZones"},
            {"name": "templateid", "type": "uuid", "required": true, "description": "template"},
            {"name": "details", "type": "map", "required": false, "description": "details"}
         ], "response": []},
        {"name": "queryAsyncJobResult", "isasync": false, "description": "job",
         "params": [{"name": "jobid", "type": "uuid", "required": true, "description": "job"}], "response": []}
    ]}})
}

fn zones() -> Value {
    json!({"listzonesresponse": {"count": 2, "zone": [
        {"id": "z1", "name": "Zone A", "allocationstate": "Enabled"},
        {"id": "z2", "name": "Zone B", "allocationstate": "Disabled"}
    ]}})
}

#[tokio::test(flavor = "multi_thread")]
async fn sync_writes_a_go_compatible_cache() {
    let env = Env::new().await;
    env.on("listApis", list_apis()).await;
    let out = env.cmk(&["sync"]).await;
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "Discovered 3 APIs\n");
    let cache: Value = serde_json::from_str(&std::fs::read_to_string(env.cache()).unwrap()).unwrap();
    assert_eq!(cache["count"], 3);
    assert_eq!(cache["api"][0]["name"], "listZones");
}

#[tokio::test(flavor = "multi_thread")]
async fn discovers_on_first_use_then_uses_the_cache() {
    let env = Env::new().await;
    env.on("listApis", list_apis()).await;
    env.on("listZones", zones()).await;

    let out = env.cmk(&["list", "zones", "available=true"]).await;
    assert!(out.status.success(), "{}", stderr(&out));
    let body: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(body, zones()["listzonesresponse"]);
    assert!(stderr(&out).contains("Discovered 3 APIs"));

    let out = env.cmk(&["listZones"]).await;
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(env.requests_for("listApis").await, 1);
    assert_eq!(env.requests_for("listZones").await, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn output_formats_and_filters() {
    let env = Env::new().await;
    env.write_cache();
    env.on("listZones", zones()).await;

    let out = env.cmk(&["-o", "csv", "list", "zones", "filter=name,id"]).await;
    assert_eq!(stdout(&out), "name,id\nZone A,z1\nZone B,z2\n");

    let out = env
        .cmk(&["-o", "column", "list", "zones", "filter=id,allocationstate"])
        .await;
    assert_eq!(stdout(&out), "ID   ALLOCATIONSTATE\nz1   Enabled\nz2   Disabled\n");

    let out = env.cmk(&["list", "zones", "exclude=allocationstate,name"]).await;
    let body: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(body["zone"], json!([{"id": "z1"}, {"id": "z2"}]));
}

#[tokio::test(flavor = "multi_thread")]
async fn async_apis_are_waited_for() {
    let env = Env::new().await;
    env.write_cache();
    env.on(
        "deployVirtualMachine",
        json!({"deployvirtualmachineresponse": {"jobid": "j1", "id": "vm1"}}),
    )
    .await;
    env.on(
        "queryAsyncJobResult",
        json!({"queryasyncjobresultresponse": {"jobid": "j1", "jobstatus": 1, "jobresultcode": 0,
               "jobresult": {"virtualmachine": {"id": "vm1", "state": "Running"}}}}),
    )
    .await;

    let out = env
        .cmk(&[
            "deploy",
            "virtualmachine",
            "zoneid=z1",
            "templateid=t1",
            "details[0].cpuNumber=2",
        ])
        .await;
    assert!(out.status.success(), "{}", stderr(&out));
    let body: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(body, json!({"virtualmachine": {"id": "vm1", "state": "Running"}}));

    let sent = env.server.received_requests().await.unwrap();
    let deploy = sent
        .iter()
        .map(|r| String::from_utf8_lossy(&r.body).into_owned())
        .find(|b| b.contains("command=deployVirtualMachine"))
        .unwrap();
    assert!(deploy.contains("details%5B0%5D.cpuNumber=2"), "{deploy}");
    assert!(deploy.contains("signature="));
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_jobs_and_api_errors_exit_non_zero() {
    let env = Env::new().await;
    env.write_cache();
    env.on(
        "deployVirtualMachine",
        json!({"deployvirtualmachineresponse": {"jobid": "j2"}}),
    )
    .await;
    env.on(
        "queryAsyncJobResult",
        json!({"queryasyncjobresultresponse": {"jobid": "j2", "jobstatus": 2, "jobresultcode": 530,
               "jobresult": {"errorcode": 530, "errortext": "Insufficient capacity"}}}),
    )
    .await;
    let out = env
        .cmk(&["deploy", "virtualmachine", "zoneid=z1", "templateid=t1"])
        .await;
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("async API failed for job j2: Insufficient capacity"),
        "{}",
        stderr(&out)
    );

    Mock::given(method("POST"))
        .and(body_string_contains("command=listZones&"))
        .respond_with(ResponseTemplate::new(431).set_body_json(
            json!({"listzonesresponse": {"errorcode": 431, "cserrorcode": 4350, "errortext": "Unable to execute API"}}),
        ))
        .mount(&env.server)
        .await;
    let out = env.cmk(&["list", "zones"]).await;
    assert!(!out.status.success());
    assert!(stderr(&out).contains("Unable to execute API"));
}

#[tokio::test(flavor = "multi_thread")]
async fn checks_parameters_before_sending() {
    let env = Env::new().await;
    env.write_cache();
    let out = env.cmk(&["deploy", "virtualmachine", "zoneid=z1"]).await;
    assert!(!out.status.success());
    assert!(stderr(&out).contains("missing required parameters: templateid"));

    let out = env.cmk(&["list", "zone"]).await;
    assert!(!out.status.success());
    assert!(stderr(&out).contains("did you mean listZones"), "{}", stderr(&out));
    assert!(env.server.received_requests().await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn help_works_offline() {
    let env = Env::new().await;
    env.write_cache();
    let out = env.cmk(&["deploy", "virtualmachine", "-h"]).await;
    let text = stdout(&out);
    assert!(text.starts_with("deployVirtualMachine: Creates and deploys a VM\nThis API is asynchronous.\n"));
    assert!(text.contains("Required params: zoneid, templateid"));
    let out = env.cmk(&["help", "listZones"]).await;
    assert!(stdout(&out).contains("available"));
    assert!(env.server.received_requests().await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn set_persists_and_overrides_do_not() {
    let env = Env::new().await;
    let out = env.cmk(&["set", "output", "table"]).await;
    assert!(out.status.success(), "{}", stderr(&out));
    let out = env
        .cmk(&["-u", "http://elsewhere:8080/client/api", "set", "timeout", "60"])
        .await;
    assert!(out.status.success(), "{}", stderr(&out));
    let config = std::fs::read_to_string(env.home.path().join(".cmk/config")).unwrap();
    assert!(config.contains("output = table"), "{config}");
    assert!(config.contains("timeout = 60"), "{config}");
    assert!(!config.contains("elsewhere"), "{config}");

    let out = env.cmk(&["set", "output", "yaml"]).await;
    assert!(!out.status.success());
    assert!(stderr(&out).contains("Supported values"));

    let out = env.cmk(&["set", "profile", "other"]).await;
    assert!(out.status.success());
    let config = std::fs::read_to_string(env.home.path().join(".cmk/config")).unwrap();
    assert!(
        config.contains("[other]") && config.contains("profile = other"),
        "{config}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn environment_variables_select_profile_and_output() {
    let env = Env::new().await;
    env.write_cache();
    env.on("listZones", zones()).await;
    let out = tokio::task::spawn_blocking({
        let home = env.home.path().to_owned();
        move || {
            std::process::Command::new(env!("CARGO_BIN_EXE_cmk"))
                .args(["list", "zones", "filter=id"])
                .env("HOME", &home)
                .env("CMK_OUTPUT", "csv")
                .env("CMK_PROFILE", "test")
                .output()
                .unwrap()
        }
    })
    .await
    .unwrap();
    assert_eq!(stdout(&out), "id\nz1\nz2\n", "{}", stderr(&out));

    let out = env.cmk(&["-p", "nope", "list", "zones"]).await;
    assert!(!out.status.success());
    assert!(stderr(&out).contains("unable to load profile 'nope'"));
}

#[tokio::test(flavor = "multi_thread")]
async fn shell_runs_local_commands() {
    let env = Env::new().await;
    let out = env.cmk(&["shell", "echo cmk-shell-test"]).await;
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "cmk-shell-test\n");

    let out = env.cmk(&["shell", "exit 3"]).await;
    assert!(!out.status.success());
    assert!(stderr(&out).contains("shell command exited"), "{}", stderr(&out));

    let out = env.cmk(&["shell"]).await;
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("please provide a shell command"),
        "{}",
        stderr(&out)
    );
    assert_eq!(env.server.received_requests().await.unwrap().len(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn command_line_keys_apply_on_top_of_the_profile() {
    let env = Env::new().await;
    env.write_cache();
    env.add_other_profile();
    env.on("listZones", zones()).await;

    // -p is applied first, whatever the order on the command line.
    let out = env
        .cmk(&["-k", "CLIKEY", "-s", "CLISECRET", "-p", "other", "list", "zones"])
        .await;
    assert!(out.status.success(), "{}", stderr(&out));
    let out = env
        .cmk(&[
            "-p",
            "other",
            "-u",
            &format!("{}/client/api", env.server.uri()),
            "list",
            "zones",
        ])
        .await;
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(env.api_keys().await, ["CLIKEY", "OTHERKEY"]);
    let config = std::fs::read_to_string(env.home.path().join(".cmk/config")).unwrap();
    assert!(!config.contains("CLI"), "{config}");
}

#[tokio::test(flavor = "multi_thread")]
async fn set_with_command_line_overrides_keeps_the_profile_intact() {
    let env = Env::new().await;
    env.write_cache();
    env.add_other_profile();
    let config_file = env.home.path().join(".cmk/config");
    let before = std::fs::read_to_string(&config_file).unwrap();
    let other = |text: &str| text[text.find("[other]").unwrap()..].trim_end().to_owned();

    // `set` saves the active profile; `-u`/`-k`/`-s` must not end up in it, nor blank its
    // stored username and password.
    let out = env
        .cmk(&[
            "-p",
            "other",
            "-u",
            "http://elsewhere:8080/client/api",
            "-k",
            "CLIKEY",
            "-s",
            "CLISECRET",
            "set",
            "output",
            "table",
        ])
        .await;
    assert!(out.status.success(), "{}", stderr(&out));
    let after = std::fs::read_to_string(&config_file).unwrap();
    assert!(after.contains("output = table"), "{after}");
    assert_eq!(other(&after), other(&before));
}

#[tokio::test(flavor = "multi_thread")]
async fn half_a_key_pair_never_falls_back_to_the_profile() {
    let env = Env::new().await;
    env.write_cache();
    env.add_other_profile();
    env.on("listZones", zones()).await;
    // `other` has a stored secret key and a password; neither may complete `-k` or `-s`.
    for flag in ["-k", "-s"] {
        let out = env.cmk(&["-p", "other", flag, "CLIHALF", "list", "zones"]).await;
        assert!(!out.status.success());
        assert!(
            stderr(&out).contains("both apikey and secretkey must be provided"),
            "{}",
            stderr(&out)
        );
    }
    assert!(env.server.received_requests().await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn shell_drops_command_line_keys_on_profile_switch() {
    let env = Env::new().await;
    env.write_cache();
    env.add_other_profile();
    env.on("listZones", zones()).await;
    let mut input = "list zones\n".to_owned();
    if cfg!(unix) {
        // A pipeline runs another cmk, which must see the session as it is now.
        input.push_str("list zones | cat\n");
    }
    input.push_str("switch profile other\nlist zones\n");
    if cfg!(unix) {
        input.push_str("list zones | cat\n");
    }
    input.push_str("exit\n");
    let out = env.shell(&["-k", "CLIKEY", "-s", "CLISECRET"], &input).await;
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!stdout(&out).contains("Error"), "{}", stdout(&out));
    let expected: &[&str] = if cfg!(unix) {
        &["CLIKEY", "CLIKEY", "OTHERKEY", "OTHERKEY"]
    } else {
        &["CLIKEY", "OTHERKEY"]
    };
    assert_eq!(env.api_keys().await, expected);
}

impl Env {
    /// Adds profile `stale`: API keys the server rejects, plus a username and password that
    /// work, and the given signature algorithm. Signed requests with its keys get a 401.
    async fn add_stale_profile(&self, algorithm: &str) {
        let config = self.home.path().join(".cmk/config");
        let mut text = std::fs::read_to_string(&config).unwrap();
        text.push_str(&format!(
            "\n[stale]\nurl = {}/client/api\nusername = admin\npassword = password\ndomain = /\n\
             apikey = STALEKEY\nsecretkey = STALESECRET\nsignaturealgorithm = {algorithm}\n",
            self.server.uri()
        ));
        std::fs::write(&config, text).unwrap();
        Mock::given(method("POST"))
            .and(body_string_contains("apiKey=STALEKEY"))
            .respond_with(ResponseTemplate::new(401).set_body_json(json!({"errorresponse": {
                "errorcode": 401, "cserrorcode": 9999,
                "errortext": "unable to verify user credentials and/or request signature"}})))
            .with_priority(1)
            .mount(&self.server)
            .await;
        self.on(
            "login",
            json!({"loginresponse": {"sessionkey": "SESSION", "username": "admin"}}),
        )
        .await;
    }

    /// Each request so far as `command/auth`, auth being `key`, `session` or `none`.
    async fn calls(&self) -> Vec<String> {
        self.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|r| {
                let body = String::from_utf8_lossy(&r.body).into_owned();
                let field = |name: &str| {
                    body.split('&')
                        .find_map(|kv| kv.strip_prefix(&format!("{name}=")).map(str::to_owned))
                };
                let auth = if field("apiKey").is_some() {
                    "key"
                } else if field("sessionkey").is_some() {
                    "session"
                } else {
                    "none"
                };
                format!("{}/{auth}", field("command").unwrap_or_default())
            })
            .collect()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rejected_profile_keys_fall_back_to_login() {
    let env = Env::new().await;
    env.add_stale_profile("auto").await;
    env.on("listApis", list_apis()).await;
    env.on("listZones", zones()).await;
    // The first sync probes both algorithms, then logs in; the session keeps logging in instead
    // of trying the keys again (sync builds a new client for the new catalog, so a new login).
    let out = env
        .shell(&["-p", "stale"], "sync\nlist zones\nlist zones\nexit\n")
        .await;
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("Discovered 3 APIs"), "{}", stdout(&out));
    assert!(stdout(&out).contains("Zone A"), "{}", stdout(&out));
    assert_eq!(
        env.calls().await,
        [
            "listApis/key",
            "listApis/key",
            "login/none",
            "listApis/session",
            "login/none",
            "listZones/session",
            "listZones/session"
        ]
    );
    // Nothing about the profile is changed by the fallback.
    let config = std::fs::read_to_string(env.home.path().join(".cmk/config")).unwrap();
    assert!(config.contains("apikey = STALEKEY"), "{config}");
    assert!(config.contains("signaturealgorithm = auto"), "{config}");
}

#[tokio::test(flavor = "multi_thread")]
async fn rejected_keys_with_explicit_algorithm_fall_back_to_login() {
    let env = Env::new().await;
    env.write_cache();
    std::fs::copy(env.cache(), env.home.path().join(".cmk/profiles/stale.cache")).unwrap();
    env.add_stale_profile("HmacSHA1").await;
    env.on("listZones", zones()).await;
    let out = env.cmk(&["-p", "stale", "list", "zones"]).await;
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(env.calls().await, ["listZones/key", "login/none", "listZones/session"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn rejected_command_line_keys_never_fall_back_to_login() {
    let env = Env::new().await;
    env.write_cache();
    std::fs::copy(env.cache(), env.home.path().join(".cmk/profiles/stale.cache")).unwrap();
    env.add_stale_profile("auto").await;
    env.on("listZones", zones()).await;
    let out = env
        .cmk(&["-p", "stale", "-k", "STALEKEY", "-s", "STALESECRET", "list", "zones"])
        .await;
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("unable to verify user credentials"),
        "{}",
        stderr(&out)
    );
    assert_eq!(env.calls().await, ["listZones/key", "listZones/key"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn server_errors_while_detecting_the_algorithm_are_reported() {
    let env = Env::new().await;
    let config = env.home.path().join(".cmk/config");
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, text.replace("HmacSHA1", "auto")).unwrap();
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({"errorresponse": {
            "errorcode": 530, "cserrorcode": 9999, "errortext": "internal server error"}})))
        .mount(&env.server)
        .await;
    let out = env.cmk(&["sync"]).await;
    assert!(!out.status.success());
    assert!(stderr(&out).contains("internal server error"), "{}", stderr(&out));
    assert_eq!(env.calls().await, ["listApis/key"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn keys_set_in_the_shell_never_fall_back_to_login() {
    let env = Env::new().await;
    env.write_cache();
    std::fs::copy(env.cache(), env.home.path().join(".cmk/profiles/stale.cache")).unwrap();
    env.add_stale_profile("HmacSHA1").await;
    env.on("listZones", zones()).await;
    let mut input = "set apikey STALEKEY\nlist zones\n".to_owned();
    if cfg!(unix) {
        input.push_str("list zones | cat\n");
    }
    // Another profile and back: the fallback applies again.
    input.push_str("switch profile test\nswitch profile stale\nlist zones\nexit\n");
    let out = env.shell(&["-p", "stale"], &input).await;
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        stdout(&out).contains("unable to verify user credentials"),
        "{}",
        stdout(&out)
    );
    let mut expected = vec!["listZones/key"];
    if cfg!(unix) {
        expected.push("listZones/key");
    }
    expected.extend(["listZones/key", "login/none", "listZones/session"]);
    assert_eq!(env.calls().await, expected);
}

#[tokio::test(flavor = "multi_thread")]
async fn another_username_in_the_shell_does_not_use_the_stored_keys() {
    let env = Env::new().await;
    env.write_cache();
    env.on("listZones", zones()).await;
    env.on(
        "login",
        json!({"loginresponse": {"sessionkey": "SESSION", "username": "bob"}}),
    )
    .await;
    let mut input = "set username bob\nset password pw\nlist zones\n".to_owned();
    if cfg!(unix) {
        input.push_str("list zones | cat\n");
    }
    input.push_str("exit\n");
    let out = env.shell(&[], &input).await;
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!stdout(&out).contains("Error"), "{}", stdout(&out));
    let mut expected = vec!["login/none", "listZones/session"];
    if cfg!(unix) {
        expected.extend(["login/none", "listZones/session"]);
    }
    assert_eq!(env.calls().await, expected);
    let requests = env.server.received_requests().await.unwrap();
    assert!(String::from_utf8_lossy(&requests[0].body).contains("username=bob"));
}

#[tokio::test(flavor = "multi_thread")]
async fn page_all_fetches_every_page() {
    let env = Env::new().await;
    env.write_cache();
    let page = |n: u32, zones: Value| {
        Mock::given(method("POST"))
            .and(body_string_contains("command=listZones&"))
            .and(body_string_contains(format!("page={n}&pagesize=2&")))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"listzonesresponse": {"count": 3, "zone": zones}})),
            )
    };
    page(1, json!([{"id": "z1", "name": "A"}, {"id": "z2", "name": "B"}]))
        .mount(&env.server)
        .await;
    page(2, json!([{"id": "z3", "name": "C"}])).mount(&env.server).await;

    let out = env
        .cmk(&["-o", "csv", "list", "zones", "page=all", "pagesize=2", "filter=id"])
        .await;
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "id\nz1\nz2\nz3\n");
    assert_eq!(env.requests_for("listZones").await, 2);

    let out = env.cmk(&["list", "zones", "page=all", "pagesize=2"]).await;
    let response: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(response["count"], 3);
    assert_eq!(response["zone"][2]["id"], "z3");

    // Only APIs that page can.
    let out = env.cmk(&["queryAsyncJobResult", "jobid=j1", "page=all"]).await;
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("queryAsyncJobResult has no page parameter"),
        "{}",
        stderr(&out)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn page_all_with_no_results_prints_nothing() {
    let env = Env::new().await;
    env.write_cache();
    env.on("listZones", json!({"listzonesresponse": {}})).await;
    let out = env.cmk(&["list", "zones", "page=all"]).await;
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "");
    assert_eq!(env.requests_for("listZones").await, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn page_all_falls_back_to_login_like_any_call() {
    let env = Env::new().await;
    env.write_cache();
    std::fs::copy(env.cache(), env.home.path().join(".cmk/profiles/stale.cache")).unwrap();
    env.add_stale_profile("HmacSHA1").await;
    env.on("listZones", zones()).await;
    let out = env.cmk(&["-p", "stale", "list", "zones", "page=all"]).await;
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("Zone B"), "{}", stdout(&out));
    assert_eq!(env.calls().await, ["listZones/key", "login/none", "listZones/session"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn show_profiles_lists_profiles_offline() {
    let env = Env::new().await;
    env.write_cache();
    env.add_other_profile();
    let out = env.cmk(&["show", "profiles"]).await;
    assert!(out.status.success(), "{}", stderr(&out));
    let listed: Value = serde_json::from_str(&stdout(&out)).unwrap();
    let url = format!("{}/client/api", env.server.uri());
    assert_eq!(
        listed,
        json!({
            "count": 2,
            "profile": [
                {"name": "test", "url": url, "active": true},
                {"name": "other", "url": url, "active": false},
            ]
        })
    );
    let text = stdout(&out);
    for secret in ["KEY", "SECRET", "password"] {
        assert!(!text.contains(secret), "{text}");
    }

    // `-p` marks another profile active, `-o` picks the format, and `switch profile` without
    // a name lists the same.
    let out = env.cmk(&["-p", "other", "-o", "csv", "switch", "profile"]).await;
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        format!("active,name,url\nfalse,test,{url}\ntrue,other,{url}\n")
    );
    assert!(env.server.received_requests().await.unwrap().is_empty());
}

/// apache/cloudstack-cloudmonkey#232 (review): after starting with `-u`/`-k`/`-s`, changing to a
/// profile that has only a username and password must log in with those, against its own url.
#[tokio::test(flavor = "multi_thread")]
async fn profile_change_to_a_password_profile_logs_in() {
    for change in ["switch profile pw", "set profile pw"] {
        let env = Env::new().await;
        let config = env.home.path().join(".cmk/config");
        let mut text = std::fs::read_to_string(&config).unwrap();
        text.push_str(&format!(
            "\n[pw]\nurl = {}/client/api\nusername = alice\npassword = alicepw\ndomain = /\n\
             apikey =\nsecretkey =\nsignaturealgorithm = HmacSHA1\n",
            env.server.uri()
        ));
        std::fs::write(&config, text).unwrap();
        std::fs::create_dir_all(env.home.path().join(".cmk/profiles")).unwrap();
        std::fs::write(
            env.home.path().join(".cmk/profiles/pw.cache"),
            list_apis()["listapisresponse"].to_string(),
        )
        .unwrap();
        env.on(
            "login",
            json!({"loginresponse": {"sessionkey": "SESSION", "username": "alice"}}),
        )
        .await;
        env.on("listZones", zones()).await;

        let out = env
            .shell(
                &["-u", "http://127.0.0.1:9/client/api", "-k", "CLIKEY", "-s", "CLISECRET"],
                &format!("{change}\nlist zones\nexit\n"),
            )
            .await;
        assert!(out.status.success(), "{change}: {}", stderr(&out));
        assert!(!stdout(&out).contains("Error"), "{change}: {}", stdout(&out));
        let requests = env.server.received_requests().await.unwrap();
        let bodies: Vec<String> = requests
            .iter()
            .map(|r| String::from_utf8_lossy(&r.body).into_owned())
            .collect();
        assert_eq!(bodies.len(), 2, "{change}: {bodies:?}");
        assert!(
            bodies[0].starts_with("command=login&") && bodies[0].contains("username=alice"),
            "{change}: {bodies:?}"
        );
        assert!(
            bodies[1].starts_with("command=listZones&") && bodies[1].contains("sessionkey=SESSION"),
            "{change}: {bodies:?}"
        );
        assert!(!bodies.iter().any(|b| b.contains("CLIKEY")), "{change}: {bodies:?}");
        let saved = std::fs::read_to_string(&config).unwrap();
        assert!(!saved.contains("CLI"), "{change}: {saved}");
    }
}
