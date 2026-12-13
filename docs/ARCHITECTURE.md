# 系统架构与模块设计（Architecture）

本文档面向开发者与贡献者，详细说明 **Colab GPU Deck** 的模块划分、会话生命周期、原生 SSH 隧道机制、本地代理协议适配以及安全存储设计。

---

## 1. 整体分层架构

应用采用 **Tauri v2 + 纯 Rust 后端 + 零构建原生 ES Module 前端** 架构：

- **前端层（`frontend/`）**：
  - 不依赖 Vite/Webpack/Node 运行时，直接由 Tauri `frontendDist: "../frontend"` 打包内嵌。
  - 通过 `window.__TAURI__.core.invoke` 调用 Rust 命令，通过 `window.__TAURI__.event.listen` 接收后端推送的 `telemetry-update`、`config-update` 和 `log-line` 三类实时事件。
- **应用编排层（`src-tauri/src/lib.rs`）**：
  - 维护全局 `AppState`（`Vault`、`AppConfig`、`RuntimeTelemetry`、`AppLogger`、`GatewayState`、`ActiveSessionHandle`）。
  - 注册 27 个 Tauri IPC Command，管理单实例插件（`tauri-plugin-single-instance`）、外部链接打开插件（`tauri-plugin-opener`）与 Windows 系统托盘。
- **核心能力层（`src-tauri/src/core/`）**：各模块高度解耦并内置单元测试，可直接通过 `cargo test --all-targets` 离线验证。

---

## 2. 核心模块职责一览

| 模块路径 | 职责说明 |
| :--- | :--- |
| `core/models.rs` | 定义配置（`AppConfig`、`GpuPolicyConfig`、`LlmParamsConfig`、`GcsConfig`、`ProxyConfig`）、遥测（`RuntimeTelemetry`、`SessionPhase`）、账号、模型与日志数据结构及默认内置模型 |
| `core/vault.rs` | 原子化读写 `config.json`（先写 `.json.tmp` 再 `rename`）；基于 `keyring` 加互斥锁读写 Windows 凭据管理器，托管 OAuth Refresh Token、HF Token、GCS HMAC、SSH Ed25519 私钥和本地 API Key |
| `core/colab_api.rs` | 实现 Google OAuth2 PKCE 本地回环登录、`refresh_access_token`、`fetch_user_info`（剥离反 XSSI 前缀 `)]}'`）、`list_assignments`、XSRF 两步握手申卡 `assign_runtime`、`unassign_runtime`、`send_keep_alive`、严格分卡队列与指数退避算法 |
| `core/ssh_tunnel.rs` | 生成/加载 OpenSSH Ed25519 密钥对；使用 `tokio-tungstenite` 携 Colab Token 建立 WebSocket 连接，桥接内存 `tokio::io::duplex(256KB)` 给纯 Rust `russh` 客户端，实现命令执行（`exec_command`）与本地 TCP 端口转发（`start_local_forward`） |
| `core/remote_scripts.rs` | 生成远端 Bash 引导脚本：LLM 模式自动部署 `s5cmd` 与 `llama-server`（支持 GCS 优先拉取、HF `hf_transfer` 回退、`-fa on -ctk q8_0 -ctv q8_0 --jinja` 与后台异步 GCS 回传）；图像/视频模式拉起 ComfyUI；定义 3 秒硬件遥测探针 `TELEMETRY_PROBE_CMD` |
| `core/proxy_gateway.rs` | 基于 Axum 0.8 监听 `127.0.0.1:18400`，实现 Bearer API Key 鉴权、`/health`、`/v1/models`、`/v1/chat/completions`（含 SSE 透传）、`/v1/responses` 转译、`reasoning_effort` 预算映射与一键测速 |
| `core/gcs_store.rs` | 纯 Rust 实现 AWS S3 Signature Version 4（HMAC-SHA256）签名，调用 GCS XML API `list-type=2` 并使用 `quick-xml` 统计缓存模型数量与总容量 |
| `core/gdrive_store.rs` | 接入 Google Drive v3 API 获取网盘配额与缓存统计，生成 Base64 编码的 `rclone.conf`（由远端 `chmod 600` 解码落盘，避免命令行参数泄露） |
| `core/hf_hub.rs` | 直连 Hugging Face Hub REST API 检索仓库、识别无审查标签、递归解析仓库文件树并计算 GGUF/视觉/KV Cache 综合显存体检报告 |
| `core/integrations.rs` | 启动 Windows Terminal / PowerShell 并注入 OpenAI 环境变量供 Codex 使用；以无损合并方式将端点写入 WorkBuddy `providers.json` |
| `core/logger.rs` | 线程安全 500 条环形日志缓冲区 + `tokio::sync::broadcast` 实时推送通道 |

---

## 3. 会话生命周期与状态机

```mermaid
stateDiagram-v2
    [*] --> Offline
    Offline --> PollingGpu: start_session()
    PollingGpu --> ConnectingSsh: assign_runtime() 成功
    ConnectingSsh --> PollingGpu: SSH 握手失败 / 盲盒小卡拒收 -> unassign
    ConnectingSsh --> DeployingModel: nvidia-smi 验卡通过
    DeployingModel --> Online: 引导脚本完成 + 本地端口转发就绪
    Online --> Online: 每 5s SSH 遥测探针 / 活跃期 60s keep-alive / 45m 令牌自动续期
    Online --> Online: hot_restart_session() 保留 GPU 热重启
    PollingGpu --> Offline: stop_session()
    ConnectingSsh --> Offline: stop_session()
    DeployingModel --> Offline: stop_session()
    Online --> Offline: stop_session() -> unassign_runtime() + 关闭隧道
```

### 关键设计细节
1. **反盲盒二次校验**：在 `assign_runtime` 返回实例后，先通过纯 Rust SSH 执行 `TELEMETRY_PROBE_CMD` 读取真实 `nvidia-smi` 显存总量（MiB）。LLM/视频模式若开启 `reject_40gb_a100` 且总显存 `< 75 GB`，立即断开 SSH 并调用 `unassign_runtime` 释放实例，避免盲盒 40GB A100 或 24GB L4 导致大模型 OOM 或无效扣点。
2. **双端口转发策略**：
   - **LLM 模式**：将远端 `127.0.0.1:8080`（`llama-server`）转发到本地临时随机端口，然后动态更新 `GatewayState.upstream_base_url`。因此对外暴露的 `http://127.0.0.1:18400/v1` 始终保持不变，换卡或热重启时客户端无需修改任何配置。
   - **图片 / 视频模式**：直接将远端 `127.0.0.1:8188`（ComfyUI）绑定到本地 `127.0.0.1:18488`。

---

## 4. 本地代理网关协议适配

`proxy_gateway.rs` 针对主流 AI 编程工具（尤其是 Codex CLI）做了专门适配：

- **鉴权**：除 `/health` 外，其余 `/v1/*` 接口强制校验 `Authorization: Bearer <local_api_key>`。
- **Codex `/v1/responses` 转译**：将 `instructions` 转为 `system` 消息、`input`（字符串或消息数组）转为 `messages`、`tools` 原样透传，并将上游 `/v1/chat/completions` 响应封装回标准 `object: "response"` 结构。
- **推理深度映射（`reasoning_effort` → `reasoning_budget`）**：
  - `"low"` → `1024`
  - `"high"` → `8192`
  - `"xhigh"` → `24576`
  - 其他值 → `4096`
- **指标采集**：自动记录每次请求的延迟（`last_latency_ms`）、生成吞吐（`last_tokens_per_sec`）与输入 token 数（`last_prompt_tokens`），实时回显到控制台面板。

---

## 5. 数据存储与安全边界

- **普通配置文件**：位于 `directories::ProjectDirs::from("com", "colabgpudeck", "ColabGPUDeck")` 对应配置目录下的 `config.json`（Windows 下通常为 `%APPDATA%\colabgpudeck\ColabGPUDeck\config\config.json`）。采用临时文件写入 + 原子重命名防止断电损坏。
- **敏感凭据存储**：全部存入操作系统凭据保险箱（Windows 凭据管理器，服务名 `ColabGPUDeck`）：
  - `oauth_refresh_token:<account_id>`
  - `hf_token`
  - `gcs_hmac_access_key` / `gcs_hmac_secret_key`
  - `gdrive_oauth_refresh_token`
  - `ssh_ed25519_private_key`
  - `local_api_key`
- **网络暴露面**：本地网关、OAuth2 回调服务器及 SSH 转发端口全部严格绑定于 `127.0.0.1`，不向局域网暴露。
- **WebView CSP**：`tauri.conf.json` 限制 `connect-src 'self' http://127.0.0.1:* ws://127.0.0.1:*`，所有外部网络请求均由 Rust 后端完成。

---

## 6. Tauri IPC 接口总览

### Commands（前端 → 后端）
- **状态与配置**：`get_bootstrap_state`、`get_telemetry`、`set_mode_and_model`、`save_settings`
- **持久化仓库**：`save_gcs_warehouse`、`refresh_gcs_stats`、`connect_google_drive_oauth`、`import_google_drive_refresh_token`、`refresh_gdrive_stats`、`disconnect_google_drive`
- **模型与 HF**：`save_hf_token`、`search_hf_models`、`inspect_hf_repo`、`add_custom_model`、`delete_custom_model`
- **账号管理**：`add_google_account_oauth`、`import_account_refresh_token`、`refresh_all_accounts`、`switch_active_account`、`stop_account_machines`、`delete_account`
- **算力控制与联动**：`start_session`、`hot_restart_session`、`stop_session`、`run_speed_test`、`launch_codex`、`sync_workbuddy`、`open_external_url`
- **日志与退出**：`get_logs`、`clear_logs`、`request_quit`

### Events（后端 → 前端）
- `telemetry-update`：硬件遥测、会话阶段与计费状态更新
- `config-update`：配置、账号列表、模型库或 GCS 统计变更
- `log-line`：单条实时日志增量推送
