# Colab GPU Deck (Windows · 纯 Rust + Tauri v2)

轻量级 Windows 桌面控制台，将 Google Colab 云端大卡（G4 96GB / A100 80GB / H100 80GB / L4 24GB）包装为本地永久固定 OpenAI / Codex 兼容网关（`http://127.0.0.1:18400/v1`）与 ComfyUI 算力底座。

- **零运行时依赖**：纯 Rust + Tauri v2（复用 Windows 10/11 内置 Edge WebView2），无需 WSL2、无需 Python、无需 `ssh.exe`。
- **完整功能**：
  1. **控制台**：在线状态、`原生 SSH` 隧道、LLM / 图片 / 视频三模式切换、后台 GCS 上传进度、`一键关机（停止扣点）` 与 `热重启`、实时 GPU/RAM/Disk 遥测、6 格关键指标、能力徽标、`http://127.0.0.1:18400/v1` 永久固定连接与 `一键测速`、Windows 一键打开 `Codex 终端` / `同步 WorkBuddy` / `查点数余额`。
  2. **模型库**：直连 Hugging Face Hub API，支持 GGUF / ComfyUI 图片 / ComfyUI 视频检索、`只看无审查` 过滤、热门榜单、贴 HF 链接自动解析文件并做 Colab 显卡显存体检。
  3. **配置**：写代码/视频大卡（自动剔除 24GB L4 与 40GB A100 盲盒）与画图 L4 严格分卡；自动按显存选最高清量化、最高 512K 上下文、看图能力（`mmproj`）；GCS HMAC 秒装缓存仓库；网络代理（支持系统代理 / HTTP / SOCKS5）。
  4. **账号**：Google 多账号保险箱（存储于 Windows 凭据管理器），聚合全家点数余额、实时费率、在线台数，支持跨账号一键停机。
  5. **日志**：实时按模块分类输出抢卡、SSH 隧道、GCS 缓存与本地代理日志。

---

## 快速上传 GitHub 并自动编译 Windows `.exe`

本仓库已内置完整的 GitHub Actions 流水线（`.github/workflows/ci.yml` 与 `.github/workflows/release.yml`），无需在本地配置 Rust/MSVC 环境，推送到 GitHub 即可由 `windows-latest` 自动编译测试并产出成品。

### 1. 在 GitHub 上新建一个空仓库
访问 https://github.com/new 创建一个仓库（例如 `colab-gpu-deck`，不要勾选初始化 README / `.gitignore`）。

### 2. 推送代码触发自动编译
```bash
git branch -M main
git remote add origin https://github.com/<你的用户名>/colab-gpu-deck.git
git push -u origin main
```
推送完成后，进入 GitHub 仓库的 **Actions** 页面，等待约 4–6 分钟即可在 `ColabGPUDeck-Windows-Build` 中下载：
- `ColabGPUDeck-portable-win64.zip`（免安装绿色单文件 `.exe`）
- NSIS `.exe` 安装包
- `.msi` 安装包

### 3. 自动发布正式 GitHub Release
```bash
git tag v0.1.0
git push origin v0.1.0
```
会自动在仓库的 **Releases** 页面生成正式版本并附带全部 Windows 安装包与便携版压缩包。

---

## Windows 本机自行编译（可选）

确保已安装 [Rust (MSVC)](https://rustup.rs/) 与 Visual Studio Build Tools（C++ 桌面开发）：
```powershell
cargo install tauri-cli --version "^2"
cargo tauri build
```
