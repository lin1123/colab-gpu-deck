# 使用与配置指南（Setup Guide）

本文档介绍 **Colab GPU Deck** 首次使用时的完整配置流程，包括 Google OAuth2 账号登录、GCS 内网秒装缓存仓库、Hugging Face Token、本地客户端联动以及常见问题排查。

---

## 一、配置 Google 账号（必选）

Colab GPU Deck 支持多 Google 账号管理，支持 **浏览器 OAuth2 PKCE 登录（推荐）** 或 **手动导入 Refresh Token**。

### 方式一：Google Cloud 桌面应用 OAuth2 PKCE 登录

1. 打开 [Google Cloud Console](https://console.cloud.google.com/)，新建或选择一个项目。
2. 进入 **API 和服务 → OAuth 同意屏幕**：
   - 应用类型选择「外部（External）」，填写应用名称与联系邮箱。
   - 在「测试用户（Test users）」中添加你要使用的所有 Gmail 账号。
3. 进入 **API 和服务 → 凭据 → 创建凭据 → OAuth 客户端 ID**：
   - 应用类型务必选择 **桌面应用（Desktop app）**（支持自动回环地址 `http://127.0.0.1:<随机端口>/oauth2callback`）。
   - 创建完成后复制生成的 **Client ID**（以及可选的 **Client Secret**）。
4. 打开 Colab GPU Deck，切换到 **账号** 页 → 点击 **添加账号**：
   - 粘贴 `Client ID`（和可选 `Client Secret`），点击 **拉起浏览器授权登录**。
   - 程序会申请以下权限范围：
     - `openid`
     - `email`
     - `profile`
     - `https://www.googleapis.com/auth/colaboratory`
   - 在浏览器中确认授权后，本地回环监听会自动换取令牌，并将 `Refresh Token` 加密写入 **Windows 凭据管理器**。

### 方式二：直接导入 Refresh Token

如果你已通过其他桌面客户端获取了对应 OAuth Client 的 `Refresh Token`（`1//0g...`）：
1. 先在 **配置** 页填入对应的 `Google OAuth Client ID`（与可选 `Client Secret`）并保存。
2. 在 **账号** 页点击 **添加账号** → 在「方式二：导入 Refresh Token」中填入 Gmail 邮箱与 Refresh Token 并保存。

---

## 二、配置网络代理（按需）

程序访问 Google OAuth、Colab API 与 Hugging Face Hub 时，可在 **配置 → 网络代理与 OAuth / 联动配置** 中选择：

| 模式 | 说明 |
| :--- | :--- |
| `system`（默认推荐） | 自动继承 Windows 系统代理及环境变量（`HTTP_PROXY` / `HTTPS_PROXY`） |
| `manual` | 手动指定节点，支持 `http://127.0.0.1:7890` 或 `socks5://127.0.0.1:7891` |
| `direct` | 强制直连，不使用任何代理 |

> 本地推理网关 `127.0.0.1:18400` 的上游回环转发默认启用 `no_proxy()`，不会被代理劫持。

---

## 三、配置 Hugging Face Token（推荐）

配置 HF Read Token 可大幅提升大文件权重下载速度，并支持检索/拉取需要申请访问权限的门控模型（Gated Models）：

1. 登录 [Hugging Face Settings → Access Tokens](https://huggingface.co/settings/tokens)，创建一个 **Read** 权限令牌（`hf_...`）。
2. 在 Colab GPU Deck 中切换到 **模型库** 页 → 点击右上角 **Token** → 粘贴并点击 **验证并保存**。
3. 程序会调用 `/api/whoami-v2` 校验有效性，并将令牌安全写入 Windows 凭据管理器。

### 添加自定义模型并做显存体检
1. 在 **模型库** 页点击 **添加模型**，选择类型（`GGUF` / `ComfyUI 图片` / `ComfyUI 视频`）。
2. 输入关键词搜索，或直接粘贴完整的 HF 仓库链接（如 `https://huggingface.co/owner/repo`）或 `owner/repo`。
3. 点击目标仓库后，程序会自动扫描仓库文件树：
   - 对 LLM 仓库：提取所有 `.gguf` 量化版本（`Q8_0` / `Q6_K` / `Q4_K_M` 等）及 `mmproj` 视觉投影文件，结合当前上下文长度估算 KV Cache 与总显存占用，并标注是否适配 `A100 80GB` 或 `G4 96GB`。
   - 选择合适的量化版本后点击 **加入模型库**，即可在控制台一键启动。

---

## 四、配置云端持久化仓库（Google Drive 免费大网盘 / GCS 私有桶）

Colab 每次分配到的虚拟机磁盘均为临时环境，关机或断连后临时文件会被销毁。本工具提供 **两种云端持久化方案**，在「配置 → 云端持久化仓库」中自由切换：

### 方案 A：Google Drive 大网盘模式（推荐 · \$0 额外费用）

如果你已有较大容量的 Google Drive（如 Google One 2TB 套餐），**无需购买付费 GCS 存储桶**：

1. **前置准备（Google Cloud Console）**：
   - 在你创建 OAuth 桌面客户端的同一个 Google Cloud 项目中，进入 **API 和服务 → 已启用的 API 和服务 → 启用 API 和服务**，搜索并启用 **Google Drive API**。
2. **绑定大容量网盘账号**：
   - 在 Colab GPU Deck 切换到 **配置** 页 → **云端持久化仓库** 选择 **Google Drive（免费大网盘）** → 点击 **绑定网盘**。
   - 按使用习惯选择权限模式：
     - 若你希望**手动把大模型权重上传到 Google 云端硬盘**并由本软件扫描加载，请选择 **完整读写 (`drive`)**；
     - 若你仅希望由本软件自动从 Hugging Face 下载并缓存到网盘，不读取网盘其他文件，请选择 **最小权限 (`drive.file`)**。
   - 令牌加密保存在 Windows 凭据管理器，关机前也会自动擦除 Colab 临时盘上的 `rclone.conf`。
3. **网盘目录结构与模型导入**：
   - `ColabGPUDeck/models/<模型名>/`：大语言模型 GGUF（支持单文件与 `*-00001-of-*.gguf` 分片）及 `mmproj` 视觉投影权重
   - `ColabGPUDeck/comfy_models/<模型名>/`：ComfyUI 图片 / 视频模型权重（支持平铺或按 `checkpoints`/`diffusion_models`/`vae`/`text_encoders`/`loras` 子目录存放，开机自动配置 `extra_model_paths.yaml` 与符号链接归位）
   - `ColabGPUDeck/comfy_outputs/`：ComfyUI 生成的图片/视频成品（15 秒本地零请求变更检测 + `--min-age 3s` 防半截文件上传 + 关机前强制刷盘，**永不删除历史作品**）
   - `ColabGPUDeck/comfy_user/`：ComfyUI 工作流与用户配置（开机自动恢复，运行时增量备份）
   - **一键导入网盘已有模型**：将权重放入上述目录后，在 **模型库** 点击右上角 **「☁ 扫云盘」** 即可自动识别模型大小与文件并一键收录，无需重复从 Hugging Face 下载。
   - **CPU 省点搬运入盘（强烈推荐）**：不想用高价 GPU（13–15 点/时）干等下载大模型时，可在控制台点击 **「☁ CPU 省点搬运到网盘」**（或在模型库卡片点 **「☁ CPU入盘」**），程序会先用低费率 CPU 实例（≈0.07 点/时）从 HF 高速拉取权重并上传到 Google 云端硬盘，传完自动关停 CPU；之后随时点 **「▶ 一键抢卡启动」** 切显卡部署并分发本地 API，或直接点 **「⚡ CPU入盘 → 切GPU部署」** 全自动衔接两步。

### 方案 B：GCS HMAC 模型秒装仓库（可选 · GCP 按量付费）

若追求同区域约 30 秒极速秒装，可切换至 **GCS 存储桶**：
1. 在 Google Cloud Storage 中创建一个私有存储桶（建议区域选 `us-central1` 等与 Colab 机房就近的区域，记录桶名如 `gs://my-colab-models`）。
2. 进入 **Cloud Storage → 设置 → 互操作性（Interoperability）**，为服务账号或用户创建一组 **HMAC 密钥**，获取：
   - **Access ID**（通常以 `GOOG1E...` 开头）
   - **Secret Key**
3. 在 Colab GPU Deck 切换到 **配置** 页 → **云端持久化仓库** 选择 **GCS 存储桶** → 点击 **换仓库**：
   - 桶名称：`gs://<你的桶名>`
   - Endpoint：`https://storage.googleapis.com`（默认）
   - 区域：`auto`（或你的存储桶区域）
   - 填入 HMAC Access ID 与 Secret Key，点击 **测试连接并保存**。
4. 勾选「开机启用 GCS 秒装缓存」即可生效。

---

## 五、接入本地 AI 客户端与 ComfyUI

### 1. Codex CLI（一键启动）
在 **控制台** 点击 **Codex 终端**，程序会自动启动 Windows Terminal（若未安装则回退至 PowerShell），并预先注入以下环境变量：
```powershell
$env:OPENAI_BASE_URL = "http://127.0.0.1:18400/v1"
$env:OPENAI_API_KEY  = "sk-colab-..."
$env:OPENAI_MODEL    = "<当前模型 ID>"
```
若本机已安装 `codex` CLI 会自动进入交互界面；否则终端保持开启，可直接运行任意依赖 OpenAI 环境变量的工具。

### 2. WorkBuddy（一键同步）
在 **控制台** 点击 **同步 WorkBuddy**，程序会将 `colab-gpu-deck` 提供商安全合并写入 `%USERPROFILE%\.workbuddy\providers.json`（可在「配置」页自定义路径），不会覆盖你已有的其他 Provider 或主题设置。

### 3. 其他 OpenAI 兼容客户端（Cursor / Continue / Cline / OpenAI SDK 等）
在客户端的自定义 OpenAI 提供商中填入控制台展示的永久固定连接：
- **Base URL**：`http://127.0.0.1:18400/v1`
- **API Key**：控制台展示的 `sk-colab-...`（点击眼睛图标可查看，点击「复制」一键复制）
- **Model ID**：控制台当前选中的 Model ID（也可随时调用 `GET /v1/models` 获取）

网关支持的端点：
- `GET /health`：检查本地网关及远端上游是否在线（无需鉴权）
- `GET /v1/models`：返回当前在线模型 ID
- `POST /v1/chat/completions`：完整支持流式（SSE）与非流式推理、工具调用、多模态看图，以及 `reasoning_effort`（`low` / `high` / `xhigh`）自动映射
- `POST /v1/responses`：兼容 OpenAI Responses API（Codex CLI 使用），自动转译至远端 `llama-server`

### 4. ComfyUI（图片 / 视频模式）
当控制台选择 **图片模型** 或 **视频模型** 并上线后，远端 ComfyUI（8188 端口）会通过原生 SSH 隧道自动映射到本地：
- 访问地址：`http://127.0.0.1:18488`
- 可在控制台直接点击 **打开面板** 在默认浏览器中打开。

---

## 六、常见问题排查（Troubleshooting）

1. **提示 `Google 未返回 refresh_token`**
   - Google OAuth 通常只在首次授权时返回 `refresh_token`。请访问 [Google 账号第三方应用权限页](https://myaccount.google.com/permissions) 移除旧授权后，再通过本应用重新授权。
2. **日志显示 `HTTP 429` / `503` 或长期处于「温和巡逻抢卡中」**
   - 说明当前目标大卡（G4/A100/H100）库存紧张或触发 Google 限流。程序会自动按指数退避策略降频重试以规避账号风控，可在「配置」页适当调大巡逻间隔（默认 90 秒）。
3. **日志显示「命中盲盒小卡，已按策略拒收」**
   - 写代码与视频模式下默认开启反盲盒校验（要求实测显存 `>= 75 GB`），若 Google 分配了 40GB A100 或 24GB L4，程序会自动释放该实例防止误扣点并继续寻找 80GB/96GB 大卡。
4. **本地固定端口 `18400` 监听失败**
   - 检查是否有其他程序占用了 `127.0.0.1:18400`（可在 PowerShell 中运行 `netstat -ano | findstr 18400` 查看）。
5. **关闭窗口后程序仍在运行？**
   - 这是预期行为：点击右上角窗口关闭按钮会隐藏至 **Windows 系统托盘** 保持隧道与代理不断线。如需完全退出，请点击界面顶部电源按钮 `⏻` 或右键托盘图标选择「退出程序」。
