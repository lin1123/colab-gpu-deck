# Colab GPU Deck

[![Platform](https://img.shields.io/badge/Platform-Windows%20x64-0078D6?logo=windows)](https://github.com)
[![Tech](https://img.shields.io/badge/Built%20with-Rust%20%2B%20Tauri%20v2-orange?logo=rust)](https://v2.tauri.app/)
[![License](https://img.shields.io/badge/License-MIT-green.svg)](./LICENSE)

轻量级 Windows 桌面控制台，将 Google Colab 云端算力卡（**G4 96GB / A100 80GB / H100 80GB / L4 24GB**）封装为本地永久固定的 **OpenAI / Codex 兼容推理网关**（`http://127.0.0.1:18400/v1`）与 **ComfyUI 图像/视频生成底座**（`http://127.0.0.1:18488`）。

- **零运行时依赖**：纯 Rust 后端 + Tauri v2 前端（复用 Windows 10/11 内置 Edge WebView2），无需 WSL2、无需本地 Python、无需外部 `ssh.exe`。
- **开箱即用的云端编译**：内置 GitHub Actions 流水线，无需本地安装 Rust/MSVC，推送代码即可自动产出 NSIS 安装包、MSI 安装包与绿色免安装便携版。

---

## 核心特性

### 1. 控制台（Console）
- **三模式一键切换**：支持 **大语言模型（`llama-server`）**、**图片模型（ComfyUI）**、**视频模型（ComfyUI）**。
- **纯 Rust 原生 SSH 隧道**：通过 `tokio-tungstenite` + `russh` 直连 Colab `/colab/ssh` WebSocket 通道，支持内存级本地端口转发、每 45 分钟 OAuth 令牌自动续期，以及仅在真实用户活跃期内（空闲超 20 分钟自动停止）触发的保活心跳。
- **实时遥测与计费监控**：每 5 秒通过 SSH 探针拉取远端 `nvidia-smi`、内存、磁盘与后台上传进度，前端采用局部就地更新不打断交互；实时展示 GPU 算力/温度/功耗、VRAM/RAM/Disk 占用、账户余额、扣点速率、本次耗时与耗点估算。
- **一键关机 & 保留显卡热重启**：关机时主动调用 Colab `unassign` 接口释放实例停止扣点；切换模型或参数时支持保留当前 GPU 热重启服务。
- **两段式省点搬运（CPU 入盘 → 切 GPU 秒部署）**：支持先申请低费率 Colab CPU 实例（≈0.07 点/时）从 Hugging Face 下载大模型权重并上传至 Google 云端硬盘（传完自动关停 CPU），再点击 **「一键抢卡启动」** 或直接点 **「⚡ CPU入盘 → 切GPU部署」** 无缝切显卡部署并分发本地固定 API。
- **永久固定连接（配一次永不改）**：本地网关固定监听 `http://127.0.0.1:18400/v1`，内置 `sk-colab-...` 本地 API Key 鉴权与一键测速，支持直接打开 **Codex 终端** 或 **同步 WorkBuddy 配置**。

### 2. 模型库（Models）
- **直连 Hugging Face Hub API**：支持按类型（GGUF / ComfyUI 图片 / ComfyUI 视频）、热门标签（GLM / Qwen / DeepSeek / Llama）及「只看无审查」筛选检索，也支持直接粘贴 Hugging Face 仓库 URL 或 `owner/repo`。
- **Colab 显卡显存自动体检**：自动解析仓库内所有 `.gguf` 量化版本及多模态视觉投影文件（`mmproj`），结合上下文长度与 KV Cache 开销估算显存占用，并给出适配 L4 24GB / A100 80GB / G4 96GB 的推荐结果。

### 3. 策略与缓存配置（Settings）
- **严格分卡与反盲盒机制**：写代码 / 视频任务默认只保留 80GB/96GB 旗舰大卡（`G4 → A100 → H100`），通过 `nvidia-smi` 实测显存自动拒收 24GB L4 与 40GB A100 盲盒；画图任务默认锁定高性价比 24GB L4。
- **温和巡逻防风控**：支持自定义巡逻间隔（默认 90 秒带随机抖动），遇到 HTTP `429` / `503` 自动执行指数退避。
- **双云端持久化仓库（免费 Google Drive 优先 / GCS 可选）**：
  - **Google Drive 大网盘闭环（推荐 · \$0 额外费用）**：
    - 支持两种权限模式：`完整读写 (drive)`（直接读取你手动上传到网盘的权重目录）与 `最小权限 (drive.file)`（仅访问本软件自动创建的目录）；模型库支持 **「☁ 扫云盘」一键发现并收录网盘权重**。
    - 连接显卡后自动通过 `rclone`（`--tpslimit 4`）将权重拉取至 Colab 本地盘并完成安装配置：LLM 自动识别单文件/分片 GGUF（`*-00001-of-*.gguf`）及 `mmproj` 并做 `8080/health` 校验；ComfyUI 自动安装 `imageio-ffmpeg`、生成 `extra_model_paths.yaml` 与智能符号链接归位（`checkpoints` / `diffusion_models` / `vae` / `text_encoders` / `loras` / `clip_vision`）并做 `8188` 就绪校验。
    - 生成图片或视频时，后台每 **15 秒**做本地零请求变更检测，发现新成品后以 `--min-age 3s`（防上传半截文件）自动增量上传回 `ColabGPUDeck/comfy_outputs/`，控制台实时展示已上传作品数与最新文件名，支持一键「立即同步」与「打开云盘作品」，关机前强制刷盘并擦除远端凭证。
  - **GCS HMAC 内网秒装仓库（付费可选）**：原生实现 AWS S3 SigV4 签名直连 Google Cloud Storage XML API，远端通过 `s5cmd` 同区约 30 秒秒装缓存权重。
- **网络代理与推理参数**：支持系统代理 / 手动 HTTP & SOCKS5 / 直连三种模式；支持最高 512K 独享上下文、`q8_0` KV Cache 量化、Flash Attention 及多模态看图开关。

### 4. 多账号保险箱（Accounts）
- **安全凭据托管**：所有敏感信息（Google OAuth Refresh Token、Hugging Face Token、GCS HMAC 密钥、SSH Ed25519 私钥、本地网关 API Key）均存入 **Windows 凭据管理器**（基于 `keyring`），本地配置文件不存明文密钥。
- **全家账单聚合**：支持浏览器 OAuth2 PKCE 一键授权登录或手动导入 Refresh Token，无需切换账号即可查看全部账号点数余额、实时费率与在线台数，并支持跨账号一键关停计费机器。

### 5. 模块化日志（Logs） & 系统托盘
- 实时按模块（`抢卡` / `SSH` / `远端部署` / `GCS` / `网关` / `账号` / `联动` / `系统`）分流显示日志，支持一键复制与清空。
- 关闭主窗口默认最小化至 Windows 系统托盘后台运行；退出时若检测到活跃会话或计费实例，会提示是否一并关机停扣点。

---

## 系统架构概览

```mermaid
flowchart LR
    Client["Codex CLI / WorkBuddy / OpenAI 客户端"] -->|http://127.0.0.1:18400/v1| GW["本地 Axum 固定网关"]
    Browser["本地浏览器"] -->|http://127.0.0.1:18488| SSH["纯 Rust 原生 SSH 隧道 (russh + WS)"]
    UI["Tauri v2 桌面界面 (WebView2)"] <-->|IPC & Events| Core["Rust 核心调度引擎"]
    Core --> Vault["Windows 凭据管理器 & config.json"]
    Core --> ColabAPI["Google Colab API (抢卡 / 查余额 / 释放)"]
    Core --> HF["Hugging Face Hub API"]
    Core --> Storage["Google Drive API / GCS XML API"]
    GW --> SSH
    SSH <-->|wss://.../colab/ssh| VM["Google Colab GPU VM (llama-server / ComfyUI)"]
    VM <-->|rclone 缓存 & 作品同步 / s5cmd| Storage
    VM <-->|hf_transfer| HF
```

更多技术细节请参阅 [架构与模块说明](docs/ARCHITECTURE.md)。

---

## 分卡策略与默认扣点参考

| 任务模式 | 默认策略 | 显存验卡门槛 | 典型 GPU 扣点速率（CCU/小时） |
| :--- | :--- | :--- | :--- |
| 大语言模型（LLM） | `G4 → A100 → H100` | `>= 75 GB`（自动拒收 24GB L4 / 40GB A100 盲盒） | H100 `15.0` / G4 (RTX PRO 6000) `14.2` / A100 `13.1` |
| 视频生成（Video） | `G4 → A100 → H100` | `>= 75 GB` | 同上 |
| 图片生成（Image） | `L4`（可切换 A100/H100） | `>= 20 GB` | L4 `1.54`（T4 `1.17`） |

> 实际费率以 Google Colab 实时返回数据为准，上述为默认参考值。

---

## 快速开始（终端用户）

### 1. 获取 Windows 安装包
前往本仓库的 **Releases**（或 **Actions** 构建产物）下载任一版本：
- **NSIS 安装包（`.exe`）**：推荐日常桌面安装使用
- **MSI 安装包（`.msi`）**：适合企业或静默部署
- **绿色便携版（`ColabGPUDeck-portable-win64.zip`）**：解压即用，单文件 `ColabGPUDeck.exe`

### 2. 首次使用配置步骤
1. **配置 Google 账号**：进入「账号」页点击 **添加账号**，填入 Google Cloud 桌面应用类型的 OAuth2 `Client ID` 拉起浏览器授权（或直接导入已有 `Refresh Token`）。
2. **可选配置**：
   - 在「模型库」页点击 **Token** 填入 Hugging Face Read Token，解锁门控模型与高速下载。
   - 在「配置」页的 **云端持久化仓库** 中优先选择 **Google Drive（免费大网盘）**，点击 **绑定网盘** 一键授权你的大容量谷歌网盘，即可自动缓存 LLM/ComfyUI 模型并每 30 秒 + 关机前自动备份 ComfyUI 作品与工作流（也支持切换为付费 **GCS 存储桶**）。
3. **启动算力**：回到「控制台」选择模式与模型，点击 **一键抢卡启动**，等待验卡与部署完成。
4. **接入客户端**：
   - 点击 **Codex 终端** 或 **同步 WorkBuddy** 一键接入；
   - 或在任意 OpenAI 兼容工具中配置：
     - `Base URL`: `http://127.0.0.1:18400/v1`
     - `API Key`: 控制台显示的 `sk-colab-...`
     - `Model ID`: 控制台显示的当前模型 ID（支持 `/v1/chat/completions` 与 Codex `/v1/responses`）

详细图文配置指引与常见问题排查，请参阅 [使用与配置指南](docs/SETUP_GUIDE.md)。

---

## 推送到 GitHub 自动编译与发布

本仓库已内置完整的 GitHub Actions 流水线（[`.github/workflows/ci.yml`](.github/workflows/ci.yml) 与 [`.github/workflows/release.yml`](.github/workflows/release.yml)），无需在本地配置 Rust/MSVC 环境，推送至 GitHub 即可由 `windows-latest` 自动完成检查、测试与打包。

### 1. 推送主分支触发 CI 构建
```powershell
git branch -M main
git remote set-url origin https://github.com/<你的用户名>/colab-gpu-deck.git
git push -u origin main
```
推送完成后，在 GitHub 仓库的 **Actions → Windows CI & Portable Build** 页面等待约 4–6 分钟，即可下载 `ColabGPUDeck-Windows-Build` 产物（包含便携版 `.zip`、NSIS `.exe` 与 `.msi`）。

### 2. 打 Tag 自动发布正式 Release
```powershell
git tag v0.1.0
git push origin v0.1.0
```
触发 `Release Windows Build` 后，系统会自动在仓库 **Releases** 页面创建正式版本并附带全部 Windows 安装包与便携版压缩包。

---

## 本机开发环境构建（可选）

### 环境要求
- Windows 10 / 11 (x64)（系统内置 Edge WebView2）
- [Rust (MSVC 工具链)](https://rustup.rs/)
- Visual Studio Build Tools（勾选「使用 C++ 的桌面开发」）

### 常用命令
```powershell
# 安装 Tauri v2 CLI
cargo install tauri-cli --version "^2"

# 运行全部单元测试与静态检查
cd src-tauri
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets

# 本地开发运行
cd ..
cargo tauri dev

# 构建 Windows 安装包（NSIS + MSI）
cargo tauri build --bundles nsis,msi
```

---

## 项目目录结构

```text
colab-gpu-deck/
├── .github/workflows/
│   ├── ci.yml                  # Push / PR 自动检查、单元测试与 Windows 打包
│   └── release.yml             # Tag (v*) 自动编译并发布 GitHub Release
├── docs/
│   ├── ARCHITECTURE.md         # 系统架构、状态机与 IPC/API 设计说明
│   └── SETUP_GUIDE.md          # Google OAuth、GCS HMAC、HF 与客户端配置指南
├── frontend/                   # 零构建依赖的原生 ES Module 前端
│   ├── index.html
│   ├── app.js                  # 全局状态、IPC 桥接、事件监听与导航
│   ├── styles.css
│   └── views/
│       ├── console.js          # 控制台（状态、遥测、连接信息、联动按钮）
│       ├── models.js           # 模型库与 Hugging Face 检索/显存体检
│       ├── settings.js         # 分卡策略、LLM 参数、GCS 仓库与代理配置
│       ├── accounts.js         # 多账号保险箱与全家账单
│       └── logs.js             # 模块化实时日志面板
├── src-tauri/
│   ├── Cargo.toml              # Rust 依赖与 Release 优化配置
│   ├── tauri.conf.json         # Tauri v2 窗口、CSP 与 Windows 打包配置
│   ├── capabilities/           # Tauri 权限声明
│   ├── icons/                  # 应用与系统托盘图标
│   └── src/
│       ├── main.rs             # Windows GUI 入口
│       ├── lib.rs              # Tauri 命令、会话编排、3 秒遥测循环与托盘
│       └── core/
│           ├── colab_api.rs    # Google OAuth PKCE、Colab 申卡/释放/保活与反盲盒校验
│           ├── ssh_tunnel.rs   # 纯 Rust russh over WebSocket 与本地端口转发
│           ├── proxy_gateway.rs# 本地 Axum OpenAI / Codex 兼容代理网关
│           ├── remote_scripts.rs# 远端 llama-server / ComfyUI 引导与探针脚本生成
│           ├── gcs_store.rs    # GCS XML API SigV4 签名与仓库统计
│           ├── gdrive_store.rs # Google Drive API 配额/缓存统计与 rclone 配置生成
│           ├── hf_hub.rs       # Hugging Face 检索与 Colab 显存体检算法
│           ├── integrations.rs # Windows Terminal Codex 联动与 WorkBuddy 配置同步
│           ├── vault.rs        # 原子化 config.json 与 Windows 凭据管理器封装
│           ├── models.rs       # 核心数据结构与默认内置模型定义
│           └── logger.rs       # 环形缓冲区实时广播日志
├── CHANGELOG.md                # 版本变更记录
├── CONTRIBUTING.md             # 贡献指南
└── LICENSE                     # MIT 开源许可证
```

---

## 文档导航

- [使用与配置指南](docs/SETUP_GUIDE.md) — Google OAuth Client ID、GCS HMAC、Hugging Face Token 与客户端接入教程
- [系统架构说明](docs/ARCHITECTURE.md) — 核心模块职责、原生 SSH 隧道原理、本地网关协议适配与 Tauri IPC 接口
- [贡献指南](CONTRIBUTING.md) — 本地开发规范、测试要求与提交流程
- [更新日志](CHANGELOG.md) — 各版本新增与变更说明

---

## 合规声明与风险提示

- **非官方客户端与接口风险**：本工具通过 Google Colab 内部隧道接口（`colab.pa.googleapis.com` / `colab.research.google.com/tun/m`）连接算力，**并非 Google 官方支持的公开稳定 API**。Google 随时可能调整接口或对非官方客户端加以限制，任何情况下均**无法保证绝对不触发限流或封禁**。
- **仅限合规付费交互使用**：请务必遵守 Google Colab 服务条款、FAQ 及生成式 AI 禁止使用政策：
  - 强烈建议仅在**已购买 Compute Units 的付费账号（Colab Pro / Pro+ / Pay-As-You-Go）**上用于个人交互式开发与研究，避免在免费版运行 WebUI 或长时间后台推理服务。
  - **严禁**利用多账号功能轮换免费额度或绕过 Google 的动态使用限制；多账号管理仅用于查看自有合规账号余额与及时关机防误扣点。
  - 程序内置了单次轮询上限（6 轮）、盲盒拒收上限（3 次）、429/503 立即熔断退避以及空闲超 20 分钟自动停止 `keep-alive` 等护栏，但仍请勿高频手动反复申卡/退卡。
- **计费与内容责任**：云端 GPU 会持续消耗 Google Colab 计算单元，使用完毕后请通过控制台「一键关机」或 Colab 官方网页核实实例已释放；下载和使用第三方 Hugging Face 模型及 Google Drive 存储内容请遵守对应许可协议与相关法律法规。

## 许可证

本项目基于 [MIT License](./LICENSE) 开源。
