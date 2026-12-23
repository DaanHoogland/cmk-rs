//! Turning `name=value` words into API parameters.

use std::path::PathBuf;

use anyhow::{Result, bail};
use cloudstack_rs::{ParamValue, Params};

/// Pseudo-parameters handled by cmk itself; never sent to the server.
pub const FILTER: &str = "filter";
pub const EXCLUDE: &str = "exclude";
pub const FILEPATH: &str = "filepath";
/// `page=all`: fetch every page of a list API and print them as one response.
pub const PAGE: &str = "page";
pub const ALL_PAGES: &str = "all";

pub fn is_upload_api(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "getuploadparamsforiso" | "getuploadparamsforvolume" | "getuploadparamsfortemplate"
    )
}

#[derive(Debug, Default)]
pub struct ApiArgs {
    pub params: Params,
    pub filter: Vec<String>,
    pub exclude: Vec<String>,
    /// From `filepath=`, for the `getUploadParamsFor*` APIs.
    pub files: Option<Vec<PathBuf>>,
    /// `page=all` was given.
    pub all_pages: bool,
    /// Words that are not `name=value`; they are ignored.
    pub ignored: Vec<String>,
}

/// Parses the words after the API name.
///
/// * `name="quoted"`: surrounding double quotes are removed.
/// * `name=@path`: the value is the content of the file at `path`, when it exists.
/// * map parameters are written as `details[0].cpuNumber=2`, exactly as on the wire.
pub fn parse(words: &[String], upload_api: bool) -> Result<ApiArgs> {
    let mut out = ApiArgs::default();
    for word in words {
        let Some((key, value)) = word.split_once('=') else {
            out.ignored.push(word.clone());
            continue;
        };
        match key {
            FILTER => out.filter.extend(split_keys(value)),
            EXCLUDE => out.exclude.extend(split_keys(value)),
            FILEPATH if upload_api => out.files = Some(file_list(value)?),
            PAGE if value.eq_ignore_ascii_case(ALL_PAGES) => out.all_pages = true,
            _ => {
                let value = value
                    .strip_prefix('"')
                    .and_then(|v| v.strip_suffix('"'))
                    .unwrap_or(value);
                out.params.set(key, ParamValue::Value(read_at_file(value)));
            }
        }
    }
    Ok(out)
}

fn split_keys(value: &str) -> impl Iterator<Item = String> + '_ {
    value
        .split(',')
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(str::to_owned)
}

fn read_at_file(value: &str) -> String {
    if let Some(path) = value.strip_prefix('@')
        && std::path::Path::new(path).is_file()
    {
        match std::fs::read_to_string(path) {
            Ok(content) => {
                tracing::debug!(path, "parameter value read from file");
                return content;
            }
            Err(e) => tracing::warn!(path, error = %e, "could not read file; sending the value as given"),
        }
    }
    value.to_owned()
}

/// A comma-separated list of files that must all exist.
pub fn file_list(value: &str) -> Result<Vec<PathBuf>> {
    let paths: Vec<PathBuf> = value
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .collect();
    let missing: Vec<String> = paths
        .iter()
        .filter(|p| !p.is_file())
        .map(|p| p.display().to_string())
        .collect();
    if !missing.is_empty() {
        bail!("file(s) do not exist or are not accessible: {}", missing.join(", "));
    }
    if paths.is_empty() {
        bail!("no valid files to upload");
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(s: &[&str]) -> Vec<String> {
        s.iter().map(|w| w.to_string()).collect()
    }

    #[test]
    fn parses_params_and_pseudo_params() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("userdata.txt");
        std::fs::write(&file, "#cloud-config").unwrap();
        let at = format!("userdata=@{}", file.display());
        let a = parse(
            &words(&[
                "name=\"web 1\"",
                "details[0].cpuNumber=2",
                "filter=id, name,",
                "exclude=nic",
                &at,
                "stray",
                "filepath=/nope",
            ]),
            false,
        )
        .unwrap();
        assert_eq!(a.params.get("name"), Some(&ParamValue::Value("web 1".into())));
        assert_eq!(
            a.params.get("details[0].cpuNumber"),
            Some(&ParamValue::Value("2".into()))
        );
        assert_eq!(
            a.params.get("userdata"),
            Some(&ParamValue::Value("#cloud-config".into()))
        );
        // Not an upload API: filepath is an ordinary parameter.
        assert!(a.params.contains("filepath"));
        assert_eq!(a.filter, vec!["id", "name"]);
        assert_eq!(a.exclude, vec!["nic"]);
        assert_eq!(a.ignored, vec!["stray"]);
        assert!(!a.all_pages);
    }

    #[test]
    fn page_all_is_not_sent() {
        let a = parse(&words(&["page=ALL", "pagesize=2"]), false).unwrap();
        assert!(a.all_pages);
        assert!(!a.params.contains("page"));
        assert!(a.params.contains("pagesize"));
        let a = parse(&words(&["page=3"]), false).unwrap();
        assert!(!a.all_pages);
        assert_eq!(a.params.get("page"), Some(&ParamValue::Value("3".into())));
    }

    #[test]
    fn upload_files_must_exist() {
        let err = parse(&words(&["filepath=/does/not/exist"]), true).unwrap_err();
        assert!(err.to_string().contains("/does/not/exist"));
        let f = tempfile::NamedTempFile::new().unwrap();
        let a = parse(&words(&[&format!("filepath={}", f.path().display())]), true).unwrap();
        assert_eq!(a.files.unwrap().len(), 1);
        assert!(is_upload_api("getUploadParamsForTemplate"));
    }
}
