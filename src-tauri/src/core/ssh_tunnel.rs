use crate::core::models::{GcsUploadProgress, OutputSyncStatus, ProxyConfig};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use base64ct::LineEnding;
use bytes::BytesMut;
use futures_util::{SinkExt, StreamExt};
use rand_core::OsRng;
use russh::client;
use russh::keys::key::PrivateKeyWithHashAlg;
use russh::keys::{Algorithm, PrivateKey, PublicKey};
use russh::ChannelMsg;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

#[derive(Debug, Error)]
pub enum SshError {
    #[error("WebSocket tunnel error: {0}")]
    WebSocket(String),
    #[error("SSH error: {0}")]
    Russh(#[from] russh::Error),
    #[error("SSH key error: {0}")]
    Key(String),
    #[error("SSH authentication rejected by remote Colab VM")]
    AuthFailed,
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone)]
pub struct ParsedTelemetry {
    pub gpu_name: String,
    pub gpu_util_pct: u32,
    pub temp_c: u32,
    pub power_w: u32,
    pub vram_used_mib: u64,
    pub vram_total_mib: u64,
    pub ram_used_mib: u64,
    pub ram_total_mib: u64,
    pub disk_used_gb: f64,
    pub disk_total_gb: f64,
    pub gcs_upload: Option<GcsUploadProgress>,
    pub output_sync: Option<OutputSyncStatus>,
}

struct ColabSshHandler;

impl client::Handler for ColabSshHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        _server_public_key: &PublicKey,
    ) -> Result<bool, Self::Error> {
        // Ephemeral Google Colab VM host keys rotate on every allocation.
        Ok(true)
    }
}

pub struct SshKeyPair {
    pub private_key: Arc<PrivateKey>,
    pub private_pem: String,
    pub public_openssh: String,
}

pub fn load_or_generate_ed25519(existing_pem: Option<&str>) -> Result<SshKeyPair, SshError> {
    let private_key = if let Some(pem) = existing_pem.filter(|s| !s.trim().is_empty()) {
        PrivateKey::from_openssh(pem.as_bytes()).map_err(|e| SshError::Key(e.to_string()))?
    } else {
        PrivateKey::random(&mut OsRng, Algorithm::Ed25519)
            .map_err(|e| SshError::Key(e.to_string()))?
    };

    let private_pem = private_key
        .to_openssh(LineEnding::LF)
        .map_err(|e| SshError::Key(e.to_string()))?
        .to_string();
    let public_openssh = private_key
        .public_key()
        .to_openssh()
        .map_err(|e| SshError::Key(e.to_string()))?;

    Ok(SshKeyPair {
        private_key: Arc::new(private_key),
        private_pem,
        public_openssh,
    })
}

pub struct ActiveSshSession {
    handle: Arc<client::Handle<ColabSshHandler>>,
    ws_pump_task: JoinHandle<()>,
    forward_tasks: Vec<JoinHandle<()>>,
    last_forward_activity_epoch: Arc<AtomicU64>,
}

fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn resolve_ws_proxy_url(proxy: &ProxyConfig) -> Option<String> {
    match proxy.mode.as_str() {
        "direct" => None,
        "manual" => {
            let trimmed = proxy.url.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        _ => {
            for key in [
                "HTTPS_PROXY",
                "https_proxy",
                "ALL_PROXY",
                "all_proxy",
                "HTTP_PROXY",
                "http_proxy",
            ] {
                if let Ok(val) = std::env::var(key) {
                    let t = val.trim();
                    if !t.is_empty() {
                        return Some(t.to_string());
                    }
                }
            }
            None
        }
    }
}

async fn establish_http_connect_tunnel(
    proxy_url: &url::Url,
    target_host: &str,
    target_port: u16,
) -> Result<TcpStream, SshError> {
    let proxy_host = proxy_url
        .host_str()
        .ok_or_else(|| SshError::WebSocket("代理地址缺少主机名".to_string()))?;
    let proxy_port = proxy_url.port_or_known_default().unwrap_or(8080);

    let mut stream = TcpStream::connect((proxy_host, proxy_port))
        .await
        .map_err(|e| SshError::WebSocket(format!("连接 HTTP 代理失败: {e}")))?;

    let mut req = format!(
        "CONNECT {target_host}:{target_port} HTTP/1.1\r\nHost: {target_host}:{target_port}\r\nProxy-Connection: Keep-Alive\r\n"
    );
    if !proxy_url.username().is_empty() {
        let user = proxy_url.username();
        let pass = proxy_url.password().unwrap_or("");
        let cred = STANDARD.encode(format!("{user}:{pass}"));
        req.push_str(&format!("Proxy-Authorization: Basic {cred}\r\n"));
    }
    req.push_str("\r\n");

    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| SshError::WebSocket(format!("发送 CONNECT 请求失败: {e}")))?;

    let mut resp_buf = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    while resp_buf.len() < 8192 {
        let n = stream
            .read(&mut byte)
            .await
            .map_err(|e| SshError::WebSocket(format!("读取代理响应失败: {e}")))?;
        if n == 0 {
            break;
        }
        resp_buf.push(byte[0]);
        if resp_buf.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let header = String::from_utf8_lossy(&resp_buf);
    let status_line = header.lines().next().unwrap_or("");
    if !status_line.contains(" 200") {
        return Err(SshError::WebSocket(format!(
            "HTTP 代理 CONNECT 隧道被拒绝: {status_line}"
        )));
    }
    Ok(stream)
}

async fn establish_socks5_tunnel(
    proxy_url: &url::Url,
    target_host: &str,
    target_port: u16,
) -> Result<TcpStream, SshError> {
    let proxy_host = proxy_url
        .host_str()
        .ok_or_else(|| SshError::WebSocket("SOCKS5 代理地址缺少主机名".to_string()))?;
    let proxy_port = proxy_url.port_or_known_default().unwrap_or(1080);

    let mut stream = TcpStream::connect((proxy_host, proxy_port))
        .await
        .map_err(|e| SshError::WebSocket(format!("连接 SOCKS5 代理失败: {e}")))?;

    let has_auth = !proxy_url.username().is_empty();
    let greeting: &[u8] = if has_auth {
        &[0x05, 0x02, 0x00, 0x02]
    } else {
        &[0x05, 0x01, 0x00]
    };
    stream
        .write_all(greeting)
        .await
        .map_err(|e| SshError::WebSocket(format!("SOCKS5 握手写入失败: {e}")))?;

    let mut method_resp = [0u8; 2];
    stream
        .read_exact(&mut method_resp)
        .await
        .map_err(|e| SshError::WebSocket(format!("SOCKS5 握手响应失败: {e}")))?;
    if method_resp[0] != 0x05 {
        return Err(SshError::WebSocket("无效的 SOCKS5 版本响应".to_string()));
    }
    if method_resp[1] == 0x02 {
        let user = proxy_url.username().as_bytes();
        let pass = proxy_url.password().unwrap_or("").as_bytes();
        if user.len() > 255 || pass.len() > 255 {
            return Err(SshError::WebSocket("SOCKS5 认证信息过长".to_string()));
        }
        let mut auth_req = Vec::with_capacity(3 + user.len() + pass.len());
        auth_req.push(0x01);
        auth_req.push(user.len() as u8);
        auth_req.extend_from_slice(user);
        auth_req.push(pass.len() as u8);
        auth_req.extend_from_slice(pass);
        stream
            .write_all(&auth_req)
            .await
            .map_err(|e| SshError::WebSocket(format!("SOCKS5 认证发送失败: {e}")))?;
        let mut auth_resp = [0u8; 2];
        stream
            .read_exact(&mut auth_resp)
            .await
            .map_err(|e| SshError::WebSocket(format!("SOCKS5 认证响应失败: {e}")))?;
        if auth_resp[1] != 0x00 {
            return Err(SshError::WebSocket("SOCKS5 用户名/密码认证失败".to_string()));
        }
    } else if method_resp[1] != 0x00 {
        return Err(SshError::WebSocket(format!(
            "SOCKS5 代理不支持的认证方式: 0x{:02x}",
            method_resp[1]
        )));
    }

    let host_bytes = target_host.as_bytes();
    if host_bytes.len() > 255 {
        return Err(SshError::WebSocket("目标主机名过长".to_string()));
    }
    let mut connect_req = Vec::with_capacity(7 + host_bytes.len());
    connect_req.extend_from_slice(&[0x05, 0x01, 0x00, 0x03, host_bytes.len() as u8]);
    connect_req.extend_from_slice(host_bytes);
    connect_req.extend_from_slice(&target_port.to_be_bytes());
    stream
        .write_all(&connect_req)
        .await
        .map_err(|e| SshError::WebSocket(format!("SOCKS5 CONNECT 发送失败: {e}")))?;

    let mut head = [0u8; 4];
    stream
        .read_exact(&mut head)
        .await
        .map_err(|e| SshError::WebSocket(format!("SOCKS5 CONNECT 响应失败: {e}")))?;
    if head[0] != 0x05 || head[1] != 0x00 {
        return Err(SshError::WebSocket(format!(
            "SOCKS5 连接目标失败 (code=0x{:02x})",
            head[1]
        )));
    }
    match head[3] {
        0x01 => {
            let mut skip = [0u8; 6];
            stream.read_exact(&mut skip).await?;
        }
        0x03 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len).await?;
            let mut skip = vec![0u8; usize::from(len[0]) + 2];
            stream.read_exact(&mut skip).await?;
        }
        0x04 => {
            let mut skip = [0u8; 18];
            stream.read_exact(&mut skip).await?;
        }
        _ => {
            return Err(SshError::WebSocket("SOCKS5 未知的地址类型".to_string()));
        }
    }
    Ok(stream)
}

async fn connect_ws_stream(
    ws_url: &str,
    req: tokio_tungstenite::tungstenite::http::Request<()>,
    proxy: &ProxyConfig,
) -> Result<WebSocketStream<MaybeTlsStream<TcpStream>>, SshError> {
    if let Some(proxy_raw) = resolve_ws_proxy_url(proxy) {
        let proxy_parsed = url::Url::parse(&proxy_raw)
            .map_err(|e| SshError::WebSocket(format!("无效的代理地址 {proxy_raw}: {e}")))?;
        let target_parsed = url::Url::parse(ws_url)
            .map_err(|e| SshError::WebSocket(format!("无效的 WebSocket 地址: {e}")))?;
        let target_host = target_parsed
            .host_str()
            .ok_or_else(|| SshError::WebSocket("WebSocket 地址缺少主机名".to_string()))?;
        let target_port = target_parsed
            .port_or_known_default()
            .unwrap_or(if target_parsed.scheme() == "wss" {
                443
            } else {
                80
            });

        let tunneled = match proxy_parsed.scheme() {
            "socks5" | "socks5h" => {
                establish_socks5_tunnel(&proxy_parsed, target_host, target_port).await?
            }
            "http" | "https" => {
                establish_http_connect_tunnel(&proxy_parsed, target_host, target_port).await?
            }
            other => {
                return Err(SshError::WebSocket(format!(
                    "WebSocket 隧道暂不支持代理协议: {other}"
                )));
            }
        };

        let (ws_stream, _) = tokio_tungstenite::client_async_tls(req, tunneled)
            .await
            .map_err(|e| SshError::WebSocket(format!("代理 TLS/WS 握手失败: {e}")))?;
        return Ok(ws_stream);
    }

    let (ws_stream, _) = tokio_tungstenite::connect_async(req)
        .await
        .map_err(|e| SshError::WebSocket(e.to_string()))?;
    Ok(ws_stream)
}

impl ActiveSshSession {
    /// Connects pure-Rust `russh` directly over Colab's `/colab/ssh` WebSocket stream (honoring proxy config).
    pub async fn connect_over_colab_ws(
        ws_url: &str,
        access_token: &str,
        proxy_token: &str,
        username: &str,
        private_key: Arc<PrivateKey>,
        proxy: &ProxyConfig,
    ) -> Result<Self, SshError> {
        let mut req = ws_url
            .into_client_request()
            .map_err(|e| SshError::WebSocket(e.to_string()))?;

        let headers = req.headers_mut();
        headers.insert("X-Colab-Tunnel", HeaderValue::from_static("Google"));
        if !access_token.is_empty() {
            let auth_val = HeaderValue::from_str(&format!("Bearer {access_token}"))
                .map_err(|e| SshError::WebSocket(e.to_string()))?;
            headers.insert("Authorization", auth_val);
        }
        if !proxy_token.is_empty() {
            let tok_val = HeaderValue::from_str(proxy_token)
                .map_err(|e| SshError::WebSocket(e.to_string()))?;
            headers.insert("X-Colab-Runtime-Proxy-Token", tok_val);
        }

        let ws_stream = connect_ws_stream(ws_url, req, proxy).await?;

        // Bridge WebSocket <-> in-memory duplex stream with zero-copy BytesMut buffers
        let (client_stream, bridge_stream) = tokio::io::duplex(256 * 1024);
        let ws_pump_task = tokio::spawn(async move {
            let (mut ws_sink, mut ws_rx) = ws_stream.split();
            let (mut bridge_rd, mut bridge_wr) = tokio::io::split(bridge_stream);

            let to_ws = async {
                let mut buf = BytesMut::with_capacity(64 * 1024);
                loop {
                    if buf.capacity() < 32 * 1024 {
                        buf.reserve(64 * 1024);
                    }
                    match bridge_rd.read_buf(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let chunk = buf.split().freeze();
                            if ws_sink.send(Message::Binary(chunk)).await.is_err() {
                                break;
                            }
                        }
                    }
                }
                let _ = ws_sink.close().await;
            };

            let from_ws = async {
                while let Some(Ok(msg)) = ws_rx.next().await {
                    match msg {
                        Message::Binary(data) => {
                            if bridge_wr.write_all(&data).await.is_err() {
                                break;
                            }
                        }
                        Message::Text(txt) => {
                            if bridge_wr.write_all(txt.as_bytes()).await.is_err() {
                                break;
                            }
                        }
                        Message::Close(_) => break,
                        _ => {}
                    }
                }
                let _ = bridge_wr.shutdown().await;
            };

            tokio::select! {
                _ = to_ws => {}
                _ = from_ws => {}
            }
        });

        let config = Arc::new(client::Config {
            keepalive_interval: Some(Duration::from_secs(15)),
            keepalive_max: 3,
            ..Default::default()
        });

        let mut handle = client::connect_stream(config, client_stream, ColabSshHandler).await?;
        let key_with_alg = PrivateKeyWithHashAlg::new(private_key, None);
        let auth = handle.authenticate_publickey(username, key_with_alg).await?;
        if !auth.success() {
            ws_pump_task.abort();
            return Err(SshError::AuthFailed);
        }

        Ok(Self {
            handle: Arc::new(handle),
            ws_pump_task,
            forward_tasks: Vec::new(),
            last_forward_activity_epoch: Arc::new(AtomicU64::new(current_epoch_secs())),
        })
    }

    pub fn last_forward_activity_epoch_secs(&self) -> u64 {
        self.last_forward_activity_epoch.load(Ordering::Relaxed)
    }

    /// Executes a command over SSH and captures stdout + stderr.
    pub async fn exec_command(&self, command: &str) -> Result<(String, u32), SshError> {
        let mut channel = self.handle.channel_open_session().await?;
        channel.exec(true, command.as_bytes()).await?;

        let mut output = Vec::new();
        let mut exit_code: u32 = 0;
        while let Some(msg) = channel.wait().await {
            match msg {
                ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. } => {
                    output.extend_from_slice(data.as_ref());
                }
                ChannelMsg::ExitStatus { exit_status } => {
                    exit_code = exit_status;
                }
                ChannelMsg::Eof | ChannelMsg::Close => break,
                _ => {}
            }
        }
        Ok((String::from_utf8_lossy(&output).into_owned(), exit_code))
    }

    /// Starts an in-memory local TCP port forward (`127.0.0.1:<local_port> -> remote_host:remote_port`).
    pub async fn start_local_forward(
        &mut self,
        local_port: u16,
        remote_host: String,
        remote_port: u32,
    ) -> Result<u16, SshError> {
        let listener = TcpListener::bind(("127.0.0.1", local_port)).await?;
        let bound_port = listener.local_addr()?.port();
        let handle = Arc::clone(&self.handle);
        let activity_ts = Arc::clone(&self.last_forward_activity_epoch);

        let task = tokio::spawn(async move {
            loop {
                let Ok((mut inbound, peer)) = listener.accept().await else {
                    break;
                };
                activity_ts.store(current_epoch_secs(), Ordering::Relaxed);
                let ssh_handle = Arc::clone(&handle);
                let host = remote_host.clone();
                let activity_inner = Arc::clone(&activity_ts);
                tokio::spawn(async move {
                    if let Ok(channel) = ssh_handle
                        .channel_open_direct_tcpip(
                            host,
                            remote_port,
                            peer.ip().to_string(),
                            u32::from(peer.port()),
                        )
                        .await
                    {
                        let mut ssh_stream = channel.into_stream();
                        let _ =
                            tokio::io::copy_bidirectional(&mut inbound, &mut ssh_stream).await;
                        activity_inner.store(current_epoch_secs(), Ordering::Relaxed);
                    }
                });
            }
        });
        self.forward_tasks.push(task);
        Ok(bound_port)
    }

    pub fn shutdown(self) {
        drop(self);
    }
}

impl Drop for ActiveSshSession {
    fn drop(&mut self) {
        for task in &self.forward_tasks {
            task.abort();
        }
        self.ws_pump_task.abort();
    }
}

pub fn parse_gcs_progress_line(raw: &str) -> Option<GcsUploadProgress> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "NONE" || trimmed == "DONE" {
        return None;
    }
    let parts: Vec<&str> = trimmed.split('|').collect();
    if parts.len() != 3 {
        return None;
    }
    let idx_parts: Vec<&str> = parts[0].split('/').collect();
    if idx_parts.len() != 2 {
        return None;
    }
    let file_index = idx_parts[0].trim().parse::<u32>().ok()?;
    let file_total = idx_parts[1].trim().parse::<u32>().ok()?;
    let percent = parts[2].trim().parse::<u8>().ok()?.min(100);
    Some(GcsUploadProgress {
        active: true,
        file_index,
        file_total,
        filename: parts[1].trim().to_string(),
        percent,
    })
}

pub fn parse_output_sync_line(raw: &str) -> Option<OutputSyncStatus> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "NONE" {
        return None;
    }
    let parts: Vec<&str> = trimmed.split('|').collect();
    if parts.len() != 3 {
        return None;
    }
    let synced_count = parts[0].trim().parse::<u32>().ok()?;
    Some(OutputSyncStatus {
        synced_count,
        latest_file: parts[1].trim().to_string(),
        last_sync_time: parts[2].trim().to_string(),
    })
}

pub fn parse_telemetry_output(raw: &str) -> ParsedTelemetry {
    let mut gpu_line = "";
    let mut mem_line = "";
    let mut disk_line = "";
    let mut gcs_line = "";
    let mut sync_line = "";
    let mut section = 0_u8;

    for line in raw.lines() {
        let t = line.trim();
        if t == "---MEM---" {
            section = 1;
            continue;
        } else if t == "---DISK---" {
            section = 2;
            continue;
        } else if t == "---GCS---" {
            section = 3;
            continue;
        } else if t == "---SYNC---" {
            section = 4;
            continue;
        } else if t == "---CPUSTAGE---" || t == "---LOG---" {
            section = 5;
            continue;
        }
        if t.is_empty() {
            continue;
        }
        match section {
            0 if gpu_line.is_empty() => gpu_line = t,
            1 if mem_line.is_empty() => mem_line = t,
            2 if disk_line.is_empty() => disk_line = t,
            3 => gcs_line = t,
            4 => sync_line = t,
            _ => {}
        }
    }

    let g: Vec<&str> = gpu_line.split(',').map(str::trim).collect();
    let gpu_name = g.first().copied().unwrap_or("Unknown GPU").to_string();
    let gpu_util_pct = g
        .get(1)
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0) as u32;
    let temp_c = g
        .get(2)
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0) as u32;
    let power_w = g
        .get(3)
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0) as u32;
    let vram_used_mib = g
        .get(4)
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0) as u64;
    let vram_total_mib = g
        .get(5)
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0) as u64;

    let m: Vec<&str> = mem_line.split(',').map(str::trim).collect();
    let ram_used_mib = m.first().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let ram_total_mib = m.get(1).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);

    let d: Vec<&str> = disk_line.split(',').map(str::trim).collect();
    let disk_used_gb = d.first().and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
    let disk_total_gb = d.get(1).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);

    ParsedTelemetry {
        gpu_name,
        gpu_util_pct,
        temp_c,
        power_w,
        vram_used_mib,
        vram_total_mib,
        ram_used_mib,
        ram_total_mib,
        disk_used_gb,
        disk_total_gb,
        gcs_upload: parse_gcs_progress_line(gcs_line),
        output_sync: parse_output_sync_line(sync_line),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_and_reloads_ed25519_keypair() {
        let kp = load_or_generate_ed25519(None).expect("generate key");
        assert!(kp.private_pem.contains("BEGIN OPENSSH PRIVATE KEY"));
        assert!(kp.public_openssh.starts_with("ssh-ed25519 "));
        let reloaded = load_or_generate_ed25519(Some(&kp.private_pem)).expect("reload key");
        assert_eq!(kp.public_openssh, reloaded.public_openssh);
    }

    #[test]
    fn resolves_manual_and_direct_ws_proxy() {
        let manual = ProxyConfig {
            mode: "manual".to_string(),
            url: "socks5://127.0.0.1:7891".to_string(),
        };
        assert_eq!(
            resolve_ws_proxy_url(&manual).as_deref(),
            Some("socks5://127.0.0.1:7891")
        );
        let direct = ProxyConfig {
            mode: "direct".to_string(),
            url: "http://127.0.0.1:7890".to_string(),
        };
        assert_eq!(resolve_ws_proxy_url(&direct), None);
    }

    #[test]
    fn parses_telemetry_and_gcs_progress() {
        let sample = "NVIDIA A100-SXM4-80GB, 0, 34, 62.4, 45670, 81920\n---MEM---\n4403,171008\n---DISK---\n59,236\n---GCS---\n1/2|Qwen4-35B-A3B-Uncensored.Q8_0.gguf|15\n---SYNC---\n4|ComfyUI_00004_.mp4|14:32:10\n";
        let parsed = parse_telemetry_output(sample);
        assert_eq!(parsed.gpu_name, "NVIDIA A100-SXM4-80GB");
        assert_eq!(parsed.temp_c, 34);
        assert_eq!(parsed.power_w, 62);
        assert_eq!(parsed.vram_total_mib, 81920);
        let gcs = parsed.gcs_upload.expect("gcs progress");
        assert_eq!(gcs.file_index, 1);
        assert_eq!(gcs.file_total, 2);
        assert_eq!(gcs.percent, 15);
        assert_eq!(gcs.filename, "Qwen4-35B-A3B-Uncensored.Q8_0.gguf");
        let sync = parsed.output_sync.expect("output sync");
        assert_eq!(sync.synced_count, 4);
        assert_eq!(sync.latest_file, "ComfyUI_00004_.mp4");
        assert_eq!(sync.last_sync_time, "14:32:10");
    }
}
