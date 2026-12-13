import { esc } from "../app.js";

export function renderSettingsView(root, ctx) {
  const { store, invoke, showToast, openModal, closeModal } = ctx;
  const cfg = store.config;
  const currentLlm =
    cfg.models.find((m) => m.id === cfg.selectedModelId && m.kind === "llm") ||
    cfg.models.find((m) => m.kind === "llm");
  const backend = cfg.storageBackend || "gdrive";
  const gdrive = cfg.gdrive || {
    accountEmail: "",
    rootFolder: "ColabGPUDeck",
    scopeMode: "drive_file",
    enableCache: true,
    syncComfyOutputs: true,
    cachedCount: 0,
    cachedSizeGb: 0,
    driveTotalGb: 0,
    driveUsedGb: 0,
    outputsFolderId: null,
    tokenConfigured: false,
  };
  const scopeLabel = gdrive.scopeMode === "drive_full" ? "完整读写 (drive)" : "最小权限 (drive.file)";

  const storageBodyHtml =
    backend === "gdrive"
      ? `
      <div class="row-between mt-8">
        <div class="row-wrap">
          <span class="badge ${gdrive.tokenConfigured ? "badge-green" : "badge-gray"}">
            ${esc(gdrive.tokenConfigured ? gdrive.accountEmail || "已绑定 Google Drive" : "未绑定 Google Drive")}
          </span>
          <span class="badge badge-blue" style="font-family:Consolas,monospace">${esc(gdrive.rootFolder || "ColabGPUDeck")}/</span>
          <span class="badge badge-purple">${esc(scopeLabel)} · $0</span>
        </div>
        <div class="row">
          ${gdrive.tokenConfigured ? `<button class="btn btn-sm" id="s-gd-open-out" title="打开云盘作品目录">📂 作品</button>` : ""}
          ${gdrive.tokenConfigured ? `<button class="btn btn-sm" id="s-gd-refresh">刷新</button>` : ""}
          <button class="btn btn-sm btn-primary" id="s-gd-bind">${gdrive.tokenConfigured ? "换网盘" : "绑定网盘"}</button>
          ${gdrive.tokenConfigured ? `<button class="btn btn-sm btn-danger-soft" id="s-gd-unlink">解绑</button>` : ""}
        </div>
      </div>

      <div class="row-wrap mt-8">
        <span class="badge badge-green">已存 ${gdrive.cachedCount || 0} 个模型</span>
        <span class="card-sub">缓存 ${(gdrive.cachedSizeGb || 0).toFixed(1)}G</span>
        ${
          gdrive.driveTotalGb > 0
            ? `<span class="card-sub">· 网盘已用 ${gdrive.driveUsedGb.toFixed(1)} / ${gdrive.driveTotalGb.toFixed(0)} GB</span>`
            : ""
        }
      </div>

      <div class="setting-row">
        <span class="setting-label">网盘根目录</span>
        <input id="s-gd-folder" class="input setting-control" value="${esc(gdrive.rootFolder || "ColabGPUDeck")}" placeholder="ColabGPUDeck" />
      </div>

      <div class="mt-10 col">
        <label class="checkbox-row">
          <input type="checkbox" id="s-gd-cache" ${gdrive.enableCache ? "checked" : ""} />
          <span>启用 Google Drive 模型缓存（LLM 与 ComfyUI 权重首装后自动入盘，换卡免重下）</span>
        </label>
        <label class="checkbox-row">
          <input type="checkbox" id="s-gd-sync" ${gdrive.syncComfyOutputs ? "checked" : ""} />
          <span>自动上传 ComfyUI 生成的图片/视频与工作流（15 秒变更检测增量备份 + 关机前强制同步，无改动零请求）</span>
        </label>
      </div>
      <div class="setting-hint">目录结构：models/（LLM 权重）、comfy_models/（图/视频权重）、comfy_outputs/（自动上传作品）、comfy_user/（工作流）。关机自动擦除远端凭证。</div>
    `
      : `
      <div class="row-between mt-8">
        <div class="row-wrap">
          <span class="badge badge-blue" style="font-family:Consolas,monospace">${esc(cfg.gcs.bucket || "未配置 gs:// 仓库")}</span>
          <span class="badge badge-purple">HMAC 直连</span>
          <span class="badge badge-green">已存 ${cfg.gcs.cachedCount} 个</span>
          <span class="card-sub">${cfg.gcs.cachedSizeGb.toFixed(1)}G</span>
        </div>
        <div class="row">
          <button class="btn btn-sm" id="s-gcs-refresh">刷新</button>
          <button class="btn btn-sm" id="s-gcs-edit">换仓库</button>
        </div>
      </div>

      <div class="mt-10">
        <label class="checkbox-row">
          <input type="checkbox" id="s-gcs-enable" ${cfg.gcs.enableCache ? "checked" : ""} />
          <span>开机启用 GCS 秒装缓存（首装满血下载并后台入库，二次约 30 秒秒开）</span>
        </label>
      </div>
      <div class="setting-hint">说明：GCS 属于 Google Cloud 按量计费存储桶，同区拉取最快；若已有大容量 Google Drive，推荐切换至免费网盘模式。</div>
    `;

  root.innerHTML = `
    <div class="card">
      <div class="card-title">各模型专属显卡策略（严格分卡，绝不混用）</div>

      <div class="setting-row">
        <span class="setting-label">写代码 / 视频大卡</span>
        <select id="s-coding-gpu" class="select setting-control">
          <option value="auto_flagship" ${cfg.gpuPolicy.codingVideoStrategy === "auto_flagship" ? "selected" : ""}>自动顶级大卡 (代码 G4→A100→H100)</option>
          <option value="G4" ${cfg.gpuPolicy.codingVideoStrategy === "G4" ? "selected" : ""}>锁定 G4 (96GB 顶级大卡)</option>
          <option value="A100" ${cfg.gpuPolicy.codingVideoStrategy === "A100" ? "selected" : ""}>锁定 A100 (仅 80GB 拒盲盒)</option>
          <option value="H100" ${cfg.gpuPolicy.codingVideoStrategy === "H100" ? "selected" : ""}>锁定 H100 (80GB)</option>
        </select>
      </div>
      <div class="setting-hint">说明：写代码与做视频均已彻底淘汰 24GB L4 小卡与 40GB A100 盲盒，只留 80GB/96GB 顶级大卡。</div>

      <div class="setting-row">
        <span class="setting-label">画图专属显卡</span>
        <select id="s-image-gpu" class="select setting-control">
          <option value="L4" ${cfg.gpuPolicy.imageStrategy === "L4" ? "selected" : ""}>最优 L4 (24GB · ≈1.54 点/时 · 省点)</option>
          <option value="A100" ${cfg.gpuPolicy.imageStrategy === "A100" ? "selected" : ""}>A100 (80GB · 极速出图)</option>
          <option value="H100" ${cfg.gpuPolicy.imageStrategy === "H100" ? "selected" : ""}>H100 (80GB · 顶级加速)</option>
        </select>
      </div>

      <div class="setting-row">
        <span class="setting-label">温和巡逻间隔 (秒)</span>
        <input id="s-poll-secs" type="number" min="60" max="600" class="input setting-control" value="${Math.max(60, cfg.gpuPolicy.pollIntervalSecs)}" />
      </div>
    </div>

    <div class="card">
      <div class="card-title">写代码模式参数 (${esc(currentLlm?.name || "LLM")})</div>

      <div class="setting-row">
        <span class="setting-label">清晰度量化</span>
        <select id="s-quant" class="select setting-control">
          <option value="auto_highest" ${cfg.llmParams.quantMode === "auto_highest" ? "selected" : ""}>自动按显存选最高清</option>
          <option value="Q8_0" ${cfg.llmParams.quantMode === "Q8_0" ? "selected" : ""}>强制 Q8_0 (近无损)</option>
          <option value="Q6_K" ${cfg.llmParams.quantMode === "Q6_K" ? "selected" : ""}>强制 Q6_K (高性价比)</option>
          <option value="Q4_K_M" ${cfg.llmParams.quantMode === "Q4_K_M" ? "selected" : ""}>强制 Q4_K_M (极速低显存)</option>
        </select>
      </div>

      <div class="setting-row">
        <span class="setting-label">独享上下文</span>
        <select id="s-ctx" class="select setting-control">
          <option value="524288" ${cfg.llmParams.contextSize === 524288 ? "selected" : ""}>512K (524,288 · 推荐超大项目)</option>
          <option value="262144" ${cfg.llmParams.contextSize === 262144 ? "selected" : ""}>256K (262,144 · 大中型项目)</option>
          <option value="131072" ${cfg.llmParams.contextSize === 131072 ? "selected" : ""}>128K (131,072 · 均衡省显存)</option>
          <option value="65536" ${cfg.llmParams.contextSize === 65536 ? "selected" : ""}>64K (65,536 · 轻量快速)</option>
        </select>
      </div>

      <div class="mt-10">
        <label class="checkbox-row">
          <input type="checkbox" id="s-vision" ${cfg.llmParams.enableVision ? "checked" : ""} />
          <span>开启看图能力（允许传截图给写代码模型，多占 ~0.9GB 显存）</span>
        </label>
      </div>
    </div>

    <div class="card">
      <div class="row-between">
        <div class="card-title">☁ 云端持久化仓库（模型缓存 & 作品防丢）</div>
      </div>
      <div class="mode-tabs mt-8" style="width:100%;display:grid;grid-template-columns:1fr 1fr">
        <button class="mode-tab ${backend === "gdrive" ? "active" : ""}" data-storage="gdrive">📁 Google Drive（免费大网盘）</button>
        <button class="mode-tab ${backend === "gcs" ? "active" : ""}" data-storage="gcs">🪣 GCS 存储桶（GCP 付费）</button>
      </div>
      ${storageBodyHtml}
    </div>

    <div class="card">
      <div class="card-title">🌐 网络代理与 OAuth / 联动配置</div>
      <div class="setting-row">
        <span class="setting-label">代理模式</span>
        <select id="s-proxy-mode" class="select setting-control">
          <option value="system" ${cfg.proxy.mode === "system" ? "selected" : ""}>自动继承 Windows 系统代理（推荐）</option>
          <option value="manual" ${cfg.proxy.mode === "manual" ? "selected" : ""}>手动指定干净节点 (HTTP/SOCKS5)</option>
          <option value="direct" ${cfg.proxy.mode === "direct" ? "selected" : ""}>直连（不使用代理）</option>
        </select>
      </div>
      <div class="setting-row">
        <span class="setting-label">代理地址</span>
        <input id="s-proxy-url" class="input setting-control" value="${esc(cfg.proxy.url)}" placeholder="如 http://127.0.0.1:7890 或 socks5://127.0.0.1:7891" />
      </div>
      <div class="setting-row">
        <span class="setting-label">Google OAuth Client ID</span>
        <input id="s-oauth-id" class="input setting-control" value="${esc(cfg.oauth.clientId)}" placeholder="桌面应用类型 Client ID" />
      </div>
      <div class="setting-row">
        <span class="setting-label">OAuth Client Secret</span>
        <input id="s-oauth-sec" type="password" class="input setting-control" value="${esc(cfg.oauth.clientSecret)}" placeholder="可选（PKCE 模式可留空或填写）" />
      </div>
      <div class="setting-row">
        <span class="setting-label">WorkBuddy 配置路径</span>
        <input id="s-wb-path" class="input setting-control" value="${esc(cfg.workbuddyConfigPath)}" placeholder="留空默认 %USERPROFILE%\\.workbuddy\\providers.json" />
      </div>

      <div class="row mt-10" style="justify-content:flex-end">
        <button class="btn btn-primary" id="s-save-all">保存配置</button>
      </div>
    </div>
  `;

  async function saveAll(overrideBackend = null) {
    const activeBackend = overrideBackend || backend;
    const gcsEnableEl = root.querySelector("#s-gcs-enable");
    const gdFolderEl = root.querySelector("#s-gd-folder");
    const gdCacheEl = root.querySelector("#s-gd-cache");
    const gdSyncEl = root.querySelector("#s-gd-sync");

    try {
      await invoke("save_settings", {
        payload: {
          gpuPolicy: {
            codingVideoStrategy: root.querySelector("#s-coding-gpu").value,
            imageStrategy: root.querySelector("#s-image-gpu").value,
            reject40gbA100: true,
            pollIntervalSecs: Math.max(60, Number(root.querySelector("#s-poll-secs").value) || 90),
          },
          llmParams: {
            quantMode: root.querySelector("#s-quant").value,
            contextSize: Number(root.querySelector("#s-ctx").value) || 524288,
            enableVision: root.querySelector("#s-vision").checked,
          },
          storageBackend: activeBackend,
          gcsEnableCache: gcsEnableEl ? gcsEnableEl.checked : cfg.gcs.enableCache,
          gdriveRootFolder: gdFolderEl
            ? gdFolderEl.value.trim() || "ColabGPUDeck"
            : gdrive.rootFolder || "ColabGPUDeck",
          gdriveEnableCache: gdCacheEl ? gdCacheEl.checked : gdrive.enableCache,
          gdriveSyncComfyOutputs: gdSyncEl ? gdSyncEl.checked : gdrive.syncComfyOutputs,
          proxy: {
            mode: root.querySelector("#s-proxy-mode").value,
            url: root.querySelector("#s-proxy-url").value.trim(),
          },
          oauth: {
            clientId: root.querySelector("#s-oauth-id").value.trim(),
            clientSecret: root.querySelector("#s-oauth-sec").value.trim(),
          },
          workbuddyConfigPath: root.querySelector("#s-wb-path").value.trim(),
          sshEngine: cfg.sshEngine || "russh",
        },
      });
      showToast("配置已保存");
    } catch (e) {
      showToast(`保存失败: ${e}`, "err");
    }
  }

  root.querySelector("#s-save-all").onclick = () => saveAll();
  ["#s-coding-gpu", "#s-image-gpu", "#s-quant", "#s-ctx", "#s-vision"].forEach((sel) => {
    root.querySelector(sel).onchange = () => saveAll();
  });

  root.querySelectorAll("[data-storage]").forEach((btn) => {
    btn.onclick = () => {
      if (btn.dataset.storage !== backend) {
        saveAll(btn.dataset.storage);
      }
    };
  });

  if (backend === "gdrive") {
    root.querySelector("#s-gd-cache").onchange = () => saveAll("gdrive");
    root.querySelector("#s-gd-sync").onchange = () => saveAll("gdrive");

    const gdOpenOut = root.querySelector("#s-gd-open-out");
    if (gdOpenOut) {
      gdOpenOut.onclick = async () => {
        try {
          await invoke("open_gdrive_outputs_folder");
        } catch (e) {
          showToast(String(e), "err");
        }
      };
    }

    const gdRefresh = root.querySelector("#s-gd-refresh");
    if (gdRefresh) {
      gdRefresh.onclick = async () => {
        showToast("正在同步 Google Drive 容量与模型缓存统计...");
        try {
          const stats = await invoke("refresh_gdrive_stats");
          showToast(
            `Google Drive 已刷新：${stats.cachedCount} 个模型 / ${stats.cachedSizeGb}GB`
          );
        } catch (e) {
          showToast(String(e), "err");
        }
      };
    }

    const gdUnlink = root.querySelector("#s-gd-unlink");
    if (gdUnlink) {
      gdUnlink.onclick = async () => {
        try {
          await invoke("disconnect_google_drive");
          showToast("已解绑 Google Drive 仓库");
        } catch (e) {
          showToast(String(e), "err");
        }
      };
    }

    root.querySelector("#s-gd-bind").onclick = () => {
      openModal(
        `
        <div class="card-title">绑定大容量 Google Drive 仓库</div>
        <div class="card-sub mt-6">只需绑定 1 个大容量谷歌网盘账号，所有 Colab 算力账号均可共享其模型缓存与 ComfyUI 作品备份，令牌将加密存入 Windows 凭据管理器。</div>

        <div class="mt-8">
          <div class="card-sub mb-6">网盘保存目录（自动使用 models / comfy_models / comfy_outputs / comfy_user）：</div>
          <input id="gd-folder" class="input" style="width:100%" value="${esc(gdrive.rootFolder || "ColabGPUDeck")}" placeholder="ColabGPUDeck" />
        </div>

        <div class="mt-8">
          <div class="card-sub mb-6">网盘权限模式：</div>
          <select id="gd-scope" class="select" style="width:100%">
            <option value="drive_full" ${gdrive.scopeMode === "drive_full" ? "selected" : ""}>完整读写 (drive) — 支持读取你手动上传到网盘的大模型权重</option>
            <option value="drive_file" ${gdrive.scopeMode !== "drive_full" ? "selected" : ""}>最小权限 (drive.file) — 仅读写本软件自动缓存的目录，不接触其他私人文件</option>
          </select>
        </div>

        <div class="card mt-10" style="background:#121419">
          <div style="font-weight:600">方式一：浏览器 OAuth2 一键授权（推荐）</div>
          <div class="col mt-6">
            <input id="gd-cid" class="input" value="${esc(cfg.oauth.clientId)}" placeholder="Google OAuth Client ID (桌面应用类型)" />
            <input id="gd-csec" type="password" class="input" value="${esc(cfg.oauth.clientSecret)}" placeholder="Client Secret（可选）" />
            <button class="btn btn-primary" id="gd-oauth-go">🌐 拉起浏览器授权 Google Drive</button>
          </div>
        </div>

        <div class="card mt-8" style="background:#121419">
          <div style="font-weight:600">方式二：导入已有 Drive Refresh Token</div>
          <div class="col mt-6">
            <input id="gd-rt" type="password" class="input" placeholder="1//0gxxxxxxxxx..." />
            <button class="btn" id="gd-rt-save">验证并绑定</button>
          </div>
        </div>

        <div class="row mt-10" style="justify-content:flex-end">
          <button class="btn" id="gd-cancel">关闭</button>
        </div>
        `,
        (card) => {
          card.querySelector("#gd-cancel").onclick = closeModal;
          card.querySelector("#gd-oauth-go").onclick = async () => {
            const clientId = card.querySelector("#gd-cid").value.trim();
            const clientSecret = card.querySelector("#gd-csec").value.trim();
            const rootFolder = card.querySelector("#gd-folder").value.trim();
            const scopeMode = card.querySelector("#gd-scope").value;
            showToast("请在打开的浏览器中完成 Google Drive 授权...");
            try {
              const stats = await invoke("connect_google_drive_oauth", {
                clientId: clientId || null,
                clientSecret: clientSecret || null,
                rootFolder: rootFolder || null,
                scopeMode,
              });
              showToast(`已绑定 Google Drive：${stats.accountEmail}`);
              closeModal();
            } catch (e) {
              showToast(String(e), "err");
            }
          };

          card.querySelector("#gd-rt-save").onclick = async () => {
            const refreshToken = card.querySelector("#gd-rt").value.trim();
            const rootFolder = card.querySelector("#gd-folder").value.trim();
            const scopeMode = card.querySelector("#gd-scope").value;
            try {
              const stats = await invoke("import_google_drive_refresh_token", {
                refreshToken,
                rootFolder: rootFolder || null,
                scopeMode,
              });
              showToast(`已绑定 Google Drive：${stats.accountEmail}`);
              closeModal();
            } catch (e) {
              showToast(String(e), "err");
            }
          };
        }
      );
    };
  } else {
    root.querySelector("#s-gcs-enable").onchange = () => saveAll("gcs");

    root.querySelector("#s-gcs-refresh").onclick = async () => {
      try {
        const stats = await invoke("refresh_gcs_stats");
        showToast(`GCS 仓库已刷新：${stats.cachedCount} 个模型 / ${stats.totalSizeGb}GB`);
      } catch (e) {
        showToast(String(e), "err");
      }
    };

    root.querySelector("#s-gcs-edit").onclick = () => {
      openModal(
        `
        <div class="card-title">配置 GCS HMAC 模型秒装仓库</div>
        <div class="card-sub mt-6">在 Google Cloud Storage → 设置 → 互操作性 中创建 HMAC 密钥，多账号可共用同一个私有桶。</div>
        <div class="col mt-10">
          <input id="g-bucket" class="input" value="${esc(cfg.gcs.bucket)}" placeholder="桶名称，如 gs://colab-models-4d6feb0d" />
          <input id="g-endpoint" class="input" value="${esc(cfg.gcs.endpoint)}" placeholder="https://storage.googleapis.com" />
          <input id="g-region" class="input" value="${esc(cfg.gcs.region)}" placeholder="区域，如 auto 或 us-central1" />
          <input id="g-ak" class="input" placeholder="HMAC Access ID (GOOG1E...)" />
          <input id="g-sk" type="password" class="input" placeholder="HMAC Secret Key" />
        </div>
        <div class="row mt-10" style="justify-content:flex-end">
          <button class="btn" id="g-cancel">取消</button>
          <button class="btn btn-primary" id="g-save">测试连接并保存</button>
        </div>
        `,
        (card) => {
          card.querySelector("#g-cancel").onclick = closeModal;
          card.querySelector("#g-save").onclick = async () => {
            try {
              const stats = await invoke("save_gcs_warehouse", {
                payload: {
                  bucket: card.querySelector("#g-bucket").value.trim(),
                  endpoint: card.querySelector("#g-endpoint").value.trim(),
                  region: card.querySelector("#g-region").value.trim(),
                  accessKey: card.querySelector("#g-ak").value.trim(),
                  secretKey: card.querySelector("#g-sk").value.trim(),
                },
              });
              showToast(`连接成功：${stats.bucket}（${stats.cachedCount} 个模型）`);
              closeModal();
            } catch (e) {
              showToast(`连接失败: ${e}`, "err");
            }
          };
        }
      );
    };
  }
}
