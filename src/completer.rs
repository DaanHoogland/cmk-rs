//! Tab completion for the shell: verbs, nouns, parameter names, and parameter values, which
//! are fetched from the matching list API (`zoneid=<tab>` calls `listZones`).

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use cloudstack_rs::{ApiCatalog, ApiInfo, ApiParam, ParamType, Validation};
use rustyline::completion::{Completer, Pair};
use rustyline::highlight::Highlighter;
use rustyline::hint::Hinter;
use rustyline::validate::Validator;
use rustyline::{Context, Helper};
use serde_json::Value;

use crate::app::{App, COMMANDS, SHOW_SUBCOMMANDS, set_options};
use crate::args::{ALL_PAGES, EXCLUDE, FILEPATH, FILTER, PAGE, is_upload_api};

pub struct CmkHelper {
    pub app: Rc<RefCell<App>>,
    pub runtime: tokio::runtime::Handle,
}

impl Helper for CmkHelper {}
impl Hinter for CmkHelper {
    type Hint = String;
}
impl Highlighter for CmkHelper {}
impl Validator for CmkHelper {}

fn pair(display: impl Into<String>, replacement: impl Into<String>) -> Pair {
    Pair {
        display: display.into(),
        replacement: replacement.into(),
    }
}

/// Candidates from `words` that start with `prefix`, each followed by `suffix`.
fn matching<'a>(words: impl IntoIterator<Item = &'a str>, prefix: &str, suffix: &str) -> Vec<Pair> {
    let mut out: Vec<Pair> = words
        .into_iter()
        .filter(|w| w.starts_with(prefix))
        .map(|w| pair(w, format!("{w}{suffix}")))
        .collect();
    out.sort_by(|a, b| a.display.cmp(&b.display));
    out.dedup_by(|a, b| a.display == b.display);
    out
}

impl Completer for CmkHelper {
    type Candidate = Pair;

    fn complete(&self, line: &str, pos: usize, _ctx: &Context<'_>) -> rustyline::Result<(usize, Vec<Pair>)> {
        let head = &line[..pos];
        let mut words: Vec<&str> = head.split_whitespace().collect();
        let current = if head.is_empty() || head.ends_with(char::is_whitespace) {
            ""
        } else {
            words.pop().unwrap_or("")
        };
        let start = pos - current.len();
        let app = self.app.borrow();
        let catalog = app.catalog();

        let candidates = match words.as_slice() {
            [] => {
                let mut verbs: Vec<&str> = COMMANDS.iter().map(|(n, _)| *n).collect();
                if let Some(c) = &catalog {
                    verbs.extend(c.verbs());
                }
                matching(verbs, current, " ")
            }
            ["set"] => matching(set_options().iter().map(|(n, _)| *n), current, " "),
            ["switch"] => matching(["profile"], current, " "),
            ["show"] => matching(SHOW_SUBCOMMANDS.iter().copied(), current, ""),
            ["set" | "switch", "profile"] => matching(app.config.profiles().iter().map(String::as_str), current, ""),
            ["set", option] => {
                let options = set_options();
                let values = options
                    .iter()
                    .find(|(n, _)| n == option)
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default();
                matching(values, current, "")
            }
            [
                "help" | "api" | "exit" | "version" | "sync" | "set" | "switch" | "shell" | "show",
                ..,
            ] => Vec::new(),
            [verb] => match &catalog {
                Some(c) => {
                    let nouns: Vec<String> = c.with_verb(verb).map(ApiInfo::noun).collect();
                    matching(nouns.iter().map(String::as_str), current, " ")
                }
                None => Vec::new(),
            },
            [verb, noun, used @ ..] => {
                let Some(c) = &catalog else {
                    return Ok((start, Vec::new()));
                };
                let Some(api) = c.with_verb(verb).find(|a| a.noun() == *noun).cloned() else {
                    return Ok((start, Vec::new()));
                };
                drop(app);
                return Ok(self.complete_arg(c, &api, used, current, start, head));
            }
        };
        Ok((start, candidates))
    }
}

impl CmkHelper {
    fn complete_arg(
        &self,
        catalog: &ApiCatalog,
        api: &ApiInfo,
        used: &[&str],
        current: &str,
        start: usize,
        line: &str,
    ) -> (usize, Vec<Pair>) {
        let Some((name, value)) = current.split_once('=') else {
            // Parameter names, without the ones already given.
            let given: Vec<&str> = used.iter().filter_map(|w| w.split_once('=').map(|(k, _)| k)).collect();
            let mut names: Vec<&str> = api.params.iter().map(|p| p.name.as_str()).collect();
            names.extend([FILTER, EXCLUDE]);
            if is_upload_api(&api.name) {
                names.push(FILEPATH);
            }
            names.retain(|n| !given.contains(n));
            return (start, matching(names, current, "="));
        };
        let value_start = start + name.len() + 1;

        if name == PAGE && api.param(PAGE).is_some() {
            return (value_start, matching([ALL_PAGES], value, " "));
        }
        if name == FILTER || name == EXCLUDE {
            // Comma-separated response keys; complete the last one.
            let (done, last) = value.rsplit_once(',').unwrap_or(("", value));
            let done: Vec<&str> = done.split(',').collect();
            let keys: Vec<&str> = api
                .response
                .iter()
                .map(|f| f.name.as_str())
                .filter(|k| !k.is_empty() && !done.contains(k))
                .collect();
            return (value_start + value.len() - last.len(), matching(keys, last, ""));
        }
        let Some(param) = api.param(name) else {
            return (value_start, Vec::new());
        };
        if param.kind == ParamType::Boolean {
            return (value_start, matching(["true", "false"], value, " "));
        }
        if !self.app.borrow().config.core.autocomplete {
            return (value_start, Vec::new());
        }
        let Some(Lookup {
            api: list_api,
            args,
            value_field,
        }) = lookup_api(catalog, api, param, line)
        else {
            return (value_start, Vec::new());
        };
        let has_id = param.name.ends_with("id") || param.name.ends_with("ids") || list_api == "listUsageTypes";
        let mut options = self.fetch_options(&list_api, args, has_id, value_field.as_deref());
        if list_api == "listUsageTypes" {
            options.sort_by_key(|(v, _)| v.parse::<i64>().unwrap_or(i64::MAX));
        } else {
            options.sort();
        }
        let candidates = options
            .into_iter()
            .filter(|(v, detail)| v.starts_with(value) || (!detail.is_empty() && detail.starts_with(value)))
            .map(|(v, detail)| {
                let display = if detail.is_empty() {
                    v.clone()
                } else {
                    format!("{v} ({detail})")
                };
                pair(display, format!("{v} "))
            })
            .collect();
        (value_start, candidates)
    }

    /// Calls a list API and turns its items into (value, detail) options. With `value_field`,
    /// the options are the distinct values of that field instead.
    fn fetch_options(
        &self,
        api: &str,
        args: Vec<(&'static str, &'static str)>,
        has_id: bool,
        value_field: Option<&str>,
    ) -> Vec<(String, String)> {
        let Ok(client) = self.app.borrow_mut().client() else {
            return Vec::new();
        };
        let request = client.request(api).params(args).validation(Validation::Off);
        let response = self
            .runtime
            .block_on(async { tokio::time::timeout(Duration::from_secs(30), request.send()).await });
        let Ok(Ok(response)) = response else {
            return Vec::new();
        };
        if let Some(field) = value_field {
            return field_values(response.items(), field);
        }
        response
            .items()
            .iter()
            .filter_map(Value::as_object)
            .map(|item| {
                let s = |k: &str| match item.get(k) {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Number(n)) => n.to_string(),
                    _ => String::new(),
                };
                let mut name = s("name");
                if name.is_empty() {
                    name = s("username");
                }
                if name.is_empty() && !s("hypervisor").is_empty() && !s("hypervisorversion").is_empty() {
                    name = format!("{} {}", s("hypervisor"), s("hypervisorversion"));
                    if !s("osdisplayname").is_empty() {
                        name = format!("{}; {name}", s("osdisplayname"));
                    }
                }
                let detail = [s("displaytext"), s("description"), s("ipaddress")]
                    .into_iter()
                    .find(|d| !d.is_empty())
                    .unwrap_or_default();
                if has_id {
                    let id = s("id");
                    (id, if name.is_empty() { detail } else { name })
                } else if name.is_empty() {
                    (detail, String::new())
                } else {
                    (name, detail)
                }
            })
            .filter(|(v, _)| !v.is_empty())
            .collect()
    }
}

/// The distinct, non-empty values of `field` in `items`, as options without details.
fn field_values(items: &[Value], field: &str) -> Vec<(String, String)> {
    let mut values: Vec<String> = items
        .iter()
        .filter_map(|item| match item.get(field)? {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
        .filter(|v| !v.is_empty())
        .collect();
    values.sort();
    values.dedup();
    values.into_iter().map(|v| (v, String::new())).collect()
}

/// Where the values for a parameter come from.
#[derive(Debug, PartialEq)]
struct Lookup {
    /// The list API to call.
    api: String,
    args: Vec<(&'static str, &'static str)>,
    /// Offer this field of the items, not their ids or names.
    value_field: Option<String>,
}

/// `policy` -> `policies`, `disk` -> `disks`: the noun of the matching list API.
fn pluralize(noun: &str) -> String {
    let consonant_y =
        noun.len() > 1 && noun.ends_with('y') && !noun[..noun.len() - 1].ends_with(['a', 'e', 'i', 'o', 'u']);
    if noun.ends_with("ies") {
        noun.to_owned()
    } else if consonant_y {
        format!("{}ies", &noun[..noun.len() - 1])
    } else if noun.ends_with(['s', 'x', 'z']) || noun.ends_with("ch") || noun.ends_with("sh") {
        format!("{noun}es")
    } else {
        format!("{noun}s")
    }
}

/// Which list API supplies values for `param` of `api`, with the arguments to call it with.
/// The same heuristics as Go CloudMonkey, plus the parameter's `related` APIs.
fn lookup_api(catalog: &ApiCatalog, api: &ApiInfo, param: &ApiParam, line: &str) -> Option<Lookup> {
    if param.kind == ParamType::Map {
        return None;
    }
    // `list hosts version=`: the versions the hosts report, not some other API's versions
    // (such as the registered Kubernetes versions).
    if param.name.eq_ignore_ascii_case("version")
        && api.verb() == "list"
        && api.response.iter().any(|f| f.name.eq_ignore_ascii_case("version"))
    {
        return Some(Lookup {
            api: api.name.clone(),
            args: vec![("listall", "true")],
            value_field: Some("version".into()),
        });
    }
    let list_with_noun = |noun: &str| {
        catalog
            .with_verb("list")
            .find(|a| a.noun() == noun)
            .map(|a| a.name.clone())
    };
    let name = param.name.to_ascii_lowercase();
    let noun = match name.as_str() {
        "id" | "ids" => {
            let own = api.noun();
            if api.verb() != "list" && list_with_noun(&own).is_none() {
                pluralize(&own)
            } else {
                own
            }
        }
        "account" => "accounts".into(),
        "ipaddressid" => "publicipaddresses".into(),
        "storageid" => "storagepools".into(),
        "associatednetworkid" => "networks".into(),
        _ => {
            let base = if let Some(b) = name.strip_suffix("ids") {
                b.to_owned()
            } else if let Some(b) = name.strip_suffix("id") {
                b.to_owned()
            } else if name == "name" && api.noun().starts_with("configuration") {
                "configuration".into()
            } else {
                name.clone()
            };
            pluralize(&base)
        }
    };
    let found = list_with_noun(&noun)
        .or_else(|| {
            noun.contains("storage")
                .then(|| list_with_noun("storagepools"))
                .flatten()
        })
        .or_else(|| {
            param
                .related
                .iter()
                .filter(|r| r.to_ascii_lowercase().starts_with("list"))
                .find_map(|r| catalog.get(r).map(|a| a.name.clone()))
        })
        .or_else(|| {
            let mut candidates = catalog.with_verb("list").filter(|a| a.noun().contains(&name));
            match (candidates.next(), candidates.next()) {
                (Some(only), None) => Some(only.name.clone()),
                _ => None,
            }
        })?;

    let mut list_api = found;
    let mut args = vec![("listall", "true")];
    match catalog.get(&list_api).map(ApiInfo::noun).as_deref() {
        Some("templates") => args.push(("templatefilter", "executable")),
        Some("isos") => args.push(("isofilter", "executable")),
        Some("virtualmachines") => args.push(("projectid", "-1")),
        _ => {}
    }
    if list_api == "listHosts" && api.name != "provisionCertificate" {
        args.push(("type", "Routing"));
    } else if api.name == "migrateSystemVm" && list_api == "listVirtualMachines" {
        list_api = "listSystemVms".into();
    } else if api.name == "associateIpAddress" {
        args.push(("state", "Free"));
    } else if api.name == "listServiceOfferings" && name == "id" && line.contains("issystem=true") {
        args.push(("issystem", "true"));
    }
    Some(Lookup {
        api: list_api,
        args,
        value_field: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn catalog() -> ApiCatalog {
        ApiCatalog::from_list_apis(&json!({"count": 10, "api": [
            {"name": "listHosts", "isasync": false,
             "params": [{"name": "version", "type": "string"}, {"name": "zoneid", "type": "uuid"}],
             "response": [{"name": "id"}, {"name": "name"}, {"name": "version"}]},
            {"name": "listRouters", "isasync": false,
             "params": [{"name": "version", "type": "string"}],
             "response": [{"name": "name"}, {"name": "version"}]},
            {"name": "listKubernetesSupportedVersions", "isasync": false, "params": [], "response": []},
            {"name": "listWidgets", "isasync": false,
             "params": [{"name": "version", "type": "string"}], "response": [{"name": "name"}]},
            {"name": "listZones", "isasync": false, "params": [], "response": []},
            {"name": "listNetworkOfferings", "isasync": false, "params": [], "response": []},
            {"name": "listStoragePools", "isasync": false, "params": [], "response": []},
            {"name": "listAlerts", "isasync": false, "params": [], "response": []},
            {"name": "listTemplates", "isasync": false, "params": [], "response": []},
            {"name": "deployVirtualMachine", "isasync": true, "params": [
                {"name": "zoneid", "type": "uuid", "required": true},
                {"name": "templateid", "type": "uuid", "required": true},
                {"name": "storageid", "type": "uuid"},
                {"name": "details", "type": "map"},
                {"name": "networkofferingid", "type": "uuid"}
            ], "response": []},
            {"name": "deleteAlerts", "isasync": false, "params": [{"name": "ids", "type": "list"}], "response": []}
        ]}))
        .unwrap()
    }

    fn lookup(api: &str, param: &str) -> Option<(String, Vec<(&'static str, &'static str)>)> {
        let c = catalog();
        let api = c.get(api).unwrap();
        lookup_api(&c, api, api.param(param).unwrap(), "").map(|l| (l.api, l.args))
    }

    #[test]
    fn plurals() {
        assert_eq!(pluralize("policy"), "policies");
        assert_eq!(pluralize("day"), "days");
        assert_eq!(pluralize("disk"), "disks");
        assert_eq!(pluralize("address"), "addresses");
        assert_eq!(pluralize("policies"), "policies");
    }

    #[test]
    fn finds_list_apis() {
        assert_eq!(lookup("deployVirtualMachine", "zoneid").unwrap().0, "listZones");
        assert_eq!(
            lookup("deployVirtualMachine", "storageid").unwrap().0,
            "listStoragePools"
        );
        assert_eq!(
            lookup("deployVirtualMachine", "networkofferingid").unwrap().0,
            "listNetworkOfferings"
        );
        let (api, args) = lookup("deployVirtualMachine", "templateid").unwrap();
        assert_eq!(api, "listTemplates");
        assert!(args.contains(&("templatefilter", "executable")));
        assert_eq!(lookup("deleteAlerts", "ids").unwrap().0, "listAlerts");
        assert!(lookup("deployVirtualMachine", "details").is_none());
    }

    #[test]
    fn versions_come_from_the_list_api_itself() {
        let c = catalog();
        for name in ["listHosts", "listRouters"] {
            let api = c.get(name).unwrap();
            assert_eq!(
                lookup_api(&c, api, api.param("version").unwrap(), ""),
                Some(Lookup {
                    api: name.into(),
                    args: vec![("listall", "true")],
                    value_field: Some("version".into()),
                })
            );
        }
        // Without a `version` response field the usual heuristics apply.
        let api = c.get("listWidgets").unwrap();
        let found = lookup_api(&c, api, api.param("version").unwrap(), "").unwrap();
        assert_eq!(found.api, "listKubernetesSupportedVersions");
        assert_eq!(found.value_field, None);
        // Other parameters of the same API are unaffected.
        assert_eq!(lookup("listHosts", "zoneid").unwrap().0, "listZones");
    }

    #[test]
    fn field_values_are_distinct() {
        let items = [
            json!({"name": "r-1", "version": "4.22.1.0", "ipaddress": "10.0.0.1"}),
            json!({"name": "r-2", "version": "4.22.1.0"}),
            json!({"name": "r-3", "version": "4.21.0.0"}),
            json!({"name": "r-4", "version": ""}),
            json!({"name": "r-5"}),
        ];
        assert_eq!(
            field_values(&items, "version"),
            [
                ("4.21.0.0".to_owned(), String::new()),
                ("4.22.1.0".to_owned(), String::new())
            ]
        );
    }
}
