import { esc } from "../app.js";

function formatDuration(secs) {
  const m = Math.floor((secs || 0) / 60);
  const s = Math.floor((secs || 0) % 60);
  return `${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`;
}

function maskApiKey(key) {
  if (!key || key.length < 14) return key || "";
  return `${key.slice(0, 9)}••••••••${key.slice(-4)}`;
}

export function patchConsoleTelemetry(root, store) {
  if (!root || !store.config || !store.telemetry) return false;
  const gpuNameEl = root.querySelector("#t-gpu-name");
  if (!gpuNameEl) return false;

  const cfg = store.config;
  const tel = store.telemetry;
  const activeAccount = cfg.accounts.find((a) => a.isActive) || cfg.accounts[0];

  const vramPct =
    tel.vramTotalGb > 0 ? Math.min(100, Math.round((tel.vramUsedGb / tel.vramTotalGb) * 100)) : 0;
  const ramPct =
    tel.ramTotalGb > 0 ? Math.min(100, Math.round((tel.ramUsedGb / tel.ramTotalGb) * 100)) : 0;
  const diskPct =
    tel.diskTotalGb > 0 ? Math.min(100, Math.round((tel.diskUsedGb / tel.diskTotalGb) * 100)) : 0;
  const latencyLabel =
    tel.latencyMs != null
      ? tel.tokensPerSec
        ? `${tel.latencyMs}ms · ${tel.tokensPerSec}t/s`
        : `${tel.latencyMs}ms`
      : "--";

  const setText = (sel, val) => {
    const el = root.querySelector(sel);
    if (el) el.textContent = val;
  };
  const setWidth = (sel, pct) => {
    const el = root.querySelector(sel);
    if (el) el.style.width = `${pct}%`;
  };

  setText("#t-status-title", tel.statusTitle);
  setText("#t-status-sub", tel.statusSubtitle);
  gpuNameEl.textContent = tel.gpuName;
  setText("#t-gpu-util", `${tel.gpuUtilPct}% 算力`);
  setText("#t-gpu-temp", `${tel.tempC}°C`);
  setText("#t-gpu-power", `${tel.powerW}W`);
  setText("#t-vram-val", `${tel.vramUsedGb.toFixed(1)} / ${tel.vramTotalGb.toFixed(0)} GB (${vramPct}%)`);
  setWidth("#t-vram-bar", vramPct);
  setText("#t-ram-val", `${tel.ramUsedGb.toFixed(1)} / ${tel.ramTotalGb.toFixed(0)} GB`);
  setWidth("#t-ram-bar", ramPct);
  setText("#t-disk-val", `${tel.diskUsedGb.toFixed(1)} / ${tel.diskTotalGb.toFixed(0)} GB`);
  setWidth("#t-disk-bar", diskPct);
  setText("#t-model-spec", tel.modelSpec);
  setText("#t-ctx-val", `${tel.ctxActiveLabel} / ${tel.ctxMaxLabel}`);
  setText("#t-lat-val", latencyLabel);
  setText(
    "#t-bal-val",
    `${(activeAccount?.balanceCcu ?? tel.accountBalanceCcu).toFixed(1)} 点 · 剩${Math.round(tel.remainingHours)}h`
  );
  setText("#t-burn-val", `${tel.burnRatePerHour.toFixed(2)} 点/时`);
  setText("#t-cost-val", `${formatDuration(tel.sessionElapsedSecs)} · ≈${tel.sessionCostCcu.toFixed(1)}点`);
  setText("#t-last-prompt", `上次输入 ${tel.lastPromptTokens ?? 0} tok`);

  const bannerHost = root.querySelector("#t-upload-banner");
  if (bannerHost) {
    const storageTargetLabel =
      (cfg.storageBackend || "gdrive") === "gdrive" ? "Google Drive" : "GCS 仓库";
    bannerHost.innerHTML = tel.gcsUpload?.active
      ? `<div class="gcs-banner mt-8">
           <span>☁ 后台存 ${storageTargetLabel} (${tel.gcsUpload.fileIndex}/${tel.gcsUpload.fileTotal}): ${esc(tel.gcsUpload.filename)}</span>
           <strong>${tel.gcsUpload.percent}%</strong>
         </div>`
      : "";
  }
  const syncEl = root.querySelector("#t-output-sync");
  if (syncEl) {
    syncEl.textContent = tel.outputSync
      ? `已自动上传 ${tel.outputSync.syncedCount} 个作品（最新: ${tel.outputSync.latestFile} · ${tel.outputSync.lastSyncTime}）`
      : "生成图片/视频后自动上传至 Google Drive";
  }
  return true;
}

export function renderConsoleView(root, ctx) {
  const { store, invoke, showToast, copyText, switchTab } = ctx;
  const cfg = store.config;
  const tel = store.telemetry;
  const conn = store.connection;

  const activeAccount = cfg.accounts.find((a) => a.isActive) || cfg.accounts[0];
  const modeModels = cfg.models.filter((m) => m.kind === cfg.selectedMode);
  const isOnline = tel.phase === "online";
  const isBusy =
    tel.phase === "polling_gpu" ||
    tel.phase === "connecting_ssh" ||
    tel.phase === "deploying_model";

  const orbClass = isOnline ? "" : isBusy ? "busy" : "offline";
  const vramPct =
    tel.vramTotalGb > 0 ? Math.min(100, Math.round((tel.vramUsedGb / tel.vramTotalGb) * 100)) : 0;
  const ramPct =
    tel.ramTotalGb > 0 ? Math.min(100, Math.round((tel.ramUsedGb / tel.ramTotalGb) * 100)) : 0;
  const diskPct =
    tel.diskTotalGb > 0 ? Math.min(100, Math.round((tel.diskUsedGb / tel.diskTotalGb) * 100)) : 0;

  const latencyLabel =
    tel.latencyMs != null
      ? tel.tokensPerSec
        ? `${tel.latencyMs}ms · ${tel.tokensPerSec}t/s`
        : `${tel.latencyMs}ms`
      : "--";

  const storageTargetLabel =
    (cfg.storageBackend || "gdrive") === "gdrive" ? "Google Drive" : "GCS 仓库";
  const gcsHtml = tel.gcsUpload?.active
    ? `<div class="gcs-banner mt-8">
         <span>☁ 后台存 ${storageTargetLabel} (${tel.gcsUpload.fileIndex}/${tel.gcsUpload.fileTotal}): ${esc(tel.gcsUpload.filename)}</span>
         <strong>${tel.gcsUpload.percent}%</strong>
       </div>`
    : "";

  root.innerHTML = `
    <div class="account-bar">
      <div class="row flex-1">
        <span>👤</span>
        ${
          cfg.accounts.length > 0
            ? `<select id="c-acc-select" class="select flex-1" style="border:none;background:transparent;padding:2px 4px;font-weight:600">
                 ${cfg.accounts
                   .map(
                     (a) =>
                       `<option value="${esc(a.id)}" ${a.isActive ? "selected" : ""}>${esc(a.email)}</option>`
                   )
                   .join("")}
               </select>`
            : `<span class="card-sub">尚未登录 Google 账号</span>`
        }
      </div>
      <button class="btn btn-sm" id="c-add-acc">＋ 加号</button>
    </div>

    <div class="card">
      <div class="row-between">
        <div class="row">
          <div class="status-orb-wrap ${orbClass}">
            <div class="status-orb ${orbClass}"></div>
          </div>
          <div>
            <div class="row">
              <span class="card-title" id="t-status-title">${esc(tel.statusTitle)}</span>
              <span class="badge badge-blue">${esc(tel.channelBadge || "原生 SSH")}</span>
            </div>
            <div class="card-sub" id="t-status-sub">${esc(tel.statusSubtitle)}</div>
          </div>
        </div>
        <button class="btn btn-icon" id="c-refresh" title="刷新状态">↻</button>
      </div>

      <div class="mt-10">
        <div class="mode-tabs">
          <button class="mode-tab ${cfg.selectedMode === "llm" ? "active" : ""}" data-mode="llm">💻 大语言模型</button>
          <button class="mode-tab ${cfg.selectedMode === "image" ? "active" : ""}" data-mode="image">🎨 图片模型</button>
          <button class="mode-tab ${cfg.selectedMode === "video" ? "active" : ""}" data-mode="video">🎬 视频模型</button>
        </div>
      </div>

      <div class="row mt-8">
        <select id="c-model-select" class="select flex-1">
          ${modeModels
            .map(
              (m) =>
                `<option value="${esc(m.id)}" ${m.id === cfg.selectedModelId ? "selected" : ""}>${esc(m.name)}</option>`
            )
            .join("")}
        </select>
        <button class="btn btn-sm" id="c-hf-add">🔍 HF加模型</button>
      </div>

      <div id="t-upload-banner">${gcsHtml}</div>

      <div class="row mt-10">
        ${
          isOnline || isBusy
            ? `<button class="btn btn-danger-lg flex-1" id="c-stop">⏻ 一键关机（停止扣点）</button>
               <button class="btn" id="c-hot-restart" ${isOnline ? "" : "disabled"} style="padding:10px 14px">↻ 热重启</button>`
            : `<button class="btn btn-start-lg flex-1" id="c-start">▶ 一键抢卡启动（GPU 部署 API）</button>`
        }
      </div>
      ${
        !isOnline && !isBusy
          ? `<div class="row mt-6">
               <button class="btn flex-1" id="c-cpu-stage" title="先连低费率 CPU 下载权重并上传至网盘，完成后自动关停 CPU">☁ CPU 省点搬运到网盘</button>
               <button class="btn btn-primary flex-1" id="c-cpu-to-gpu" title="CPU 搬运入网盘后自动释放 CPU，并切 GPU 一键部署分发 API">⚡ CPU入盘 → 切GPU部署</button>
             </div>`
          : ""
      }
    </div>

    <div class="card">
      <div class="row-between">
        <div class="row">
          <span>▦</span>
          <span class="card-title" id="t-gpu-name">${esc(tel.gpuName)}</span>
        </div>
        <div class="row">
          <span class="badge badge-purple" id="t-gpu-util">${tel.gpuUtilPct}% 算力</span>
          <span class="badge badge-amber" id="t-gpu-temp">${tel.tempC}°C</span>
          <span class="badge badge-gray" id="t-gpu-power">${tel.powerW}W</span>
        </div>
      </div>

      <div class="bar-item">
        <div class="row-between">
          <span class="card-sub">GPU 显存 (VRAM)</span>
          <span id="t-vram-val" style="font-weight:600">${tel.vramUsedGb.toFixed(1)} / ${tel.vramTotalGb.toFixed(0)} GB (${vramPct}%)</span>
        </div>
        <div class="bar-track"><div id="t-vram-bar" class="bar-fill green" style="width:${vramPct}%"></div></div>
      </div>

      <div class="bar-item">
        <div class="row-between">
          <span class="card-sub">云端内存 (RAM)</span>
          <span id="t-ram-val" style="font-weight:600">${tel.ramUsedGb.toFixed(1)} / ${tel.ramTotalGb.toFixed(0)} GB</span>
        </div>
        <div class="bar-track"><div id="t-ram-bar" class="bar-fill blue" style="width:${ramPct}%"></div></div>
      </div>

      <div class="bar-item">
        <div class="row-between">
          <span class="card-sub">云端硬盘 (Disk)</span>
          <span id="t-disk-val" style="font-weight:600">${tel.diskUsedGb.toFixed(1)} / ${tel.diskTotalGb.toFixed(0)} GB</span>
        </div>
        <div class="bar-track"><div id="t-disk-bar" class="bar-fill purple" style="width:${diskPct}%"></div></div>
      </div>
    </div>

    <div class="metrics-grid">
      <div class="metric-cell">
        <div class="metric-label">模型规格</div>
        <div class="metric-value" id="t-model-spec">${esc(tel.modelSpec)}</div>
      </div>
      <div class="metric-cell">
        <div class="metric-label">独享上下文</div>
        <div class="metric-value blue" id="t-ctx-val">${esc(tel.ctxActiveLabel)} / ${esc(tel.ctxMaxLabel)}</div>
      </div>
      <div class="metric-cell">
        <div class="metric-label">延迟 / 吐字</div>
        <div class="metric-value green" id="t-lat-val">${esc(latencyLabel)}</div>
      </div>
      <div class="metric-cell">
        <div class="metric-label">账户真实余额</div>
        <div class="metric-value green" id="t-bal-val">${(activeAccount?.balanceCcu ?? tel.accountBalanceCcu).toFixed(1)} 点 · 剩${Math.round(tel.remainingHours)}h</div>
      </div>
      <div class="metric-cell">
        <div class="metric-label">实时扣点速率</div>
        <div class="metric-value amber" id="t-burn-val">${tel.burnRatePerHour.toFixed(2)} 点/时</div>
      </div>
      <div class="metric-cell">
        <div class="metric-label">本次时长 · 耗点</div>
        <div class="metric-value" id="t-cost-val">${formatDuration(tel.sessionElapsedSecs)} · ≈${tel.sessionCostCcu.toFixed(1)}点</div>
      </div>
    </div>

    <div class="row-between" style="padding:2px 2px">
      <div class="row-wrap">
        <span class="badge badge-gray">${esc(tel.paramLabel)} 参数</span>
        <span class="badge badge-green">工具调用 ${tel.supportsTools ? "✓" : "×"}</span>
        <span class="badge badge-green">看图 ${tel.supportsVision ? "✓" : "×"}</span>
        <span class="badge badge-purple">思考: ${esc(tel.thinkingLevels)}</span>
      </div>
      <span class="card-sub" id="t-last-prompt">上次输入 ${tel.lastPromptTokens ?? 0} tok</span>
    </div>

    <div class="card">
      <div class="row-between mb-6">
        <span class="card-title">💻 永久固定连接（配一次永不改）</span>
        <button class="btn btn-sm" id="c-speed-test">⏱ 一键测速</button>
      </div>
      <div class="conn-row">
        <span class="conn-label">Base URL</span>
        <span class="conn-val">${esc(conn.baseUrl)}</span>
        <button class="btn btn-sm" id="c-copy-url">复制</button>
      </div>
      <div class="conn-row">
        <span class="conn-label">Model ID</span>
        <span class="conn-val">${esc(conn.modelId)}</span>
        <button class="btn btn-sm" id="c-copy-model">复制</button>
      </div>
      <div class="conn-row">
        <span class="conn-label">API Key</span>
        <span class="conn-val">${esc(store.revealApiKey ? conn.apiKey : maskApiKey(conn.apiKey))}</span>
        <div class="row">
          <button class="btn btn-sm" id="c-eye" title="显示/隐藏">👁</button>
          <button class="btn btn-sm" id="c-copy-key">复制</button>
        </div>
      </div>
      ${
        cfg.selectedMode !== "llm"
          ? `<div class="conn-row mt-6">
               <span class="conn-label">ComfyUI</span>
               <span class="conn-val">${esc(conn.comfyUrl)}</span>
               <button class="btn btn-sm btn-primary" id="c-open-comfy">打开面板</button>
             </div>
             <div class="conn-row mt-6">
               <span class="conn-label">云盘作品</span>
               <span class="card-sub" id="t-output-sync" style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap">
                 ${esc(
                   tel.outputSync
                     ? `已自动上传 ${tel.outputSync.syncedCount} 个作品（最新: ${tel.outputSync.latestFile} · ${tel.outputSync.lastSyncTime}）`
                     : "生成图片/视频后自动上传至 Google Drive"
                 )}
               </span>
               <div class="row">
                 <button class="btn btn-sm" id="c-sync-now" ${isOnline ? "" : "disabled"}>☁ 立即同步</button>
                 <button class="btn btn-sm" id="c-open-drive-out">📂 打开</button>
               </div>
             </div>`
          : ""
      }
    </div>

    <div class="row-wrap">
      <button class="btn" id="c-codex">>_ Codex 终端</button>
      <button class="btn" id="c-workbuddy">↻ 同步 WorkBuddy</button>
      <button class="btn" id="c-billing">🧭 查点数余额</button>
    </div>
  `;

  root.querySelector("#c-add-acc").onclick = () => switchTab("accounts");
  root.querySelector("#c-hf-add").onclick = () => {
    store.addDrawerOpen = true;
    store.hfSearchKind = cfg.selectedMode;
    switchTab("models");
  };

  const accSelect = root.querySelector("#c-acc-select");
  if (accSelect) {
    accSelect.onchange = async () => {
      try {
        await invoke("switch_active_account", { accountId: accSelect.value });
        showToast("已切换账号");
      } catch (e) {
        showToast(String(e), "err");
      }
    };
  }

  root.querySelectorAll(".mode-tab").forEach((btn) => {
    btn.onclick = async () => {
      try {
        const data = await invoke("set_mode_and_model", {
          mode: btn.dataset.mode,
          modelId: null,
        });
        store.config = data.config;
        store.connection = data.connection;
        ctx.render();
      } catch (e) {
        showToast(String(e), "err");
      }
    };
  });

  root.querySelector("#c-model-select").onchange = async (e) => {
    try {
      const data = await invoke("set_mode_and_model", {
        mode: cfg.selectedMode,
        modelId: e.target.value,
      });
      store.config = data.config;
      store.connection = data.connection;
      ctx.render();
    } catch (err) {
      showToast(String(err), "err");
    }
  };

  root.querySelector("#c-refresh").onclick = async () => {
    await ctx.reloadBootstrap();
    showToast("状态已刷新");
  };

  const startBtn = root.querySelector("#c-start");
  if (startBtn) {
    startBtn.onclick = async () => {
      try {
        const msg = await invoke("start_session");
        showToast(msg);
      } catch (e) {
        showToast(String(e), "err");
      }
    };
  }

  const cpuStageBtn = root.querySelector("#c-cpu-stage");
  if (cpuStageBtn) {
    cpuStageBtn.onclick = async () => {
      try {
        const msg = await invoke("stage_model_via_cpu", {
          modelId: null,
          autoSwitchToGpu: false,
        });
        showToast(msg);
      } catch (e) {
        showToast(String(e), "err");
      }
    };
  }

  const cpuToGpuBtn = root.querySelector("#c-cpu-to-gpu");
  if (cpuToGpuBtn) {
    cpuToGpuBtn.onclick = async () => {
      try {
        const msg = await invoke("stage_model_via_cpu", {
          modelId: null,
          autoSwitchToGpu: true,
        });
        showToast(msg);
      } catch (e) {
        showToast(String(e), "err");
      }
    };
  }

  const stopBtn = root.querySelector("#c-stop");
  if (stopBtn) {
    stopBtn.onclick = async () => {
      try {
        const msg = await invoke("stop_session");
        showToast(msg);
      } catch (e) {
        showToast(String(e), "err");
      }
    };
  }

  const restartBtn = root.querySelector("#c-hot-restart");
  if (restartBtn) {
    restartBtn.onclick = async () => {
      try {
        showToast("正在保留显卡执行热重启...");
        const msg = await invoke("hot_restart_session");
        showToast(msg);
      } catch (e) {
        showToast(String(e), "err");
      }
    };
  }

  root.querySelector("#c-speed-test").onclick = async () => {
    try {
      showToast("正在测速...");
      const res = await invoke("run_speed_test");
      showToast(res.message, res.ok ? "ok" : "err");
    } catch (e) {
      showToast(String(e), "err");
    }
  };

  root.querySelector("#c-copy-url").onclick = () => copyText(conn.baseUrl, "Base URL 已复制");
  root.querySelector("#c-copy-model").onclick = () => copyText(conn.modelId, "Model ID 已复制");
  root.querySelector("#c-copy-key").onclick = () => copyText(conn.apiKey, "API Key 已复制");
  root.querySelector("#c-eye").onclick = () => {
    store.revealApiKey = !store.revealApiKey;
    ctx.render();
  };

  const openComfy = root.querySelector("#c-open-comfy");
  if (openComfy) {
    openComfy.onclick = () => invoke("open_external_url", { url: conn.comfyUrl });
  }

  const syncNowBtn = root.querySelector("#c-sync-now");
  if (syncNowBtn) {
    syncNowBtn.onclick = async () => {
      try {
        showToast("正在同步最新生成作品到 Google Drive...");
        const msg = await invoke("sync_comfy_outputs_now");
        showToast(msg);
      } catch (e) {
        showToast(String(e), "err");
      }
    };
  }

  const openDriveOut = root.querySelector("#c-open-drive-out");
  if (openDriveOut) {
    openDriveOut.onclick = async () => {
      try {
        await invoke("open_gdrive_outputs_folder");
      } catch (e) {
        showToast(String(e), "err");
      }
    };
  }

  root.querySelector("#c-codex").onclick = async () => {
    try {
      const msg = await invoke("launch_codex");
      showToast(msg);
    } catch (e) {
      showToast(String(e), "err");
    }
  };

  root.querySelector("#c-workbuddy").onclick = async () => {
    try {
      const msg = await invoke("sync_workbuddy");
      showToast(msg);
    } catch (e) {
      showToast(String(e), "err");
    }
  };

  root.querySelector("#c-billing").onclick = async () => {
    await invoke("open_external_url", { url: "https://colab.research.google.com/signup" });
    await invoke("refresh_all_accounts").catch(() => {});
  };
}
