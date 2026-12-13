use crate::core::models::{AccountAssignment, GpuPolicyConfig, ModelKind, ProxyConfig};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::Utc;
use rand::Rng;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::Duration;
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

pub const COLAB_PA_BASE: &str = "https://colab.pa.googleapis.com";
pub const COLAB_TUN_BASE: &str = "https://colab.research.google.com/tun/m";
pub const GOOGLE_TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";
pub const GOOGLE_AUTH_ENDPOINT: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const GOOGLE_USERINFO_ENDPOINT: &str = "https://www.googleapis.com/oauth2/v3/userinfo";

#[derive(Debug, Error)]
pub enum ColabError {
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("Rate limited or unavailable (HTTP {status}): {body}")]
    Backoff { status: u16, body: String },
    #[error("Unauthorized (HTTP 401): token expired or missing scopes")]
    Unauthorized,
    #[error("OAuth error: {0}")]
    OAuth(String),
    #[error("API parse error: {0}")]
    Parse(String),
    #[error("Proxy configuration error: {0}")]
    Proxy(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColabUserInfo {
    pub balance_ccu: f64,
    pub burn_rate_map: std::collections::HashMap<String, f64>,
    pub eligible_gpus: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssignedRuntime {
    pub endpoint: String,
    pub accelerator: String,
    pub proxy_url: String,
    pub proxy_token: String,
    pub ssh_ws_url: String,
}

#[derive(Debug, Clone)]
pub struct OAuthTokenBundle {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub email: String,
}

pub fn build_http_client(proxy: &ProxyConfig) -> Result<Client, ColabError> {
    let mut builder = Client::builder()
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(10))
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_keepalive(Duration::from_secs(30))
        .user_agent("ColabGPUDeck/0.1.1");

    match proxy.mode.as_str() {
        "manual" if !proxy.url.trim().is_empty() => {
            let p = reqwest::Proxy::all(proxy.url.trim())
                .map_err(|e| ColabError::Proxy(e.to_string()))?;
            builder = builder.proxy(p);
        }
        "direct" => {
            builder = builder.no_proxy();
        }
        _ => {
            // "system": reqwest automatically picks up HTTP_PROXY/HTTPS_PROXY/system settings
        }
    }

    Ok(builder.build()?)
}

/// Strips Colab's anti-XSSI prefix `)]}'\n` if present.
pub fn strip_xssi_prefix(raw: &str) -> &str {
    let trimmed = raw.trim_start();
    if let Some(rest) = trimmed.strip_prefix(")]}'") {
        rest.trim_start()
    } else {
        trimmed
    }
}

/// Ordered candidate accelerators according to the strict card-splitting strategy.
pub fn candidate_accelerators(kind: ModelKind, policy: &GpuPolicyConfig) -> Vec<String> {
    match kind {
        ModelKind::Image => match policy.image_strategy.as_str() {
            "A100" => vec!["A100".to_string()],
            "H100" => vec!["H100".to_string()],
            _ => vec!["L4".to_string()],
        },
        ModelKind::Llm | ModelKind::Video => match policy.coding_video_strategy.as_str() {
            "G4" => vec!["G4".to_string()],
            "A100" => vec!["A100".to_string()],
            "H100" => vec!["H100".to_string()],
            _ => vec!["G4".to_string(), "A100".to_string(), "H100".to_string()],
        },
    }
}

/// Anti-blind-box verification: rejects 24GB L4 and 40GB A100 when flagship 80GB/96GB is required.
pub fn is_gpu_accepted(
    kind: ModelKind,
    policy: &GpuPolicyConfig,
    gpu_name: &str,
    vram_total_mib: u64,
) -> Result<(), String> {
    let vram_gb = vram_total_mib as f64 / 1024.0;
    match kind {
        ModelKind::Image => {
            if vram_gb < 20.0 {
                return Err(format!(
                    "画图模式显存不足：{gpu_name} ({vram_gb:.1}GB < 20GB)"
                ));
            }
            Ok(())
        }
        ModelKind::Llm | ModelKind::Video => {
            if policy.reject_40gb_a100 && vram_gb < 75.0 {
                return Err(format!(
                    "命中盲盒小卡 {gpu_name} ({vram_gb:.1}GB)，已按策略拒收（仅保留 80GB/96GB 大卡）"
                ));
            }
            Ok(())
        }
    }
}

/// Gentle polling delay with random jitter around base_secs (minimum 60s floor)
/// plus exponential backoff on 503/429 errors.
pub fn next_poll_delay_secs(base_secs: u64, consecutive_503: u32) -> u64 {
    let base = base_secs.max(60);
    if consecutive_503 > 0 {
        let shift = consecutive_503.min(4);
        return (base * (1_u64 << shift)).min(1800);
    }
    let spread = (base / 6).max(5);
    let low = base.saturating_sub(spread);
    let high = base + spread;
    rand::thread_rng().gen_range(low..=high)
}

pub fn default_burn_rate_for_gpu(accelerator: &str) -> f64 {
    let upper = accelerator.to_uppercase();
    if upper.contains("H100") {
        15.0
    } else if upper.contains("G4") || upper.contains("PRO 6000") {
        14.2
    } else if upper.contains("A100") {
        13.1
    } else if upper.contains("L4") {
        1.54
    } else if upper.contains("T4") {
        1.17
    } else if upper.contains("CPU") {
        0.07
    } else {
        5.0
    }
}

pub async fn refresh_access_token(
    client: &Client,
    client_id: &str,
    client_secret: &str,
    refresh_token: &str,
) -> Result<String, ColabError> {
    if client_id.trim().is_empty() {
        return Err(ColabError::OAuth(
            "请先在「配置」或「添加账号」中填写 Google OAuth Client ID".to_string(),
        ));
    }
    let mut form = vec![
        ("client_id", client_id),
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
    ];
    if !client_secret.trim().is_empty() {
        form.push(("client_secret", client_secret));
    }

    let resp = client
        .post(GOOGLE_TOKEN_ENDPOINT)
        .form(&form)
        .send()
        .await?;
    let status = resp.status().as_u16();
    let body = resp.text().await?;
    if status != 200 {
        return Err(ColabError::OAuth(format!(
            "刷新 Token 失败 (HTTP {status}): {body}"
        )));
    }
    let val: serde_json::Value =
        serde_json::from_str(&body).map_err(|e| ColabError::Parse(e.to_string()))?;
    val.get("access_token")
        .and_then(|v| v.as_str())
        .map(ToString::to_string)
        .ok_or_else(|| ColabError::Parse("响应中缺少 access_token".to_string()))
}

pub async fn fetch_google_email(client: &Client, access_token: &str) -> Result<String, ColabError> {
    let resp = client
        .get(GOOGLE_USERINFO_ENDPOINT)
        .bearer_auth(access_token)
        .send()
        .await?;
    if resp.status().as_u16() == 401 {
        return Err(ColabError::Unauthorized);
    }
    let body = resp.text().await?;
    let val: serde_json::Value =
        serde_json::from_str(&body).map_err(|e| ColabError::Parse(e.to_string()))?;
    val.get("email")
        .and_then(|v| v.as_str())
        .map(ToString::to_string)
        .ok_or_else(|| ColabError::Parse("未能读取 Google 账号邮箱".to_string()))
}

/// Runs a local PKCE OAuth2 loopback flow for Google Colab scopes.
pub async fn run_oauth_pkce_flow<F>(
    client: &Client,
    client_id: &str,
    client_secret: &str,
    open_browser: F,
) -> Result<OAuthTokenBundle, ColabError>
where
    F: FnOnce(&str) -> Result<(), String>,
{
    run_oauth_pkce_flow_with_scopes(
        client,
        client_id,
        client_secret,
        "openid email profile https://www.googleapis.com/auth/colaboratory",
        open_browser,
    )
    .await
}

/// Runs a local PKCE OAuth2 loopback flow in the user's browser with custom scopes and returns tokens + email.
pub async fn run_oauth_pkce_flow_with_scopes<F>(
    client: &Client,
    client_id: &str,
    client_secret: &str,
    scopes: &str,
    open_browser: F,
) -> Result<OAuthTokenBundle, ColabError>
where
    F: FnOnce(&str) -> Result<(), String>,
{
    if client_id.trim().is_empty() {
        return Err(ColabError::OAuth(
            "未配置 Google OAuth Client ID（桌面应用类型），请先填写后再登录".to_string(),
        ));
    }

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| ColabError::OAuth(format!("绑定本地回调端口失败: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| ColabError::OAuth(e.to_string()))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}/oauth2callback");

    // PKCE verifier & S256 challenge
    let verifier_bytes: [u8; 32] = rand::thread_rng().gen();
    let code_verifier = URL_SAFE_NO_PAD.encode(verifier_bytes);
    let challenge_hash = Sha256::digest(code_verifier.as_bytes());
    let code_challenge = URL_SAFE_NO_PAD.encode(challenge_hash);

    let state_bytes: [u8; 16] = rand::thread_rng().gen();
    let state = URL_SAFE_NO_PAD.encode(state_bytes);

    let mut auth_url =
        url::Url::parse(GOOGLE_AUTH_ENDPOINT).map_err(|e| ColabError::OAuth(e.to_string()))?;
    auth_url
        .query_pairs_mut()
        .append_pair("client_id", client_id.trim())
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", scopes)
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent")
        .append_pair("code_challenge", &code_challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", &state);

    open_browser(auth_url.as_str()).map_err(ColabError::OAuth)?;

    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(180), listener.accept())
        .await
        .map_err(|_| ColabError::OAuth("等待浏览器登录回调超时（180 秒）".to_string()))?
        .map_err(|e| ColabError::OAuth(e.to_string()))?;

    let mut buf = [0u8; 4096];
    let n = socket
        .read(&mut buf)
        .await
        .map_err(|e| ColabError::OAuth(e.to_string()))?;
    let req_str = String::from_utf8_lossy(&buf[..n]);
    let first_line = req_str.lines().next().unwrap_or("");
    let path_and_query = first_line.split_whitespace().nth(1).unwrap_or("/");
    let parsed = url::Url::parse(&format!("http://127.0.0.1{path_and_query}"))
        .map_err(|e| ColabError::OAuth(e.to_string()))?;

    let mut code = None;
    let mut returned_state = None;
    let mut err_param = None;
    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "code" => code = Some(v.into_owned()),
            "state" => returned_state = Some(v.into_owned()),
            "error" => err_param = Some(v.into_owned()),
            _ => {}
        }
    }

    let html = if err_param.is_none() && code.is_some() {
        "<html><body style='background:#111214;color:#e5e7eb;font-family:sans-serif;text-align:center;padding-top:80px'><h2>Google 授权成功</h2><p>可以关闭此页面并返回 Colab GPU Deck。</p></body></html>"
    } else {
        "<html><body style='background:#111214;color:#f87171;font-family:sans-serif;text-align:center;padding-top:80px'><h2>授权未完成</h2><p>请返回 Colab GPU Deck 查看详情。</p></body></html>"
    };
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        html.len(),
        html
    );
    let _ = socket.write_all(response.as_bytes()).await;

    if let Some(err) = err_param {
        return Err(ColabError::OAuth(format!("Google 返回错误: {err}")));
    }
    if returned_state.as_deref() != Some(state.as_str()) {
        return Err(ColabError::OAuth("OAuth state 校验失败".to_string()));
    }
    let code =
        code.ok_or_else(|| ColabError::OAuth("回调中缺少 authorization code".to_string()))?;

    let mut form = vec![
        ("client_id", client_id.trim()),
        ("code", code.as_str()),
        ("code_verifier", code_verifier.as_str()),
        ("grant_type", "authorization_code"),
        ("redirect_uri", redirect_uri.as_str()),
    ];
    if !client_secret.trim().is_empty() {
        form.push(("client_secret", client_secret.trim()));
    }

    let token_resp = client
        .post(GOOGLE_TOKEN_ENDPOINT)
        .form(&form)
        .send()
        .await?;
    let status = token_resp.status().as_u16();
    let token_body = token_resp.text().await?;
    if status != 200 {
        return Err(ColabError::OAuth(format!(
            "换取 Token 失败 (HTTP {status}): {token_body}"
        )));
    }
    let val: serde_json::Value =
        serde_json::from_str(&token_body).map_err(|e| ColabError::Parse(e.to_string()))?;
    let access_token = val
        .get("access_token")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ColabError::Parse("缺少 access_token".to_string()))?
        .to_string();
    let refresh_token = val
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .map(ToString::to_string);

    let email = fetch_google_email(client, &access_token).await?;

    Ok(OAuthTokenBundle {
        access_token,
        refresh_token,
        email,
    })
}

pub async fn fetch_user_info(
    client: &Client,
    access_token: &str,
) -> Result<ColabUserInfo, ColabError> {
    let url = format!("{COLAB_PA_BASE}/v1/user-info");
    let resp = client.get(&url).bearer_auth(access_token).send().await?;
    let status = resp.status().as_u16();
    let raw = resp.text().await?;
    if status == 401 {
        return Err(ColabError::Unauthorized);
    }
    if status == 429 || status >= 500 {
        return Err(ColabError::Backoff { status, body: raw });
    }
    if status != 200 {
        return Err(ColabError::Parse(format!("HTTP {status}: {raw}")));
    }
    parse_user_info_json(strip_xssi_prefix(&raw))
}

pub fn parse_user_info_json(json_str: &str) -> Result<ColabUserInfo, ColabError> {
    let val: serde_json::Value =
        serde_json::from_str(json_str).map_err(|e| ColabError::Parse(e.to_string()))?;

    let paid_balance = val
        .get("paidComputeUnitsBalance")
        .or_else(|| val.pointer("/ccuInfo/paidBalance"))
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);

    let mut eligible_gpus = Vec::new();
    if let Some(arr) = val
        .get("eligibleAccelerators")
        .or_else(|| val.get("eligibleGpus"))
        .and_then(|v| v.as_array())
    {
        for item in arr {
            if let Some(s) = item.as_str() {
                eligible_gpus.push(s.to_string());
            } else if let Some(models) = item.get("models").and_then(|m| m.as_array()) {
                for m in models {
                    if let Some(s) = m.as_str() {
                        eligible_gpus.push(s.to_string());
                    }
                }
            }
        }
    }

    let mut burn_rate_map = std::collections::HashMap::new();
    for gpu in ["L4", "A100", "H100", "G4", "T4"] {
        burn_rate_map.insert(gpu.to_string(), default_burn_rate_for_gpu(gpu));
    }
    if let Some(rates) = val.get("burnRates").and_then(|v| v.as_object()) {
        for (k, v) in rates {
            if let Some(rate) = v.as_f64() {
                burn_rate_map.insert(k.clone(), rate);
            }
        }
    }

    Ok(ColabUserInfo {
        balance_ccu: paid_balance,
        burn_rate_map,
        eligible_gpus,
    })
}

pub async fn list_assignments(
    client: &Client,
    access_token: &str,
) -> Result<Vec<AccountAssignment>, ColabError> {
    let url = format!("{COLAB_TUN_BASE}/assignments");
    let resp = client
        .get(&url)
        .bearer_auth(access_token)
        .header("X-Colab-Tunnel", "Google")
        .send()
        .await?;
    let status = resp.status().as_u16();
    let raw = resp.text().await?;
    if status == 401 {
        return Err(ColabError::Unauthorized);
    }
    if status == 429 || status >= 500 {
        return Err(ColabError::Backoff { status, body: raw });
    }
    parse_assignments_json(strip_xssi_prefix(&raw))
}

pub fn parse_assignments_json(json_str: &str) -> Result<Vec<AccountAssignment>, ColabError> {
    let val: serde_json::Value =
        serde_json::from_str(json_str).map_err(|e| ColabError::Parse(e.to_string()))?;
    let arr = val
        .get("assignments")
        .and_then(|v| v.as_array())
        .or_else(|| val.as_array());

    let mut out = Vec::new();
    if let Some(list) = arr {
        for item in list {
            let endpoint = item
                .get("endpoint")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if endpoint.is_empty() {
                continue;
            }
            let accelerator = item
                .get("accelerator")
                .and_then(|v| v.as_str())
                .unwrap_or("GPU")
                .to_string();
            let burn_rate = item
                .get("burnRate")
                .and_then(|v| v.as_f64())
                .unwrap_or_else(|| default_burn_rate_for_gpu(&accelerator));
            out.push(AccountAssignment {
                endpoint,
                accelerator,
                burn_rate_per_hour: burn_rate,
                started_at: Some(Utc::now()),
            });
        }
    }
    Ok(out)
}

pub async fn assign_runtime(
    client: &Client,
    access_token: &str,
    accelerator: &str,
) -> Result<AssignedRuntime, ColabError> {
    let nbh = uuid::Uuid::new_v4().to_string().replace('-', "_");
    let url =
        format!("{COLAB_TUN_BASE}/assign?nbh={nbh}&variant=GPU&accelerator={accelerator}&shape=hm");
    assign_runtime_at_url(client, access_token, &url, accelerator).await
}

/// Assigns a low-cost standard Colab CPU runtime (no GPU accelerator) for staging large model weights.
pub async fn assign_cpu_runtime(
    client: &Client,
    access_token: &str,
) -> Result<AssignedRuntime, ColabError> {
    let nbh = uuid::Uuid::new_v4().to_string().replace('-', "_");
    let url = format!("{COLAB_TUN_BASE}/assign?nbh={nbh}&variant=DEFAULT");
    assign_runtime_at_url(client, access_token, &url, "CPU").await
}

async fn assign_runtime_at_url(
    client: &Client,
    access_token: &str,
    url: &str,
    fallback_acc: &str,
) -> Result<AssignedRuntime, ColabError> {
    // First GET obtains the XSRF token required by Colab Tunnel Frontend
    let get_resp = client
        .get(url)
        .bearer_auth(access_token)
        .header("X-Colab-Tunnel", "Google")
        .send()
        .await?;
    let get_status = get_resp.status().as_u16();
    let get_body = get_resp.text().await?;
    if get_status == 401 {
        return Err(ColabError::Unauthorized);
    }
    if get_status == 429 || get_status >= 500 {
        return Err(ColabError::Backoff {
            status: get_status,
            body: get_body,
        });
    }
    let get_val: serde_json::Value = serde_json::from_str(strip_xssi_prefix(&get_body))
        .map_err(|e| ColabError::Parse(e.to_string()))?;

    // If GET already returned an active runtime assignment, parse directly
    if get_val.get("endpoint").and_then(|v| v.as_str()).is_some() {
        return parse_assigned_runtime(&get_val, fallback_acc);
    }

    let xsrf = get_val
        .get("token")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ColabError::Parse(format!("申卡握手未返回 XSRF token: {get_body}")))?;

    let post_resp = client
        .post(url)
        .bearer_auth(access_token)
        .header("X-Colab-Tunnel", "Google")
        .header("X-Goog-Colab-Token", xsrf)
        .send()
        .await?;
    let post_status = post_resp.status().as_u16();
    let post_body = post_resp.text().await?;
    if post_status == 401 {
        return Err(ColabError::Unauthorized);
    }
    if post_status == 429 || post_status >= 500 {
        return Err(ColabError::Backoff {
            status: post_status,
            body: post_body,
        });
    }
    let post_val: serde_json::Value = serde_json::from_str(strip_xssi_prefix(&post_body))
        .map_err(|e| ColabError::Parse(e.to_string()))?;
    parse_assigned_runtime(&post_val, fallback_acc)
}

fn parse_assigned_runtime(
    val: &serde_json::Value,
    fallback_acc: &str,
) -> Result<AssignedRuntime, ColabError> {
    let endpoint = val
        .get("endpoint")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ColabError::Parse(format!("未能分配到实例: {val}")))?
        .to_string();
    let accelerator = val
        .get("accelerator")
        .and_then(|v| v.as_str())
        .unwrap_or(fallback_acc)
        .to_string();
    let proxy_url = val
        .pointer("/runtimeProxyInfo/url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let proxy_token = val
        .pointer("/runtimeProxyInfo/token")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let ssh_ws_url = if proxy_url.starts_with("https://") {
        format!(
            "wss://{}/colab/ssh",
            proxy_url
                .trim_start_matches("https://")
                .trim_end_matches('/')
        )
    } else if proxy_url.starts_with("http://") {
        format!(
            "ws://{}/colab/ssh",
            proxy_url
                .trim_start_matches("http://")
                .trim_end_matches('/')
        )
    } else {
        format!("wss://colab.research.google.com/tun/m/{endpoint}/colab/ssh")
    };

    Ok(AssignedRuntime {
        endpoint,
        accelerator,
        proxy_url,
        proxy_token,
        ssh_ws_url,
    })
}

pub async fn unassign_runtime(
    client: &Client,
    access_token: &str,
    endpoint: &str,
) -> Result<(), ColabError> {
    let url = format!("{COLAB_TUN_BASE}/unassign/{endpoint}");
    let get_resp = client
        .get(&url)
        .bearer_auth(access_token)
        .header("X-Colab-Tunnel", "Google")
        .send()
        .await?;
    let get_body = get_resp.text().await?;
    let xsrf = serde_json::from_str::<serde_json::Value>(strip_xssi_prefix(&get_body))
        .ok()
        .and_then(|v| {
            v.get("token")
                .and_then(|t| t.as_str())
                .map(ToString::to_string)
        });

    let mut req = client
        .post(&url)
        .bearer_auth(access_token)
        .header("X-Colab-Tunnel", "Google");
    if let Some(token) = xsrf {
        req = req.header("X-Goog-Colab-Token", token);
    }
    let resp = req.send().await?;
    let status = resp.status().as_u16();
    if status == 401 {
        return Err(ColabError::Unauthorized);
    }
    if status >= 400 && status != 404 {
        let body = resp.text().await.unwrap_or_default();
        return Err(ColabError::Parse(format!(
            "释放实例失败 (HTTP {status}): {body}"
        )));
    }
    Ok(())
}

pub async fn send_keep_alive(
    client: &Client,
    access_token: &str,
    endpoint: &str,
) -> Result<(), ColabError> {
    let url = format!("{COLAB_TUN_BASE}/{endpoint}/keep-alive/");
    let resp = client
        .get(&url)
        .bearer_auth(access_token)
        .header("X-Colab-Tunnel", "Google")
        .send()
        .await?;
    if resp.status().as_u16() == 401 {
        return Err(ColabError::Unauthorized);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_40gb_a100_blind_box_for_coding() {
        let policy = GpuPolicyConfig::default();
        assert!(is_gpu_accepted(ModelKind::Llm, &policy, "NVIDIA A100-SXM4-40GB", 40960).is_err());
        assert!(is_gpu_accepted(ModelKind::Llm, &policy, "NVIDIA L4", 24576).is_err());
        assert!(is_gpu_accepted(ModelKind::Llm, &policy, "NVIDIA A100-SXM4-80GB", 81920).is_ok());
        assert!(is_gpu_accepted(ModelKind::Llm, &policy, "NVIDIA RTX PRO 6000", 98304).is_ok());
        assert!(is_gpu_accepted(ModelKind::Image, &policy, "NVIDIA L4", 24576).is_ok());
    }

    #[test]
    fn candidate_queue_respects_strict_splitting() {
        let policy = GpuPolicyConfig::default();
        assert_eq!(
            candidate_accelerators(ModelKind::Llm, &policy),
            vec!["G4", "A100", "H100"]
        );
        assert_eq!(
            candidate_accelerators(ModelKind::Image, &policy),
            vec!["L4"]
        );
    }

    #[test]
    fn strips_xssi_and_parses_user_info() {
        let raw =
            ")]}'\n{\"paidComputeUnitsBalance\": 2490.7, \"eligibleGpus\": [\"L4\", \"A100\"]}";
        let info = parse_user_info_json(strip_xssi_prefix(raw)).expect("parse");
        assert!((info.balance_ccu - 2490.7).abs() < 0.01);
        assert_eq!(info.eligible_gpus, vec!["L4", "A100"]);
    }

    #[test]
    fn exponential_backoff_grows_on_503() {
        assert_eq!(next_poll_delay_secs(90, 1), 180);
        assert_eq!(next_poll_delay_secs(90, 2), 360);
        assert_eq!(next_poll_delay_secs(90, 6), 1440);
    }
}
