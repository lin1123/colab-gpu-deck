# Changelog

All notable changes to **Colab GPU Deck** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- **Google Drive 持久化仓库（`rclone` 零额外费用方案）**：
  - 新增独立的大容量 Google Drive 账号 OAuth2 PKCE 授权与 Refresh Token 导入（令牌存入 Windows 凭据管理器，多 Colab 算力账号共享同一网盘）。
  - 在「配置」页支持自由切换 `Google Drive（免费大网盘）` 与 `GCS 存储桶（GCP 付费）`，实时展示网盘容量与已缓存模型统计。
  - LLM（GGUF + `mmproj`）与 ComfyUI（图片 / 视频模型）全面接入 Google Drive 缓存读写（先高速拉取到本地 NVMe SSD 再推理，避免 FUSE 挂载卡顿）。
  - ComfyUI 新增历史工作流开机自动恢复、每 30 秒后台增量备份（`rclone copy`，绝不误删历史作品）以及关机释放实例前强制同步（`FLUSH_SYNC_CMD`）。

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
