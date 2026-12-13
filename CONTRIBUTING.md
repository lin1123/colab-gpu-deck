# 贡献指南（Contributing Guide）

感谢你关注并参与 **Colab GPU Deck** 的开发！以下是本地开发、代码规范与提交流程说明。

## 开发环境准备

1. **操作系统**：Windows 10 / 11 (x64)
2. **Rust 工具链**：通过 [rustup](https://rustup.rs/) 安装稳定版 Rust（`x86_64-pc-windows-msvc`）
3. **C++ 构建工具**：安装 Visual Studio Build Tools，并勾选「使用 C++ 的桌面开发」
4. **Tauri CLI v2**：
   ```powershell
   cargo install tauri-cli --version "^2"
   ```
5. **前端说明**：`frontend/` 采用零构建依赖的原生 HTML / CSS / ES Modules，无需 Node.js 或 npm 打包即可直接由 Tauri 加载。

## 本地运行与调试

```powershell
# 启动开发模式（支持热重载前端）
cargo tauri dev
```

## 代码检查与测试要求

所有提交到 `main` 分支的 Pull Request 均需通过 `.github/workflows/ci.yml` 中的全部检查。提交前请在 `src-tauri/` 目录下运行：

```powershell
cd src-tauri

# 1. 代码格式化检查
cargo fmt --all -- --check

# 2. Clippy 静态分析（严格将警告视为错误）
cargo clippy --all-targets -- -D warnings

# 3. 运行全部单元测试
cargo test --all-targets
```

若需要自动修复格式，请运行 `cargo fmt --all`。

## 提交流程（Pull Request）

1. Fork 本仓库并从 `main` 创建功能分支（例如 `feat/custom-gateway-port` 或 `fix/ssh-reconnect`）。
2. 提交信息建议遵循 [Conventional Commits](https://www.conventionalcommits.org/) 规范：
   - `feat:` 新增功能
   - `fix:` 修复 Bug
   - `docs:` 文档补充或修改
   - `refactor:` 代码重构
   - `test:` 补充或调整测试
   - `chore:` 构建脚本、CI 或杂项调整
3. 严禁在提交中包含任何真实凭据（OAuth Client Secret、Refresh Token、HF Token、GCS HMAC 密钥或 SSH 私钥）。
4. 提交 PR 时请简要说明改动动机、测试方法以及对现有配置或 UI 的影响。

## 安全问题反馈

如果你发现了凭据存储、本地网关鉴权或 SSH 隧道相关的安全隐患，请避免直接在公开 Issue 中贴出可复现的敏感信息，建议通过 GitHub Security Advisories 或私信维护者报告。
