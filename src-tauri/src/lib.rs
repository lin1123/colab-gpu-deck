pub mod core;

use crate::core::colab_api::{
    self, build_http_client, candidate_accelerators, default_burn_rate_for_gpu, is_gpu_accepted,
    next_poll_delay_secs, AssignedRuntime, ColabError,
};
use crate::core::gcs_store::{self, GcsBucketStats};
use crate::core::gdrive_store::{self, GdriveDiscoveredModel, GdriveStats};
use crate::core::hf_hub::{self, HfInspectReport, HfSearchResult};
use crate::core::integrations;
use crate::core::logger::AppLogger;
use crate::core::models::{
    AccountRecord, AppConfig, ConnectionInfo, GpuPolicyConfig, LlmParamsConfig, LogEntry,
    ModelItem, ModelKind, OAuthClientConfig, ProxyConfig, RuntimeTelemetry, SessionPhase,
    SpeedTestResult,
};
use crate::core::proxy_gateway::{self, GatewayState};
use crate::core::remote_scripts::{
    build_comfy_bootstrap_script, build_cpu_stage_model_script, build_llm_bootstrap_script,
    GdriveRuntimeAuth, RemoteBootstrapParams, CPU_TELEMETRY_AND_STATUS_CMD, FLUSH_SYNC_CMD,
    MANUAL_SYNC_NOW_CMD, TELEMETRY_PROBE_CMD,
};
use crate::core::ssh_tunnel::{
    load_or_generate_ed25519, parse_output_sync_line, parse_telemetry_output, ActiveSshSession,
};
use crate::core::vault::Vault;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tauri::menu::{MenuBuilder, MenuItemBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
use tauri_plugin_opener::OpenerExt;
use tokio::sync::{Mutex, RwLock};
use tokio::task::JoinHandle;

pub struct ActiveSessionHandle {
    pub account_id: String,
    pub access_token: String,
    pub token_refreshed_at: Instant,
    pub runtime: Option<AssignedRuntime>,
    pub ssh: Option<Arc<Mutex<ActiveSshSession>>>,
    pub worker_task: Option<JoinHandle<()>>,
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
    http_client_cache: RwLock<Option<(String, String, reqwest::Client)>>,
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

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

async fn refresh_account_token(
    state: &Arc<AppState>,
    client: &reqwest::Client,
    account_id: &str,
) -> Result<String, String> {
    let oauth = state.config.read().await.oauth.clone();
    let rt = state
        .vault
        .get_account_refresh_token(account_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "未找到该账号的 Refresh Token".to_string())?;
    colab_api::refresh_access_token(client, &oauth.client_id, &oauth.client_secret, &rt)
        .await
        .map_err(|e| e.to_string())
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
        format!("已从 Google Drive ({folder}) 扫描到 {} 个大模型目录", models.len()),
    );
    Ok(models)
}

#[tauri::command]
async fn sync_comfy_outputs_now(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<String, String> {
    let ssh_arc = {
        let sess = state.session.lock().await;
        sess.as_ref()
            .and_then(|s| s.ssh.clone())
            .ok_or_else(|| "当前没有在线的显卡会话，无法同步作品".to_string())?
    };

    let res = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let guard = ssh_arc.lock().await;
        guard.exec_command(MANUAL_SYNC_NOW_CMD).await
    })
    .await
    .map_err(|_| "同步超时（30 秒），大视频文件仍在后台继续上传".to_string())?
    .map_err(|e| format!("执行云盘同步失败: {e}"))?;

    let (out, _) = res;
    if out.contains("NO_SYNC_SCRIPT") {
        return Err("当前会话未启用 Google Drive 作品自动同步，请先在「配置」页绑定网盘并勾选同步".to_string());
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
    state
        .logger
        .info("模型库", format!("已添加模型：{} ({})", model.name, model.hf_repo));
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
async fn add_google_account_oauth(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    client_id: Option<String>,
    client_secret: Option<String>,
) -> Result<AccountRecord, String> {
    let (cid, csec, proxy) = {
        let mut cfg = state.config.write().await;
        if let Some(id) = client_id.filter(|s| !s.trim().is_empty()) {
            cfg.oauth.client_id = id.trim().to_string();
        }
        if let Some(sec) = client_secret {
            if !sec.trim().is_empty() {
                cfg.oauth.client_secret = sec.trim().to_string();
            }
        }
        let _ = state.vault.save_config(&cfg);
        (
            cfg.oauth.client_id.clone(),
            cfg.oauth.client_secret.clone(),
            cfg.proxy.clone(),
        )
    };

    let client = state.http_client(&proxy).await?;
    let app_clone = app.clone();
    state
        .logger
        .info("账号", "正在拉起系统浏览器进行 Google OAuth2 授权...");

    let bundle = colab_api::run_oauth_pkce_flow(&client, &cid, &csec, |url| {
        app_clone
            .opener()
            .open_url(url, None::<&str>)
            .map_err(|e| format!("无法打开浏览器: {e}"))
    })
    .await
    .map_err(|e| e.to_string())?;

    let refresh_token = bundle.refresh_token.ok_or_else(|| {
        "Google 未返回 refresh_token，请在授权页重新勾选同意权限或移除旧授权后重试".to_string()
    })?;

    upsert_account_and_sync(&app, &state, bundle.email, refresh_token, Some(bundle.access_token))
        .await
}

#[tauri::command]
async fn import_account_refresh_token(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    email: String,
    refresh_token: String,
) -> Result<AccountRecord, String> {
    let email_clean = email.trim().to_string();
    if email_clean.is_empty() || refresh_token.trim().is_empty() {
        return Err("邮箱与 Refresh Token 均不能为空".to_string());
    }
    upsert_account_and_sync(&app, &state, email_clean, refresh_token.trim().to_string(), None).await
}

async fn upsert_account_and_sync(
    app: &AppHandle,
    state: &Arc<AppState>,
    email: String,
    refresh_token: String,
    access_token_opt: Option<String>,
) -> Result<AccountRecord, String> {
    let account_id = {
        let mut cfg = state.config.write().await;
        if let Some(existing) = cfg.accounts.iter().find(|a| a.email == email) {
            existing.id.clone()
        } else {
            let id = uuid::Uuid::new_v4().to_string();
            let is_first = cfg.accounts.is_empty();
            cfg.accounts.push(AccountRecord {
                id: id.clone(),
                email: email.clone(),
                is_active: is_first,
                balance_ccu: 0.0,
                burn_rate_per_hour: 0.0,
                active_machines: 0,
                assignments: Vec::new(),
                last_synced_at: None,
            });
            state
                .vault
                .save_config(&cfg)
                .map_err(|e| format!("保存账号失败: {e}"))?;
            id
        }
    };

    state
        .vault
        .set_account_refresh_token(&account_id, &refresh_token)
        .map_err(|e| format!("写入 Windows 凭据管理器失败: {e}"))?;

    state
        .logger
        .info("账号", format!("账号 {email} 已存入保险箱，正在同步余额与实例..."));

    // Attempt immediate sync; if OAuth client_id is not set yet during manual import, still succeed gracefully
    let _ = sync_single_account(state, &account_id, access_token_opt, true).await;
    state.emit_config(app).await;

    let cfg = state.config.read().await;
    cfg.accounts
        .iter()
        .find(|a| a.id == account_id)
        .cloned()
        .ok_or_else(|| "账号写入后未找到".to_string())
}

async fn sync_single_account(
    state: &Arc<AppState>,
    account_id: &str,
    prefetched_access_token: Option<String>,
    persist_config: bool,
) -> Result<(), String> {
    let (oauth, proxy) = {
        let cfg = state.config.read().await;
        (cfg.oauth.clone(), cfg.proxy.clone())
    };
    let client = state.http_client(&proxy).await?;
    let access_token = if let Some(tok) = prefetched_access_token {
        tok
    } else {
        let rt = state
            .vault
            .get_account_refresh_token(account_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "未找到该账号的 Refresh Token".to_string())?;
        colab_api::refresh_access_token(&client, &oauth.client_id, &oauth.client_secret, &rt)
            .await
            .map_err(|e| e.to_string())?
    };

    let info = colab_api::fetch_user_info(&client, &access_token)
        .await
        .map_err(|e| e.to_string())?;
    let assignments = colab_api::list_assignments(&client, &access_token)
        .await
        .unwrap_or_default();

    let total_burn: f64 = assignments.iter().map(|a| a.burn_rate_per_hour).sum();
    let active_count = assignments.len() as u32;

    let mut cfg = state.config.write().await;
    if let Some(acc) = cfg.accounts.iter_mut().find(|a| a.id == account_id) {
        acc.balance_ccu = (info.balance_ccu * 10.0).round() / 10.0;
        acc.burn_rate_per_hour = (total_burn * 100.0).round() / 100.0;
        acc.active_machines = active_count;
        acc.assignments = assignments;
        acc.last_synced_at = Some(Utc::now());
        if acc.is_active {
            let mut tel = state.telemetry.write().await;
            tel.account_balance_ccu = acc.balance_ccu;
            if tel.burn_rate_per_hour > 0.01 {
                tel.remaining_hours = (acc.balance_ccu / tel.burn_rate_per_hour).floor();
            }
        }
    }
    if persist_config {
        let _ = state.vault.save_config(&cfg);
    }
    Ok(())
}

#[tauri::command]
async fn refresh_all_accounts(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<AccountRecord>, String> {
    let ids: Vec<String> = state
        .config
        .read()
        .await
        .accounts
        .iter()
        .map(|a| a.id.clone())
        .collect();

    for id in ids {
        if let Err(e) = sync_single_account(&state, &id, None, false).await {
            state
                .logger
                .warn("账号", format!("刷新账号 {id} 失败: {e}"));
        }
    }
    {
        let cfg = state.config.read().await;
        let _ = state.vault.save_config(&cfg);
    }
    state.emit_config(&app).await;
    state.emit_telemetry(&app).await;
    Ok(state.config.read().await.accounts.clone())
}

#[tauri::command]
async fn switch_active_account(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    account_id: String,
) -> Result<Vec<AccountRecord>, String> {
    let accounts = {
        let mut cfg = state.config.write().await;
        for acc in &mut cfg.accounts {
            acc.is_active = acc.id == account_id;
        }
        state
            .vault
            .save_config(&cfg)
            .map_err(|e| format!("保存配置失败: {e}"))?;
        cfg.accounts.clone()
    };
    if let Some(active) = accounts.iter().find(|a| a.is_active) {
        state
            .logger
            .info("账号", format!("已切换当前使用账号为 {}", active.email));
        let mut tel = state.telemetry.write().await;
        tel.account_balance_ccu = active.balance_ccu;
    }
    state.emit_config(&app).await;
    state.emit_telemetry(&app).await;
    Ok(accounts)
}

#[tauri::command]
async fn stop_account_machines(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    account_id: String,
) -> Result<String, String> {
    let (oauth, proxy, assignments, email) = {
        let cfg = state.config.read().await;
        let acc = cfg
            .accounts
            .iter()
            .find(|a| a.id == account_id)
            .ok_or_else(|| "账号不存在".to_string())?;
        (
            cfg.oauth.clone(),
            cfg.proxy.clone(),
            acc.assignments.clone(),
            acc.email.clone(),
        )
    };

    let rt = state
        .vault
        .get_account_refresh_token(&account_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "未找到该账号凭证".to_string())?;
    let client = state.http_client(&proxy).await?;
    let access_token =
        colab_api::refresh_access_token(&client, &oauth.client_id, &oauth.client_secret, &rt)
            .await
            .map_err(|e| e.to_string())?;

    // Fetch live assignments in case local list is stale
    let live = colab_api::list_assignments(&client, &access_token)
        .await
        .unwrap_or(assignments);
    let mut stopped = 0_u32;
    for item in &live {
        if colab_api::unassign_runtime(&client, &access_token, &item.endpoint)
            .await
            .is_ok()
        {
            stopped += 1;
        }
    }

    // If this account owns the active local session, tear down tunnel too
    let is_current_session = {
        let sess = state.session.lock().await;
        sess.as_ref()
            .map(|s| s.account_id == account_id)
            .unwrap_or(false)
    };
    if is_current_session {
        teardown_local_session(&app, &state).await;
    }

    let _ = sync_single_account(&state, &account_id, Some(access_token), true).await;
    let msg = format!("已关停 {email} 下 {stopped} 台计费机器");
    state.logger.info("账号", &msg);
    state.emit_config(&app).await;
    Ok(msg)
}

#[tauri::command]
async fn delete_account(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    account_id: String,
) -> Result<Vec<AccountRecord>, String> {
    let _ = state.vault.delete_account_refresh_token(&account_id);
    let accounts = {
        let mut cfg = state.config.write().await;
        cfg.accounts.retain(|a| a.id != account_id);
        if !cfg.accounts.iter().any(|a| a.is_active) {
            if let Some(first) = cfg.accounts.first_mut() {
                first.is_active = true;
            }
        }
        state
            .vault
            .save_config(&cfg)
            .map_err(|e| format!("保存配置失败: {e}"))?;
        cfg.accounts.clone()
    };
    state.logger.info("账号", "已从保险箱移除账号及凭据");
    state.emit_config(&app).await;
    Ok(accounts)
}

#[tauri::command]
async fn start_session(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<String, String> {
    {
        let sess = state.session.lock().await;
        if sess.is_some() {
            return Err("当前已有任务运行或正在抢卡中，请先停止后再启动".to_string());
        }
    }

    let cfg = state.config.read().await.clone();
    let active_acc = cfg
        .accounts
        .iter()
        .find(|a| a.is_active)
        .cloned()
        .ok_or_else(|| "请先在「账号」页添加并启用一个 Google 账号".to_string())?;
    let selected_model = cfg
        .models
        .iter()
        .find(|m| m.id == cfg.selected_model_id)
        .cloned()
        .ok_or_else(|| "请先选择一个有效模型".to_string())?;

    let refresh_token = state
        .vault
        .get_account_refresh_token(&active_acc.id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "当前账号缺少 OAuth Refresh Token，请重新登录".to_string())?;

    let client = state.http_client(&cfg.proxy).await?;
    let access_token = colab_api::refresh_access_token(
        &client,
        &cfg.oauth.client_id,
        &cfg.oauth.client_secret,
        &refresh_token,
    )
    .await
    .map_err(|e| e.to_string())?;

    let state_arc = Arc::clone(&state);
    let app_clone = app.clone();
    let account_id = active_acc.id.clone();
    let token_for_worker = access_token.clone();

    let worker = tokio::spawn(async move {
        run_provision_and_monitor_loop(
            app_clone,
            state_arc,
            account_id,
            token_for_worker,
            selected_model,
        )
        .await;
    });

    {
        let mut sess = state.session.lock().await;
        *sess = Some(ActiveSessionHandle {
            account_id: active_acc.id,
            access_token,
            token_refreshed_at: Instant::now(),
            runtime: None,
            ssh: None,
            worker_task: Some(worker),
            started_at: Instant::now(),
            burn_rate_per_hour: 0.0,
        });
    }

    {
        let mut tel = state.telemetry.write().await;
        tel.phase = SessionPhase::PollingGpu;
        tel.status_title = "温和巡逻抢卡中...".to_string();
        tel.status_subtitle = "按分卡策略自动规避 503 风控与 40GB 盲盒".to_string();
    }
    state.emit_telemetry(&app).await;
    Ok("已启动自动抢卡与部署流水线".to_string())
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

    let active_acc = cfg
        .accounts
        .iter()
        .find(|a| a.is_active)
        .cloned()
        .ok_or_else(|| "请先在「账号」页添加并启用一个 Google 账号".to_string())?;
    let selected_model = cfg
        .models
        .iter()
        .find(|m| m.id == cfg.selected_model_id)
        .cloned()
        .ok_or_else(|| "请先选择一个有效模型".to_string())?;

    if selected_model.hf_repo.trim().is_empty() || selected_model.hf_repo.starts_with("gdrive://")
    {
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

    let refresh_token = state
        .vault
        .get_account_refresh_token(&active_acc.id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "当前账号缺少 OAuth Refresh Token，请重新登录".to_string())?;

    let client = state.http_client(&cfg.proxy).await?;
    let access_token = colab_api::refresh_access_token(
        &client,
        &cfg.oauth.client_id,
        &cfg.oauth.client_secret,
        &refresh_token,
    )
    .await
    .map_err(|e| e.to_string())?;

    let auto_gpu = auto_switch_to_gpu.unwrap_or(false);
    let state_arc = Arc::clone(&state);
    let app_clone = app.clone();
    let account_id = active_acc.id.clone();
    let token_for_worker = access_token.clone();

    let worker = tokio::spawn(async move {
        run_cpu_stage_worker(
            app_clone,
            state_arc,
            account_id,
            token_for_worker,
            selected_model,
            auto_gpu,
        )
        .await;
    });

    {
        let mut sess = state.session.lock().await;
        *sess = Some(ActiveSessionHandle {
            account_id: active_acc.id,
            access_token,
            token_refreshed_at: Instant::now(),
            runtime: None,
            ssh: None,
            worker_task: Some(worker),
            started_at: Instant::now(),
            burn_rate_per_hour: 0.07,
        });
    }

    {
        let mut tel = state.telemetry.write().await;
        tel.phase = SessionPhase::DeployingModel;
        tel.gpu_name = "Colab CPU (低费率搬运)".to_string();
        tel.burn_rate_per_hour = 0.07;
        tel.status_title = "申请低费率 CPU 实例中...".to_string();
        tel.status_subtitle = if auto_gpu {
            "CPU 下载入网盘后将自动释放并切 GPU 一键部署 API".to_string()
        } else {
            "使用低费率 CPU 下载权重至网盘，完成后自动关机".to_string()
        };
    }
    state.emit_telemetry(&app).await;
    Ok(if auto_gpu {
        "已启动两段式流水线：CPU 搬运入盘 → 自动切 GPU 部署".to_string()
    } else {
        "已启动 CPU 省点搬运任务（下载并上传至云盘）".to_string()
    })
}

async fn run_cpu_stage_worker(
    app: AppHandle,
    state: Arc<AppState>,
    account_id: String,
    mut access_token: String,
    model: ModelItem,
    auto_switch_to_gpu: bool,
) {
    const MAX_CPU_ATTEMPTS: u32 = 3;
    const TOKEN_REFRESH_INTERVAL_SECS: u64 = 45 * 60;

    let cfg = state.config.read().await.clone();
    let client = match state.http_client(&cfg.proxy).await {
        Ok(c) => c,
        Err(e) => {
            abort_failed_session(&app, &state, "CPU 搬运失败", &format!("HTTP 初始化失败: {e}"))
                .await;
            return;
        }
    };

    let keypair = {
        let existing = state.vault.get_ssh_private_key().ok().flatten();
        match load_or_generate_ed25519(existing.as_deref()) {
            Ok(kp) => {
                if existing.is_none() {
                    let _ = state.vault.set_ssh_private_key(&kp.private_pem);
                }
                kp
            }
            Err(e) => {
                abort_failed_session(&app, &state, "CPU 搬运失败", &format!("生成 SSH 密钥失败: {e}"))
                    .await;
                return;
            }
        }
    };

    let mut token_refreshed_at = Instant::now();
    let mut cpu_established: Option<(AssignedRuntime, ActiveSshSession)> = None;

    for attempt in 1..=MAX_CPU_ATTEMPTS {
        state
            .logger
            .info("云盘", format!("第 {attempt}/{MAX_CPU_ATTEMPTS} 次申请低费率 Colab CPU 实例..."));
        match colab_api::assign_cpu_runtime(&client, &access_token).await {
            Ok(rt) => {
                state.logger.info(
                    "SSH",
                    format!("已分配 CPU 实例 {}，正在建立原生 SSH 隧道...", rt.endpoint),
                );
                match ActiveSshSession::connect_over_colab_ws(
                    &rt.ssh_ws_url,
                    &access_token,
                    &rt.proxy_token,
                    "root",
                    Arc::clone(&keypair.private_key),
                    &cfg.proxy,
                )
                .await
                {
                    Ok(ssh_sess) => {
                        cpu_established = Some((rt, ssh_sess));
                        break;
                    }
                    Err(e) => {
                        state
                            .logger
                            .warn("SSH", format!("CPU 实例 SSH 握手失败，释放后重试: {e}"));
                        let _ = colab_api::unassign_runtime(&client, &access_token, &rt.endpoint)
                            .await;
                    }
                }
            }
            Err(ColabError::Backoff { status, .. }) => {
                let msg = format!("申请 CPU 触发 Google 限流 (HTTP {status})，已停止尝试");
                state.logger.warn("合规", &msg);
                abort_failed_session(&app, &state, "CPU 申请受限", &msg).await;
                return;
            }
            Err(ColabError::Unauthorized) => {
                match refresh_account_token(&state, &client, &account_id).await {
                    Ok(fresh) => {
                        access_token = fresh;
                        token_refreshed_at = Instant::now();
                        sync_session_token(&state, &access_token, token_refreshed_at).await;
                    }
                    Err(err) => {
                        abort_failed_session(&app, &state, "账号授权已失效", &err).await;
                        return;
                    }
                }
            }
            Err(e) => {
                state
                    .logger
                    .warn("云盘", format!("申请 CPU 实例暂未成功: {e}"));
            }
        }
        if attempt < MAX_CPU_ATTEMPTS {
            tokio::time::sleep(std::time::Duration::from_secs(15)).await;
        }
    }

    let Some((runtime, ssh_sess)) = cpu_established else {
        abort_failed_session(
            &app,
            &state,
            "未能申请到 CPU 实例",
            "请稍后重试或直接启动 GPU 实例",
        )
        .await;
        return;
    };

    let ssh_arc = Arc::new(Mutex::new(ssh_sess));
    {
        let mut sess = state.session.lock().await;
        if let Some(handle) = sess.as_mut() {
            handle.runtime = Some(runtime.clone());
            handle.ssh = Some(Arc::clone(&ssh_arc));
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
            gcs_hmac: gcs_hmac
                .as_ref()
                .map(|(a, s)| (a.as_str(), s.as_str())),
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
        tel.active_endpoint = Some(runtime.endpoint.clone());
    }
    state.emit_telemetry(&app).await;

    let launch_res = {
        let guard = ssh_arc.lock().await;
        guard.exec_command(&script).await
    };
    match launch_res {
        Ok((out, code)) if code != 0 => {
            let detail = format!("下发 CPU 搬运脚本异常 (exit={code}): {}", out.trim());
            state.logger.error("云盘", &detail);
            let _ = colab_api::unassign_runtime(&client, &access_token, &runtime.endpoint).await;
            abort_failed_session(&app, &state, "CPU 搬运启动失败", &detail).await;
            return;
        }
        Err(e) => {
            state.logger.error("云盘", format!("下发 CPU 搬运脚本失败: {e}"));
            let _ = colab_api::unassign_runtime(&client, &access_token, &runtime.endpoint).await;
            abort_failed_session(&app, &state, "CPU 搬运启动失败", &e.to_string()).await;
            return;
        }
        Ok(_) => {}
    }

    state.logger.info(
        "云盘",
        format!("CPU 搬运任务已启动（{}），正在实时监控下载与入盘进度...", model.name),
    );

    let started = Instant::now();
    let mut tick = 0_u64;
    let mut consecutive_ssh_errors = 0_u32;
    let mut last_log_tail = String::new();

    let (stage_ok, stage_msg) = loop {
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        tick += 1;

        // Unified single SSH channel probe (Disk/RAM/Upload progress + CPU stage status & logs)
        let probe_res = {
            let guard = ssh_arc.lock().await;
            guard.exec_command(CPU_TELEMETRY_AND_STATUS_CMD).await
        };
        match probe_res {
            Ok((raw, _)) => {
                consecutive_ssh_errors = 0;
                let parsed = parse_telemetry_output(&raw);
                let elapsed = started.elapsed().as_secs();
                let cost = ((elapsed as f64 / 3600.0) * 0.07 * 100.0).round() / 100.0;
                {
                    let mut tel = state.telemetry.write().await;
                    tel.ram_used_gb = ((parsed.ram_used_mib as f64 / 1024.0) * 10.0).round() / 10.0;
                    tel.ram_total_gb =
                        ((parsed.ram_total_mib as f64 / 1024.0) * 10.0).round() / 10.0;
                    tel.disk_used_gb = parsed.disk_used_gb;
                    tel.disk_total_gb = parsed.disk_total_gb;
                    tel.gcs_upload = parsed.gcs_upload;
                    tel.session_elapsed_secs = elapsed;
                    tel.session_cost_ccu = cost;
                }
                state.emit_telemetry(&app).await;

                if let Some((_, stage_rest)) = raw.split_once("---CPUSTAGE---") {
                    let mut parts = stage_rest.splitn(2, "---LOG---");
                    let status_line = parts.next().unwrap_or("").trim();
                    let log_tail = parts.next().unwrap_or("").trim();
                    if !log_tail.is_empty() && log_tail != last_log_tail {
                        if let Some(latest) =
                            log_tail.lines().last().map(str::trim).filter(|s| !s.is_empty())
                        {
                            state.logger.info("云盘", latest);
                        }
                        last_log_tail = log_tail.to_string();
                    }

                    if status_line == "DONE" {
                        break (true, format!("{} 已通过 CPU 完整存入云盘", model.name));
                    } else if status_line == "ALREADY_CACHED" {
                        break (true, format!("{} 云盘中已存在缓存，无需重复搬运", model.name));
                    } else if status_line.starts_with("FAILED") {
                        break (false, format!("CPU 搬运失败 ({status_line}): {log_tail}"));
                    }
                }
            }
            Err(e) => {
                consecutive_ssh_errors += 1;
                state.logger.warn(
                    "SSH",
                    format!("CPU 搬运探针失败 ({consecutive_ssh_errors}/3): {e}"),
                );
                if consecutive_ssh_errors >= 3 {
                    break (false, format!("CPU 实例 SSH 连续 3 次失联，搬运中断: {e}"));
                }
            }
        }

        if token_refreshed_at.elapsed().as_secs() >= TOKEN_REFRESH_INTERVAL_SECS {
            if let Ok(fresh) = refresh_account_token(&state, &client, &account_id).await {
                access_token = fresh;
                token_refreshed_at = Instant::now();
                sync_session_token(&state, &access_token, token_refreshed_at).await;
            }
        }

        if tick.is_multiple_of(12) {
            let _ = colab_api::send_keep_alive(&client, &access_token, &runtime.endpoint).await;
        }
    };

    // Always tear down SSH and release the CPU VM immediately after staging finishes
    {
        let mut sess = state.session.lock().await;
        if let Some(handle) = sess.as_mut() {
            handle.ssh = None;
            handle.runtime = None;
        }
    }
    if let Ok(ssh_mutex) = Arc::try_unwrap(ssh_arc) {
        ssh_mutex.into_inner().shutdown();
    }

    let mut unassign_res = colab_api::unassign_runtime(&client, &access_token, &runtime.endpoint).await;
    if matches!(unassign_res, Err(ColabError::Unauthorized)) {
        if let Ok(fresh) = refresh_account_token(&state, &client, &account_id).await {
            access_token = fresh;
            token_refreshed_at = Instant::now();
            sync_session_token(&state, &access_token, token_refreshed_at).await;
            unassign_res =
                colab_api::unassign_runtime(&client, &access_token, &runtime.endpoint).await;
        }
    }
    match unassign_res {
        Ok(()) => state.logger.info(
            "云盘",
            format!("CPU 搬运实例 {} 已自动关机释放", runtime.endpoint),
        ),
        Err(e) => state.logger.error(
            "云盘",
            format!("释放 CPU 实例 {} 失败，请在 Colab 网页核验: {e}", runtime.endpoint),
        ),
    }

    // Refresh Drive stats so the newly staged model immediately shows up in Settings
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

    // Seamlessly transition to GPU provisioning & deployment!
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
    run_provision_and_monitor_loop(app, state, account_id, access_token, model).await;
}

async fn run_provision_and_monitor_loop(
    app: AppHandle,
    state: Arc<AppState>,
    account_id: String,
    mut access_token: String,
    model: ModelItem,
) {
    const MAX_POLL_ROUNDS: u32 = 6;
    const MAX_BLIND_BOX_REJECTIONS: u32 = 3;
    const TOKEN_REFRESH_INTERVAL_SECS: u64 = 45 * 60;
    const TELEMETRY_INTERVAL_SECS: u64 = 5;
    const IDLE_KEEPALIVE_CUTOFF_SECS: u64 = 20 * 60;

    let cfg = state.config.read().await.clone();
    let client = match state.http_client(&cfg.proxy).await {
        Ok(c) => c,
        Err(e) => {
            state.logger.error("抢卡", format!("HTTP 客户端初始化失败: {e}"));
            return;
        }
    };

    let candidates = candidate_accelerators(model.kind, &cfg.gpu_policy);
    state.logger.info(
        "抢卡",
        format!(
            "开始为模型 [{}] 申请算力（上限 {MAX_POLL_ROUNDS} 轮，候选队列 {:?}）",
            model.name, candidates
        ),
    );

    let keypair = {
        let existing = state.vault.get_ssh_private_key().ok().flatten();
        match load_or_generate_ed25519(existing.as_deref()) {
            Ok(kp) => {
                if existing.is_none() {
                    let _ = state.vault.set_ssh_private_key(&kp.private_pem);
                }
                kp
            }
            Err(e) => {
                state.logger.error("SSH", format!("生成 Ed25519 密钥失败: {e}"));
                return;
            }
        }
    };

    let mut token_refreshed_at = Instant::now();
    let mut consecutive_503 = 0_u32;
    let mut blind_box_rejections = 0_u32;
    let mut round = 0_u32;
    let mut established: Option<(AssignedRuntime, ActiveSshSession, String, u64)> = None;

    while established.is_none() {
        if round >= MAX_POLL_ROUNDS {
            let msg = format!(
                "已连续尝试 {MAX_POLL_ROUNDS} 轮仍未分配到目标显卡，已自动停止轮询（避免触发 Google 风控），请稍后手动重试"
            );
            state.logger.warn("合规", &msg);
            abort_failed_session(&app, &state, "轮询已自动停止", &msg).await;
            return;
        }
        round += 1;

        if token_refreshed_at.elapsed().as_secs() >= TOKEN_REFRESH_INTERVAL_SECS {
            if let Ok(fresh) = refresh_account_token(&state, &client, &account_id).await {
                access_token = fresh;
                token_refreshed_at = Instant::now();
                sync_session_token(&state, &access_token, token_refreshed_at).await;
            }
        }

        for (idx, acc) in candidates.iter().enumerate() {
            if idx > 0 {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            }
            state
                .logger
                .info("抢卡", format!("第 {round}/{MAX_POLL_ROUNDS} 轮尝试申请 {acc} 实例..."));
            match colab_api::assign_runtime(&client, &access_token, acc).await {
                Ok(rt) => {
                    consecutive_503 = 0;
                    state.logger.info(
                        "SSH",
                        format!("已分配实例 {} ({})，正在建立纯 Rust 原生 SSH 隧道...", rt.endpoint, rt.accelerator),
                    );
                    {
                        let mut tel = state.telemetry.write().await;
                        tel.phase = SessionPhase::ConnectingSsh;
                        tel.status_title = "建立原生 SSH 隧道...".to_string();
                        tel.status_subtitle = format!("正在连接 {} 并校验显卡显存", rt.endpoint);
                        tel.active_endpoint = Some(rt.endpoint.clone());
                    }
                    state.emit_telemetry(&app).await;

                    match ActiveSshSession::connect_over_colab_ws(
                        &rt.ssh_ws_url,
                        &access_token,
                        &rt.proxy_token,
                        "root",
                        Arc::clone(&keypair.private_key),
                        &cfg.proxy,
                    )
                    .await
                    {
                        Ok(ssh_sess) => {
                            // Anti-blind-box GPU verification via nvidia-smi
                            let probe = ssh_sess
                                .exec_command(TELEMETRY_PROBE_CMD)
                                .await
                                .map(|(out, _)| parse_telemetry_output(&out));
                            match probe {
                                Ok(parsed) => {
                                    if let Err(reason) = is_gpu_accepted(
                                        model.kind,
                                        &cfg.gpu_policy,
                                        &parsed.gpu_name,
                                        parsed.vram_total_mib,
                                    ) {
                                        blind_box_rejections += 1;
                                        state.logger.warn("抢卡", &reason);
                                        ssh_sess.shutdown();
                                        let _ = colab_api::unassign_runtime(
                                            &client,
                                            &access_token,
                                            &rt.endpoint,
                                        )
                                        .await;
                                        if blind_box_rejections >= MAX_BLIND_BOX_REJECTIONS {
                                            let msg = format!(
                                                "连续拒收盲盒小卡达上限（{MAX_BLIND_BOX_REJECTIONS} 次），已自动停止以避免高频申卡/退卡触发 Colab 限制"
                                            );
                                            state.logger.warn("合规", &msg);
                                            abort_failed_session(&app, &state, "已停止申卡（防风控）", &msg)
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
                                    established = Some((
                                        rt,
                                        ssh_sess,
                                        parsed.gpu_name,
                                        parsed.vram_total_mib,
                                    ));
                                    break;
                                }
                                Err(e) => {
                                    state.logger.warn("SSH", format!("验卡探针失败: {e}"));
                                    ssh_sess.shutdown();
                                    let _ = colab_api::unassign_runtime(
                                        &client,
                                        &access_token,
                                        &rt.endpoint,
                                    )
                                    .await;
                                }
                            }
                        }
                        Err(e) => {
                            state
                                .logger
                                .warn("SSH", format!("原生 SSH 握手失败，释放实例后重试: {e}"));
                            let _ = colab_api::unassign_runtime(
                                &client,
                                &access_token,
                                &rt.endpoint,
                            )
                            .await;
                        }
                    }
                }
                Err(ColabError::Backoff { status, .. }) => {
                    consecutive_503 += 1;
                    state.logger.warn(
                        "合规",
                        format!(
                            "触发 Google 限流/缺卡 (HTTP {status})，立即终止本轮其余候选并执行指数退避"
                        ),
                    );
                    break;
                }
                Err(ColabError::Unauthorized) => {
                    state
                        .logger
                        .warn("账号", "Colab 令牌已过期 (HTTP 401)，正在尝试刷新令牌...");
                    match refresh_account_token(&state, &client, &account_id).await {
                        Ok(fresh) => {
                            access_token = fresh;
                            token_refreshed_at = Instant::now();
                            sync_session_token(&state, &access_token, token_refreshed_at).await;
                            break;
                        }
                        Err(err) => {
                            let msg = format!("刷新 Google 账号令牌失败，请重新授权登录: {err}");
                            state.logger.error("账号", &msg);
                            abort_failed_session(&app, &state, "账号授权已失效", &msg).await;
                            return;
                        }
                    }
                }
                Err(e) => {
                    state
                        .logger
                        .warn("抢卡", format!("申请 {acc} 暂未成功: {e}"));
                }
            }
        }

        if established.is_none() && round < MAX_POLL_ROUNDS {
            let delay = next_poll_delay_secs(cfg.gpu_policy.poll_interval_secs, consecutive_503);
            state
                .logger
                .info("抢卡", format!("本轮未命中目标大卡，温和等待 {delay} 秒后继续巡逻..."));
            tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
        }
    }

    let Some((runtime, mut ssh_sess, gpu_name, vram_mib)) = established else {
        return;
    };

    // CRITICAL P0: Register runtime IMMEDIATELY before long download/deploy so clicking Stop ALWAYS unassigns the GPU!
    let burn_rate = default_burn_rate_for_gpu(&gpu_name);
    {
        let mut sess = state.session.lock().await;
        if let Some(handle) = sess.as_mut() {
            handle.runtime = Some(runtime.clone());
            handle.burn_rate_per_hour = burn_rate;
            handle.started_at = Instant::now();
        }
    }

    // Deploy remote inference engine (llama-server or ComfyUI)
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
            gcs_hmac: gcs_hmac
                .as_ref()
                .map(|(a, s)| (a.as_str(), s.as_str())),
            gdrive_auth: gdrive_auth.as_ref().map(OwnedGdriveAuth::as_borrowed),
        };
        match model.kind {
            ModelKind::Llm => build_llm_bootstrap_script(&params),
            ModelKind::Image | ModelKind::Video => build_comfy_bootstrap_script(&params),
        }
    };

    state.logger.info("远端部署", "正在通过原生 SSH 下发模型启动脚本...");
    let deploy_err: Option<String> = match ssh_sess.exec_command(&script).await {
        Ok((out, code)) => {
            if !out.trim().is_empty() {
                for line in out.lines().rev().take(6) {
                    if code == 0 {
                        state.logger.info("远端部署", line.trim());
                    } else {
                        state.logger.error("远端部署", line.trim());
                    }
                }
            }
            if code == 0 {
                state
                    .logger
                    .info("远端部署", "远端安装、配置与健康检查全部通过 (exit=0)");
                None
            } else {
                let tail = out
                    .lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("请查看日志详情")
                    .trim();
                Some(format!("远端引导失败 (exit={code}): {tail}"))
            }
        }
        Err(e) => Some(format!("执行远端引导脚本失败: {e}")),
    };

    if let Some(err_msg) = deploy_err {
        state.logger.error("远端部署", &err_msg);
        ssh_sess.shutdown();
        let mut unassign_res =
            colab_api::unassign_runtime(&client, &access_token, &runtime.endpoint).await;
        if matches!(unassign_res, Err(ColabError::Unauthorized)) {
            if let Ok(fresh) = refresh_account_token(&state, &client, &account_id).await {
                access_token = fresh;
                unassign_res =
                    colab_api::unassign_runtime(&client, &access_token, &runtime.endpoint).await;
            }
        }
        match unassign_res {
            Ok(()) => state.logger.info(
                "抢卡",
                format!("部署失败，已自动释放显卡实例 {}（止损停扣点）", runtime.endpoint),
            ),
            Err(e) => state.logger.error(
                "抢卡",
                format!("部署失败且释放实例 {} 异常，请立即去 Colab 网页停机: {e}", runtime.endpoint),
            ),
        }
        abort_failed_session(&app, &state, "远端部署失败（已自动关机）", &err_msg).await;
        return;
    }

    // Start local TCP port forward into the fixed gateway / ComfyUI port
    let (remote_port, bind_port) = match model.kind {
        ModelKind::Llm => (8080_u32, 0_u16),
        ModelKind::Image | ModelKind::Video => (8188_u32, 18488_u16),
    };
    match ssh_sess
        .start_local_forward(bind_port, "127.0.0.1".to_string(), remote_port)
        .await
    {
        Ok(local_port) => {
            if model.kind == ModelKind::Llm {
                state
                    .gateway
                    .set_upstream(Some(format!("http://127.0.0.1:{local_port}")), Some(model.id.clone()));
                state.logger.info(
                    "网关",
                    format!(
                        "隧道已接通：127.0.0.1:{} -> 原生 SSH -> 远端 8080，固定地址 http://127.0.0.1:{}/v1 已就绪",
                        local_port, cfg.local_gateway_port
                    ),
                );
            } else {
                state.logger.info(
                    "网关",
                    format!("ComfyUI 已通过原生 SSH 映射到本地 http://127.0.0.1:{local_port}"),
                );
            }
        }
        Err(e) => {
            state.logger.error("SSH", format!("本地端口转发失败: {e}"));
        }
    }

    let ssh_arc = Arc::new(Mutex::new(ssh_sess));
    {
        let mut sess = state.session.lock().await;
        if let Some(handle) = sess.as_mut() {
            handle.ssh = Some(Arc::clone(&ssh_arc));
        }
    }

    // Mark Online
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
    let _ = sync_single_account(&state, &account_id, Some(access_token.clone()), true).await;
    state.emit_config(&app).await;

    // Continuous 5-second telemetry + activity-gated keep-alive & automatic OAuth token refresh loop
    let started = Instant::now();
    let online_started_epoch = now_epoch_secs();
    state.gateway.touch_activity();
    let mut tick = 0_u64;
    let mut consecutive_ssh_errors = 0_u32;
    let mut idle_notice_logged = false;
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(TELEMETRY_INTERVAL_SECS)).await;
        tick += 1;

        let probe_res = {
            let guard = ssh_arc.lock().await;
            guard.exec_command(TELEMETRY_PROBE_CMD).await
        };

        match probe_res {
            Ok((raw, _)) => {
                consecutive_ssh_errors = 0;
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
                consecutive_ssh_errors += 1;
                state.logger.warn(
                    "SSH",
                    format!("在线遥测探针失败 ({consecutive_ssh_errors}/3): {e}"),
                );
                if consecutive_ssh_errors >= 3 {
                    let msg = "SSH 隧道连续 3 次探测失败，云端实例可能已断线或被回收，请核验 Colab 状态";
                    state.logger.error("SSH", msg);
                    state.gateway.set_upstream(None, None);
                    abort_failed_session(&app, &state, "SSH 连接已断开", msg).await;
                    return;
                }
            }
        }

        // Proactively refresh Colab OAuth access_token every 45 minutes so keep-alive and shutdown unassign never fail with 401
        if token_refreshed_at.elapsed().as_secs() >= TOKEN_REFRESH_INTERVAL_SECS {
            match refresh_account_token(&state, &client, &account_id).await {
                Ok(fresh) => {
                    access_token = fresh;
                    token_refreshed_at = Instant::now();
                    sync_session_token(&state, &access_token, token_refreshed_at).await;
                }
                Err(e) => {
                    state
                        .logger
                        .warn("账号", format!("定时刷新 Colab 访问令牌失败: {e}"));
                }
            }
        }

        // Send Colab keep-alive every 60 seconds (12 * 5s) ONLY while user has recent real activity (<= 20 min idle)
        if tick.is_multiple_of(12) {
            let gw_last = state.gateway.last_activity_epoch_secs();
            let fwd_last = {
                let guard = ssh_arc.lock().await;
                guard.last_forward_activity_epoch_secs()
            };
            let last_active = gw_last.max(fwd_last).max(online_started_epoch);
            let idle_secs = now_epoch_secs().saturating_sub(last_active);
            if idle_secs <= IDLE_KEEPALIVE_CUTOFF_SECS {
                idle_notice_logged = false;
                if let Err(ColabError::Unauthorized) =
                    colab_api::send_keep_alive(&client, &access_token, &runtime.endpoint).await
                {
                    if let Ok(fresh) = refresh_account_token(&state, &client, &account_id).await {
                        access_token = fresh;
                        token_refreshed_at = Instant::now();
                        sync_session_token(&state, &access_token, token_refreshed_at).await;
                    }
                }
            } else if !idle_notice_logged {
                idle_notice_logged = true;
                state.logger.warn(
                    "合规",
                    "检测到连续空闲超过 20 分钟，已停止发送自动 keep-alive，以遵守 Colab 空闲回收策略并避免空转扣点",
                );
            }
        }
    }
}

async fn sync_session_token(
    state: &Arc<AppState>,
    access_token: &str,
    refreshed_at: Instant,
) {
    let mut sess = state.session.lock().await;
    if let Some(handle) = sess.as_mut() {
        handle.access_token = access_token.to_string();
        handle.token_refreshed_at = refreshed_at;
    }
}

async fn abort_failed_session(
    app: &AppHandle,
    state: &Arc<AppState>,
    title: &str,
    subtitle: &str,
) {
    {
        let mut sess = state.session.lock().await;
        sess.take();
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

#[tauri::command]
async fn hot_restart_session(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<String, String> {
    let ssh_arc = {
        let sess = state.session.lock().await;
        sess.as_ref()
            .and_then(|s| s.ssh.clone())
            .ok_or_else(|| "当前没有在线的原生 SSH 会话，无法热重启".to_string())?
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
            gcs_hmac: gcs_hmac
                .as_ref()
                .map(|(a, s)| (a.as_str(), s.as_str())),
            gdrive_auth: gdrive_auth.as_ref().map(OwnedGdriveAuth::as_borrowed),
        };
        match model.kind {
            ModelKind::Llm => build_llm_bootstrap_script(&params),
            ModelKind::Image | ModelKind::Video => build_comfy_bootstrap_script(&params),
        }
    };

    state
        .logger
        .info("远端部署", format!("保留当前 GPU 显卡，正在热重启并加载 [{}]...", model.name));
    let mut guard = ssh_arc.lock().await;
    let (out, code) = guard
        .exec_command(&script)
        .await
        .map_err(|e| format!("热重启失败: {e}"))?;
    if code != 0 {
        let tail = out
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("请查看日志")
            .trim();
        let err = format!("热重启引导失败 (exit={code}): {tail}");
        state.logger.error("远端部署", &err);
        return Err(err);
    }

    // Ensure local port forward & gateway upstream match the new model's kind (handles LLM <-> ComfyUI switch)
    match model.kind {
        ModelKind::Llm => {
            let local_port = guard
                .start_local_forward(0, "127.0.0.1".to_string(), 8080)
                .await
                .map_err(|e| format!("热重启建立 LLM 转发失败: {e}"))?;
            state.gateway.set_upstream(
                Some(format!("http://127.0.0.1:{local_port}")),
                Some(model.id.clone()),
            );
        }
        ModelKind::Image | ModelKind::Video => {
            state.gateway.set_upstream(None, Some(model.id.clone()));
            if let Err(e) = guard
                .start_local_forward(18488, "127.0.0.1".to_string(), 8188)
                .await
            {
                // Port 18488 may already be bound by our own session's existing ComfyUI forward
                state
                    .logger
                    .info("网关", format!("ComfyUI 本地转发复用或提示: {e}"));
            }
        }
    }
    drop(guard);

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

    state.logger.info("远端部署", "热重启完成，永久固定连接继续可用");
    state.emit_telemetry(&app).await;
    Ok("热重启完成".to_string())
}

async fn teardown_local_session(app: &AppHandle, state: &Arc<AppState>) {
    let taken = {
        let mut sess = state.session.lock().await;
        sess.take()
    };
    state.gateway.set_upstream(None, None);

    if let Some(handle) = taken {
        if let Some(worker) = handle.worker_task {
            worker.abort();
        }
        // Flush pending ComfyUI outputs & workflows to Google Drive before destroying the VM
        if let Some(ssh_arc) = handle.ssh.as_ref() {
            let flush = tokio::time::timeout(std::time::Duration::from_secs(25), async {
                let guard = ssh_arc.lock().await;
                guard.exec_command(FLUSH_SYNC_CMD).await
            })
            .await;
            if matches!(flush, Ok(Ok((ref out, _))) if out.contains("SYNC_FLUSH_OK")) {
                state.logger.info(
                    "云盘",
                    "关机前已将 ComfyUI 作品与工作流同步至 Google Drive，并已擦除远端临时凭证",
                );
            } else if matches!(flush, Ok(Ok((ref out, _))) if out.contains("SYNC_FLUSH_FAILED")) {
                state.logger.warn(
                    "云盘",
                    "关机前强制同步作品未完全成功（远端临时凭证已擦除），请在网盘核对最新作品",
                );
            }
        }
        let mut shutdown_token = handle.access_token;
        if let Some(rt) = handle.runtime {
            let proxy = state.config.read().await.proxy.clone();
            if let Ok(client) = state.http_client(&proxy).await {
                if handle.token_refreshed_at.elapsed().as_secs() >= 45 * 60 {
                    if let Ok(fresh) =
                        refresh_account_token(state, &client, &handle.account_id).await
                    {
                        shutdown_token = fresh;
                    }
                }
                let mut res =
                    colab_api::unassign_runtime(&client, &shutdown_token, &rt.endpoint).await;
                if matches!(res, Err(ColabError::Unauthorized)) {
                    if let Ok(fresh) =
                        refresh_account_token(state, &client, &handle.account_id).await
                    {
                        shutdown_token = fresh;
                        res = colab_api::unassign_runtime(&client, &shutdown_token, &rt.endpoint)
                            .await;
                    }
                }
                match res {
                    Ok(()) => {
                        state.logger.info(
                            "抢卡",
                            format!("已发送关机释放指令：{}（停止扣点）", rt.endpoint),
                        );
                    }
                    Err(e) => {
                        state.logger.error(
                            "抢卡",
                            format!(
                                "释放实例 {} 失败，请立即在 Colab 网页确认停机以免继续扣点: {e}",
                                rt.endpoint
                            ),
                        );
                    }
                }
            }
        }
        if let Some(ssh_arc) = handle.ssh {
            if let Ok(ssh_mutex) = Arc::try_unwrap(ssh_arc) {
                ssh_mutex.into_inner().shutdown();
            }
        }
        let _ = sync_single_account(state, &handle.account_id, Some(shutdown_token), true).await;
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

#[tauri::command]
async fn stop_session(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<String, String> {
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
    let path = integrations::sync_workbuddy_config(custom, &conn.base_url, &conn.api_key, &conn.model_id)
        .map_err(|e| e.to_string())?;
    let msg = format!("已同步 WorkBuddy 配置：{}", path.display());
    state.logger.info("联动", &msg);
    Ok(msg)
}

#[tauri::command]
async fn open_external_url(app: AppHandle, url: String) -> Result<(), String> {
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
    let logger = Arc::new(AppLogger::new());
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
                        gw_logger.error(
                            "网关",
                            format!("本地固定端口 {gateway_port} 监听失败: {e}"),
                        );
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
                        app.exit(0);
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
            add_google_account_oauth,
            import_account_refresh_token,
            refresh_all_accounts,
            switch_active_account,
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
