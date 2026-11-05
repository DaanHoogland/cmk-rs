//! Uploading files after `getUploadParamsForIso/Template/Volume`.
//!
//! Those APIs return a `getuploadparams` object with a `postURL` on secondary storage and a
//! signature; the file itself is then POSTed there as `multipart/form-data`.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::TryStreamExt;
use indicatif::{ProgressBar, ProgressStyle};
use reqwest::multipart::{Form, Part};
use serde_json::{Map, Value};
use tokio_util::io::ReaderStream;

/// Uploads `files` with the parameters in an API response. Reports per file; fails when any
/// file failed.
pub async fn upload_files(response: &Map<String, Value>, files: &[PathBuf], verify_cert: bool) -> Result<()> {
    let params = response
        .get("getuploadparams")
        .and_then(Value::as_object)
        .context("invalid response format for getuploadparams")?;
    let field = |key: &str| -> Result<String> {
        match params.get(key) {
            Some(Value::String(s)) => Ok(s.clone()),
            Some(Value::Null) | None => bail!("missing required key '{key}' in getuploadparams response"),
            Some(other) => Ok(other.to_string()),
        }
    };
    let (url, signature, expires, metadata) = (
        field("postURL")?,
        field("signature")?,
        field("expires")?,
        field("metadata")?,
    );

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(24 * 3600))
        .danger_accept_invalid_certs(!verify_cert)
        .build()?;
    println!(
        "Uploading files: {}",
        files
            .iter()
            .map(|f| f.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
    let mut failed = 0;
    for (i, path) in files.iter().enumerate() {
        let label = format!("[{}/{}] {}", i + 1, files.len(), file_name(path));
        match upload_one(&http, &url, &signature, &expires, &metadata, path, &label).await {
            Ok(()) => println!("{label} ✅"),
            Err(e) => {
                println!("{label} upload failed: {e:#}");
                failed += 1;
            }
        }
    }
    if failed > 0 {
        bail!("{failed} out of {} files failed to upload", files.len());
    }
    println!("All files uploaded successfully.");
    Ok(())
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

async fn upload_one(
    http: &reqwest::Client,
    url: &str,
    signature: &str,
    expires: &str,
    metadata: &str,
    path: &Path,
    label: &str,
) -> Result<()> {
    let file = tokio::fs::File::open(path)
        .await
        .with_context(|| format!("cannot open {}", path.display()))?;
    let size = file.metadata().await?.len();

    let bar = if std::io::stderr().is_terminal() {
        let bar = ProgressBar::new(size);
        bar.set_style(
            ProgressStyle::with_template("{msg} [{bar:24}] {percent}% {bytes}/{total_bytes} {bytes_per_sec}")
                .unwrap()
                .progress_chars("=> "),
        );
        bar.set_message(label.to_owned());
        bar
    } else {
        ProgressBar::hidden()
    };
    let progress = bar.clone();
    let stream = ReaderStream::new(file).inspect_ok(move |chunk| progress.inc(chunk.len() as u64));
    let part = Part::stream_with_length(reqwest::Body::wrap_stream(stream), size)
        .file_name(file_name(path))
        .mime_str("application/octet-stream")?;

    let resp = http
        .post(url)
        .header("x-signature", signature)
        .header("x-expires", expires)
        .header("x-metadata", metadata)
        .multipart(Form::new().part("file", part))
        .send()
        .await;
    bar.finish_and_clear();
    let resp = resp?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        bail!("HTTP {status}: {}", body.trim());
    }
    Ok(())
}
