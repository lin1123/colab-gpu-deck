use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelKind {
    Llm,
    Image,
    Video,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelItem {
    pub id: String,
    pub name: String,
    pub kind: ModelKind,
    pub hf_repo: String,
    pub est_size_gb: f64,
    pub gpu_badge: String,
    pub builtin: bool,
    pub uncensored: bool,
    pub selected_quant: Option<String>,
    pub gguf_file: Option<String>,
    pub mmproj_file: Option<String>,
    pub param_label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountAssignment {
    pub endpoint: String,
    pub accelerator: String,
    pub burn_rate_per_hour: f64,
    pub started_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountRecord {
    pub id: String,
    pub email: String,
    pub is_active: bool,
    pub balance_ccu: f64,
    pub burn_rate_per_hour: f64,
    pub active_machines: u32,
    pub assignments: Vec<AccountAssignment>,
    pub last_synced_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuPolicyConfig {
    /// e.g. "auto_flagship" (G4 -> A100 -> H100), "G4", "A100", "H100"
    pub coding_video_strategy: String,
    /// e.g. "L4"
    pub image_strategy: String,
    /// Reject 24GB L4 and 40GB A100 blind-box assignments for coding/video
    pub reject_40gb_a100: bool,
    pub poll_interval_secs: u64,
}

impl Default for GpuPolicyConfig {
    fn default() -> Self {
        Self {
            coding_video_strategy: "auto_flagship".to_string(),
            image_strategy: "L4".to_string(),
            reject_40gb_a100: true,
            poll_interval_secs: 90,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LlmParamsConfig {
    /// "auto_highest" or explicit quant e.g. "Q8_0", "Q6_K", "Q4_K_M"
    pub quant_mode: String,
    /// e.g. 524288 (512K)
    pub context_size: u32,
    pub enable_vision: bool,
}

impl Default for LlmParamsConfig {
    fn default() -> Self {
        Self {
            quant_mode: "auto_highest".to_string(),
            context_size: 524_288,
            enable_vision: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GcsConfig {
    pub bucket: String,
    pub endpoint: String,
    pub region: String,
    pub enable_cache: bool,
    pub cached_count: u32,
    pub cached_size_gb: f64,
    pub hmac_configured: bool,
}

impl Default for GcsConfig {
    fn default() -> Self {
        Self {
            bucket: String::new(),
            endpoint: "https://storage.googleapis.com".to_string(),
            region: "auto".to_string(),
            enable_cache: true,
            cached_count: 0,
            cached_size_gb: 0.0,
            hmac_configured: false,
        }
    }
}

fn default_gdrive_scope_mode() -> String {
    "drive_file".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoogleDriveConfig {
    pub account_email: String,
    pub root_folder: String,
    /// "drive_file" (least-privilege drive.file) or "drive_full" (full drive, reads manually uploaded weights)
    #[serde(default = "default_gdrive_scope_mode")]
    pub scope_mode: String,
    pub enable_cache: bool,
    pub sync_comfy_outputs: bool,
    pub cached_count: u32,
    pub cached_size_gb: f64,
    pub drive_total_gb: f64,
    pub drive_used_gb: f64,
    #[serde(default)]
    pub outputs_folder_id: Option<String>,
    pub token_configured: bool,
}

impl Default for GoogleDriveConfig {
    fn default() -> Self {
        Self {
            account_email: String::new(),
            root_folder: "ColabGPUDeck".to_string(),
            scope_mode: default_gdrive_scope_mode(),
            enable_cache: true,
            sync_comfy_outputs: true,
            cached_count: 0,
            cached_size_gb: 0.0,
            drive_total_gb: 0.0,
            drive_used_gb: 0.0,
            outputs_folder_id: None,
            token_configured: false,
        }
    }
}

fn default_storage_backend() -> String {
    "gdrive".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyConfig {
    /// "system", "manual", or "direct"
    pub mode: String,
    pub url: String,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            mode: "system".to_string(),
            url: String::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthClientConfig {
    pub client_id: String,
    pub client_secret: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    pub accounts: Vec<AccountRecord>,
    pub models: Vec<ModelItem>,
    pub selected_mode: ModelKind,
    pub selected_model_id: String,
    pub gpu_policy: GpuPolicyConfig,
    pub llm_params: LlmParamsConfig,
    /// "gdrive" (Google Drive via rclone) or "gcs" (GCS HMAC via s5cmd)
    #[serde(default = "default_storage_backend")]
    pub storage_backend: String,
    pub gcs: GcsConfig,
    #[serde(default)]
    pub gdrive: GoogleDriveConfig,
    pub proxy: ProxyConfig,
    pub oauth: OAuthClientConfig,
    pub hf_token_configured: bool,
    pub local_gateway_port: u16,
    pub workbuddy_config_path: String,
    /// "russh" (built-in pure Rust) or "openssh" (fallback)
    pub ssh_engine: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        let builtin_models = default_builtin_models();
        let default_selected = builtin_models[0].id.clone();
        Self {
            accounts: Vec::new(),
            models: builtin_models,
            selected_mode: ModelKind::Llm,
            selected_model_id: default_selected,
            gpu_policy: GpuPolicyConfig::default(),
            llm_params: LlmParamsConfig::default(),
            storage_backend: default_storage_backend(),
            gcs: GcsConfig::default(),
            gdrive: GoogleDriveConfig::default(),
            proxy: ProxyConfig::default(),
            oauth: OAuthClientConfig::default(),
            hf_token_configured: false,
            local_gateway_port: 18400,
            workbuddy_config_path: String::new(),
            ssh_engine: "russh".to_string(),
        }
    }
}

pub fn default_builtin_models() -> Vec<ModelItem> {
    vec![
        ModelItem {
            id: "qwen4-35b-a3b-uncensored".to_string(),
            name: "Qwen4-35B-A3B 无审查".to_string(),
            kind: ModelKind::Llm,
            hf_repo: "mradermacher/Qwen4-35B-A3B-Uncensored-GGUF".to_string(),
            est_size_gb: 51.0,
            gpu_badge: "自动显卡".to_string(),
            builtin: true,
            uncensored: true,
            selected_quant: Some("Q8_0".to_string()),
            gguf_file: Some("Qwen4-35B-A3B-Uncensored.Q8_0.gguf".to_string()),
            mmproj_file: Some("mmproj-model-f16.gguf".to_string()),
            param_label: Some("35B-A3B".to_string()),
        },
        ModelItem {
            id: "qwen-image-2.1-uncensored".to_string(),
            name: "Qwen-Image-2.1 无审查画图".to_string(),
            kind: ModelKind::Image,
            hf_repo: "Comfy-Org/Qwen-Image-2.1".to_string(),
            est_size_gb: 26.0,
            gpu_badge: "L4".to_string(),
            builtin: true,
            uncensored: true,
            selected_quant: None,
            gguf_file: None,
            mmproj_file: None,
            param_label: None,
        },
        ModelItem {
            id: "minimax-h3-video".to_string(),
            name: "MiniMax-H3 音画视频".to_string(),
            kind: ModelKind::Video,
            hf_repo: "Comfy-Org/MiniMax-H3".to_string(),
            est_size_gb: 46.0,
            gpu_badge: "FLAGSHIP".to_string(),
            builtin: true,
            uncensored: false,
            selected_quant: None,
            gguf_file: None,
            mmproj_file: None,
            param_label: None,
        },
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GcsUploadProgress {
    pub active: bool,
    pub file_index: u32,
    pub file_total: u32,
    pub filename: String,
    pub percent: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputSyncStatus {
    pub synced_count: u32,
    pub latest_file: String,
    pub last_sync_time: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionPhase {
    Offline,
    PollingGpu,
    ConnectingSsh,
    DeployingModel,
    Online,
    Stopping,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeTelemetry {
    pub phase: SessionPhase,
    pub status_title: String,
    pub status_subtitle: String,
    pub channel_badge: String,
    pub gpu_name: String,
    pub gpu_util_pct: u32,
    pub temp_c: u32,
    pub power_w: u32,
    pub vram_used_gb: f64,
    pub vram_total_gb: f64,
    pub ram_used_gb: f64,
    pub ram_total_gb: f64,
    pub disk_used_gb: f64,
    pub disk_total_gb: f64,
    pub model_spec: String,
    pub ctx_active_label: String,
    pub ctx_max_label: String,
    pub latency_ms: Option<u64>,
    pub tokens_per_sec: Option<f64>,
    pub account_balance_ccu: f64,
    pub remaining_hours: f64,
    pub burn_rate_per_hour: f64,
    pub session_elapsed_secs: u64,
    pub session_cost_ccu: f64,
    pub param_label: String,
    pub supports_tools: bool,
    pub supports_vision: bool,
    pub thinking_levels: String,
    pub last_prompt_tokens: Option<u64>,
    pub gcs_upload: Option<GcsUploadProgress>,
    #[serde(default)]
    pub output_sync: Option<OutputSyncStatus>,
    pub active_endpoint: Option<String>,
    pub comfy_url: Option<String>,
}

impl Default for RuntimeTelemetry {
    fn default() -> Self {
        Self {
            phase: SessionPhase::Offline,
            status_title: "待机中（未扣点）".to_string(),
            status_subtitle: "选择模型后点击一键抢卡启动".to_string(),
            channel_badge: "原生 SSH".to_string(),
            gpu_name: "未分配 GPU".to_string(),
            gpu_util_pct: 0,
            temp_c: 0,
            power_w: 0,
            vram_used_gb: 0.0,
            vram_total_gb: 0.0,
            ram_used_gb: 0.0,
            ram_total_gb: 0.0,
            disk_used_gb: 0.0,
            disk_total_gb: 0.0,
            model_spec: "--".to_string(),
            ctx_active_label: "512K".to_string(),
            ctx_max_label: "1M".to_string(),
            latency_ms: None,
            tokens_per_sec: None,
            account_balance_ccu: 0.0,
            remaining_hours: 0.0,
            burn_rate_per_hour: 0.0,
            session_elapsed_secs: 0,
            session_cost_ccu: 0.0,
            param_label: "--".to_string(),
            supports_tools: true,
            supports_vision: true,
            thinking_levels: "low/high/xhigh".to_string(),
            last_prompt_tokens: None,
            gcs_upload: None,
            output_sync: None,
            active_endpoint: None,
            comfy_url: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionInfo {
    pub base_url: String,
    pub model_id: String,
    pub api_key: String,
    pub comfy_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEntry {
    pub timestamp: String,
    pub level: String,
    pub module: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeedTestResult {
    pub ok: bool,
    pub latency_ms: u64,
    pub tokens_per_sec: Option<f64>,
    pub prompt_tokens: Option<u64>,
    pub message: String,
}
