# Changelog

All notable changes to **Colab GPU Deck** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- **Google Drive 持久化仓库与全流程闭环（`rclone` 零额外费用方案）**：
  - 支持在绑定网盘时选择 `完整读写 (drive)`（可读取用户手动上传至网盘的权重）或 `最小权限 (drive.file)`，令牌存入 Windows 凭据管理器。
  - 模型库新增 **「☁ 扫云盘」** 一键扫描并导入 Google 云端硬盘中的 LLM / 图片 / 视频权重目录（支持纯云盘 `gdrive://` 来源，无需依赖 Hugging Face）。
  - 连接显卡后自动从 Google Drive 下载并完成安装配置：LLM 自动识别单文件/分片 GGUF 与 `mmproj` 并执行 `8080/health` 校验；ComfyUI 自动安装 `imageio-ffmpeg`、生成 `extra_model_paths.yaml` 并智能符号链接归位各类权重子目录，等待 `8188` 端口就绪。
  - 图片/视频生成作品采用 15 秒本地零请求变更检测 + `--min-age 3s` 防半截文件上传自动增量回传至 `comfy_outputs/`；控制台实时展示已上传作品数与最新文件名，并提供「☁ 立即同步」与「📂 打开云盘作品」快捷入口，关机前强制刷盘并擦除远端 `rclone.conf`。
- **P0 / P1 / P2 可靠性、同步与性能全面修复**：
  - **P0**：验卡成功后部署前立即注册 `handle.runtime`（杜绝部署中点击关机漏释放 GPU 扣点）；远端 `llama-server` 改为优先下载 Linux CUDA 预编译包并通过包装脚本保留同目录 `.so` 动态库与 `--version` 校验；强制校验远端部署脚本退出码与 `8080/health`、`8188/system_stats` 就绪状态（失败自动释放显卡止损不再假在线）；原生 SSH-over-WebSocket 隧道补齐 HTTP `CONNECT` 与 SOCKS5 代理拨号支持。
  - **P1**：彻底修复 ComfyUI `sync_outputs.sh` 的 `--min-age 3s` + `CUR_HASH` 竞态漏传与 `|| true` 假成功问题（仅哈希已稳定文件，校验 `rclone` 真实退出码并失败自动重试）；修复 Codex `/v1/responses` 在 `stream: true` 时返回空内容问题；增加在线监控与 CPU 搬运 SSH 连续 3 次失联自动断开检测；修复跨模式热重启互斥停旧引擎、补建端口转发与状态更新；移除 ComfyUI `extra_model_paths.yaml` 重复挂载改用纯智能分类软链；支持 HF 分片 GGUF（`*-00001-of-*.gguf`）自动整组拉取；补齐 Google Drive 目录分页、改根目录清旧 `outputs_folder_id` 与退出前权重上传提醒。
  - **P2**：Google Drive 大模型拉取启用 `--fast-list --multi-thread-streams 4 --multi-thread-cutoff 64M` 单文件多线程提速并解析 `rclone --stats-one-line` 真实上传百分比；ComfyUI 安装自动过滤 `torch`/`torchvision`/`torchaudio` 避免重装；CPU 搬运探针合并为单 SSH 通道；WebSocket 转发泵改用 `BytesMut` 零拷贝缓冲；补齐流式 `/v1/chat/completions` 真实 `tokens/s` 与 `prompt_tokens` 统计。
- **两段式 CPU 省点搬运 → 切 GPU 一键部署 API**：
  - 新增 `colab_api::assign_cpu_runtime`、`build_cpu_stage_model_script` 与 `stage_model_via_cpu` 命令：先连接低费率 Colab CPU 实例（≈0.07 点/时）下载 HF 大模型并上传至 Google Drive / GCS，实时回传磁盘与入盘进度，完成后自动关停 CPU 并刷新网盘缓存统计。
  - 控制台新增 **「☁ CPU 省点搬运到网盘」** 与 **「⚡ CPU入盘 → 切GPU部署」** 按钮（模型库卡片同步新增 **「☁ CPU入盘」**），支持搬完自动切 GPU 部署并分发 `http://127.0.0.1:18400/v1` 本地固定 API。

### Changed & Fixed
- **性能优化**：
  - 在 `AppState` 中缓存复用 `reqwest::Client`（按代理配置键控）并开启连接池与 TCP Keep-Alive，消除原先 15 处每次请求重建 TLS 根证书与连接池的开销；批量刷新多账号合并单次落盘。
  - Google Drive 缓存目录容量统计改为 4 并发有界查询，降低 N+1 串行延迟。
  - SSH 遥测探针周期从 3 秒优化为 5 秒；前端控制台改为局部 DOM 就地更新（不再打断下拉选框与文本复制），日志页改为单行增量追加。
  - 消除 `proxy_gateway.rs` 运行时 `RwLock::read().unwrap()` 的潜在 panic。
- **稳定性与合规护栏**：
  - 修复会话运行超过 1 小时后 OAuth `access_token` 过期导致保活与关机释放（`unassign_runtime`）静默 401 失败的严重隐患：改为每 45 分钟主动续期，关机遇 401 自动续期重试并显式告警。
  - `keep-alive` 改为真实活跃度门控（追踪本地网关与 SSH 端口转发流量），连续空闲超过 20 分钟自动停止发送保活。
  - 申卡轮询增加硬上限（单次最多 6 轮、连续拒收盲盒卡最多 3 次、最小间隔 60 秒、候选间隔 5 秒），遇 HTTP 429/503 立即终止本轮其余候选并退避。

## [0.1.0] - 2026-12-13

### Added
- **Tauri v2 + Pure Rust Windows Desktop App**：零外部运行时依赖（无需 WSL2 / Python / `ssh.exe`），支持单实例防重复打开与 Windows 系统托盘驻留。
- **Google Colab 调度与反盲盒机制**：
  - 支持 Google OAuth2 PKCE 本地回调登录与 Refresh Token 导入。
  - 多账号保险箱（基于 Windows 凭据管理器）聚合全部账号余额、实时扣点速率、在线实例数，支持跨账号一键关停。
  - 严格分卡策略：写代码/视频任务默认 `G4 → A100 → H100` 并通过 `nvidia-smi` 自动拒收 24GB L4 / 40GB A100 盲盒；画图任务默认锁定 L4 24GB。
  - 温和巡逻抢卡与 HTTP 429/503 指数退避，内置 60 秒 Colab `keep-alive` 心跳。
- **纯 Rust 原生 SSH 隧道**：基于 `tokio-tungstenite` + `russh` 直连 Colab `/colab/ssh` WebSocket，提供命令执行、3 秒实时硬件遥测（GPU/VRAM/RAM/Disk/GCS 上传进度）及本地 TCP 端口转发。
- **本地永久固定推理网关（`127.0.0.1:18400/v1`）**：
  - 兼容 `/health`、`/v1/models`、`/v1/chat/completions`（含 SSE 流式输出）及 Codex `/v1/responses` 接口。
  - 自动将 `reasoning_effort`（`low` / `high` / `xhigh`）映射为 `reasoning_budget`。
  - 本地随机生成 `sk-colab-...` Bearer API Key 鉴权与一键测速。
  - ComfyUI 图像/视频引擎自动映射至本地 `http://127.0.0.1:18488`。
- **Hugging Face 模型库与显存体检**：直连 HF Hub API 检索 GGUF / ComfyUI 模型，支持直接贴链接解析仓库、自动识别 `mmproj` 视觉投影文件并估算显存占用。
- **GCS HMAC 内网秒装缓存**：原生 AWS S3 SigV4 签名查询存储桶统计，远端通过 `s5cmd` 实现缓存命中极速启动与首次下载后后台异步入库。
- **Windows 工具联动**：一键拉起预注入环境变量的 Windows Terminal / PowerShell Codex 终端，一键安全合并同步 WorkBuddy `providers.json`。
- **GitHub Actions 自动化流水线**：Push/PR 自动执行 `fmt`、`clippy`、`cargo test` 并产出便携版 `.zip` / NSIS `.exe` / `.msi`；推送 `v*` 标签自动发布正式 GitHub Release。
