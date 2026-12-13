use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum IntegrationError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Launch error: {0}")]
    Launch(String),
}

/// Opens a Windows Terminal (or PowerShell fallback) pre-configured with the fixed gateway env vars.
pub fn launch_codex_terminal(
    base_url: &str,
    api_key: &str,
    model_id: &str,
) -> Result<String, IntegrationError> {
    #[cfg(target_os = "windows")]
    {
        use std::process::Command;

        let ps_cmd = format!(
            "$env:OPENAI_BASE_URL='{}'; $env:OPENAI_API_KEY='{}'; $env:OPENAI_MODEL='{}'; Write-Host 'Colab GPU Deck -> Codex 已连接: {}' -ForegroundColor Green; if (Get-Command codex -ErrorAction SilentlyContinue) {{ codex }} else {{ Write-Host '提示: 本机未检测到 codex CLI，环境变量已注入，可直接运行其他 OpenAI 客户端。' -ForegroundColor Yellow }}",
            base_url.replace('\'', "''"),
            api_key.replace('\'', "''"),
            model_id.replace('\'', "''"),
            model_id.replace('\'', "''"),
        );

        let wt_attempt = Command::new("wt.exe")
            .args(["powershell.exe", "-NoExit", "-Command", &ps_cmd])
            .spawn();
        if wt_attempt.is_ok() {
            return Ok("已在 Windows Terminal 中启动 Codex 终端".to_string());
        }

        Command::new("powershell.exe")
            .args(["-NoExit", "-Command", &ps_cmd])
            .spawn()
            .map_err(|e| IntegrationError::Launch(format!("无法启动 PowerShell: {e}")))?;
        Ok("已在 PowerShell 中启动 Codex 终端".to_string())
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (base_url, api_key, model_id);
        Ok(format!(
            "当前为非 Windows 环境，请在终端执行: OPENAI_BASE_URL={base_url} OPENAI_API_KEY={api_key} codex"
        ))
    }
}

pub fn default_workbuddy_config_path() -> PathBuf {
    if let Some(base) = directories::BaseDirs::new() {
        return base
            .home_dir()
            .join(".workbuddy")
            .join("providers.json");
    }
    PathBuf::from(".workbuddy").join("providers.json")
}

/// Safely merges the fixed Colab GPU Deck endpoint into WorkBuddy's JSON config without wiping other fields.
pub fn sync_workbuddy_config(
    custom_path: Option<&str>,
    base_url: &str,
    api_key: &str,
    model_id: &str,
) -> Result<PathBuf, IntegrationError> {
    let path = match custom_path.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => default_workbuddy_config_path(),
    };
    write_workbuddy_json(&path, base_url, api_key, model_id)?;
    Ok(path)
}

pub fn write_workbuddy_json(
    path: &Path,
    base_url: &str,
    api_key: &str,
    model_id: &str,
) -> Result<(), IntegrationError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let mut root: Value = if path.exists() {
        let raw = fs::read_to_string(path)?;
        serde_json::from_str(&raw).unwrap_or_else(|_| json!({}))
    } else {
        json!({})
    };

    if !root.is_object() {
        root = json!({});
    }

    let providers = root
        .as_object_mut()
        .unwrap()
        .entry("providers")
        .or_insert_with(|| json!({}));
    if !providers.is_object() {
        *providers = json!({});
    }

    providers.as_object_mut().unwrap().insert(
        "colab-gpu-deck".to_string(),
        json!({
            "name": "Colab GPU Deck (固定通道)",
            "type": "openai",
            "baseUrl": base_url,
            "apiKey": api_key,
            "model": model_id
        }),
    );

    root.as_object_mut()
        .unwrap()
        .insert("activeProvider".to_string(), json!("colab-gpu-deck"));

    let pretty = serde_json::to_string_pretty(&root)?;
    fs::write(path, pretty)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_workbuddy_config_preserving_existing_providers() {
        let dir = std::env::temp_dir().join(format!("wb_test_{}", uuid::Uuid::new_v4()));
        let file = dir.join("providers.json");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            &file,
            r#"{"providers":{"existing":{"baseUrl":"https://api.example.com"}},"theme":"dark"}"#,
        )
        .unwrap();

        write_workbuddy_json(
            &file,
            "http://127.0.0.1:18400/v1",
            "sk-colab-1234",
            "qwen4-35b-a3b-uncensored",
        )
        .unwrap();

        let merged: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(merged["theme"], "dark");
        assert_eq!(
            merged["providers"]["existing"]["baseUrl"],
            "https://api.example.com"
        );
        assert_eq!(
            merged["providers"]["colab-gpu-deck"]["baseUrl"],
            "http://127.0.0.1:18400/v1"
        );
        assert_eq!(merged["activeProvider"], "colab-gpu-deck");
        let _ = fs::remove_dir_all(dir);
    }
}
