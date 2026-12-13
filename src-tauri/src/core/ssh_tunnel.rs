use crate::core::models::{GcsUploadProgress, OutputSyncStatus};
use base64ct::LineEnding;
use bytes::Bytes;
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
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;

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

impl ActiveSshSession {
    /// Connects pure-Rust `russh` directly over Colab's `/colab/ssh` WebSocket stream.
    pub async fn connect_over_colab_ws(
        ws_url: &str,
        access_token: &str,
        proxy_token: &str,
        username: &str,
        private_key: Arc<PrivateKey>,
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

        let (ws_stream, _) = tokio_tungstenite::connect_async(req)
            .await
            .map_err(|e| SshError::WebSocket(e.to_string()))?;

        // Bridge WebSocket <-> in-memory duplex stream so `russh` gets a clean AsyncRead+AsyncWrite
        let (client_stream, bridge_stream) = tokio::io::duplex(256 * 1024);
        let ws_pump_task = tokio::spawn(async move {
            let (mut ws_sink, mut ws_rx) = ws_stream.split();
            let (mut bridge_rd, mut bridge_wr) = tokio::io::split(bridge_stream);

            let to_ws = async {
                let mut buf = vec![0u8; 32 * 1024];
                loop {
                    match bridge_rd.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if ws_sink
                                .send(Message::Binary(Bytes::copy_from_slice(&buf[..n])))
                                .await
                                .is_err()
                            {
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
