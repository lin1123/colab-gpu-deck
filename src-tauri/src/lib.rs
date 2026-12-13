pub mod core;

use crate::core::colab_api::{
    self, build_http_client, candidate_accelerators, default_burn_rate_for_gpu, is_gpu_accepted,
    next_poll_delay_secs,
};
use crate::core::colab_cli::{
    self, CliAuthStart, CliPortForwardHandle, CliUsageInfo, PendingCliAuth,
};
use crate::core::gcs_store::{self, GcsBucketStats};
use crate::core::gdrive_store::{self, GdriveDiscoveredModel, GdriveStats};
use crate::core::hf_hub::{self, HfInspectReport, HfSearchResult};
use crate::core::integrations;
use crate::core::logger::AppLogger;
use crate::core::models::{
    AccountRecord, AppConfig, ConnectionInfo, GcsUploadProgress, GpuPolicyConfig, LlmParamsConfig,
    LogEntry, ModelItem, ModelKind, OAuthClientConfig, ProxyConfig, RuntimeTelemetry, SessionPhase,
    SpeedTestResult,
};
use crate::core::proxy_gateway::{self, GatewayState};
use crate::core::remote_scripts::{
    build_comfy_bootstrap_script, build_cpu_stage_model_script, build_llm_bootstrap_script,
    GdriveRuntimeAuth, RemoteBootstrapParams, FLUSH_SYNC_CMD, MANUAL_SYNC_NOW_CMD,
    TELEMETRY_PROBE_CMD,
};
use crate::core::ssh_tunnel::{parse_output_sync_line, parse_telemetry_output};
use crate::core::vault::Vault;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;
use tauri::menu::{MenuBuilder, MenuItemBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
use tauri_plugin_opener::OpenerExt;
use tokio::sync::{Mutex, RwLock};
use tokio::task::JoinHandle;

const LOCAL_LLM_FORWARD_PORT: u16 = 18401;
const LOCAL_COMFY_FORWARD_PORT: u16 = 18488;
const COLAB_CLI_ACCOUNT_ID: &str = "colab-cli-official";

pub struct ActiveSessionHandle {
    pub session_name: Option<String>,
    pub tunnel: Option<Arc<Mutex<CliPortForwardHandle>>>,
    pub worker_task: Option<JoinHandle<()>>,
    pub cancel_requested: Arc<AtomicBool>,
    pub started_at: Instant,
    pub burn_rate_per_hour: f64,
}

pub struct AppState {
    pub vault: Arc<Vault>,
    pub config: Arc<RwLock<AppConfig>>,
    pub telemetry: Arc<RwLock<RuntimeTelemetry>>,
    pub logger: Arc<AppLogger>,
    pub gateway: Arc<GatewayState>,
    pub local_api_key: String,
    pub session: Arc<Mutex<Option<ActiveSessionHandle>>>,
    pub pending_cli_auth: Mutex<Option<PendingCliAuth>>,
    http_client_cache: RwLock<Option<(String, String, reqwest::Client)>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CliAuthStartResponse {
    pub status: String,
    pub auth_url: Option<String>,
    pub account: Option<AccountRecord>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapPayload {
    pub config: AppConfig,
    pub telemetry: RuntimeTelemetry,
    pub connection: ConnectionInfo,
    pub logs: Vec<LogEntry>,
}

impl AppState {
    pub fn connection_info(&self, cfg: &AppConfig) -> ConnectionInfo {
        ConnectionInfo {
            base_url: format!("http://127.0.0.1:{}/v1", cfg.local_gateway_port),
            model_id: cfg.selected_model_id.clone(),
            api_key: self.local_api_key.clone(),
            comfy_url: "http://127.0.0.1:18488".to_string(),
        }
    }

    async fn emit_telemetry(&self, app: &AppHandle) {
        let snap = self.telemetry.read().await.clone();
        let _ = app.emit("telemetry-update", snap);
    }

    async fn emit_config(&self, app: &AppHandle) {
        let snap = self.config.read().await.clone();
        let _ = app.emit("config-update", snap);
    }

    pub async fn http_client(&self, proxy: &ProxyConfig) -> Result<reqwest::Client, String> {
        {
            let guard = self.http_client_cache.read().await;
            if let Some((_, _, client)) = guard
                .as_ref()
                .filter(|(mode, url, _)| mode == &proxy.mode && url == &proxy.url)
            {
                return Ok(client.clone());
            }
        }
        let built = build_http_client(proxy).map_err(|e| e.to_string())?;
        let mut guard = self.http_client_cache.write().await;
        *guard = Some((proxy.mode.clone(), proxy.url.clone(), built.clone()));
        Ok(built)
    }
}

fn vault_config_dir(vault: &Vault) -> PathBuf {
    vault
        .config_path()
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn format_ctx_label(ctx: u32) -> String {
    if ctx >= 1_048_576 {
        format!("{}M", ctx / 1_048_576)
    } else if ctx >= 1024 {
        format!("{}K", ctx / 1024)
    } else {
        ctx.to_string()
    }
}

#[tauri::command]
async fn get_bootstrap_state(state: State<'_, Arc<AppState>>) -> Result<BootstrapPayload, String> {
    let config = state.config.read().await.clone();
    let mut telemetry = state.telemetry.read().await.clone();
    let metrics = state.gateway.get_metrics();
    telemetry.latency_ms = metrics.last_latency_ms;
    telemetry.tokens_per_sec = metrics.last_tokens_per_sec;
    telemetry.last_prompt_tokens = metrics.last_prompt_tokens;
    let connection = state.connection_info(&config);
    let logs = state.logger.snapshot();
    Ok(BootstrapPayload {
        config,
        telemetry,
        connection,
        logs,
    })
}

#[tauri::command]
async fn get_telemetry(state: State<'_, Arc<AppState>>) -> Result<RuntimeTelemetry, String> {
    let mut telemetry = state.telemetry.read().await.clone();
    let metrics = state.gateway.get_metrics();
    telemetry.latency_ms = metrics.last_latency_ms;
    telemetry.tokens_per_sec = metrics.last_tokens_per_sec;
    telemetry.last_prompt_tokens = metrics.last_prompt_tokens;
    Ok(telemetry)
}

#[tauri::command]
async fn set_mode_and_model(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    mode: ModelKind,
    model_id: Option<String>,
) -> Result<BootstrapPayload, String> {
    {
        let mut cfg = state.config.write().await;
        cfg.selected_mode = mode;
        if let Some(mid) = model_id.filter(|s| !s.is_empty()) {
            cfg.selected_model_id = mid;
        } else if !cfg
            .models
            .iter()
            .any(|m| m.id == cfg.selected_model_id && m.kind == mode)
        {
            if let Some(first) = cfg.models.iter().find(|m| m.kind == mode) {
                cfg.selected_model_id = first.id.clone();
            }
        }
        state.gateway.set_model_id(cfg.selected_model_id.clone());
        state
            .vault
            .save_config(&cfg)
            .map_err(|e| format!("保存配置失败: {e}"))?;
    }
    state.emit_config(&app).await;
    get_bootstrap_state(state).await
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveSettingsPayload {
    pub gpu_policy: GpuPolicyConfig,
    pub llm_params: LlmParamsConfig,
    #[serde(default)]
    pub storage_backend: String,
    pub gcs_enable_cache: bool,
    #[serde(default)]
    pub gdrive_root_folder: String,
    #[serde(default)]
    pub gdrive_enable_cache: bool,
    #[serde(default)]
    pub gdrive_sync_comfy_outputs: bool,
    pub proxy: ProxyConfig,
    pub oauth: OAuthClientConfig,
    pub workbuddy_config_path: String,
    pub ssh_engine: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveGcsPayload {
    pub bucket: String,
    pub endpoint: String,
    pub region: String,
    pub access_key: String,
    pub secret_key: String,
}

#[tauri::command]
async fn save_settings(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    payload: SaveSettingsPayload,
) -> Result<AppConfig, String> {
    let updated = {
        let mut cfg = state.config.write().await;
        cfg.gpu_policy = payload.gpu_policy;
        cfg.llm_params = payload.llm_params;
        if payload.storage_backend == "gcs" || payload.storage_backend == "gdrive" {
            cfg.storage_backend = payload.storage_backend;
        }
        cfg.gcs.enable_cache = payload.gcs_enable_cache;
        if !payload.gdrive_root_folder.trim().is_empty() {
            let normalized = gdrive_store::normalize_root_folder(&payload.gdrive_root_folder);
            if cfg.gdrive.root_folder != normalized {
                cfg.gdrive.root_folder = normalized;
                cfg.gdrive.outputs_folder_id = None;
            }
        }
        cfg.gdrive.enable_cache = payload.gdrive_enable_cache;
        cfg.gdrive.sync_comfy_outputs = payload.gdrive_sync_comfy_outputs;
        cfg.proxy = payload.proxy;
        cfg.oauth = payload.oauth;
        cfg.workbuddy_config_path = payload.workbuddy_config_path;
        cfg.ssh_engine = payload.ssh_engine;
        state
            .vault
            .save_config(&cfg)
            .map_err(|e| format!("保存设置失败: {e}"))?;
        cfg.clone()
    };
    {
        let mut tel = state.telemetry.write().await;
        tel.ctx_active_label = format_ctx_label(updated.llm_params.context_size);
        tel.supports_vision = updated.llm_params.enable_vision;
    }
    state.logger.info("系统", "配置已保存并生效");
    state.emit_config(&app).await;
    state.emit_telemetry(&app).await;
    Ok(updated)
}

#[tauri::command]
async fn save_gcs_warehouse(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    payload: SaveGcsPayload,
) -> Result<GcsBucketStats, String> {
    let proxy = state.config.read().await.proxy.clone();
    let client = state.http_client(&proxy).await?;

    let ep = if payload.endpoint.trim().is_empty() {
        "https://storage.googleapis.com".to_string()
    } else {
        payload.endpoint.trim().to_string()
    };
    let reg = if payload.region.trim().is_empty() {
        "auto".to_string()
    } else {
        payload.region.trim().to_string()
    };

    let stats = gcs_store::fetch_bucket_stats(
        &client,
        &ep,
        &payload.bucket,
        &reg,
        &payload.access_key,
        &payload.secret_key,
    )
    .await
    .map_err(|e| e.to_string())?;

    state
        .vault
        .set_gcs_hmac(payload.access_key.trim(), payload.secret_key.trim())
        .map_err(|e| format!("保存 GCS HMAC 密钥失败: {e}"))?;

    {
        let mut cfg = state.config.write().await;
        cfg.storage_backend = "gcs".to_string();
        cfg.gcs.bucket = stats.bucket.clone();
        cfg.gcs.endpoint = ep;
        cfg.gcs.region = reg;
        cfg.gcs.cached_count = stats.cached_count;
        cfg.gcs.cached_size_gb = stats.total_size_gb;
        cfg.gcs.hmac_configured = true;
        state
            .vault
            .save_config(&cfg)
            .map_err(|e| format!("保存配置失败: {e}"))?;
    }

    state.logger.info(
        "GCS",
        format!(
            "已连接仓库 {}（已存 {} 个模型，占用 {:.1}GB）",
            stats.bucket, stats.cached_count, stats.total_size_gb
        ),
    );
    state.emit_config(&app).await;
    Ok(stats)
}

#[tauri::command]
async fn refresh_gcs_stats(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<GcsBucketStats, String> {
    let (gcs_cfg, proxy) = {
        let cfg = state.config.read().await;
        (cfg.gcs.clone(), cfg.proxy.clone())
    };
    let (ak, sk) = state
        .vault
        .get_gcs_hmac()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "尚未配置 GCS HMAC 密钥，请点击「换仓库」完成配置".to_string())?;

    let client = state.http_client(&proxy).await?;
    let stats = gcs_store::fetch_bucket_stats(
        &client,
        &gcs_cfg.endpoint,
        &gcs_cfg.bucket,
        &gcs_cfg.region,
        &ak,
        &sk,
    )
    .await
    .map_err(|e| e.to_string())?;

    {
        let mut cfg = state.config.write().await;
        cfg.gcs.cached_count = stats.cached_count;
        cfg.gcs.cached_size_gb = stats.total_size_gb;
        state
            .vault
            .save_config(&cfg)
            .map_err(|e| format!("保存配置失败: {e}"))?;
    }
    state.logger.info(
        "GCS",
        format!(
            "仓库刷新完成：{}（{} 个模型 / {:.1}GB）",
            stats.bucket, stats.cached_count, stats.total_size_gb
        ),
    );
    state.emit_config(&app).await;
    Ok(stats)
}

async fn apply_gdrive_stats_to_config(
    app: &AppHandle,
    state: &Arc<AppState>,
    stats: GdriveStats,
) -> Result<GdriveStats, String> {
    {
        let mut cfg = state.config.write().await;
        cfg.storage_backend = "gdrive".to_string();
        if !stats.account_email.is_empty() {
            cfg.gdrive.account_email = stats.account_email.clone();
        }
        cfg.gdrive.root_folder = stats.root_folder.clone();
        cfg.gdrive.scope_mode = stats.scope_mode.clone();
        cfg.gdrive.cached_count = stats.cached_count;
        cfg.gdrive.cached_size_gb = stats.cached_size_gb;
        cfg.gdrive.drive_total_gb = stats.drive_total_gb;
        cfg.gdrive.drive_used_gb = stats.drive_used_gb;
        cfg.gdrive.outputs_folder_id = stats.outputs_folder_id.clone();
        cfg.gdrive.token_configured = true;
        state
            .vault
            .save_config(&cfg)
            .map_err(|e| format!("保存 Google Drive 配置失败: {e}"))?;
    }
    state.logger.info(
        "云盘",
        format!(
            "Google Drive 已同步：{} / {}（已缓存 {} 个模型，约 {:.1}GB；网盘已用 {:.1}/{:.1}GB）",
            stats.account_email,
            stats.root_folder,
            stats.cached_count,
            stats.cached_size_gb,
            stats.drive_used_gb,
            stats.drive_total_gb
        ),
    );
    state.emit_config(app).await;
    Ok(stats)
}

#[tauri::command]
async fn connect_google_drive_oauth(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    client_id: Option<String>,
    client_secret: Option<String>,
    root_folder: Option<String>,
    scope_mode: Option<String>,
) -> Result<GdriveStats, String> {
    let (cid, csec, proxy, folder, effective_scope) = {
        let mut cfg = state.config.write().await;
        if let Some(id) = client_id.filter(|s| !s.trim().is_empty()) {
            cfg.oauth.client_id = id.trim().to_string();
        }
        if let Some(sec) = client_secret.filter(|s| !s.trim().is_empty()) {
            cfg.oauth.client_secret = sec.trim().to_string();
        }
        if let Some(rf) = root_folder.filter(|s| !s.trim().is_empty()) {
            cfg.gdrive.root_folder = gdrive_store::normalize_root_folder(&rf);
        }
        if let Some(sm) = scope_mode.filter(|s| s == "drive_file" || s == "drive_full") {
            cfg.gdrive.scope_mode = sm;
        }
        let _ = state.vault.save_config(&cfg);
        (
            cfg.oauth.client_id.clone(),
            cfg.oauth.client_secret.clone(),
            cfg.proxy.clone(),
            cfg.gdrive.root_folder.clone(),
            cfg.gdrive.scope_mode.clone(),
        )
    };

    let client = state.http_client(&proxy).await?;
    let app_clone = app.clone();
    state
        .logger
        .info("云盘", "正在拉起浏览器授权大容量 Google Drive 仓库...");

    let bundle = colab_api::run_oauth_pkce_flow_with_scopes(
        &client,
        &cid,
        &csec,
        gdrive_store::oauth_scopes_for_mode(&effective_scope),
        |url| {
            app_clone
                .opener()
                .open_url(url, None::<&str>)
                .map_err(|e| format!("无法打开浏览器: {e}"))
        },
    )
    .await
    .map_err(|e| e.to_string())?;

    let refresh_token = bundle.refresh_token.ok_or_else(|| {
        "Google 未返回 refresh_token，请先在 Google 账号安全页移除旧授权后重新绑定".to_string()
    })?;

    state
        .vault
        .set_gdrive_refresh_token(&refresh_token)
        .map_err(|e| format!("保存 Google Drive 凭据失败: {e}"))?;

    let mut stats =
        gdrive_store::fetch_drive_stats(&client, &bundle.access_token, &folder, &effective_scope)
            .await
            .map_err(|e| format!("读取 Google Drive 容量失败: {e}"))?;
    if stats.account_email.is_empty() {
        stats.account_email = bundle.email;
    }

    apply_gdrive_stats_to_config(&app, &state, stats).await
}

#[tauri::command]
async fn import_google_drive_refresh_token(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    refresh_token: String,
    root_folder: Option<String>,
    scope_mode: Option<String>,
) -> Result<GdriveStats, String> {
    let rt = refresh_token.trim().to_string();
    if rt.is_empty() {
        return Err("Google Drive Refresh Token 不能为空".to_string());
    }
    let (oauth, proxy, folder, effective_scope) = {
        let mut cfg = state.config.write().await;
        if let Some(rf) = root_folder.filter(|s| !s.trim().is_empty()) {
            cfg.gdrive.root_folder = gdrive_store::normalize_root_folder(&rf);
        }
        if let Some(sm) = scope_mode.filter(|s| s == "drive_file" || s == "drive_full") {
            cfg.gdrive.scope_mode = sm;
        }
        (
            cfg.oauth.clone(),
            cfg.proxy.clone(),
            cfg.gdrive.root_folder.clone(),
            cfg.gdrive.scope_mode.clone(),
        )
    };
    let client = state.http_client(&proxy).await?;
    let access_token =
        colab_api::refresh_access_token(&client, &oauth.client_id, &oauth.client_secret, &rt)
            .await
            .map_err(|e| e.to_string())?;
    let stats = gdrive_store::fetch_drive_stats(&client, &access_token, &folder, &effective_scope)
        .await
        .map_err(|e| format!("验证 Google Drive Token 失败: {e}"))?;

    state
        .vault
        .set_gdrive_refresh_token(&rt)
        .map_err(|e| format!("保存 Google Drive 凭据失败: {e}"))?;

    apply_gdrive_stats_to_config(&app, &state, stats).await
}

#[tauri::command]
async fn refresh_gdrive_stats(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<GdriveStats, String> {
    let (oauth, proxy, folder, scope_mode) = {
        let cfg = state.config.read().await;
        (
            cfg.oauth.clone(),
            cfg.proxy.clone(),
            cfg.gdrive.root_folder.clone(),
            cfg.gdrive.scope_mode.clone(),
        )
    };
    let rt = state
        .vault
        .get_gdrive_refresh_token()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "尚未绑定 Google Drive 账号，请点击「绑定网盘」完成授权".to_string())?;

    let client = state.http_client(&proxy).await?;
    let access_token =
        colab_api::refresh_access_token(&client, &oauth.client_id, &oauth.client_secret, &rt)
            .await
            .map_err(|e| e.to_string())?;
    let stats = gdrive_store::fetch_drive_stats(&client, &access_token, &folder, &scope_mode)
        .await
        .map_err(|e| e.to_string())?;

    apply_gdrive_stats_to_config(&app, &state, stats).await
}

#[tauri::command]
async fn scan_gdrive_models(
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<GdriveDiscoveredModel>, String> {
    let (oauth, proxy, folder) = {
        let cfg = state.config.read().await;
        (
            cfg.oauth.clone(),
            cfg.proxy.clone(),
            cfg.gdrive.root_folder.clone(),
        )
    };
    let rt = state
        .vault
        .get_gdrive_refresh_token()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "尚未绑定 Google Drive，请先在「配置」页绑定你的谷歌网盘".to_string())?;
    let client = state.http_client(&proxy).await?;
    let access_token =
        colab_api::refresh_access_token(&client, &oauth.client_id, &oauth.client_secret, &rt)
            .await
            .map_err(|e| e.to_string())?;
    let models = gdrive_store::scan_drive_models(&client, &access_token, &folder)
        .await
        .map_err(|e| format!("扫描 Google Drive 模型目录失败: {e}"))?;
    state.logger.info(
        "云盘",
        format!(
            "已从 Google Drive ({folder}) 扫描到 {} 个大模型目录",
            models.len()
        ),
    );
    Ok(models)
}

#[tauri::command]
async fn sync_comfy_outputs_now(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<String, String> {
    let session_name = {
        let sess = state.session.lock().await;
        sess.as_ref()
            .and_then(|s| s.session_name.clone())
            .ok_or_else(|| "当前没有在线的显卡会话，无法同步作品".to_string())?
    };
    let proxy = state.config.read().await.proxy.clone();

    let (out, _) = colab_cli::exec_bash(&proxy, &session_name, MANUAL_SYNC_NOW_CMD, 35)
        .await
        .map_err(|e| format!("执行云盘同步失败: {e}"))?;

    if out.contains("NO_SYNC_SCRIPT") {
        return Err(
            "当前会话未启用 Google Drive 作品自动同步，请先在「配置」页绑定网盘并勾选同步"
                .to_string(),
        );
    }
    if let Some(status) = out.lines().rev().find_map(parse_output_sync_line) {
        let msg = format!(
            "已同步 {} 个作品到 Google Drive（最新：{}）",
            status.synced_count, status.latest_file
        );
        {
            let mut tel = state.telemetry.write().await;
            tel.output_sync = Some(status);
        }
        state.logger.info("云盘", &msg);
        state.emit_telemetry(&app).await;
        return Ok(msg);
    }
    state.logger.info("云盘", "已触发 Google Drive 作品同步");
    Ok("已触发 Google Drive 作品同步".to_string())
}

#[tauri::command]
async fn open_gdrive_outputs_folder(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<String, String> {
    let (folder_id, root_folder) = {
        let cfg = state.config.read().await;
        (
            cfg.gdrive.outputs_folder_id.clone(),
            cfg.gdrive.root_folder.clone(),
        )
    };
    let url = gdrive_store::build_outputs_folder_url(folder_id.as_deref(), &root_folder);
    app.opener()
        .open_url(&url, None::<&str>)
        .map_err(|e| format!("无法打开 Google Drive 链接: {e}"))?;
    Ok(url)
}

#[tauri::command]
async fn disconnect_google_drive(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<AppConfig, String> {
    let _ = state.vault.delete_gdrive_refresh_token();
    let updated = {
        let mut cfg = state.config.write().await;
        cfg.gdrive.account_email.clear();
        cfg.gdrive.cached_count = 0;
        cfg.gdrive.cached_size_gb = 0.0;
        cfg.gdrive.drive_total_gb = 0.0;
        cfg.gdrive.drive_used_gb = 0.0;
        cfg.gdrive.outputs_folder_id = None;
        cfg.gdrive.token_configured = false;
        state
            .vault
            .save_config(&cfg)
            .map_err(|e| format!("保存配置失败: {e}"))?;
        cfg.clone()
    };
    state
        .logger
        .info("云盘", "已解绑 Google Drive 仓库并清除本地凭据");
    state.emit_config(&app).await;
    Ok(updated)
}

struct OwnedGdriveAuth {
    client_id: String,
    client_secret: String,
    access_token: String,
    refresh_token: String,
}

impl OwnedGdriveAuth {
    fn as_borrowed(&self) -> GdriveRuntimeAuth<'_> {
        GdriveRuntimeAuth {
            client_id: &self.client_id,
            client_secret: &self.client_secret,
            access_token: &self.access_token,
            refresh_token: &self.refresh_token,
        }
    }
}

async fn resolve_gdrive_auth(
    state: &Arc<AppState>,
    client: &reqwest::Client,
    cfg: &AppConfig,
) -> Option<OwnedGdriveAuth> {
    if cfg.storage_backend != "gdrive" || !cfg.gdrive.token_configured {
        return None;
    }
    let refresh_token = match state.vault.get_gdrive_refresh_token() {
        Ok(Some(rt)) if !rt.trim().is_empty() => rt,
        _ => return None,
    };
    match colab_api::refresh_access_token(
        client,
        &cfg.oauth.client_id,
        &cfg.oauth.client_secret,
        &refresh_token,
    )
    .await
    {
        Ok(access_token) => Some(OwnedGdriveAuth {
            client_id: cfg.oauth.client_id.clone(),
            client_secret: cfg.oauth.client_secret.clone(),
            access_token,
            refresh_token,
        }),
        Err(e) => {
            state.logger.warn(
                "云盘",
                format!("刷新 Google Drive Token 失败，本次降级直连 HF 下载: {e}"),
            );
            None
        }
    }
}

#[tauri::command]
async fn save_hf_token(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    token: String,
) -> Result<String, String> {
    let proxy = state.config.read().await.proxy.clone();
    let client = state.http_client(&proxy).await?;
    let username = hf_hub::verify_token(&client, &token)
        .await
        .map_err(|e| format!("HF Token 验证失败: {e}"))?;

    state
        .vault
        .set_hf_token(token.trim())
        .map_err(|e| format!("保存 HF Token 失败: {e}"))?;
    {
        let mut cfg = state.config.write().await;
        cfg.hf_token_configured = true;
        state
            .vault
            .save_config(&cfg)
            .map_err(|e| format!("保存配置失败: {e}"))?;
    }
    state
        .logger
        .info("模型库", format!("Hugging Face Token 已验证 ({username})"));
    state.emit_config(&app).await;
    Ok(username)
}

#[tauri::command]
async fn search_hf_models(
    state: State<'_, Arc<AppState>>,
    kind: ModelKind,
    query: String,
    uncensored_only: bool,
    tag: Option<String>,
) -> Result<Vec<HfSearchResult>, String> {
    let proxy = state.config.read().await.proxy.clone();
    let client = state.http_client(&proxy).await?;
    let hf_token = state.vault.get_hf_token().ok().flatten();
    hf_hub::search_models(
        &client,
        hf_token.as_deref(),
        kind,
        &query,
        uncensored_only,
        tag.as_deref(),
    )
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn inspect_hf_repo(
    state: State<'_, Arc<AppState>>,
    repo_id: String,
    kind: ModelKind,
) -> Result<HfInspectReport, String> {
    let (proxy, llm_params) = {
        let cfg = state.config.read().await;
        (cfg.proxy.clone(), cfg.llm_params.clone())
    };
    let client = state.http_client(&proxy).await?;
    let hf_token = state.vault.get_hf_token().ok().flatten();
    hf_hub::inspect_repo(
        &client,
        hf_token.as_deref(),
        &repo_id,
        kind,
        llm_params.context_size,
        llm_params.enable_vision,
    )
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn add_custom_model(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    model: ModelItem,
) -> Result<Vec<ModelItem>, String> {
    let models = {
        let mut cfg = state.config.write().await;
        if let Some(existing) = cfg.models.iter_mut().find(|m| m.id == model.id) {
            *existing = model.clone();
        } else {
            cfg.models.push(model.clone());
        }
        state
            .vault
            .save_config(&cfg)
            .map_err(|e| format!("保存模型库失败: {e}"))?;
        cfg.models.clone()
    };
    state.logger.info(
        "模型库",
        format!("已添加模型：{} ({})", model.name, model.hf_repo),
    );
    state.emit_config(&app).await;
    Ok(models)
}

#[tauri::command]
async fn delete_custom_model(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    model_id: String,
) -> Result<Vec<ModelItem>, String> {
    let models = {
        let mut cfg = state.config.write().await;
        cfg.models.retain(|m| m.id != model_id || m.builtin);
        state
            .vault
            .save_config(&cfg)
            .map_err(|e| format!("保存模型库失败: {e}"))?;
        cfg.models.clone()
    };
    state.emit_config(&app).await;
    Ok(models)
}

#[tauri::command]
async fn start_colab_cli_auth(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<CliAuthStartResponse, String> {
    // Cancel any previous half-finished auth subprocess first
    {
        let mut pending = state.pending_cli_auth.lock().await;
        pending.take();
    }

    let proxy = state.config.read().await.proxy.clone();
    let ver = colab_cli::check_version(&proxy)
        .await
        .map_err(|e| e.to_string())?;
    state.logger.info(
        "账号",
        format!("检测到 Google 官方 Colab CLI（{ver}），正在发起官方授权..."),
    );

    match colab_cli::start_interactive_auth(&proxy)
        .await
        .map_err(|e| {
            let msg = e.to_string();
            state
                .logger
                .warn("账号", format!("启动官方 CLI 授权失败: {msg}"));
            msg
        })? {
        CliAuthStart::AlreadyAuthenticated(usage) => {
            let acc = apply_cli_usage_to_account(&app, &state, usage, true).await?;
            state.logger.info(
                "账号",
                format!(
                    "官方 Colab CLI 已登录并同步成功：剩余 {:.1} 点，当前 {} 台在线",
                    acc.balance_ccu, acc.active_machines
                ),
            );
            Ok(CliAuthStartResponse {
                status: "authenticated".to_string(),
                auth_url: None,
                account: Some(acc),
            })
        }
        CliAuthStart::NeedsCode { auth_url, pending } => {
            {
                let mut slot = state.pending_cli_auth.lock().await;
                *slot = Some(*pending);
            }
            if let Err(e) = app.opener().open_url(&auth_url, None::<&str>) {
                state.logger.warn(
                    "账号",
                    format!("自动拉起浏览器失败，请手动复制弹窗中的授权链接: {e}"),
                );
            } else {
                state.logger.info(
                    "账号",
                    "已自动打开 Google 官方授权页，请在浏览器同意后复制授权码粘贴回弹窗",
                );
            }
            Ok(CliAuthStartResponse {
                status: "needs_code".to_string(),
                auth_url: Some(auth_url),
                account: None,
            })
        }
    }
}

#[tauri::command]
async fn submit_colab_cli_auth_code(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    code: String,
) -> Result<AccountRecord, String> {
    let pending = {
        let mut slot = state.pending_cli_auth.lock().await;
        slot.take()
    }
    .ok_or_else(|| {
        "当前没有等待中的授权会话，请先点击「打开 Google 授权页」重新发起".to_string()
    })?;

    state
        .logger
        .info("账号", "正在提交授权码给 Google 官方 Colab CLI 完成登录...");
    let usage = colab_cli::complete_interactive_auth(pending, &code)
        .await
        .map_err(|e| {
            let msg = format!("授权码验证失败，请重新点击打开授权页重试: {e}");
            state.logger.warn("账号", &msg);
            msg
        })?;

    let acc = apply_cli_usage_to_account(&app, &state, usage, true).await?;
    state.logger.info(
        "账号",
        format!(
            "Google 官方 Colab CLI 登录成功：剩余 {:.1} 点，当前 {} 台在线",
            acc.balance_ccu, acc.active_machines
        ),
    );
    Ok(acc)
}

#[tauri::command]
async fn cancel_colab_cli_auth(state: State<'_, Arc<AppState>>) -> Result<(), String> {
    let mut slot = state.pending_cli_auth.lock().await;
    slot.take();
    Ok(())
}

#[tauri::command]
async fn add_google_account_oauth(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    client_id: Option<String>,
    client_secret: Option<String>,
) -> Result<AccountRecord, String> {
    let proxy = {
        let mut cfg = state.config.write().await;
        if let Some(id) = client_id.filter(|s| !s.trim().is_empty()) {
            cfg.oauth.client_id = id.trim().to_string();
        }
        if let Some(sec) = client_secret.filter(|s| !s.trim().is_empty()) {
            cfg.oauth.client_secret = sec.trim().to_string();
        }
        let _ = state.vault.save_config(&cfg);
        cfg.proxy.clone()
    };

    let ver = colab_cli::check_version(&proxy)
        .await
        .map_err(|e| e.to_string())?;
    state.logger.info(
        "账号",
        format!("检测到 Google 官方 Colab CLI（{ver}），正在同步余额..."),
    );

    sync_cli_account(&app, &state, true).await
}

#[tauri::command]
async fn update_cli_account_label(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    email: String,
) -> Result<AccountRecord, String> {
    let label = email.trim().to_string();
    if !label.is_empty() {
        let mut cfg = state.config.write().await;
        if let Some(acc) = cfg.accounts.iter_mut().find(|a| a.is_active) {
            acc.email = label;
        }
        let _ = state.vault.save_config(&cfg);
    }
    sync_cli_account(&app, &state, true).await
}

async fn apply_cli_usage_to_account(
    app: &AppHandle,
    state: &Arc<AppState>,
    usage: CliUsageInfo,
    persist_config: bool,
) -> Result<AccountRecord, String> {
    let proxy = state.config.read().await.proxy.clone();
    let assignments = colab_cli::list_sessions(&proxy).await.unwrap_or_default();

    let active_count = (assignments.len() as u32).max(usage.active_assignments);
    let burn_rate = if usage.usage_rate_per_hour > 0.0 {
        (usage.usage_rate_per_hour * 100.0).round() / 100.0
    } else {
        let sum: f64 = assignments.iter().map(|a| a.burn_rate_per_hour).sum();
        (sum * 100.0).round() / 100.0
    };
    let balance = (usage.balance_ccu * 10.0).round() / 10.0;

    let updated = {
        let mut cfg = state.config.write().await;
        let idx = cfg.accounts.iter().position(|a| a.is_active).or_else(|| {
            cfg.accounts
                .iter()
                .position(|a| a.id == COLAB_CLI_ACCOUNT_ID)
        });
        for account in &mut cfg.accounts {
            account.is_active = false;
        }

        let rec = if let Some(i) = idx {
            let acc = &mut cfg.accounts[i];
            acc.is_active = true;
            acc.balance_ccu = balance;
            acc.burn_rate_per_hour = burn_rate;
            acc.active_machines = active_count;
            acc.assignments = assignments;
            acc.last_synced_at = Some(Utc::now());
            acc.clone()
        } else {
            let fallback_email = if !cfg.gdrive.account_email.trim().is_empty() {
                format!("{} (官方 Colab CLI)", cfg.gdrive.account_email.trim())
            } else {
                "Google Colab 官方 CLI 账号".to_string()
            };
            let new_acc = AccountRecord {
                id: COLAB_CLI_ACCOUNT_ID.to_string(),
                email: fallback_email,
                is_active: true,
                balance_ccu: balance,
                burn_rate_per_hour: burn_rate,
                active_machines: active_count,
                assignments,
                last_synced_at: Some(Utc::now()),
            };
            cfg.accounts.push(new_acc.clone());
            new_acc
        };

        if persist_config {
            let _ = state.vault.save_config(&cfg);
        }
        rec
    };

    {
        let mut tel = state.telemetry.write().await;
        tel.account_balance_ccu = updated.balance_ccu;
        if tel.burn_rate_per_hour > 0.01 {
            tel.remaining_hours = (updated.balance_ccu / tel.burn_rate_per_hour).floor();
        }
    }
    state.emit_config(app).await;
    state.emit_telemetry(app).await;
    Ok(updated)
}

async fn sync_cli_account(
    app: &AppHandle,
    state: &Arc<AppState>,
    persist_config: bool,
) -> Result<AccountRecord, String> {
    let proxy = state.config.read().await.proxy.clone();
    let usage = colab_cli::fetch_usage(&proxy)
        .await
        .map_err(|e| e.to_string())?;
    apply_cli_usage_to_account(app, state, usage, persist_config).await
}

#[tauri::command]
async fn refresh_all_accounts(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<AccountRecord>, String> {
    if let Err(e) = sync_cli_account(&app, &state, true).await {
        state
            .logger
            .warn("账号", format!("刷新官方 Colab CLI 账单失败: {e}"));
        return Err(e);
    }
    Ok(state.config.read().await.accounts.clone())
}

#[tauri::command]
async fn stop_account_machines(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    account_id: String,
) -> Result<String, String> {
    let selected = {
        let cfg = state.config.read().await;
        cfg.accounts
            .iter()
            .find(|account| account.id == account_id)
            .cloned()
            .ok_or_else(|| "找不到所选的本地账号记录".to_string())?
    };
    if !selected.is_active {
        return Err("官方 Colab CLI 使用单一登录态，请先切换到当前 CLI 登录账号".to_string());
    }
    let proxy = state.config.read().await.proxy.clone();
    teardown_local_session(&app, &state).await;
    let out = colab_cli::stop_all_sessions(&proxy)
        .await
        .map_err(|e| e.to_string())?;
    let _ = sync_cli_account(&app, &state, true).await;
    let msg = if out.is_empty() {
        "已通过官方 Colab CLI 关停当前登录态下的全部在线实例".to_string()
    } else {
        format!("已关停当前登录态下的实例：{out}")
    };
    state.logger.info("账号", &msg);
    Ok(msg)
}

#[tauri::command]
async fn delete_account(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    account_id: String,
) -> Result<Vec<AccountRecord>, String> {
    let is_active = state
        .config
        .read()
        .await
        .accounts
        .iter()
        .find(|account| account.id == account_id)
        .map(|account| account.is_active)
        .ok_or_else(|| "找不到要移除的本地账号记录".to_string())?;
    if is_active {
        if state.session.lock().await.is_some() {
            teardown_local_session(&app, &state).await;
        }
        let proxy = state.config.read().await.proxy.clone();
        colab_cli::logout(&proxy)
            .await
            .map_err(|e| format!("退出官方 Colab CLI 登录失败: {e}"))?;
    }
    let _ = state.vault.delete_account_refresh_token(&account_id);
    let accounts = {
        let mut cfg = state.config.write().await;
        cfg.accounts.retain(|a| a.id != account_id);
        state
            .vault
            .save_config(&cfg)
            .map_err(|e| format!("保存配置失败: {e}"))?;
        cfg.accounts.clone()
    };
    state
        .logger
        .info("账号", "已退出官方 Colab CLI 登录并移除本地账号记录");
    state.emit_config(&app).await;
    Ok(accounts)
}

#[tauri::command]
async fn start_session(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<String, String> {
    {
        let sess = state.session.lock().await;
        if sess.is_some() {
            return Err("当前已有任务运行或正在抢卡中，请先停止后再启动".to_string());
        }
    }

    let cfg = state.config.read().await.clone();
    let selected_model = cfg
        .models
        .iter()
        .find(|m| m.id == cfg.selected_model_id)
        .cloned()
        .ok_or_else(|| "请先选择一个有效模型".to_string())?;

    colab_cli::check_version(&cfg.proxy)
        .await
        .map_err(|e| e.to_string())?;

    let state_arc = Arc::clone(&state);
    let app_clone = app.clone();
    let cancel_requested = Arc::new(AtomicBool::new(false));

    {
        let mut sess = state.session.lock().await;
        if sess.is_some() {
            return Err("当前已有任务运行或正在抢卡中，请先停止后再启动".to_string());
        }
        let worker = tokio::spawn(async move {
            run_provision_and_monitor_loop(app_clone, state_arc, selected_model, cancel_requested)
                .await;
        });
        *sess = Some(ActiveSessionHandle {
            session_name: None,
            tunnel: None,
            worker_task: Some(worker),
            cancel_requested: Arc::clone(&cancel_requested),
            started_at: Instant::now(),
            burn_rate_per_hour: 0.0,
        });
    }

    {
        let mut tel = state.telemetry.write().await;
        tel.phase = SessionPhase::PollingGpu;
        tel.status_title = "官方 Colab CLI 申卡中...".to_string();
        tel.status_subtitle = "通过 Google 官方 google-colab-cli 申请目标显卡并验显存".to_string();
    }
    state.emit_telemetry(&app).await;
    Ok("已通过 Google 官方 Colab CLI 启动申卡与部署流水线".to_string())
}

#[tauri::command]
async fn stage_model_via_cpu(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    model_id: Option<String>,
    auto_switch_to_gpu: Option<bool>,
) -> Result<String, String> {
    {
        let sess = state.session.lock().await;
        if sess.is_some() {
            return Err("当前已有任务运行或正在搬运/抢卡中，请先停止后再操作".to_string());
        }
    }

    let cfg = {
        let mut guard = state.config.write().await;
        let picked = model_id.filter(|s| !s.trim().is_empty()).and_then(|mid| {
            guard
                .models
                .iter()
                .find(|m| m.id == mid)
                .map(|m| (m.kind, m.id.clone()))
        });
        if let Some((kind, id)) = picked {
            guard.selected_mode = kind;
            guard.selected_model_id = id;
            state.gateway.set_model_id(guard.selected_model_id.clone());
            let _ = state.vault.save_config(&guard);
        }
        guard.clone()
    };
    state.emit_config(&app).await;

    let selected_model = cfg
        .models
        .iter()
        .find(|m| m.id == cfg.selected_model_id)
        .cloned()
        .ok_or_else(|| "请先选择一个有效模型".to_string())?;

    if selected_model.hf_repo.trim().is_empty() || selected_model.hf_repo.starts_with("gdrive://") {
        return Err(
            "该模型权重已在 Google 云端硬盘中，无需 CPU 搬运，直接点击「一键抢卡启动」切显卡部署即可"
                .to_string(),
        );
    }

    if cfg.storage_backend == "gdrive" {
        if !cfg.gdrive.token_configured {
            return Err(
                "尚未绑定 Google 云端硬盘，请先在「配置 → 云端持久化仓库」完成网盘授权".to_string(),
            );
        }
    } else if !cfg.gcs.hmac_configured || cfg.gcs.bucket.trim().is_empty() {
        return Err("尚未配置 GCS 仓库，请先在「配置 → 云端持久化仓库」完成配置".to_string());
    }

    colab_cli::check_version(&cfg.proxy)
        .await
        .map_err(|e| e.to_string())?;

    let auto_gpu = auto_switch_to_gpu.unwrap_or(false);
    let state_arc = Arc::clone(&state);
    let app_clone = app.clone();
    let cancel_requested = Arc::new(AtomicBool::new(false));

    {
        let mut sess = state.session.lock().await;
        if sess.is_some() {
            return Err("当前已有任务运行或正在搬运/抢卡中，请先停止后再操作".to_string());
        }
        let worker = tokio::spawn(async move {
            run_cpu_stage_worker(
                app_clone,
                state_arc,
                selected_model,
                auto_gpu,
                cancel_requested,
            )
            .await;
        });
        *sess = Some(ActiveSessionHandle {
            session_name: None,
            tunnel: None,
            worker_task: Some(worker),
            cancel_requested: Arc::clone(&cancel_requested),
            started_at: Instant::now(),
            burn_rate_per_hour: 0.07,
        });
    }

    {
        let mut tel = state.telemetry.write().await;
        tel.phase = SessionPhase::DeployingModel;
        tel.gpu_name = "Colab CPU (低费率搬运)".to_string();
        tel.burn_rate_per_hour = 0.07;
        tel.status_title = "申请官方 Colab CPU 实例中...".to_string();
        tel.status_subtitle = if auto_gpu {
            "CPU 下载入网盘后将自动释放并切 GPU 一键部署 API".to_string()
        } else {
            "使用低费率 CPU 下载权重至网盘，完成后自动关机".to_string()
        };
    }
    state.emit_telemetry(&app).await;
    Ok(if auto_gpu {
        "已启动两段式流水线：官方 CLI CPU 搬运入盘 → 自动切 GPU 部署".to_string()
    } else {
        "已启动官方 CLI CPU 省点搬运任务（下载并上传至云盘）".to_string()
    })
}

async fn run_cpu_stage_worker(
    app: AppHandle,
    state: Arc<AppState>,
    model: ModelItem,
    auto_switch_to_gpu: bool,
    cancel_requested: Arc<AtomicBool>,
) {
    const MAX_CPU_ATTEMPTS: u32 = 3;

    let cfg = state.config.read().await.clone();
    let client = match state.http_client(&cfg.proxy).await {
        Ok(c) => c,
        Err(e) => {
            abort_failed_session(
                &app,
                &state,
                "CPU 搬运失败",
                &format!("HTTP 初始化失败: {e}"),
            )
            .await;
            return;
        }
    };

    let sess_name = format!("deck-cpu-{}", &uuid::Uuid::new_v4().to_string()[..6]);
    let mut created = false;

    for attempt in 1..=MAX_CPU_ATTEMPTS {
        if cancel_requested.load(Ordering::Relaxed) {
            abort_failed_session(&app, &state, "任务已取消", "CPU 搬运任务已取消").await;
            return;
        }
        state.logger.info(
            "云盘",
            format!("第 {attempt}/{MAX_CPU_ATTEMPTS} 次通过官方 Colab CLI 申请 CPU 实例 ({sess_name})..."),
        );
        match colab_cli::create_session(&cfg.proxy, &sess_name, None, false).await {
            Ok(out) => {
                if !out.is_empty() {
                    state.logger.info("云盘", &out);
                }
                created = true;
                {
                    let mut sess = state.session.lock().await;
                    if let Some(handle) = sess.as_mut() {
                        handle.session_name = Some(sess_name.clone());
                        handle.burn_rate_per_hour = 0.07;
                        handle.started_at = Instant::now();
                    }
                }
                break;
            }
            Err(e) => {
                state
                    .logger
                    .warn("云盘", format!("申请 CPU 实例暂未成功: {e}"));
                let lower = e.to_string().to_lowercase();
                if lower.contains("429") || lower.contains("rate limit") {
                    abort_failed_session(&app, &state, "CPU 申请受限", &e.to_string()).await;
                    return;
                }
            }
        }
        if attempt < MAX_CPU_ATTEMPTS && wait_for_cancel(&cancel_requested, 15).await {
            abort_failed_session(&app, &state, "任务已取消", "CPU 搬运任务已取消").await;
            return;
        }
    }

    if !created {
        abort_failed_session(
            &app,
            &state,
            "未能申请到 CPU 实例",
            "请查看日志确认官方 Colab CLI 登录状态后重试",
        )
        .await;
        return;
    }

    {
        let mut sess = state.session.lock().await;
        if let Some(handle) = sess.as_mut() {
            handle.session_name = Some(sess_name.clone());
            handle.burn_rate_per_hour = 0.07;
            handle.started_at = Instant::now();
        }
    }

    let hf_token = state.vault.get_hf_token().ok().flatten();
    let gcs_hmac = state.vault.get_gcs_hmac().ok().flatten();
    let gdrive_auth = resolve_gdrive_auth(&state, &client, &cfg).await;
    let script = {
        let params = RemoteBootstrapParams {
            model: &model,
            llm_params: &cfg.llm_params,
            storage_backend: &cfg.storage_backend,
            gcs: &cfg.gcs,
            gdrive: &cfg.gdrive,
            hf_token: hf_token.as_deref(),
            gcs_hmac: gcs_hmac.as_ref().map(|(a, s)| (a.as_str(), s.as_str())),
            gdrive_auth: gdrive_auth.as_ref().map(OwnedGdriveAuth::as_borrowed),
        };
        build_cpu_stage_model_script(&params)
    };

    {
        let mut tel = state.telemetry.write().await;
        tel.phase = SessionPhase::DeployingModel;
        tel.gpu_name = "Colab CPU (省点搬运中)".to_string();
        tel.status_title = "CPU 搬运大模型至云盘中...".to_string();
        tel.status_subtitle = format!("正在高速拉取 {} 并上传至云端硬盘", model.name);
        tel.active_endpoint = Some(sess_name.clone());
    }
    state.emit_telemetry(&app).await;

    if cancel_requested.load(Ordering::Relaxed) {
        abort_failed_session(&app, &state, "任务已取消", "CPU 搬运任务已取消").await;
        return;
    }

    state.logger.info(
        "云盘",
        format!(
            "CPU 搬运已以前台持续流式模式启动（{}），内核全程保持活跃避免 15 分钟空闲回收...",
            model.name
        ),
    );

    let started = Instant::now();
    let (line_tx, mut line_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let state_for_stream = Arc::clone(&state);
    let app_for_stream = app.clone();
    let consumer = tokio::spawn(async move {
        let mut already_cached = false;
        let mut in_upload_phase = false;
        let mut last_pct: Option<u8> = None;
        let mut last_dl_log_at = Instant::now();
        let mut last_dl_mb: u64 = 0;

        while let Some(raw_line) = line_rx.recv().await {
            let (visible_prefix, marker) = split_stream_protocol_marker(&raw_line);
            if let Some(clean_text) = visible_prefix {
                if !clean_text.contains("__COLAB_DECK_EXIT__:") {
                    state_for_stream.logger.info("云盘", clean_text);
                }
            }

            let Some(marker) = marker else {
                continue;
            };
            if let Some(rest) = marker.strip_prefix("@@METRICS|") {
                let parts: Vec<&str> = rest.split('|').collect();
                if parts.len() >= 4 {
                    let ram_used = parts[0].parse::<f64>().unwrap_or(0.0);
                    let ram_total = parts[1].parse::<f64>().unwrap_or(0.0);
                    let disk_used = parts[2].parse::<f64>().unwrap_or(0.0);
                    let disk_total = parts[3].parse::<f64>().unwrap_or(0.0);
                    let stage_mb = parts
                        .get(4)
                        .and_then(|s| s.trim().parse::<u64>().ok())
                        .unwrap_or(0);
                    let elapsed = started.elapsed().as_secs();
                    let cost = ((elapsed as f64 / 3600.0) * 0.07 * 100.0).round() / 100.0;
                    let ram_used_gb = ((ram_used / 1024.0) * 10.0).round() / 10.0;
                    let ram_total_gb = ((ram_total / 1024.0) * 10.0).round() / 10.0;
                    {
                        let mut tel = state_for_stream.telemetry.write().await;
                        tel.ram_used_gb = ram_used_gb;
                        tel.ram_total_gb = ram_total_gb;
                        tel.disk_used_gb = disk_used;
                        tel.disk_total_gb = disk_total;
                        tel.session_elapsed_secs = elapsed;
                        tel.session_cost_ccu = cost;
                    }
                    state_for_stream.emit_telemetry(&app_for_stream).await;

                    if !in_upload_phase && stage_mb > 0 {
                        let since_last = last_dl_log_at.elapsed().as_secs_f64();
                        if since_last >= 30.0 {
                            let written_gb = stage_mb as f64 / 1024.0;
                            let delta_mb = stage_mb.saturating_sub(last_dl_mb);
                            let speed_mb_s = delta_mb as f64 / since_last.max(1.0);
                            last_dl_log_at = Instant::now();
                            last_dl_mb = stage_mb;
                            if delta_mb > 0 {
                                state_for_stream.logger.info(
                                    "云盘",
                                    format!(
                                        "正在下载权重：本地已写入 {written_gb:.2} GB（近 {:.0} 秒均速 {speed_mb_s:.1} MB/s，内存 {ram_used_gb:.1}/{ram_total_gb:.1} GB）",
                                        since_last
                                    ),
                                );
                            } else {
                                state_for_stream.logger.info(
                                    "云盘",
                                    format!(
                                        "正在下载/校验权重：本地已写入 {written_gb:.2} GB（内存 {ram_used_gb:.1}/{ram_total_gb:.1} GB）"
                                    ),
                                );
                            }
                        }
                    }
                }
                continue;
            }
            if let Some(rest) = marker.strip_prefix("@@PROGRESS|") {
                let parts: Vec<&str> = rest.split('|').collect();
                if parts.len() >= 3 {
                    let (file_index, file_total) = parts[0]
                        .split_once('/')
                        .map(|(a, b)| {
                            (
                                a.trim().parse::<u32>().unwrap_or(1),
                                b.trim().parse::<u32>().unwrap_or(1),
                            )
                        })
                        .unwrap_or((1, 1));
                    if file_index >= 2 {
                        in_upload_phase = true;
                    }
                    let item_label = parts[1].to_string();
                    let percent = parts[2].parse::<u8>().unwrap_or(0).min(100);
                    let elapsed = started.elapsed().as_secs();
                    let cost = ((elapsed as f64 / 3600.0) * 0.07 * 100.0).round() / 100.0;
                    {
                        let mut tel = state_for_stream.telemetry.write().await;
                        tel.gcs_upload = Some(GcsUploadProgress {
                            active: percent < 100,
                            file_index,
                            file_total,
                            filename: item_label.clone(),
                            percent,
                        });
                        tel.session_elapsed_secs = elapsed;
                        tel.session_cost_ccu = cost;
                    }
                    state_for_stream.emit_telemetry(&app_for_stream).await;
                    if last_pct
                        .map(|p| percent >= p.saturating_add(10))
                        .unwrap_or(true)
                        && percent > 0
                    {
                        last_pct = Some(percent);
                        state_for_stream
                            .logger
                            .info("云盘", format!("{item_label}：{percent}%"));
                    }
                }
                continue;
            }
            if marker == "@@STAGE|ALREADY_CACHED" {
                already_cached = true;
            }
        }

        already_cached
    });

    let exec_res = colab_cli::exec_bash_streaming(&cfg.proxy, &sess_name, &script, |line| {
        let _ = line_tx.send(line);
    })
    .await;
    drop(line_tx);
    let already_cached = consumer.await.unwrap_or(false);

    let (stage_ok, stage_msg) = match exec_res {
        Ok(()) if already_cached => (
            true,
            format!("{} 云盘中已存在缓存，无需重复搬运", model.name),
        ),
        Ok(()) => (true, format!("{} 已通过 CPU 完整存入云盘", model.name)),
        Err(e) => (false, format!("CPU 搬运失败: {e}")),
    };

    match colab_cli::stop_session(&cfg.proxy, &sess_name).await {
        Ok(()) => {
            clear_registered_session(&state, &sess_name).await;
            state.logger.info(
                "云盘",
                format!("CPU 搬运实例 {sess_name} 已通过官方 CLI 自动关机释放"),
            );
        }
        Err(e) => {
            state.logger.error(
                "云盘",
                format!("释放 CPU 实例 {sess_name} 失败，请在 Colab 核验: {e}"),
            );
            abort_failed_session(&app, &state, "CPU 实例释放失败", &e.to_string()).await;
            return;
        }
    }

    if stage_ok && cfg.storage_backend == "gdrive" && cfg.gdrive.token_configured {
        if let Some(gd_auth) = resolve_gdrive_auth(&state, &client, &cfg).await {
            if let Ok(stats) = gdrive_store::fetch_drive_stats(
                &client,
                &gd_auth.access_token,
                &cfg.gdrive.root_folder,
                &cfg.gdrive.scope_mode,
            )
            .await
            {
                let _ = apply_gdrive_stats_to_config(&app, &state, stats).await;
            }
        }
    }

    if !stage_ok {
        state.logger.error("云盘", &stage_msg);
        abort_failed_session(&app, &state, "CPU 搬运失败（CPU 已关机）", &stage_msg).await;
        return;
    }

    state.logger.info("云盘", &stage_msg);
    if !auto_switch_to_gpu {
        abort_failed_session(
            &app,
            &state,
            "模型已存入云盘（CPU 已自动关机）",
            "随时可点击「一键抢卡启动」切换显卡直接部署并分发 API",
        )
        .await;
        return;
    }

    state.logger.info(
        "抢卡",
        "CPU 搬运完成并已释放，正在无缝切换至 GPU 显卡实例部署模型与本地 API...",
    );
    {
        let mut tel = state.telemetry.write().await;
        tel.phase = SessionPhase::PollingGpu;
        tel.gpu_name = "正在切换 GPU 显卡...".to_string();
        tel.status_title = "CPU 入盘完成，正在申请 GPU...".to_string();
        tel.status_subtitle = format!("抢到显卡后将直接从云盘高速加载 {}", model.name);
        tel.gcs_upload = None;
    }
    state.emit_telemetry(&app).await;
    run_provision_and_monitor_loop(app, state, model, cancel_requested).await;
}

async fn run_provision_and_monitor_loop(
    app: AppHandle,
    state: Arc<AppState>,
    model: ModelItem,
    cancel_requested: Arc<AtomicBool>,
) {
    const MAX_POLL_ROUNDS: u32 = 6;
    const MAX_BLIND_BOX_REJECTIONS: u32 = 3;
    const TELEMETRY_INTERVAL_SECS: u64 = 6;

    let cfg = state.config.read().await.clone();
    let client = match state.http_client(&cfg.proxy).await {
        Ok(c) => c,
        Err(e) => {
            abort_failed_session(
                &app,
                &state,
                "初始化失败",
                &format!("HTTP 客户端初始化失败: {e}"),
            )
            .await;
            return;
        }
    };

    let candidates = candidate_accelerators(model.kind, &cfg.gpu_policy);
    state.logger.info(
        "抢卡",
        format!(
            "开始通过官方 Colab CLI 为 [{}] 申请算力（上限 {MAX_POLL_ROUNDS} 轮，候选队列 {:?}）",
            model.name, candidates
        ),
    );

    let mut consecutive_503 = 0_u32;
    let mut blind_box_rejections = 0_u32;
    let mut round = 0_u32;
    let mut established: Option<(String, String, u64)> = None;

    while established.is_none() {
        if cancel_requested.load(Ordering::Relaxed) {
            abort_failed_session(&app, &state, "任务已取消", "GPU 申卡任务已取消").await;
            return;
        }
        if round >= MAX_POLL_ROUNDS {
            let msg = format!(
                "已连续尝试 {MAX_POLL_ROUNDS} 轮仍未分配到目标显卡，已自动停止轮询，请稍后手动重试"
            );
            state.logger.warn("合规", &msg);
            abort_failed_session(&app, &state, "轮询已自动停止", &msg).await;
            return;
        }
        round += 1;

        for (idx, acc) in candidates.iter().enumerate() {
            if cancel_requested.load(Ordering::Relaxed) {
                abort_failed_session(&app, &state, "任务已取消", "GPU 申卡任务已取消").await;
                return;
            }
            if idx > 0 && wait_for_cancel(&cancel_requested, 5).await {
                abort_failed_session(&app, &state, "任务已取消", "GPU 申卡任务已取消").await;
                return;
            }
            let sess_name = format!("deck-gpu-{}", &uuid::Uuid::new_v4().to_string()[..6]);
            let high_mem = acc.eq_ignore_ascii_case("A100") || acc.eq_ignore_ascii_case("T4");
            state.logger.info(
                "抢卡",
                format!(
                    "第 {round}/{MAX_POLL_ROUNDS} 轮通过官方 CLI 申请 {acc} 实例 ({sess_name})..."
                ),
            );
            match colab_cli::create_session(&cfg.proxy, &sess_name, Some(acc), high_mem).await {
                Ok(out) => {
                    consecutive_503 = 0;
                    {
                        let mut sess = state.session.lock().await;
                        if let Some(handle) = sess.as_mut() {
                            handle.session_name = Some(sess_name.clone());
                            handle.burn_rate_per_hour = default_burn_rate_for_gpu(acc);
                            handle.started_at = Instant::now();
                        }
                    }
                    if cancel_requested.load(Ordering::Relaxed) {
                        if colab_cli::stop_session(&cfg.proxy, &sess_name)
                            .await
                            .is_ok()
                        {
                            clear_registered_session(&state, &sess_name).await;
                        }
                        abort_failed_session(&app, &state, "任务已取消", "GPU 申卡任务已取消")
                            .await;
                        return;
                    }
                    if !out.is_empty() {
                        state.logger.info("抢卡", &out);
                    }
                    {
                        let mut tel = state.telemetry.write().await;
                        tel.phase = SessionPhase::ConnectingSsh;
                        tel.status_title = "校验显卡显存中...".to_string();
                        tel.status_subtitle = format!("正在通过官方 CLI 探测 {sess_name} 真实显存");
                        tel.active_endpoint = Some(sess_name.clone());
                    }
                    state.emit_telemetry(&app).await;

                    match colab_cli::exec_bash(&cfg.proxy, &sess_name, TELEMETRY_PROBE_CMD, 35)
                        .await
                    {
                        Ok((raw, _)) => {
                            let parsed = parse_telemetry_output(&raw);
                            if let Err(reason) = is_gpu_accepted(
                                model.kind,
                                &cfg.gpu_policy,
                                &parsed.gpu_name,
                                parsed.vram_total_mib,
                            ) {
                                blind_box_rejections += 1;
                                state.logger.warn("抢卡", &reason);
                                let stop_ok = colab_cli::stop_session(&cfg.proxy, &sess_name)
                                    .await
                                    .is_ok();
                                if stop_ok {
                                    clear_registered_session(&state, &sess_name).await;
                                } else {
                                    abort_failed_session(
                                        &app,
                                        &state,
                                        "实例释放失败",
                                        "拒收显卡后无法确认实例已关停，请在 Colab 核验",
                                    )
                                    .await;
                                    return;
                                }
                                if blind_box_rejections >= MAX_BLIND_BOX_REJECTIONS {
                                    let msg = format!(
                                        "连续拒收盲盒小卡达上限（{MAX_BLIND_BOX_REJECTIONS} 次），已自动停止"
                                    );
                                    state.logger.warn("合规", &msg);
                                    abort_failed_session(
                                        &app,
                                        &state,
                                        "已停止申卡（防风控）",
                                        &msg,
                                    )
                                    .await;
                                    return;
                                }
                                continue;
                            }
                            state.logger.info(
                                "抢卡",
                                format!(
                                    "验卡通过：{} ({:.1}GB VRAM)",
                                    parsed.gpu_name,
                                    parsed.vram_total_mib as f64 / 1024.0
                                ),
                            );
                            established = Some((sess_name, parsed.gpu_name, parsed.vram_total_mib));
                            break;
                        }
                        Err(e) => {
                            state
                                .logger
                                .warn("抢卡", format!("验卡探针失败，释放实例后重试: {e}"));
                            if colab_cli::stop_session(&cfg.proxy, &sess_name)
                                .await
                                .is_ok()
                            {
                                clear_registered_session(&state, &sess_name).await;
                            } else {
                                abort_failed_session(
                                    &app,
                                    &state,
                                    "实例释放失败",
                                    "验卡失败后无法确认实例已关停，请在 Colab 核验",
                                )
                                .await;
                                return;
                            }
                        }
                    }
                }
                Err(e) => {
                    let msg = e.to_string();
                    let lower = msg.to_lowercase();
                    if lower.contains("429")
                        || lower.contains("503")
                        || lower.contains("rate limit")
                        || lower.contains("too many")
                    {
                        consecutive_503 += 1;
                        state
                            .logger
                            .warn("合规", format!("触发限流/缺卡或额度限制，本轮退避: {msg}"));
                        break;
                    }
                    state
                        .logger
                        .warn("抢卡", format!("申请 {acc} 暂未成功: {msg}"));
                }
            }
        }

        if established.is_none() && round < MAX_POLL_ROUNDS {
            let delay = next_poll_delay_secs(cfg.gpu_policy.poll_interval_secs, consecutive_503);
            state.logger.info(
                "抢卡",
                format!("本轮未命中目标大卡，温和等待 {delay} 秒后继续巡逻..."),
            );
            if wait_for_cancel(&cancel_requested, delay).await {
                abort_failed_session(&app, &state, "任务已取消", "GPU 申卡任务已取消").await;
                return;
            }
        }
    }

    let Some((session_name, gpu_name, vram_mib)) = established else {
        return;
    };

    // Register session_name IMMEDIATELY before long deploy so Stop ALWAYS releases the GPU!
    let burn_rate = default_burn_rate_for_gpu(&gpu_name);
    {
        let mut sess = state.session.lock().await;
        if let Some(handle) = sess.as_mut() {
            handle.session_name = Some(session_name.clone());
            handle.burn_rate_per_hour = burn_rate;
            handle.started_at = Instant::now();
        }
    }

    {
        let mut tel = state.telemetry.write().await;
        tel.phase = SessionPhase::DeployingModel;
        tel.gpu_name = gpu_name.clone();
        tel.vram_total_gb = ((vram_mib as f64 / 1024.0) * 10.0).round() / 10.0;
        tel.burn_rate_per_hour = burn_rate;
        tel.status_title = if cfg.storage_backend == "gdrive" && cfg.gdrive.token_configured {
            "模型部署中（Google Drive 缓存 / HF 拉取）...".to_string()
        } else {
            "模型部署中（GCS 秒装 / HF 拉取）...".to_string()
        };
        tel.status_subtitle = format!("正在远端启动 {}", model.name);
    }
    state.emit_telemetry(&app).await;

    let hf_token = state.vault.get_hf_token().ok().flatten();
    let gcs_hmac = state.vault.get_gcs_hmac().ok().flatten();
    let gdrive_auth = resolve_gdrive_auth(&state, &client, &cfg).await;
    let script = {
        let params = RemoteBootstrapParams {
            model: &model,
            llm_params: &cfg.llm_params,
            storage_backend: &cfg.storage_backend,
            gcs: &cfg.gcs,
            gdrive: &cfg.gdrive,
            hf_token: hf_token.as_deref(),
            gcs_hmac: gcs_hmac.as_ref().map(|(a, s)| (a.as_str(), s.as_str())),
            gdrive_auth: gdrive_auth.as_ref().map(OwnedGdriveAuth::as_borrowed),
        };
        match model.kind {
            ModelKind::Llm => build_llm_bootstrap_script(&params),
            ModelKind::Image | ModelKind::Video => build_comfy_bootstrap_script(&params),
        }
    };

    state.logger.info(
        "远端部署",
        "正在通过官方 Colab CLI 下发模型启动与健康检查脚本...",
    );
    match colab_cli::exec_bash(&cfg.proxy, &session_name, &script, 600).await {
        Ok((out, _)) => {
            if !out.trim().is_empty() {
                for line in out.lines().rev().take(6) {
                    state.logger.info("远端部署", line.trim());
                }
            }
            state
                .logger
                .info("远端部署", "远端安装、配置与健康检查全部通过 (exit=0)");
        }
        Err(e) => {
            let err_msg = format!("远端引导失败: {e}");
            state.logger.error("远端部署", &err_msg);
            match colab_cli::stop_session(&cfg.proxy, &session_name).await {
                Ok(()) => state.logger.info(
                    "抢卡",
                    format!("部署失败，已自动释放显卡实例 {session_name}（止损停扣点）"),
                ),
                Err(se) => state.logger.error(
                    "抢卡",
                    format!("部署失败且释放实例 {session_name} 异常: {se}"),
                ),
            }
            abort_failed_session(&app, &state, "远端部署失败（已自动关机）", &err_msg).await;
            return;
        }
    }

    // Start single official OpenSSH port-forward tunnel via `colab ssh --proxy-mode`
    let probe_port = if model.kind == ModelKind::Llm {
        LOCAL_LLM_FORWARD_PORT
    } else {
        LOCAL_COMFY_FORWARD_PORT
    };
    let config_dir = vault_config_dir(&state.vault);
    state.logger.info(
        "SSH",
        "正在通过官方 `colab ssh --proxy-mode` 建立本地端口转发隧道...",
    );
    let tunnel = match colab_cli::start_port_forward_tunnel(
        &cfg.proxy,
        &config_dir,
        &session_name,
        LOCAL_LLM_FORWARD_PORT,
        LOCAL_COMFY_FORWARD_PORT,
        probe_port,
    )
    .await
    {
        Ok(t) => t,
        Err(e) => {
            let err_msg = format!("建立官方 SSH 端口转发失败: {e}");
            state.logger.error("SSH", &err_msg);
            let _ = colab_cli::stop_session(&cfg.proxy, &session_name).await;
            abort_failed_session(&app, &state, "端口转发失败（已自动关机）", &err_msg).await;
            return;
        }
    };

    if model.kind == ModelKind::Llm {
        state.gateway.set_upstream(
            Some(format!("http://127.0.0.1:{LOCAL_LLM_FORWARD_PORT}")),
            Some(model.id.clone()),
        );
        state.logger.info(
            "网关",
            format!(
                "隧道已接通：127.0.0.1:{LOCAL_LLM_FORWARD_PORT} -> 官方 colab ssh -> 远端 8080，固定地址 http://127.0.0.1:{}/v1 已就绪",
                cfg.local_gateway_port
            ),
        );
    } else {
        state.gateway.set_upstream(None, Some(model.id.clone()));
        state.logger.info(
            "网关",
            format!(
                "ComfyUI 已通过官方 colab ssh 映射到本地 http://127.0.0.1:{LOCAL_COMFY_FORWARD_PORT}"
            ),
        );
    }

    let tunnel_arc = Arc::new(Mutex::new(tunnel));
    {
        let mut sess = state.session.lock().await;
        if let Some(handle) = sess.as_mut() {
            handle.tunnel = Some(Arc::clone(&tunnel_arc));
        }
    }

    {
        let mut tel = state.telemetry.write().await;
        tel.phase = SessionPhase::Online;
        tel.status_title = match model.kind {
            ModelKind::Llm => "写代码在线".to_string(),
            ModelKind::Image => "画图引擎在线".to_string(),
            ModelKind::Video => "视频引擎在线".to_string(),
        };
        tel.status_subtitle = match model.kind {
            ModelKind::Llm => "写代码大脑在线（可直接用 Codex / WorkBuddy）".to_string(),
            _ => "ComfyUI 云端大卡在线（本地 http://127.0.0.1:18488）".to_string(),
        };
        tel.burn_rate_per_hour = burn_rate;
        tel.model_spec = format!(
            "{} · {:.1}GB",
            model.selected_quant.as_deref().unwrap_or("BF16"),
            model.est_size_gb
        );
        tel.ctx_active_label = format_ctx_label(cfg.llm_params.context_size);
        tel.param_label = model
            .param_label
            .clone()
            .unwrap_or_else(|| "开源权重".to_string());
        tel.supports_vision = cfg.llm_params.enable_vision;
        tel.comfy_url = if model.kind != ModelKind::Llm {
            Some("http://127.0.0.1:18488".to_string())
        } else {
            None
        };
    }
    state.emit_telemetry(&app).await;
    let _ = sync_cli_account(&app, &state, true).await;

    // Continuous 6-second telemetry & tunnel liveness monitoring loop
    let started = Instant::now();
    state.gateway.touch_activity();
    let mut consecutive_probe_errors = 0_u32;

    loop {
        if wait_for_cancel(&cancel_requested, TELEMETRY_INTERVAL_SECS).await {
            abort_failed_session(&app, &state, "任务已取消", "GPU 运行任务已取消").await;
            return;
        }

        // Auto-recover SSH port-forward tunnel once if it dropped unexpectedly
        let tunnel_alive = {
            let mut t = tunnel_arc.lock().await;
            t.is_alive()
        };
        if !tunnel_alive {
            state
                .logger
                .warn("SSH", "检测到本地端口转发隧道已断开，正在尝试自动重连...");
            let latest_proxy = state.config.read().await.proxy.clone();
            match colab_cli::start_port_forward_tunnel(
                &latest_proxy,
                &config_dir,
                &session_name,
                LOCAL_LLM_FORWARD_PORT,
                LOCAL_COMFY_FORWARD_PORT,
                probe_port,
            )
            .await
            {
                Ok(fresh) => {
                    let mut t = tunnel_arc.lock().await;
                    *t = fresh;
                    state.logger.info("SSH", "端口转发隧道已自动重连恢复");
                }
                Err(e) => {
                    state.logger.warn("SSH", format!("端口转发重连失败: {e}"));
                }
            }
        }

        let latest_proxy = state.config.read().await.proxy.clone();
        match colab_cli::exec_bash(&latest_proxy, &session_name, TELEMETRY_PROBE_CMD, 25).await {
            Ok((raw, _)) => {
                consecutive_probe_errors = 0;
                let parsed = parse_telemetry_output(&raw);
                let elapsed = started.elapsed().as_secs();
                let cost = ((elapsed as f64 / 3600.0) * burn_rate * 10.0).round() / 10.0;
                let metrics = state.gateway.get_metrics();

                let mut tel = state.telemetry.write().await;
                tel.gpu_name = parsed.gpu_name;
                tel.gpu_util_pct = parsed.gpu_util_pct;
                tel.temp_c = parsed.temp_c;
                tel.power_w = parsed.power_w;
                tel.vram_used_gb = ((parsed.vram_used_mib as f64 / 1024.0) * 10.0).round() / 10.0;
                tel.vram_total_gb = ((parsed.vram_total_mib as f64 / 1024.0) * 10.0).round() / 10.0;
                tel.ram_used_gb = ((parsed.ram_used_mib as f64 / 1024.0) * 10.0).round() / 10.0;
                tel.ram_total_gb = ((parsed.ram_total_mib as f64 / 1024.0) * 10.0).round() / 10.0;
                tel.disk_used_gb = parsed.disk_used_gb;
                tel.disk_total_gb = parsed.disk_total_gb;
                tel.gcs_upload = parsed.gcs_upload;
                tel.output_sync = parsed.output_sync;
                tel.session_elapsed_secs = elapsed;
                tel.session_cost_ccu = cost;
                tel.latency_ms = metrics.last_latency_ms;
                tel.tokens_per_sec = metrics.last_tokens_per_sec;
                tel.last_prompt_tokens = metrics.last_prompt_tokens;
                if burn_rate > 0.01 && tel.account_balance_ccu > 0.0 {
                    tel.remaining_hours = (tel.account_balance_ccu / burn_rate).floor();
                }
                drop(tel);
                state.emit_telemetry(&app).await;
            }
            Err(e) => {
                consecutive_probe_errors += 1;
                let error_text = e.to_string().to_lowercase();
                if error_text.contains("404")
                    || error_text.contains("401")
                    || error_text.contains("not found")
                    || error_text.contains("session") && error_text.contains("lost")
                {
                    let msg =
                        "官方 CLI 已报告云端实例不存在或会话失效，正在停止本地任务并释放计费状态";
                    state.logger.error("SSH", format!("{msg}: {e}"));
                    abort_failed_session(&app, &state, "云端会话已失效", msg).await;
                    return;
                }
                state.logger.warn(
                    "SSH",
                    format!("在线遥测探针失败 ({consecutive_probe_errors}/3): {e}"),
                );
                if consecutive_probe_errors >= 3 {
                    let msg = "云端实例连续 3 次探测失败，可能已断线或被回收，请核验 Colab 状态";
                    state.logger.error("SSH", msg);
                    state.gateway.set_upstream(None, None);
                    {
                        let mut t = tunnel_arc.lock().await;
                        t.close().await;
                    }
                    abort_failed_session(&app, &state, "云端连接已断开", msg).await;
                    return;
                }
            }
        }
    }
}

async fn abort_failed_session(app: &AppHandle, state: &Arc<AppState>, title: &str, subtitle: &str) {
    let taken = {
        let mut sess = state.session.lock().await;
        sess.take()
    };
    state.gateway.set_upstream(None, None);

    if let Some(handle) = taken {
        if let Some(tunnel) = handle.tunnel {
            let mut tunnel = tunnel.lock().await;
            tunnel.close().await;
        }
        if let Some(session_name) = handle.session_name {
            let proxy = state.config.read().await.proxy.clone();
            match colab_cli::stop_session(&proxy, &session_name).await {
                Ok(()) => state
                    .logger
                    .info("抢卡", format!("失败清理已释放远端实例 {session_name}")),
                Err(e) => state.logger.error(
                    "抢卡",
                    format!("失败清理无法释放远端实例 {session_name}: {e}"),
                ),
            }
        }
    }
    {
        let mut tel = state.telemetry.write().await;
        let balance = tel.account_balance_ccu;
        *tel = RuntimeTelemetry {
            phase: SessionPhase::Offline,
            status_title: title.to_string(),
            status_subtitle: subtitle.to_string(),
            account_balance_ccu: balance,
            ..RuntimeTelemetry::default()
        };
    }
    state.emit_telemetry(app).await;
}

async fn wait_for_cancel(cancel_requested: &AtomicBool, seconds: u64) -> bool {
    for _ in 0..seconds {
        if cancel_requested.load(Ordering::Relaxed) {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    cancel_requested.load(Ordering::Relaxed)
}

async fn clear_registered_session(state: &Arc<AppState>, session_name: &str) {
    let mut sess = state.session.lock().await;
    if sess
        .as_ref()
        .and_then(|handle| handle.session_name.as_deref())
        == Some(session_name)
    {
        if let Some(handle) = sess.as_mut() {
            handle.session_name = None;
        }
    }
}

#[tauri::command]
async fn hot_restart_session(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<String, String> {
    let (session_name, tunnel_opt) = {
        let sess = state.session.lock().await;
        let handle = sess
            .as_ref()
            .ok_or_else(|| "当前没有在线的显卡会话，无法热重启".to_string())?;
        let name = handle
            .session_name
            .clone()
            .ok_or_else(|| "当前会话尚未就绪，无法热重启".to_string())?;
        (name, handle.tunnel.clone())
    };

    let cfg = state.config.read().await.clone();
    let model = cfg
        .models
        .iter()
        .find(|m| m.id == cfg.selected_model_id)
        .cloned()
        .ok_or_else(|| "未找到当前选中模型".to_string())?;
    let hf_token = state.vault.get_hf_token().ok().flatten();
    let gcs_hmac = state.vault.get_gcs_hmac().ok().flatten();
    let gdrive_auth = match state.http_client(&cfg.proxy).await {
        Ok(client) => resolve_gdrive_auth(&state, &client, &cfg).await,
        Err(_) => None,
    };

    let script = {
        let params = RemoteBootstrapParams {
            model: &model,
            llm_params: &cfg.llm_params,
            storage_backend: &cfg.storage_backend,
            gcs: &cfg.gcs,
            gdrive: &cfg.gdrive,
            hf_token: hf_token.as_deref(),
            gcs_hmac: gcs_hmac.as_ref().map(|(a, s)| (a.as_str(), s.as_str())),
            gdrive_auth: gdrive_auth.as_ref().map(OwnedGdriveAuth::as_borrowed),
        };
        match model.kind {
            ModelKind::Llm => build_llm_bootstrap_script(&params),
            ModelKind::Image | ModelKind::Video => build_comfy_bootstrap_script(&params),
        }
    };

    state.logger.info(
        "远端部署",
        format!(
            "保留当前 GPU 显卡，正在通过官方 CLI 热重启并加载 [{}]...",
            model.name
        ),
    );
    colab_cli::exec_bash(&cfg.proxy, &session_name, &script, 600)
        .await
        .map_err(|e| format!("热重启失败: {e}"))?;

    // Verify port-forward tunnel is still alive (already forwards both 18401->8080 and 18488->8188)
    let probe_port = if model.kind == ModelKind::Llm {
        LOCAL_LLM_FORWARD_PORT
    } else {
        LOCAL_COMFY_FORWARD_PORT
    };
    let need_rebind = if let Some(ref t_arc) = tunnel_opt {
        let mut t = t_arc.lock().await;
        !t.is_alive()
    } else {
        true
    };
    if need_rebind {
        let config_dir = vault_config_dir(&state.vault);
        let fresh = colab_cli::start_port_forward_tunnel(
            &cfg.proxy,
            &config_dir,
            &session_name,
            LOCAL_LLM_FORWARD_PORT,
            LOCAL_COMFY_FORWARD_PORT,
            probe_port,
        )
        .await
        .map_err(|e| format!("热重启重建端口转发失败: {e}"))?;
        if let Some(t_arc) = tunnel_opt {
            let mut t = t_arc.lock().await;
            *t = fresh;
        } else {
            let mut sess = state.session.lock().await;
            if let Some(handle) = sess.as_mut() {
                handle.tunnel = Some(Arc::new(Mutex::new(fresh)));
            }
        }
    }

    match model.kind {
        ModelKind::Llm => {
            state.gateway.set_upstream(
                Some(format!("http://127.0.0.1:{LOCAL_LLM_FORWARD_PORT}")),
                Some(model.id.clone()),
            );
        }
        ModelKind::Image | ModelKind::Video => {
            state.gateway.set_upstream(None, Some(model.id.clone()));
        }
    }

    {
        let mut tel = state.telemetry.write().await;
        tel.status_title = match model.kind {
            ModelKind::Llm => "写代码在线".to_string(),
            ModelKind::Image => "画图引擎在线".to_string(),
            ModelKind::Video => "视频引擎在线".to_string(),
        };
        tel.status_subtitle = match model.kind {
            ModelKind::Llm => "写代码大脑在线（可直接用 Codex / WorkBuddy）".to_string(),
            _ => "ComfyUI 云端大卡在线（本地 http://127.0.0.1:18488）".to_string(),
        };
        tel.model_spec = format!(
            "{} · {:.1}GB",
            model.selected_quant.as_deref().unwrap_or("BF16"),
            model.est_size_gb
        );
        tel.ctx_active_label = format_ctx_label(cfg.llm_params.context_size);
        tel.supports_vision = cfg.llm_params.enable_vision;
        tel.comfy_url = if model.kind != ModelKind::Llm {
            Some("http://127.0.0.1:18488".to_string())
        } else {
            None
        };
    }

    state
        .logger
        .info("远端部署", "热重启完成，永久固定连接继续可用");
    state.emit_telemetry(&app).await;
    Ok("热重启完成".to_string())
}

async fn teardown_local_session(app: &AppHandle, state: &Arc<AppState>) {
    let pending_worker = {
        let mut sess = state.session.lock().await;
        match sess.as_mut() {
            Some(handle) if handle.session_name.is_none() => {
                handle.cancel_requested.store(true, Ordering::Relaxed);
                handle.worker_task.take()
            }
            _ => None,
        }
    };
    if let Some(worker) = pending_worker {
        let _ = worker.await;
    }

    let taken = {
        let mut sess = state.session.lock().await;
        sess.take()
    };
    state.gateway.set_upstream(None, None);

    if let Some(handle) = taken {
        handle.cancel_requested.store(true, Ordering::Relaxed);
        if let Some(worker) = handle.worker_task {
            worker.abort();
        }
        let proxy = state.config.read().await.proxy.clone();

        if let Some(ref session_name) = handle.session_name {
            // Flush pending ComfyUI outputs & workflows to Google Drive and wipe remote rclone.conf
            match colab_cli::exec_bash(&proxy, session_name, FLUSH_SYNC_CMD, 35).await {
                Ok((out, _)) if out.contains("SYNC_FLUSH_OK") => {
                    state.logger.info(
                        "云盘",
                        "关机前已将 ComfyUI 作品与工作流同步至 Google Drive，并已擦除远端临时凭证",
                    );
                }
                Ok((out, _)) if out.contains("SYNC_FLUSH_FAILED") => {
                    state.logger.warn(
                        "云盘",
                        "关机前强制同步作品未完全成功（远端临时凭证已擦除），请在网盘核对最新作品",
                    );
                }
                _ => {}
            }
        }

        if let Some(t_arc) = handle.tunnel {
            let mut t = t_arc.lock().await;
            t.close().await;
        }

        if let Some(session_name) = handle.session_name {
            match colab_cli::stop_session(&proxy, &session_name).await {
                Ok(()) => {
                    state.logger.info(
                        "抢卡",
                        format!("已通过官方 Colab CLI 关机释放：{session_name}（停止扣点）"),
                    );
                }
                Err(e) => {
                    state.logger.error(
                        "抢卡",
                        format!("释放实例 {session_name} 失败，请在 Colab 核验停机: {e}"),
                    );
                }
            }
        }
        let _ = sync_cli_account(app, state, true).await;
    }

    {
        let mut tel = state.telemetry.write().await;
        let balance = tel.account_balance_ccu;
        *tel = RuntimeTelemetry {
            account_balance_ccu: balance,
            ..RuntimeTelemetry::default()
        };
    }
    state.emit_telemetry(app).await;
    state.emit_config(app).await;
}

/// Splits any embedded `@@METRICS|`, `@@PROGRESS|`, or `@@STAGE|` control marker out of a streamed
/// stdout line so `tqdm` carriage-return output never leaks raw protocol markers into user logs.
fn split_stream_protocol_marker(raw: &str) -> (Option<String>, Option<String>) {
    let cleaned = raw.trim_matches(|c| c == '\r' || c == '\n').trim();
    if cleaned.is_empty() {
        return (None, None);
    }
    let marker_idx = ["@@METRICS|", "@@PROGRESS|", "@@STAGE|"]
        .iter()
        .filter_map(|tag| cleaned.find(tag))
        .min();

    match marker_idx {
        Some(idx) => {
            let prefix = cleaned[..idx]
                .rsplit('\r')
                .next()
                .unwrap_or("")
                .trim();
            let marker = cleaned[idx..].trim();
            let visible = if prefix.is_empty() {
                None
            } else {
                Some(prefix.to_string())
            };
            (visible, Some(marker.to_string()))
        }
        None => {
            let visible = cleaned.rsplit('\r').next().unwrap_or(cleaned).trim();
            if visible.is_empty() {
                (None, None)
            } else {
                (Some(visible.to_string()), None)
            }
        }
    }
}

#[cfg(test)]
mod stream_parser_tests {
    use super::split_stream_protocol_marker;

    #[test]
    fn splits_embedded_metrics_from_tqdm_line() {
        let raw = "Fetching 21 files:  29%|██▊ | 6/21 [02:55<06:26]@@METRICS|5732|12975|7|226|7120";
        let (vis, marker) = split_stream_protocol_marker(raw);
        assert_eq!(
            vis.as_deref(),
            Some("Fetching 21 files:  29%|██▊ | 6/21 [02:55<06:26]")
        );
        assert_eq!(marker.as_deref(), Some("@@METRICS|5732|12975|7|226|7120"));
    }

    #[test]
    fn handles_standalone_metrics_without_visible_text() {
        let (vis, marker) = split_stream_protocol_marker("@@METRICS|1200|12975|2|226|1024");
        assert!(vis.is_none());
        assert_eq!(marker.as_deref(), Some("@@METRICS|1200|12975|2|226|1024"));
    }
}

#[tauri::command]
async fn stop_session(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<String, String> {
    teardown_local_session(&app, &state).await;
    Ok("已关机并停止扣点".to_string())
}

#[tauri::command]
async fn run_speed_test(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<SpeedTestResult, String> {
    let port = state.config.read().await.local_gateway_port;
    let res = proxy_gateway::run_speed_test(&state.gateway, port).await;
    if res.ok {
        let mut tel = state.telemetry.write().await;
        tel.latency_ms = Some(res.latency_ms);
        tel.tokens_per_sec = res.tokens_per_sec;
        if let Some(pt) = res.prompt_tokens {
            tel.last_prompt_tokens = Some(pt);
        }
        drop(tel);
        state.emit_telemetry(&app).await;
    }
    state.logger.info("网关", &res.message);
    Ok(res)
}

#[tauri::command]
async fn launch_codex(state: State<'_, Arc<AppState>>) -> Result<String, String> {
    let cfg = state.config.read().await.clone();
    let conn = state.connection_info(&cfg);
    let msg = integrations::launch_codex_terminal(&conn.base_url, &conn.api_key, &conn.model_id)
        .map_err(|e| e.to_string())?;
    state.logger.info("联动", &msg);
    Ok(msg)
}

#[tauri::command]
async fn sync_workbuddy(state: State<'_, Arc<AppState>>) -> Result<String, String> {
    let cfg = state.config.read().await.clone();
    let conn = state.connection_info(&cfg);
    let custom = if cfg.workbuddy_config_path.trim().is_empty() {
        None
    } else {
        Some(cfg.workbuddy_config_path.as_str())
    };
    let path =
        integrations::sync_workbuddy_config(custom, &conn.base_url, &conn.api_key, &conn.model_id)
            .map_err(|e| e.to_string())?;
    let msg = format!("已同步 WorkBuddy 配置：{}", path.display());
    state.logger.info("联动", &msg);
    Ok(msg)
}

#[tauri::command]
async fn open_external_url(app: AppHandle, url: String) -> Result<(), String> {
    proxy_gateway::validate_external_url(&url)?;
    app.opener()
        .open_url(&url, None::<&str>)
        .map_err(|e| format!("无法打开链接: {e}"))
}

#[tauri::command]
async fn get_logs(state: State<'_, Arc<AppState>>) -> Result<Vec<LogEntry>, String> {
    Ok(state.logger.snapshot())
}

#[tauri::command]
async fn clear_logs(state: State<'_, Arc<AppState>>) -> Result<(), String> {
    state.logger.clear();
    Ok(())
}

#[tauri::command]
async fn request_quit(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    stop_machines: bool,
) -> Result<(), String> {
    if stop_machines {
        teardown_local_session(&app, &state).await;
    }
    app.exit(0);
    Ok(())
}

pub fn run() {
    let _ = tracing_subscriber::fmt::try_init();
    let vault = Arc::new(Vault::new().expect("initialize local vault"));
    let initial_cfg = vault.load_config().unwrap_or_default();
    let local_api_key = vault.get_or_create_local_api_key();
    let log_path = vault_config_dir(&vault).join("logs").join("app.log");
    let logger = Arc::new(AppLogger::with_log_file(log_path));
    let gateway = Arc::new(GatewayState::new(
        local_api_key.clone(),
        initial_cfg.selected_model_id.clone(),
        Arc::clone(&logger),
    ));

    let gateway_port = initial_cfg.local_gateway_port;
    let initial_balance = initial_cfg
        .accounts
        .iter()
        .find(|a| a.is_active)
        .map(|a| a.balance_ccu)
        .unwrap_or(0.0);

    let initial_telemetry = RuntimeTelemetry {
        account_balance_ccu: initial_balance,
        ctx_active_label: format_ctx_label(initial_cfg.llm_params.context_size),
        supports_vision: initial_cfg.llm_params.enable_vision,
        ..RuntimeTelemetry::default()
    };

    let app_state = Arc::new(AppState {
        vault,
        config: Arc::new(RwLock::new(initial_cfg)),
        telemetry: Arc::new(RwLock::new(initial_telemetry)),
        logger: Arc::clone(&logger),
        gateway: Arc::clone(&gateway),
        local_api_key,
        session: Arc::new(Mutex::new(None)),
        pending_cli_auth: Mutex::new(None),
        http_client_cache: RwLock::new(None),
    });

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.show();
                let _ = win.set_focus();
            }
        }))
        .manage(Arc::clone(&app_state))
        .setup(move |app| {
            // Start fixed local OpenAI/Codex proxy gateway on 127.0.0.1:18400
            let gw_state = Arc::clone(&gateway);
            let gw_logger = Arc::clone(&logger);
            tauri::async_runtime::spawn(async move {
                match proxy_gateway::start_gateway_server(gateway_port, gw_state).await {
                    Ok(bound) => {
                        gw_logger.info(
                            "网关",
                            format!("永久固定代理已就绪：http://127.0.0.1:{bound}/v1"),
                        );
                    }
                    Err(e) => {
                        gw_logger
                            .error("网关", format!("本地固定端口 {gateway_port} 监听失败: {e}"));
                    }
                }
            });

            // Forward Rust logs to WebView frontend events in real time
            let handle_for_logs = app.handle().clone();
            let mut log_rx = logger.subscribe();
            tauri::async_runtime::spawn(async move {
                while let Ok(entry) = log_rx.recv().await {
                    let _ = handle_for_logs.emit("log-line", entry);
                }
            });

            // Build Windows system tray
            let show_item = MenuItemBuilder::with_id("show", "显示主面板").build(app)?;
            let quit_item = MenuItemBuilder::with_id("quit", "退出程序").build(app)?;
            let menu = MenuBuilder::new(app)
                .items(&[&show_item, &quit_item])
                .build()?;

            let mut tray_builder = TrayIconBuilder::with_id("main-tray")
                .tooltip("Colab GPU Deck")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "show" => {
                        if let Some(win) = app.get_webview_window("main") {
                            let _ = win.show();
                            let _ = win.set_focus();
                        }
                    }
                    "quit" => {
                        let app_handle = app.clone();
                        let state = app.state::<Arc<AppState>>().inner().clone();
                        tauri::async_runtime::spawn(async move {
                            teardown_local_session(&app_handle, &state).await;
                            app_handle.exit(0);
                        });
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let app = tray.app_handle();
                        if let Some(win) = app.get_webview_window("main") {
                            let _ = win.show();
                            let _ = win.set_focus();
                        }
                    }
                });

            if let Some(icon) = app.default_window_icon() {
                tray_builder = tray_builder.icon(icon.clone());
            }
            let _tray = tray_builder.build(app)?;

            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_bootstrap_state,
            get_telemetry,
            set_mode_and_model,
            save_settings,
            save_gcs_warehouse,
            refresh_gcs_stats,
            connect_google_drive_oauth,
            import_google_drive_refresh_token,
            refresh_gdrive_stats,
            scan_gdrive_models,
            sync_comfy_outputs_now,
            open_gdrive_outputs_folder,
            disconnect_google_drive,
            save_hf_token,
            search_hf_models,
            inspect_hf_repo,
            add_custom_model,
            delete_custom_model,
            start_colab_cli_auth,
            submit_colab_cli_auth_code,
            cancel_colab_cli_auth,
            add_google_account_oauth,
            update_cli_account_label,
            refresh_all_accounts,
            stop_account_machines,
            delete_account,
            start_session,
            stage_model_via_cpu,
            hot_restart_session,
            stop_session,
            run_speed_test,
            launch_codex,
            sync_workbuddy,
            open_external_url,
            get_logs,
            clear_logs,
            request_quit,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Colab GPU Deck");
}
