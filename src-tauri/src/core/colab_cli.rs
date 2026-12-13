use crate::core::colab_api::default_burn_rate_for_gpu;
use crate::core::models::{AccountAssignment, ProxyConfig};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chrono::Utc;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::oneshot;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Error)]
pub enum ColabCliError {
    #[error(
        "未检测到 Google 官方 colab CLI，请在终端执行 `pip install -U google-colab-cli` 安装后再试"
    )]
    NotInstalled,
    #[error("执行 colab CLI 失败: {0}")]
    Command(String),
    #[error("colab CLI 命令超时（{0} 秒）")]
    Timeout(u64),
    #[error("SSH 端口转发隧道建立失败: {0}")]
    Tunnel(String),
    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone)]
pub struct ColabCliLauncher {
    pub program: String,
    pub prefix_args: Vec<String>,
}

static CLI_LAUNCHER_CACHE: OnceLock<Mutex<Option<(String, String, ColabCliLauncher)>>> =
    OnceLock::new();

#[derive(Debug, Clone)]
pub struct CliUsageInfo {
    pub balance_ccu: f64,
    pub usage_rate_per_hour: f64,
    pub active_assignments: u32,
}

pub struct PendingCliAuth {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout_rx: Option<oneshot::Receiver<String>>,
    stderr_rx: Option<oneshot::Receiver<String>>,
}

impl Drop for PendingCliAuth {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

pub enum CliAuthStart {
    AlreadyAuthenticated(CliUsageInfo),
    NeedsCode {
        auth_url: String,
        pending: Box<PendingCliAuth>,
    },
}

pub struct CliPortForwardHandle {
    child: Child,
    pub local_llm_port: u16,
    pub local_comfy_port: u16,
}

impl CliPortForwardHandle {
    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub async fn close(&mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }
}

impl Drop for CliPortForwardHandle {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

fn apply_no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

fn apply_proxy_env(cmd: &mut Command, proxy: &ProxyConfig) {
    cmd.env("PYTHONUTF8", "1");
    cmd.env("PYTHONIOENCODING", "utf-8");
    cmd.env("PYTHONUNBUFFERED", "1");
    cmd.env("NO_COLOR", "1");
    cmd.env("TERM", "dumb");

    match proxy.mode.as_str() {
        "manual" if !proxy.url.trim().is_empty() => {
            let url = proxy.url.trim();
            cmd.env("HTTP_PROXY", url);
            cmd.env("HTTPS_PROXY", url);
            cmd.env("ALL_PROXY", url);
            cmd.env("http_proxy", url);
            cmd.env("https_proxy", url);
            cmd.env("all_proxy", url);
            cmd.env("NO_PROXY", "127.0.0.1,localhost");
            cmd.env("no_proxy", "127.0.0.1,localhost");
        }
        "direct" => {
            for k in [
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "ALL_PROXY",
                "http_proxy",
                "https_proxy",
                "all_proxy",
            ] {
                cmd.env_remove(k);
            }
        }
        _ => {}
    }
}

fn build_cli_command(launcher: &ColabCliLauncher, proxy: &ProxyConfig, args: &[&str]) -> Command {
    let mut cmd = Command::new(&launcher.program);
    cmd.args(&launcher.prefix_args);
    cmd.args(args);
    cmd.stdin(Stdio::null());
    cmd.kill_on_drop(true);
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    apply_proxy_env(&mut cmd, proxy);
    apply_no_window(&mut cmd);
    cmd
}

/// Resolves the official `google-colab-cli` launcher (`colab` on PATH, or `python -m colab_cli.cli`).
pub async fn resolve_cli(proxy: &ProxyConfig) -> Result<ColabCliLauncher, ColabCliError> {
    let cache = CLI_LAUNCHER_CACHE.get_or_init(|| Mutex::new(None));
    if let Some((mode, url, launcher)) = cache.lock().ok().and_then(|guard| {
        guard
            .as_ref()
            .map(|(mode, url, launcher)| (mode.clone(), url.clone(), launcher.clone()))
    }) {
        if mode == proxy.mode && url == proxy.url {
            return Ok(launcher);
        }
    }

    let candidates: Vec<(&str, Vec<&str>)> = vec![
        ("colab", vec![]),
        ("python", vec!["-m", "colab_cli.cli"]),
        ("python3", vec!["-m", "colab_cli.cli"]),
        ("py", vec!["-3", "-m", "colab_cli.cli"]),
    ];

    for (prog, prefix) in candidates {
        let launcher = ColabCliLauncher {
            program: prog.to_string(),
            prefix_args: prefix.iter().map(|s| (*s).to_string()).collect(),
        };
        let mut cmd = build_cli_command(&launcher, proxy, &["version"]);
        if let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(12), cmd.output()).await {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                if text.to_lowercase().contains("version") {
                    if let Ok(mut guard) = cache.lock() {
                        *guard = Some((proxy.mode.clone(), proxy.url.clone(), launcher.clone()));
                    }
                    return Ok(launcher);
                }
            }
        }
    }

    Err(ColabCliError::NotInstalled)
}

async fn run_cli(
    launcher: &ColabCliLauncher,
    proxy: &ProxyConfig,
    args: &[&str],
    timeout_secs: u64,
) -> Result<(i32, String, String), ColabCliError> {
    let mut cmd = build_cli_command(launcher, proxy, args);
    let output = tokio::time::timeout(Duration::from_secs(timeout_secs), cmd.output())
        .await
        .map_err(|_| ColabCliError::Timeout(timeout_secs))??;
    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    Ok((code, stdout, stderr))
}

pub async fn check_version(proxy: &ProxyConfig) -> Result<String, ColabCliError> {
    let launcher = resolve_cli(proxy).await?;
    let (code, stdout, stderr) = run_cli(&launcher, proxy, &["version"], 15).await?;
    if code != 0 {
        return Err(ColabCliError::Command(format_cli_err(&stdout, &stderr)));
    }
    Ok(stdout.trim().to_string())
}

pub async fn fetch_usage(proxy: &ProxyConfig) -> Result<CliUsageInfo, ColabCliError> {
    let launcher = resolve_cli(proxy).await?;
    let (code, stdout, stderr) = run_cli(&launcher, proxy, &["usage"], 45).await?;
    if code != 0 {
        let combined = format_cli_err(&stdout, &stderr);
        if is_auth_prompt_output(&combined) {
            return Err(ColabCliError::Command(
                "官方 Colab CLI 尚未登录，请点击「官方 CLI 登录 / 同步」打开授权页并粘贴授权码完成登录"
                    .to_string(),
            ));
        }
        return Err(ColabCliError::Command(combined));
    }
    parse_usage_output(&stdout)
}

/// Starts an interactive `colab usage` process for in-app OAuth login:
/// - If already logged in, returns `AlreadyAuthenticated(usage)` immediately.
/// - If Google auth is needed, captures the exact OAuth URL from stderr and keeps the
///   child process alive waiting for `submit_cli_auth_code`.
pub async fn start_interactive_auth(proxy: &ProxyConfig) -> Result<CliAuthStart, ColabCliError> {
    let launcher = resolve_cli(proxy).await?;
    let mut cmd = Command::new(&launcher.program);
    cmd.args(&launcher.prefix_args);
    cmd.args(["usage"]);
    cmd.stdin(Stdio::piped());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    cmd.kill_on_drop(true);
    apply_proxy_env(&mut cmd, proxy);
    apply_no_window(&mut cmd);

    let mut child = cmd.spawn()?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| ColabCliError::Command("无法打开 colab CLI 标准输入".to_string()))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| ColabCliError::Command("无法打开 colab CLI 标准输出".to_string()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| ColabCliError::Command("无法打开 colab CLI 标准错误".to_string()))?;

    let (stdout_tx, stdout_rx) = oneshot::channel();
    tokio::spawn(async move {
        let mut buf = String::new();
        let _ = stdout.read_to_string(&mut buf).await;
        let _ = stdout_tx.send(buf);
    });

    let mut reader = BufReader::new(stderr).lines();
    let mut stderr_acc = String::new();

    let scan_res = tokio::time::timeout(Duration::from_secs(30), async {
        while let Ok(Some(line)) = reader.next_line().await {
            stderr_acc.push_str(&line);
            stderr_acc.push('\n');
            if let Some(url) = extract_auth_url(&line) {
                return Some(url);
            }
        }
        None
    })
    .await;

    match scan_res {
        Ok(Some(auth_url)) => {
            let (stderr_tx, stderr_rx) = oneshot::channel();
            tokio::spawn(async move {
                while let Ok(Some(line)) = reader.next_line().await {
                    stderr_acc.push_str(&line);
                    stderr_acc.push('\n');
                }
                let _ = stderr_tx.send(stderr_acc);
            });
            Ok(CliAuthStart::NeedsCode {
                auth_url,
                pending: Box::new(PendingCliAuth {
                    child,
                    stdin: Some(stdin),
                    stdout_rx: Some(stdout_rx),
                    stderr_rx: Some(stderr_rx),
                }),
            })
        }
        Ok(None) => {
            let status = tokio::time::timeout(Duration::from_secs(15), child.wait())
                .await
                .map_err(|_| ColabCliError::Timeout(15))??;
            let stdout_str = stdout_rx.await.unwrap_or_default();
            if status.success() {
                let usage = parse_usage_output(&stdout_str)?;
                Ok(CliAuthStart::AlreadyAuthenticated(usage))
            } else {
                Err(ColabCliError::Command(format_cli_err(
                    &stdout_str,
                    &stderr_acc,
                )))
            }
        }
        Err(_) => {
            let _ = child.kill().await;
            Err(ColabCliError::Timeout(30))
        }
    }
}

/// Feeds the user's pasted Google authorization code into the waiting `colab usage` process
/// and returns the resulting live balance & usage info.
pub async fn complete_interactive_auth(
    mut pending: PendingCliAuth,
    auth_code: &str,
) -> Result<CliUsageInfo, ColabCliError> {
    let code = auth_code.trim();
    if code.is_empty() {
        return Err(ColabCliError::Command("授权码不能为空".to_string()));
    }

    let mut stdin = pending.stdin.take().ok_or_else(|| {
        ColabCliError::Command("授权会话输入流已关闭，请重新点击打开授权页".to_string())
    })?;
    stdin
        .write_all(format!("{code}\n").as_bytes())
        .await
        .map_err(|e| {
            ColabCliError::Command(format!(
                "写入授权码失败（会话可能已过期，请重新点击开始登录）: {e}"
            ))
        })?;
    let _ = stdin.flush().await;
    let _ = stdin.shutdown().await;
    drop(stdin);

    let status = tokio::time::timeout(Duration::from_secs(60), pending.child.wait())
        .await
        .map_err(|_| ColabCliError::Timeout(60))??;
    let stdout_str = match pending.stdout_rx.take() {
        Some(rx) => rx.await.unwrap_or_default(),
        None => String::new(),
    };
    let stderr_str = match pending.stderr_rx.take() {
        Some(rx) => rx.await.unwrap_or_default(),
        None => String::new(),
    };

    if !status.success() {
        return Err(ColabCliError::Command(format_cli_err(
            &stdout_str,
            &stderr_str,
        )));
    }
    parse_usage_output(&stdout_str)
}

pub fn extract_auth_url(line: &str) -> Option<String> {
    line.split_whitespace()
        .find(|tok| tok.starts_with("https://accounts.google.com/"))
        .map(ToString::to_string)
}

fn is_auth_prompt_output(text: &str) -> bool {
    text.contains("To authorize colab-cli")
        || text.contains("Enter the authorization code")
        || text.contains("EOF when reading a line")
}

pub async fn list_sessions(proxy: &ProxyConfig) -> Result<Vec<AccountAssignment>, ColabCliError> {
    let launcher = resolve_cli(proxy).await?;
    let (code, stdout, stderr) = run_cli(&launcher, proxy, &["sessions"], 60).await?;
    if code != 0 {
        return Err(ColabCliError::Command(format_cli_err(&stdout, &stderr)));
    }
    Ok(parse_sessions_output(&stdout))
}

pub async fn logout(proxy: &ProxyConfig) -> Result<(), ColabCliError> {
    let launcher = resolve_cli(proxy).await?;
    let (code, stdout, stderr) = run_cli(&launcher, proxy, &["logout"], 30).await?;
    if code != 0 {
        return Err(ColabCliError::Command(format_cli_err(&stdout, &stderr)));
    }
    Ok(())
}

pub async fn create_session(
    proxy: &ProxyConfig,
    session_name: &str,
    gpu: Option<&str>,
    high_mem: bool,
) -> Result<String, ColabCliError> {
    let launcher = resolve_cli(proxy).await?;
    let mut args = vec!["new", "-s", session_name];
    if let Some(g) = gpu {
        args.push("--gpu");
        args.push(g);
    }
    if high_mem {
        args.push("--high-mem");
    }
    let (code, stdout, stderr) = run_cli(&launcher, proxy, &args, 180).await?;
    if code != 0 {
        return Err(ColabCliError::Command(format_cli_err(&stdout, &stderr)));
    }
    Ok(stdout.trim().to_string())
}

fn is_session_already_gone(text: &str) -> bool {
    let normalized = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    normalized.contains("not found")
        || normalized.contains("no active")
        || normalized.contains("404")
}

pub async fn stop_session(proxy: &ProxyConfig, session_name: &str) -> Result<(), ColabCliError> {
    let launcher = resolve_cli(proxy).await?;
    let (code, stdout, stderr) =
        run_cli(&launcher, proxy, &["stop", "-s", session_name], 45).await?;
    if code != 0 {
        let combined = format_cli_err(&stdout, &stderr);
        if is_session_already_gone(&combined) {
            return Ok(());
        }
        return Err(ColabCliError::Command(combined));
    }
    Ok(())
}

pub async fn stop_all_sessions(proxy: &ProxyConfig) -> Result<String, ColabCliError> {
    let launcher = resolve_cli(proxy).await?;
    let (code, stdout, stderr) = run_cli(&launcher, proxy, &["stop", "--all"], 60).await?;
    if code != 0 {
        return Err(ColabCliError::Command(format_cli_err(&stdout, &stderr)));
    }
    Ok(stdout.trim().to_string())
}

/// Executes an arbitrary bash script on a Colab runtime via `colab exec -s <session>`
/// (Jupyter kernel channel — zero contention with the OpenSSH port-forwarding tunnel).
pub async fn exec_bash(
    proxy: &ProxyConfig,
    session_name: &str,
    bash_script: &str,
    timeout_secs: u64,
) -> Result<(String, String), ColabCliError> {
    let launcher = resolve_cli(proxy).await?;
    let b64 = STANDARD.encode(bash_script.as_bytes());
    let py_wrapper = format!(
        "import base64, subprocess, sys\n\
         _s = base64.b64decode('{b64}').decode('utf-8')\n\
         _p = subprocess.run(['bash', '-s'], input=_s, text=True, capture_output=True)\n\
         if _p.stdout: sys.stdout.write(_p.stdout)\n\
         if _p.stderr: sys.stderr.write(_p.stderr)\n\
         sys.stdout.flush(); sys.stderr.flush()\n\
         if _p.returncode != 0:\n\
         \tprint(f'__COLAB_DECK_EXIT__:{{_p.returncode}}', file=sys.stderr)\n\
         \tsys.exit(_p.returncode)\n"
    );

    let cli_timeout = timeout_secs.to_string();
    let mut cmd = Command::new(&launcher.program);
    cmd.args(&launcher.prefix_args);
    cmd.args(["exec", "-s", session_name, "--timeout", &cli_timeout]);
    cmd.stdin(Stdio::piped());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    apply_proxy_env(&mut cmd, proxy);
    apply_no_window(&mut cmd);

    let mut child = cmd.spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(py_wrapper.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }

    let wait_budget = timeout_secs.saturating_add(30).max(45);
    let output = tokio::time::timeout(Duration::from_secs(wait_budget), child.wait_with_output())
        .await
        .map_err(|_| ColabCliError::Timeout(wait_budget))??;

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let combined = format!("{stdout}\n{stderr}");

    if !output.status.success() || combined.contains("__COLAB_DECK_EXIT__:") {
        return Err(ColabCliError::Command(format_cli_err(&stdout, &stderr)));
    }
    Ok((stdout, stderr))
}

/// Runs a long-lived bash script directly in the foreground of `colab exec -s <session> --timeout 0`,
/// streaming stdout/stderr lines in real time to `on_line`. Because the Colab Jupyter kernel stays
/// continuously busy for the duration of the command, Google Colab will NOT reclaim the runtime as
/// idle after 15 minutes.
pub async fn exec_bash_streaming<F>(
    proxy: &ProxyConfig,
    session_name: &str,
    bash_script: &str,
    mut on_line: F,
) -> Result<(), ColabCliError>
where
    F: FnMut(String),
{
    let launcher = resolve_cli(proxy).await?;
    let b64 = STANDARD.encode(bash_script.as_bytes());
    let py_wrapper = format!(
        "import base64, subprocess, sys\n\
         _s = base64.b64decode('{b64}').decode('utf-8')\n\
         _p = subprocess.Popen(['bash', '-s'], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, bufsize=1)\n\
         assert _p.stdin is not None and _p.stdout is not None\n\
         _p.stdin.write(_s)\n\
         _p.stdin.close()\n\
         for _line in _p.stdout:\n\
         \tsys.stdout.write(_line)\n\
         \tsys.stdout.flush()\n\
         _rc = _p.wait()\n\
         if _rc != 0:\n\
         \tprint(f'__COLAB_DECK_EXIT__:{{_rc}}', flush=True)\n\
         \tsys.exit(_rc)\n"
    );

    let mut cmd = Command::new(&launcher.program);
    cmd.args(&launcher.prefix_args);
    cmd.args(["exec", "-s", session_name, "--timeout", "0"]);
    cmd.stdin(Stdio::piped());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    cmd.kill_on_drop(true);
    apply_proxy_env(&mut cmd, proxy);
    apply_no_window(&mut cmd);

    let mut child = cmd.spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(py_wrapper.as_bytes()).await;
        let _ = stdin.flush().await;
        let _ = stdin.shutdown().await;
    }

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ColabCliError::Command("无法打开流式标准输出".to_string()))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| ColabCliError::Command("无法打开流式标准错误".to_string()))?;

    let (stderr_tx, stderr_rx) = oneshot::channel();
    tokio::spawn(async move {
        let mut buf = String::new();
        let _ = stderr.read_to_string(&mut buf).await;
        let _ = stderr_tx.send(buf);
    });

    let mut reader = BufReader::new(stdout).lines();
    let mut exit_marker: Option<String> = None;
    let mut tail_lines: Vec<String> = Vec::new();

    while let Ok(Some(line)) = reader.next_line().await {
        if line.contains("__COLAB_DECK_EXIT__:") {
            exit_marker = Some(line.clone());
        } else {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                tail_lines.push(trimmed.to_string());
                if tail_lines.len() > 8 {
                    tail_lines.remove(0);
                }
            }
        }
        on_line(line);
    }

    let status = child.wait().await?;
    let stderr_str = stderr_rx.await.unwrap_or_default();

    if !status.success() || exit_marker.is_some() {
        let out_summary = tail_lines.join(" | ");
        return Err(ColabCliError::Command(format_cli_err(
            &out_summary,
            &stderr_str,
        )));
    }
    Ok(())
}

/// Ensures a dedicated passwordless Ed25519 keypair exists inside `config_dir` for `colab ssh --proxy-mode`.
pub async fn ensure_ssh_keypair(config_dir: &Path) -> Result<(PathBuf, PathBuf), ColabCliError> {
    let priv_path = config_dir.join("colab_deck_ed25519");
    let pub_path = config_dir.join("colab_deck_ed25519.pub");
    if priv_path.exists() && pub_path.exists() {
        return Ok((priv_path, pub_path));
    }

    let mut cmd = Command::new("ssh-keygen");
    cmd.args([
        "-t",
        "ed25519",
        "-N",
        "",
        "-C",
        "colab-gpu-deck",
        "-f",
        priv_path.to_string_lossy().as_ref(),
    ]);
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    apply_no_window(&mut cmd);

    let out = cmd.output().await.map_err(|e| {
        ColabCliError::Tunnel(format!(
            "无法调用 ssh-keygen 生成 SSH 密钥（请确认已启用 Windows OpenSSH）: {e}"
        ))
    })?;
    if !out.status.success() {
        return Err(ColabCliError::Tunnel(format!(
            "ssh-keygen 生成密钥失败: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok((priv_path, pub_path))
}

fn format_path_for_proxy_cmd(p: &Path) -> String {
    let s = p.to_string_lossy().to_string();
    #[cfg(windows)]
    {
        s.replace('\\', "/")
    }
    #[cfg(not(windows))]
    {
        s
    }
}

fn quote_arg_for_proxy_cmd(arg: &str) -> String {
    if arg.contains(' ') {
        format!("\"{arg}\"")
    } else {
        arg.to_string()
    }
}

fn build_proxy_command_string(
    launcher: &ColabCliLauncher,
    session_name: &str,
    priv_key_path: &Path,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    let prog = Path::new(&launcher.program);
    parts.push(quote_arg_for_proxy_cmd(&format_path_for_proxy_cmd(prog)));
    for a in &launcher.prefix_args {
        parts.push(quote_arg_for_proxy_cmd(a));
    }
    parts.push("ssh".to_string());
    parts.push("--proxy-mode".to_string());
    parts.push("-s".to_string());
    parts.push(quote_arg_for_proxy_cmd(session_name));
    parts.push("-i".to_string());
    parts.push(quote_arg_for_proxy_cmd(&format_path_for_proxy_cmd(
        priv_key_path,
    )));
    parts.push("--force".to_string());
    parts.join(" ")
}

/// Starts a single native OpenSSH `-N -L` tunnel using `colab ssh --proxy-mode` as ProxyCommand,
/// forwarding both LLM (`local_llm_port -> 8080`) and ComfyUI (`local_comfy_port -> 8188`).
pub async fn start_port_forward_tunnel(
    proxy: &ProxyConfig,
    config_dir: &Path,
    session_name: &str,
    local_llm_port: u16,
    local_comfy_port: u16,
    probe_port: u16,
) -> Result<CliPortForwardHandle, ColabCliError> {
    let launcher = resolve_cli(proxy).await?;
    let (priv_path, _) = ensure_ssh_keypair(config_dir).await?;
    let proxy_cmd = build_proxy_command_string(&launcher, session_name, &priv_path);
    let null_dev = if cfg!(windows) { "NUL" } else { "/dev/null" };

    let mut cmd = Command::new("ssh");
    cmd.args([
        "-N",
        "-T",
        "-i",
        priv_path.to_string_lossy().as_ref(),
        "-L",
        &format!("127.0.0.1:{local_llm_port}:127.0.0.1:8080"),
        "-L",
        &format!("127.0.0.1:{local_comfy_port}:127.0.0.1:8188"),
        "-o",
        &format!("ProxyCommand={proxy_cmd}"),
        "-o",
        "ExitOnForwardFailure=yes",
        "-o",
        "StrictHostKeyChecking=no",
        "-o",
        &format!("UserKnownHostsFile={null_dev}"),
        "-o",
        "ControlMaster=no",
        "-o",
        "ControlPath=none",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=3",
        "-o",
        "LogLevel=ERROR",
        "colab-runtime",
    ]);
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::null());
    cmd.stderr(Stdio::piped());
    cmd.kill_on_drop(true);
    apply_proxy_env(&mut cmd, proxy);
    apply_no_window(&mut cmd);

    let mut child = cmd.spawn().map_err(|e| {
        ColabCliError::Tunnel(format!(
            "无法启动本地 ssh 进程（请确认已安装 OpenSSH）: {e}"
        ))
    })?;

    // Wait up to 25 seconds for local forwarded port to start listening
    for _ in 0..50 {
        if let Ok(Some(status)) = child.try_wait() {
            let mut err_text = String::new();
            if let Some(mut se) = child.stderr.take() {
                let _ = se.read_to_string(&mut err_text).await;
            }
            return Err(ColabCliError::Tunnel(format!(
                "SSH 端口转发提前退出 ({status}): {}",
                err_text.trim()
            )));
        }
        if tokio::net::TcpStream::connect(("127.0.0.1", probe_port))
            .await
            .is_ok()
        {
            return Ok(CliPortForwardHandle {
                child,
                local_llm_port,
                local_comfy_port,
            });
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    let _ = child.kill().await;
    Err(ColabCliError::Tunnel(
        "等待官方 colab ssh 端口转发建立超时（25 秒）".to_string(),
    ))
}

fn format_cli_err(stdout: &str, stderr: &str) -> String {
    let err = stderr.trim();
    let out = stdout.trim();
    if !err.is_empty() && !out.is_empty() {
        format!("{err} | {out}")
    } else if !err.is_empty() {
        err.to_string()
    } else if !out.is_empty() {
        out.to_string()
    } else {
        "未知 CLI 错误（无输出）".to_string()
    }
}

pub fn parse_usage_output(raw: &str) -> Result<CliUsageInfo, ColabCliError> {
    let mut balance: Option<f64> = None;
    let mut rate: f64 = 0.0;
    let mut active: u32 = 0;

    for line in raw.lines() {
        let lower = line.trim().to_lowercase();
        if let Some((_, rest)) = lower.split_once("current balance:") {
            if let Some(num_str) = rest.split_whitespace().next() {
                balance = num_str.parse::<f64>().ok();
            }
        } else if let Some((_, rest)) = lower.split_once("usage rate:") {
            let num_str = rest.split('/').next().unwrap_or("").trim();
            if let Ok(v) = num_str.parse::<f64>() {
                rate = v;
            }
        } else if let Some((_, rest)) = lower.split_once("active assignments:") {
            if let Ok(v) = rest.trim().parse::<u32>() {
                active = v;
            }
        }
    }

    let balance_ccu = balance.ok_or_else(|| {
        ColabCliError::Command(format!("无法解析 `colab usage` 输出: {}", raw.trim()))
    })?;
    Ok(CliUsageInfo {
        balance_ccu,
        usage_rate_per_hour: rate,
        active_assignments: active,
    })
}

pub fn parse_sessions_output(raw: &str) -> Vec<AccountAssignment> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('[') {
            continue;
        }
        let Some((name_part, rest)) = trimmed.split_once(']') else {
            continue;
        };
        let sess_name = name_part.trim_start_matches('[').trim();
        let segments: Vec<&str> = rest.split('|').map(str::trim).collect();
        let endpoint = segments.first().copied().unwrap_or("").trim();
        if endpoint.is_empty() && sess_name.is_empty() {
            continue;
        }
        let mut accelerator = "CPU".to_string();
        for seg in &segments[1..] {
            if let Some(hw) = seg.strip_prefix("Hardware:") {
                accelerator = hw.trim().to_string();
            }
        }
        let burn_rate = default_burn_rate_for_gpu(&accelerator);
        let id = if sess_name.is_empty() || sess_name == "?" {
            endpoint.to_string()
        } else {
            sess_name.to_string()
        };
        out.push(AccountAssignment {
            endpoint: id,
            accelerator,
            burn_rate_per_hour: burn_rate,
            started_at: Some(Utc::now()),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_official_colab_usage_output() {
        let sample = "Enter the authorization code: Current balance: 142.50 compute units\nUsage rate: 1.54/hr\nActive assignments: 1\n";
        let info = parse_usage_output(sample).expect("parse usage");
        assert!((info.balance_ccu - 142.5).abs() < 0.01);
        assert!((info.usage_rate_per_hour - 1.54).abs() < 0.01);
        assert_eq!(info.active_assignments, 1);
    }

    #[test]
    fn parses_official_colab_sessions_output() {
        let sample = "[deck-gpu-1] m-s-abc123 | Hardware: L4 | Shape: Standard | Variant: GPU | Status: Idle\n\
                      [?] m-s-orphan | Hardware: A100 | Shape: High-RAM | Variant: GPU\n";
        let list = parse_sessions_output(sample);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].endpoint, "deck-gpu-1");
        assert_eq!(list[0].accelerator, "L4");
        assert_eq!(list[1].endpoint, "m-s-orphan");
        assert_eq!(list[1].accelerator, "A100");
    }

    #[test]
    fn extracts_google_auth_url_and_detects_prompt() {
        let line = "  https://accounts.google.com/o/oauth2/auth?response_type=code&state=abc  ";
        assert_eq!(
            extract_auth_url(line).as_deref(),
            Some("https://accounts.google.com/o/oauth2/auth?response_type=code&state=abc")
        );
        assert!(extract_auth_url("To authorize colab-cli, visit this URL:").is_none());
        assert!(is_auth_prompt_output(
            "EOF when reading a line | Enter the authorization code:"
        ));
    }

    #[test]
    fn builds_proxy_command_for_module_launcher() {
        let launcher = ColabCliLauncher {
            program: "python".to_string(),
            prefix_args: vec!["-m".to_string(), "colab_cli.cli".to_string()],
        };
        let cmd = build_proxy_command_string(&launcher, "deck-1", Path::new("C:/keys/id_ed25519"));
        assert!(cmd.contains("-m colab_cli.cli ssh --proxy-mode -s deck-1"));
        assert!(cmd.contains("--force"));
    }

    #[test]
    fn recognizes_wrapped_404_not_found_on_stop() {
        let wrapped = "ColabRequestError: Failed to issue request GET https://colab.research.google.com/tun/m/unassign/m-s-1: Not \nFound";
        assert!(is_session_already_gone(wrapped));
        assert!(is_session_already_gone("No active sessions"));
        assert!(!is_session_already_gone("Permission denied"));
    }
}
