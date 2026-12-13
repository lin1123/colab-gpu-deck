use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chrono::{Duration, Utc};
use futures_util::{stream, StreamExt};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;

/// Least-privilege Google Drive scope: only accesses files/folders created by this app,
/// while still supporting `about.get` storage quota queries.
pub const GDRIVE_OAUTH_SCOPES: &str =
    "openid email profile https://www.googleapis.com/auth/drive.file";
const GDRIVE_API_BASE: &str = "https://www.googleapis.com/drive/v3";

#[derive(Debug, Error)]
pub enum GdriveError {
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("Google Drive API error (HTTP {0}): {1}")]
    Api(u16, String),
    #[error("Google Drive parse error: {0}")]
    Parse(String),
    #[error("Google Drive configuration error: {0}")]
    Config(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GdriveStats {
    pub account_email: String,
    pub root_folder: String,
    pub cached_count: u32,
    pub cached_size_gb: f64,
    pub drive_total_gb: f64,
    pub drive_used_gb: f64,
}

#[derive(Debug, Clone)]
pub struct DriveAboutInfo {
    pub account_email: String,
    pub drive_total_gb: f64,
    pub drive_used_gb: f64,
}

pub fn normalize_root_folder(raw: &str) -> String {
    let cleaned = raw
        .trim()
        .trim_matches('/')
        .trim_matches('\\')
        .replace(['\'', '"', '\n', '\r'], "");
    if cleaned.is_empty() {
        "ColabGPUDeck".to_string()
    } else {
        cleaned
    }
}

/// Builds a complete `rclone.conf` for Google Drive and returns it as standard Base64
/// so remote bash scripts can decode it directly with `chmod 600` without shell quoting issues.
pub fn build_rclone_conf_base64(
    client_id: &str,
    client_secret: &str,
    access_token: &str,
    refresh_token: &str,
) -> String {
    let expiry = (Utc::now() + Duration::minutes(50)).to_rfc3339();
    let token_json = json!({
        "access_token": access_token,
        "token_type": "Bearer",
        "refresh_token": refresh_token,
        "expiry": expiry,
    })
    .to_string();

    let mut conf = format!(
        "[gdrive]\ntype = drive\nclient_id = {}\n",
        client_id.trim()
    );
    if !client_secret.trim().is_empty() {
        conf.push_str(&format!("client_secret = {}\n", client_secret.trim()));
    }
    conf.push_str("scope = drive.file\n");
    conf.push_str(&format!("token = {token_json}\n"));

    STANDARD.encode(conf.as_bytes())
}

pub fn parse_about_json(json_str: &str) -> Result<DriveAboutInfo, GdriveError> {
    let val: Value =
        serde_json::from_str(json_str).map_err(|e| GdriveError::Parse(e.to_string()))?;
    let account_email = val
        .pointer("/user/emailAddress")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let limit_bytes = val
        .pointer("/storageQuota/limit")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let usage_bytes = val
        .pointer("/storageQuota/usage")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);

    let to_gb = |bytes: u64| ((bytes as f64 / 1_073_741_824.0) * 10.0).round() / 10.0;
    Ok(DriveAboutInfo {
        account_email,
        drive_total_gb: to_gb(limit_bytes),
        drive_used_gb: to_gb(usage_bytes),
    })
}

pub fn sum_file_sizes_from_list_json(json_str: &str) -> Result<(usize, u64), GdriveError> {
    let val: Value =
        serde_json::from_str(json_str).map_err(|e| GdriveError::Parse(e.to_string()))?;
    let files = val
        .get("files")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut total_bytes: u64 = 0;
    for f in &files {
        if let Some(sz) = f
            .get("size")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<u64>().ok())
        {
            total_bytes = total_bytes.saturating_add(sz);
        }
    }
    Ok((files.len(), total_bytes))
}

async fn find_child_folder_id(
    client: &Client,
    access_token: &str,
    parent_id: &str,
    folder_name: &str,
) -> Result<Option<String>, GdriveError> {
    let escaped = folder_name.replace('\'', "\\'");
    let q = format!(
        "'{parent_id}' in parents and name = '{escaped}' and mimeType = 'application/vnd.google-apps.folder' and trashed = false"
    );
    let mut url = url::Url::parse(&format!("{GDRIVE_API_BASE}/files"))
        .map_err(|e| GdriveError::Parse(e.to_string()))?;
    url.query_pairs_mut()
        .append_pair("q", &q)
        .append_pair("fields", "files(id,name)")
        .append_pair("pageSize", "1");

    let resp = client.get(url).bearer_auth(access_token).send().await?;
    let status = resp.status().as_u16();
    let body = resp.text().await?;
    if status != 200 {
        return Err(GdriveError::Api(status, body));
    }
    let val: Value =
        serde_json::from_str(&body).map_err(|e| GdriveError::Parse(e.to_string()))?;
    let id = val
        .pointer("/files/0/id")
        .and_then(|v| v.as_str())
        .map(ToString::to_string);
    Ok(id)
}

async fn list_child_folder_ids(
    client: &Client,
    access_token: &str,
    parent_id: &str,
) -> Result<Vec<String>, GdriveError> {
    let q = format!(
        "'{parent_id}' in parents and mimeType = 'application/vnd.google-apps.folder' and trashed = false"
    );
    let mut url = url::Url::parse(&format!("{GDRIVE_API_BASE}/files"))
        .map_err(|e| GdriveError::Parse(e.to_string()))?;
    url.query_pairs_mut()
        .append_pair("q", &q)
        .append_pair("fields", "files(id)")
        .append_pair("pageSize", "100");

    let resp = client.get(url).bearer_auth(access_token).send().await?;
    let status = resp.status().as_u16();
    let body = resp.text().await?;
    if status != 200 {
        return Err(GdriveError::Api(status, body));
    }
    let val: Value =
        serde_json::from_str(&body).map_err(|e| GdriveError::Parse(e.to_string()))?;
    let ids = val
        .get("files")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.get("id").and_then(|v| v.as_str()).map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default();
    Ok(ids)
}

async fn sum_folder_direct_files(
    client: &Client,
    access_token: &str,
    folder_id: &str,
) -> Result<u64, GdriveError> {
    let q = format!(
        "'{folder_id}' in parents and mimeType != 'application/vnd.google-apps.folder' and trashed = false"
    );
    let mut url = url::Url::parse(&format!("{GDRIVE_API_BASE}/files"))
        .map_err(|e| GdriveError::Parse(e.to_string()))?;
    url.query_pairs_mut()
        .append_pair("q", &q)
        .append_pair("fields", "files(size)")
        .append_pair("pageSize", "200");

    let resp = client.get(url).bearer_auth(access_token).send().await?;
    let status = resp.status().as_u16();
    let body = resp.text().await?;
    if status != 200 {
        return Err(GdriveError::Api(status, body));
    }
    let (_, bytes) = sum_file_sizes_from_list_json(&body)?;
    Ok(bytes)
}

pub async fn fetch_drive_stats(
    client: &Client,
    access_token: &str,
    root_folder_raw: &str,
) -> Result<GdriveStats, GdriveError> {
    let root_folder = normalize_root_folder(root_folder_raw);

    let about_url = format!(
        "{GDRIVE_API_BASE}/about?fields=user(emailAddress),storageQuota(limit,usage)"
    );
    let about_resp = client
        .get(&about_url)
        .bearer_auth(access_token)
        .send()
        .await?;
    let status = about_resp.status().as_u16();
    let about_body = about_resp.text().await?;
    if status != 200 {
        return Err(GdriveError::Api(status, about_body));
    }
    let about = parse_about_json(&about_body)?;

    let mut cached_count: u32 = 0;
    let mut total_bytes: u64 = 0;

    if let Ok(Some(root_id)) = find_child_folder_id(client, access_token, "root", &root_folder).await
    {
        for category in ["models", "comfy_models"] {
            let Ok(Some(cat_id)) =
                find_child_folder_id(client, access_token, &root_id, category).await
            else {
                continue;
            };
            let Ok(model_dirs) = list_child_folder_ids(client, access_token, &cat_id).await else {
                continue;
            };
            cached_count += model_dirs.len() as u32;
            let sizes: Vec<u64> = stream::iter(model_dirs)
                .map(|dir_id| async move {
                    sum_folder_direct_files(client, access_token, &dir_id)
                        .await
                        .unwrap_or(0)
                })
                .buffer_unordered(4)
                .collect()
                .await;
            for sz in sizes {
                total_bytes = total_bytes.saturating_add(sz);
            }
        }
    }

    let cached_size_gb = ((total_bytes as f64 / 1_073_741_824.0) * 10.0).round() / 10.0;
    Ok(GdriveStats {
        account_email: about.account_email,
        root_folder,
        cached_count,
        cached_size_gb,
        drive_total_gb: about.drive_total_gb,
        drive_used_gb: about.drive_used_gb,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_root_folder_safely() {
        assert_eq!(normalize_root_folder("  /ColabGPUDeck/  "), "ColabGPUDeck");
        assert_eq!(normalize_root_folder(""), "ColabGPUDeck");
        assert_eq!(normalize_root_folder("MyModels/Sub"), "MyModels/Sub");
    }

    #[test]
    fn builds_decodable_rclone_conf() {
        let b64 = build_rclone_conf_base64("cid-123", "csec-456", "acc-tok", "ref-tok");
        let decoded = String::from_utf8(STANDARD.decode(b64).expect("decode")).expect("utf8");
        assert!(decoded.contains("[gdrive]"));
        assert!(decoded.contains("type = drive"));
        assert!(decoded.contains("client_id = cid-123"));
        assert!(decoded.contains("client_secret = csec-456"));
        assert!(decoded.contains("scope = drive.file"));
        assert!(decoded.contains("\"refresh_token\":\"ref-tok\""));
    }

    #[test]
    fn parses_about_quota_and_file_sizes() {
        let about = parse_about_json(
            r#"{"user":{"emailAddress":"vault@gmail.com"},"storageQuota":{"limit":"2199023255552","usage":"107374182400"}}"#,
        )
        .expect("parse about");
        assert_eq!(about.account_email, "vault@gmail.com");
        assert!((about.drive_total_gb - 2048.0).abs() < 0.2);
        assert!((about.drive_used_gb - 100.0).abs() < 0.2);

        let (count, bytes) = sum_file_sizes_from_list_json(
            r#"{"files":[{"size":"1073741824"},{"size":"2147483648"}]}"#,
        )
        .expect("parse files");
        assert_eq!(count, 2);
        assert_eq!(bytes, 3_221_225_472);
    }
}
