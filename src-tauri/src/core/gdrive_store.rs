use crate::core::models::ModelKind;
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
pub const GDRIVE_SCOPE_FILE: &str =
    "openid email profile https://www.googleapis.com/auth/drive.file";
/// Full Google Drive scope: allows reading model weight folders manually uploaded by the user.
pub const GDRIVE_SCOPE_FULL: &str =
    "openid email profile https://www.googleapis.com/auth/drive";
const GDRIVE_API_BASE: &str = "https://www.googleapis.com/drive/v3";
const COMFY_CATEGORY_DIRS: &[&str] = &[
    "checkpoints",
    "diffusion_models",
    "unet",
    "text_encoders",
    "clip",
    "vae",
    "loras",
    "clip_vision",
    "controlnet",
    "upscale_models",
    "embeddings",
    "style_models",
];

pub fn oauth_scopes_for_mode(scope_mode: &str) -> &'static str {
    if scope_mode == "drive_full" {
        GDRIVE_SCOPE_FULL
    } else {
        GDRIVE_SCOPE_FILE
    }
}

pub fn rclone_scope_for_mode(scope_mode: &str) -> &'static str {
    if scope_mode == "drive_full" {
        "drive"
    } else {
        "drive.file"
    }
}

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
    pub scope_mode: String,
    pub cached_count: u32,
    pub cached_size_gb: f64,
    pub drive_total_gb: f64,
    pub drive_used_gb: f64,
    pub outputs_folder_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GdriveDiscoveredModel {
    pub id: String,
    pub name: String,
    pub kind: ModelKind,
    pub drive_path: String,
    pub size_gb: f64,
    pub file_count: usize,
    pub gguf_file: Option<String>,
    pub mmproj_file: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DriveAboutInfo {
    pub account_email: String,
    pub drive_total_gb: f64,
    pub drive_used_gb: f64,
}

#[derive(Debug, Clone)]
struct DriveFileEntry {
    id: String,
    name: String,
    size: u64,
    is_folder: bool,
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

pub fn build_outputs_folder_url(outputs_folder_id: Option<&str>, root_folder: &str) -> String {
    if let Some(id) = outputs_folder_id.map(str::trim).filter(|s| !s.is_empty()) {
        format!("https://drive.google.com/drive/folders/{id}")
    } else {
        let folder = normalize_root_folder(root_folder);
        format!("https://drive.google.com/drive/search?q={folder}")
    }
}

/// Builds a base64-encoded Google OAuth2 authorized-user JSON payload consumed by the
/// official Google Python Drive SDK (`google.oauth2.credentials.Credentials`) on Colab runtimes.
pub fn build_gdrive_auth_json_base64(
    client_id: &str,
    client_secret: &str,
    access_token: &str,
    refresh_token: &str,
) -> String {
    let mut obj = json!({
        "token": access_token,
        "refresh_token": refresh_token,
        "token_uri": "https://oauth2.googleapis.com/token",
        "client_id": client_id.trim(),
    });
    if !client_secret.trim().is_empty() {
        obj["client_secret"] = json!(client_secret.trim());
    }
    STANDARD.encode(obj.to_string().as_bytes())
}

/// Builds a complete `rclone.conf` for Google Drive and returns it as standard Base64
/// so remote bash scripts can decode it directly with `chmod 600` without shell quoting issues.
#[allow(dead_code)]
pub fn build_rclone_conf_base64(
    client_id: &str,
    client_secret: &str,
    access_token: &str,
    refresh_token: &str,
    scope_mode: &str,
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
    let scope = rclone_scope_for_mode(scope_mode);
    conf.push_str(&format!("scope = {scope}\n"));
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

pub fn infer_comfy_kind(folder_name: &str) -> ModelKind {
    let lower = folder_name.to_lowercase();
    if lower.contains("video")
        || lower.contains("wan")
        || lower.contains("minimax")
        || lower.contains("hunyuan")
        || lower.contains("ltx")
        || lower.contains("cogvideo")
        || lower.contains("mochi")
        || lower.contains("i2v")
        || lower.contains("t2v")
    {
        ModelKind::Video
    } else {
        ModelKind::Image
    }
}

pub fn is_comfy_category_dir(name: &str) -> bool {
    let lower = name.to_lowercase();
    COMFY_CATEGORY_DIRS.contains(&lower.as_str())
}

fn is_standard_comfy_models_entries(entries: &[DriveFileEntry]) -> bool {
    entries
        .iter()
        .any(|e| e.is_folder && is_comfy_category_dir(&e.name))
}

pub fn infer_comfy_kind_from_filenames(file_names: &[String]) -> ModelKind {
    if file_names
        .iter()
        .any(|n| infer_comfy_kind(n) == ModelKind::Video)
    {
        ModelKind::Video
    } else {
        ModelKind::Image
    }
}

pub fn select_primary_gguf_and_mmproj(file_names: &[String]) -> (Option<String>, Option<String>) {
    let mut mmproj: Option<String> = None;
    let mut ggufs: Vec<&String> = Vec::new();
    for name in file_names {
        let lower = name.to_lowercase();
        if !lower.ends_with(".gguf") {
            continue;
        }
        if lower.contains("mmproj") {
            if mmproj.is_none() || lower.contains("f16") {
                mmproj = Some(name.clone());
            }
        } else {
            ggufs.push(name);
        }
    }
    ggufs.sort();
    // Prefer shard 00001-of-* if the model is split across multiple GGUF files
    let primary = ggufs
        .iter()
        .find(|n| n.to_lowercase().contains("-00001-of-"))
        .or_else(|| ggufs.first())
        .map(|s| (*s).clone());
    (primary, mmproj)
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
        .append_pair("pageSize", "1")
        .append_pair("supportsAllDrives", "true")
        .append_pair("includeItemsFromAllDrives", "true");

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

async fn find_folder_by_path(
    client: &Client,
    access_token: &str,
    path: &str,
) -> Result<Option<String>, GdriveError> {
    let normalized = normalize_root_folder(path);
    let mut current_id = "root".to_string();
    for segment in normalized.split('/').filter(|s| !s.is_empty()) {
        let Some(next_id) =
            find_child_folder_id(client, access_token, &current_id, segment).await?
        else {
            return Ok(None);
        };
        current_id = next_id;
    }
    Ok(Some(current_id))
}

async fn list_child_entries(
    client: &Client,
    access_token: &str,
    parent_id: &str,
) -> Result<Vec<DriveFileEntry>, GdriveError> {
    let q = format!("'{parent_id}' in parents and trashed = false");
    let mut out = Vec::new();
    let mut page_token: Option<String> = None;

    for _ in 0..5 {
        let mut url = url::Url::parse(&format!("{GDRIVE_API_BASE}/files"))
            .map_err(|e| GdriveError::Parse(e.to_string()))?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs
                .append_pair("q", &q)
                .append_pair("fields", "nextPageToken,files(id,name,size,mimeType)")
                .append_pair("pageSize", "200")
                .append_pair("supportsAllDrives", "true")
                .append_pair("includeItemsFromAllDrives", "true");
            if let Some(ref tok) = page_token {
                pairs.append_pair("pageToken", tok);
            }
        }

        let resp = client.get(url).bearer_auth(access_token).send().await?;
        let status = resp.status().as_u16();
        let body = resp.text().await?;
        if status != 200 {
            return Err(GdriveError::Api(status, body));
        }
        let val: Value =
            serde_json::from_str(&body).map_err(|e| GdriveError::Parse(e.to_string()))?;
        if let Some(arr) = val.get("files").and_then(|v| v.as_array()) {
            for item in arr {
                let Some(id) = item.get("id").and_then(|v| v.as_str()) else {
                    continue;
                };
                let name = item
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let size = item
                    .get("size")
                    .and_then(|v| v.as_str())
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                let is_folder = item
                    .get("mimeType")
                    .and_then(|v| v.as_str())
                    .map(|m| m == "application/vnd.google-apps.folder")
                    .unwrap_or(false);
                out.push(DriveFileEntry {
                    id: id.to_string(),
                    name,
                    size,
                    is_folder,
                });
            }
        }
        page_token = val
            .get("nextPageToken")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if page_token.is_none() {
            break;
        }
    }
    Ok(out)
}

async fn inspect_model_folder_summary(
    client: &Client,
    access_token: &str,
    folder_id: &str,
) -> Result<(usize, u64, Vec<String>), GdriveError> {
    let mut file_count = 0_usize;
    let mut total_bytes = 0_u64;
    let mut file_names = Vec::new();
    let mut queue: Vec<(String, u8)> = vec![(folder_id.to_string(), 0)];
    let mut visited = 0_usize;

    while let Some((cur_id, depth)) = queue.pop() {
        if visited >= 40 {
            break;
        }
        visited += 1;
        let entries = match list_child_entries(client, access_token, &cur_id).await {
            Ok(list) => list,
            Err(e) if depth == 0 => return Err(e),
            Err(_) => continue,
        };
        for e in entries {
            if e.is_folder {
                if depth < 2 {
                    queue.push((e.id, depth + 1));
                }
            } else {
                file_count += 1;
                total_bytes = total_bytes.saturating_add(e.size);
                file_names.push(e.name);
            }
        }
    }

    Ok((file_count, total_bytes, file_names))
}

pub async fn fetch_drive_stats(
    client: &Client,
    access_token: &str,
    root_folder_raw: &str,
    scope_mode: &str,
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
    let mut outputs_folder_id: Option<String> = None;

    if let Ok(Some(root_id)) = find_folder_by_path(client, access_token, &root_folder).await {
        outputs_folder_id =
            match find_child_folder_id(client, access_token, &root_id, "comfy_outputs").await {
                Ok(Some(id)) => Some(id),
                _ => find_child_folder_id(client, access_token, &root_id, "output")
                    .await
                    .ok()
                    .flatten(),
            };

        for category in ["models", "llm_models", "comfy_models"] {
            let Ok(Some(cat_id)) =
                find_child_folder_id(client, access_token, &root_id, category).await
            else {
                continue;
            };
            let Ok(entries) = list_child_entries(client, access_token, &cat_id).await else {
                continue;
            };
            let is_native_comfy = category == "models" && is_standard_comfy_models_entries(&entries);
            let model_dirs: Vec<String> = entries
                .iter()
                .filter(|e| e.is_folder)
                .map(|e| e.id.clone())
                .collect();
            let loose_gguf_bytes: u64 = if category == "models" && !is_native_comfy {
                entries
                    .iter()
                    .filter(|e| !e.is_folder && e.name.to_lowercase().ends_with(".gguf"))
                    .map(|e| e.size)
                    .sum()
            } else {
                0
            };

            let sizes: Vec<(usize, u64)> = stream::iter(model_dirs)
                .map(|dir_id| async move {
                    inspect_model_folder_summary(client, access_token, &dir_id)
                        .await
                        .map(|(cnt, bytes, _)| (cnt, bytes))
                        .unwrap_or((0, 0))
                })
                .buffer_unordered(4)
                .collect()
                .await;

            if is_native_comfy {
                let mut total_files = 0_usize;
                for (cnt, sz) in sizes {
                    total_files += cnt;
                    total_bytes = total_bytes.saturating_add(sz);
                }
                if total_files > 0 {
                    cached_count += 1;
                }
            } else {
                cached_count += sizes.len() as u32;
                for (_, sz) in sizes {
                    total_bytes = total_bytes.saturating_add(sz);
                }
                if loose_gguf_bytes > 0 {
                    cached_count += 1;
                    total_bytes = total_bytes.saturating_add(loose_gguf_bytes);
                }
            }
        }
    }

    let cached_size_gb = ((total_bytes as f64 / 1_073_741_824.0) * 10.0).round() / 10.0;
    Ok(GdriveStats {
        account_email: about.account_email,
        root_folder,
        scope_mode: scope_mode.to_string(),
        cached_count,
        cached_size_gb,
        drive_total_gb: about.drive_total_gb,
        drive_used_gb: about.drive_used_gb,
        outputs_folder_id,
    })
}

/// Scans configured `<root_folder>` (and auto-checks `ComfyUI_Data` if present at Drive root),
/// supporting both native ComfyUI layout (`models/{checkpoints,diffusion_models,loras,vae,...}`)
/// and ColabGPUDeck layout (`models/<llm>/`, `llm_models/<llm>/`, `comfy_models/<comfy>/`).
pub async fn scan_drive_models(
    client: &Client,
    access_token: &str,
    root_folder_raw: &str,
) -> Result<Vec<GdriveDiscoveredModel>, GdriveError> {
    let root_folder = normalize_root_folder(root_folder_raw);
    let add_default_comfy = !root_folder.eq_ignore_ascii_case("ComfyUI_Data");
    let mut candidate_roots = vec![root_folder];
    if add_default_comfy {
        candidate_roots.push("ComfyUI_Data".to_string());
    }

    let mut discovered = Vec::new();
    for cand_root in candidate_roots {
        let Some(root_id) = find_folder_by_path(client, access_token, &cand_root).await? else {
            continue;
        };
        let root_leaf = cand_root.rsplit('/').next().unwrap_or(&cand_root);

        for (category, default_is_llm) in [
            ("models", true),
            ("llm_models", true),
            ("comfy_models", false),
        ] {
            let Ok(Some(cat_id)) =
                find_child_folder_id(client, access_token, &root_id, category).await
            else {
                continue;
            };
            let Ok(entries) = list_child_entries(client, access_token, &cat_id).await else {
                continue;
            };

            // Native ComfyUI tree inside `<root>/models/` (checkpoints/, diffusion_models/, vae/, loras/, upscale_models/, ...)
            if category == "models" && is_standard_comfy_models_entries(&entries) {
                let cat_folders: Vec<DriveFileEntry> =
                    entries.into_iter().filter(|e| e.is_folder).collect();
                let summaries: Vec<(usize, u64, Vec<String>)> = stream::iter(cat_folders)
                    .map(|folder| async move {
                        inspect_model_folder_summary(client, access_token, &folder.id)
                            .await
                            .unwrap_or((0, 0, Vec::new()))
                    })
                    .buffer_unordered(4)
                    .collect()
                    .await;

                let mut total_files = 0_usize;
                let mut total_bytes = 0_u64;
                let mut all_names = Vec::new();
                for (cnt, bytes, names) in summaries {
                    total_files += cnt;
                    total_bytes = total_bytes.saturating_add(bytes);
                    all_names.extend(names);
                }

                let size_gb = ((total_bytes as f64 / 1_073_741_824.0) * 10.0).round() / 10.0;
                let kind = infer_comfy_kind_from_filenames(&all_names);
                discovered.push(GdriveDiscoveredModel {
                    id: root_leaf.to_string(),
                    name: format!("{root_leaf} 模型库 (云盘 ComfyUI)"),
                    kind,
                    drive_path: format!("{cand_root}/models"),
                    size_gb,
                    file_count: total_files,
                    gguf_file: None,
                    mmproj_file: None,
                });
                continue;
            }

            let folders: Vec<DriveFileEntry> =
                entries.iter().filter(|e| e.is_folder).cloned().collect();
            let root_ref = &cand_root;

            let batch: Vec<GdriveDiscoveredModel> = stream::iter(folders)
                .map(|folder| async move {
                    let (file_count, bytes, names) =
                        inspect_model_folder_summary(client, access_token, &folder.id)
                            .await
                            .unwrap_or((0, 0, Vec::new()));
                    let size_gb = ((bytes as f64 / 1_073_741_824.0) * 10.0).round() / 10.0;
                    let (kind, gguf_file, mmproj_file) = if default_is_llm {
                        let (gguf, mmproj) = select_primary_gguf_and_mmproj(&names);
                        (ModelKind::Llm, gguf, mmproj)
                    } else {
                        (infer_comfy_kind(&folder.name), None, None)
                    };
                    GdriveDiscoveredModel {
                        id: folder.name.clone(),
                        name: format!("{} (云盘)", folder.name),
                        kind,
                        drive_path: format!("{root_ref}/{category}/{}", folder.name),
                        size_gb,
                        file_count,
                        gguf_file,
                        mmproj_file,
                    }
                })
                .buffer_unordered(4)
                .collect()
                .await;

            discovered.extend(batch);

            // Also discover loose .gguf files placed directly under models/ or llm_models/
            if default_is_llm {
                let loose_ggufs: Vec<&DriveFileEntry> = entries
                    .iter()
                    .filter(|e| !e.is_folder && e.name.to_lowercase().ends_with(".gguf"))
                    .collect();
                if !loose_ggufs.is_empty() {
                    let names: Vec<String> = loose_ggufs.iter().map(|e| e.name.clone()).collect();
                    let bytes: u64 = loose_ggufs.iter().map(|e| e.size).sum();
                    let size_gb = ((bytes as f64 / 1_073_741_824.0) * 10.0).round() / 10.0;
                    let (gguf_file, mmproj_file) = select_primary_gguf_and_mmproj(&names);
                    discovered.push(GdriveDiscoveredModel {
                        id: format!("{root_leaf}-gguf"),
                        name: format!("{root_leaf} GGUF (云盘)"),
                        kind: ModelKind::Llm,
                        drive_path: format!("{cand_root}/{category}"),
                        size_gb,
                        file_count: loose_ggufs.len(),
                        gguf_file,
                        mmproj_file,
                    });
                }
            }
        }
    }

    discovered.sort_by(|a, b| a.drive_path.cmp(&b.drive_path));
    discovered.dedup_by(|a, b| a.drive_path == b.drive_path);
    discovered.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(discovered)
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
    fn builds_decodable_rclone_conf_for_both_scopes() {
        let b64_file =
            build_rclone_conf_base64("cid-123", "csec-456", "acc-tok", "ref-tok", "drive_file");
        let decoded_file =
            String::from_utf8(STANDARD.decode(b64_file).expect("decode")).expect("utf8");
        assert!(decoded_file.contains("[gdrive]"));
        assert!(decoded_file.contains("scope = drive.file"));

        let b64_full =
            build_rclone_conf_base64("cid-123", "", "acc-tok", "ref-tok", "drive_full");
        let decoded_full =
            String::from_utf8(STANDARD.decode(b64_full).expect("decode")).expect("utf8");
        assert!(decoded_full.contains("scope = drive\n"));
        assert!(!decoded_full.contains("client_secret"));

        let sdk_b64 = build_gdrive_auth_json_base64("cid-123", "csec-456", "acc-tok", "ref-tok");
        let sdk_json: Value = serde_json::from_slice(&STANDARD.decode(sdk_b64).expect("decode sdk"))
            .expect("valid json");
        assert_eq!(sdk_json["client_id"], "cid-123");
        assert_eq!(sdk_json["client_secret"], "csec-456");
        assert_eq!(sdk_json["token"], "acc-tok");
        assert_eq!(sdk_json["refresh_token"], "ref-tok");
        assert_eq!(sdk_json["token_uri"], "https://oauth2.googleapis.com/token");
    }

    #[test]
    fn selects_sharded_gguf_and_mmproj_and_infers_comfy_kind() {
        let files = vec![
            "model-00002-of-00003.gguf".to_string(),
            "model-00001-of-00003.gguf".to_string(),
            "mmproj-model-f16.gguf".to_string(),
        ];
        let (gguf, mmproj) = select_primary_gguf_and_mmproj(&files);
        assert_eq!(gguf.as_deref(), Some("model-00001-of-00003.gguf"));
        assert_eq!(mmproj.as_deref(), Some("mmproj-model-f16.gguf"));
        assert_eq!(infer_comfy_kind("Wan2.1-I2V-14B"), ModelKind::Video);
        assert_eq!(infer_comfy_kind("Flux-Dev-FP8"), ModelKind::Image);
    }

    #[test]
    fn recognizes_standard_comfy_category_folders_and_video_filenames() {
        assert!(is_comfy_category_dir("checkpoints"));
        assert!(is_comfy_category_dir("diffusion_models"));
        assert!(is_comfy_category_dir("upscale_models"));
        assert!(is_comfy_category_dir("VAE"));
        assert!(!is_comfy_category_dir("Qwen3-32B-GGUF"));

        let comfy_entries = vec![
            DriveFileEntry {
                id: "1".to_string(),
                name: "checkpoints".to_string(),
                size: 0,
                is_folder: true,
            },
            DriveFileEntry {
                id: "2".to_string(),
                name: "loras".to_string(),
                size: 0,
                is_folder: true,
            },
        ];
        assert!(is_standard_comfy_models_entries(&comfy_entries));

        assert_eq!(
            infer_comfy_kind_from_filenames(&[
                "flux1-dev-fp8.safetensors".to_string(),
                "ae.safetensors".to_string(),
            ]),
            ModelKind::Image
        );
        assert_eq!(
            infer_comfy_kind_from_filenames(&[
                "wan2.1_i2v_720p_14B_fp8.safetensors".to_string(),
                "umt5_xxl_fp8.safetensors".to_string(),
            ]),
            ModelKind::Video
        );
    }

    #[test]
    fn builds_outputs_url_with_or_without_folder_id() {
        assert_eq!(
            build_outputs_folder_url(Some("abc123"), "ColabGPUDeck"),
            "https://drive.google.com/drive/folders/abc123"
        );
        assert_eq!(
            build_outputs_folder_url(None, "ColabGPUDeck"),
            "https://drive.google.com/drive/search?q=ColabGPUDeck"
        );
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
