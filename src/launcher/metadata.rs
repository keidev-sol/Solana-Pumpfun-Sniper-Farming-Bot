//! Pump.fun metadata upload. Pushes the image + token metadata to Pump.fun's
//! IPFS endpoint and returns the resulting `metadata_uri` to embed in `create`.
//!
//! ⚠️ The endpoint and field names are not a stable public API and have changed
//! before. If `metadata_uri` is set in config, the launcher skips this entirely
//! and uses it directly — that's the robust path for production.

use anyhow::{anyhow, Context, Result};
use tracing::info;

use crate::config::LaunchCfg;

const PUMP_IPFS_ENDPOINT: &str = "https://pump.fun/api/ipfs";

/// Upload image + metadata, returning the metadata URI.
pub async fn upload(cfg: &LaunchCfg) -> Result<String> {
    if cfg.image_path.is_empty() {
        return Err(anyhow!("launch.image_path empty and metadata_uri not set; nothing to upload"));
    }
    let image_bytes = std::fs::read(&cfg.image_path)
        .with_context(|| format!("reading image {}", cfg.image_path))?;
    let file_name = std::path::Path::new(&cfg.image_path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("image.png")
        .to_string();

    let part = reqwest::multipart::Part::bytes(image_bytes)
        .file_name(file_name)
        .mime_str("image/png")?;
    let form = reqwest::multipart::Form::new()
        .part("file", part)
        .text("name", cfg.name.clone())
        .text("symbol", cfg.symbol.clone())
        .text("description", cfg.description.clone())
        .text("twitter", cfg.twitter.clone())
        .text("telegram", cfg.telegram.clone())
        .text("website", cfg.website.clone())
        .text("showName", "true");

    let client = reqwest::Client::new();
    let resp = client
        .post(PUMP_IPFS_ENDPOINT)
        .multipart(form)
        .send()
        .await
        .context("uploading metadata to pump.fun ipfs")?;
    if !resp.status().is_success() {
        return Err(anyhow!("metadata upload http {}", resp.status()));
    }
    let val: serde_json::Value = resp.json().await.context("parsing ipfs response")?;
    let uri = val
        .get("metadataUri")
        .or_else(|| val.get("metadata_uri"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("ipfs response missing metadataUri: {val}"))?
        .to_string();
    info!(%uri, "uploaded metadata");
    Ok(uri)
}
