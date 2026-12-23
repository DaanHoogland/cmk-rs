# cmk-rs

A Rust port of [CloudMonkey](https://github.com/apache/cloudstack-cloudmonkey) (`cmk`), the
Apache CloudStack command line interface. It is built on [`cloudstack-rs`](https://github.com/DaanHoogland/cloudstack-rs),
which handles signing, sessions, async jobs and API metadata. This crate holds only the CLI.

```sh
cargo build --release          # binary: target/release/cmk
cmk list zones                  # run one API and exit
cmk                             # interactive shell with tab completion
```

## Compatible with Go CloudMonkey

- **Same files.** It reads and writes `~/.cmk/config` (go-ini format: core options at the top,
  one `[section]` per profile). It also uses `~/.cmk/profiles/<profile>.cache` (the raw
  `listApis` response) and `~/.cmk/history`. Go `cmk` and this one can share a config and the
  API caches in both directions.
- **Same flags and environment variables:** `-o -p -d -c -u -k -s -v -h`, and `CMK_OUTPUT`,
  `CMK_PROFILE`, `CMK_DEBUG`, `CMK_CONFIG`, `CMK_URL`, `CMK_API_KEY`, `CMK_SECRET_KEY`. Flags
  win over the environment.
- **Same commands:** `sync`, `set <option> <value>`, `switch profile <name>`, `help [api]`,
  `version`, `exit`, plus any API as `listZones` or `list zones`, and `<api> -h` for its
  documentation.
- **Listing profiles:** `show profiles` (or `switch profile` without a name) lists each
  profile's name, URL and whether it is active, in the `-o` output format. Keys, passwords
  and any `user:password@` in a URL are never printed.
- **Same API arguments:** `name=value`, `name=@file` (value read from the file), map
  parameters as `details[0].cpuNumber=2`, and the pseudo-parameters `filter=a,b`,
  `exclude=a,b` and `filepath=` (uploads for `getUploadParamsForIso/Template/Volume`).
- **Same output formats:** `json` (default), `text`, `table`, `column`, `csv`.
- **Same shell:** profile prompt (`-fips` with HmacSHA512), completion of verbs, nouns,
  parameters, booleans and filter keys. Parameter values are completed live from the matching
  list API (`zoneid=<tab>` calls `listZones`), using Go cmk's heuristics plus the `related`
  metadata from `listApis`. A line containing `|` is handed to bash, and Ctrl-C abandons a
  running call. `!<command>` or `shell <command>` runs a local command with `$SHELL -c`
  (`sh -c` if unset, `cmd /C` on Windows), e.g. `!ls -lR /etc/cloudstack/extensions/`.
- **Same authentication:** API key and secret, or username, password and domain (session
  login, 2FA prompt). The signature algorithm is `auto`, `HmacSHA1` or `HmacSHA512`. When a
  profile has both and the server rejects its keys, cmk logs in with the username and
  password instead, for the rest of the session (not for keys given with `-k`/`-s`).
  `postrequest`, `verifycert`, `timeout` and `asyncblock` behave as in Go cmk.

## Deliberate differences

- **No bundled API list.** Go cmk falls back to an embedded 5.5 MB `apis.json` when a
  profile has no cache. This port runs `sync` automatically the first time an API is called.
  `set`, `switch` and the like work without a server.
- **Parameters are checked against the cache before sending.** Missing required parameters
  stop the call. Unknown names (with "did you mean"), malformed booleans and numbers, and
  over-long strings produce warnings, and the call still goes out. A mistyped API name gets
  suggestions.
- **Errors go to stderr, and every failure exits 1.** That includes missing parameters, which
  Go cmk prints to stdout with exit 0. stdout carries only API output, so
  `cmk ... | jq` stays clean.
- **Command-line overrides are never saved.** In Go cmk, `-u`, `-k`, `-s` and `-o` can end up
  in the config file when a later `set` saves it. Here they apply to the current run only.
- **Keys from the command line replace all stored credentials.** As in Go cmk since
  apache/cloudstack-cloudmonkey#232: `-u`, `-k` and `-s` (or their environment variables)
  apply on top of `-p`, and with `-k` or `-s` the profile's keys, username and password are not
  used at all; giving only one of the two keys is an error. In the shell, `switch profile`,
  `set profile` and setting `url` or credentials drop them, including for `|` pipelines.
- **Changing credentials in the shell chooses which ones the session uses**
  (apache/cloudstack-cloudmonkey#188). After `set apikey` or `set secretkey`, only keys are
  used: a rejected key is an error, never a login with the stored username and password.
  After `set username` or `set domain` to another value, the stored keys are not used. The
  values are saved as usual. Only the choice is per session, and `switch profile` or
  `set profile` resets it.
- **Text, table, column and CSV output is deterministic.** Keys are sorted, where Go iterates
  maps in random order. Nested values are printed as compact JSON. Tables are not wrapped.
- **Signing and transport come from cloudstack-rs.** Java-compatible URL encoding (values
  containing `~` sign correctly), 10-minute signature expiry instead of 15, and automatic
  re-login on an expired session. Async jobs are polled with backoff, bounded by `timeout`.
- **With `signaturealgorithm = auto`, the detected algorithm is not written back** to the
  config file. It is detected again in each new process, which costs at most one extra
  request.
- **`page=all` fetches every page** of a list API and prints them as one response
  (apache/cloudstack-cloudmonkey#153, not in Go cmk): `list virtualmachines page=all`. Pages
  hold `pagesize` items when given, otherwise 500; filters and output formats apply to the
  whole result.
- **`-d` debug output** goes to stderr through `tracing`, with secrets in parameters masked.
  `set debug true` turns it on in the shell.

## Layout

| File | Contents |
|---|---|
| `src/main.rs` | flags, environment, one-shot run vs. shell loop |
| `src/app.rs` | commands, API execution, help |
| `src/config.rs` | `~/.cmk/config` (go-ini compatible reader/writer), profiles, caches |
| `src/args.rs` | `name=value` parsing, pseudo-parameters |
| `src/output.rs` | output formats, `filter`/`exclude` |
| `src/completer.rs` | tab completion, list-API lookup heuristics |
| `src/upload.rs` | multipart upload after `getUploadParamsFor*` |
| `src/ui.rs` | spinner, prompt, colours, logging |

## Tests

`cargo test` runs unit tests and end-to-end tests (`tests/cli.rs`). The end-to-end tests start
the `cmk` binary against a mock management server, with `HOME` pointed at a temporary
directory.

GitHub Actions runs two workflows:

- **Build** (`.github/workflows/build.yml`, every push to `main` and every pull request):
  `cargo fmt --check`, `cargo clippy -D warnings`, and `cargo test` on Linux and macOS, with
  both stable Rust and the minimum supported version (1.95).
- **Simulator CI** (`.github/workflows/simulator.yml`, pull requests or a manual run): builds
  the latest Apache CloudStack release with the simulator, deploys two advanced zones with
  Marvin, and runs `cmk` against it: sync, listing with filters and output formats, create
  and async APIs, API keys from flags and environment variables, and switching profiles.
  A manual run can pick another CloudStack tag or branch.

## License

Licensed under the [Apache License, Version 2.0](LICENSE). See [NOTICE](NOTICE) for attribution.
