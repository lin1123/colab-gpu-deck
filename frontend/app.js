import { renderConsoleView, patchConsoleTelemetry } from "./views/console.js";
import { renderModelsView } from "./views/models.js";
import { renderSettingsView } from "./views/settings.js";
import { renderAccountsView } from "./views/accounts.js";
import { renderLogsView, appendLogLine } from "./views/logs.js";

const tauriInvoke = window.__TAURI__?.core?.invoke;
const tauriListen = window.__TAURI__?.event?.listen;

export const store = {
  activeTab: "console",
  config: null,
  telemetry: null,
  connection: null,
  logs: [],
  revealApiKey: false,
  modelFilter: "all",
  addDrawerOpen: false,
  hfSearchKind: "llm",
  hfUncensoredOnly: true,
  hfActiveTag: "hot",
  hfQuery: "",
  hfResults: [],
  hfSearching: false,
  logModuleFilter: "ALL",
  settingsDraft: null,
};

export function esc(str) {
  return String(str ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

export async function invoke(cmd, args = {}) {
  if (!tauriInvoke) {
    throw new Error("当前不在 Tauri 桌面环境中运行");
  }
  return tauriInvoke(cmd, args);
}

export function showToast(message, type = "ok") {
  const host = document.getElementById("toast-container");
  const el = document.createElement("div");
  el.className = `toast ${type}`;
  el.textContent = message;
  host.appendChild(el);
  setTimeout(() => {
    el.remove();
  }, 3200);
}

export async function copyText(text, label = "已复制") {
  try {
    await navigator.clipboard.writeText(text);
    showToast(`${label}: ${text.length > 36 ? text.slice(0, 36) + "..." : text}`);
  } catch {
    showToast("复制失败，请手动选中复制", "err");
  }
}

export function openModal(html, bindFn) {
  const backdrop = document.getElementById("modal-backdrop");
  const card = document.getElementById("modal-card");
  card.innerHTML = html;
  backdrop.classList.remove("hidden");
  backdrop.onclick = (e) => {
    if (e.target === backdrop) closeModal();
  };
  if (typeof bindFn === "function") {
    bindFn(card);
  }
}

export function closeModal() {
  document.getElementById("modal-backdrop").classList.add("hidden");
}

export function switchTab(tab) {
  if (store.activeTab === "settings" && tab !== "settings") {
    store.settingsDraft = null;
  }
  store.activeTab = tab;
  document.querySelectorAll(".nav-pill").forEach((btn) => {
    btn.classList.toggle("active", btn.dataset.tab === tab);
  });
  renderCurrentView();
}

export function renderCurrentView() {
  const root = document.getElementById("view-root");
  if (!store.config || !store.telemetry) {
    root.innerHTML = `<div class="card"><div class="card-sub">正在初始化 Colab GPU Deck...</div></div>`;
    return;
  }
  const ctx = {
    store,
    invoke,
    showToast,
    copyText,
    openModal,
    closeModal,
    switchTab,
    render: renderCurrentView,
    reloadBootstrap,
  };

  switch (store.activeTab) {
    case "console":
      renderConsoleView(root, ctx);
      break;
    case "models":
      renderModelsView(root, ctx);
      break;
    case "settings":
      renderSettingsView(root, ctx);
      break;
    case "accounts":
      renderAccountsView(root, ctx);
      break;
    case "logs":
      renderLogsView(root, ctx);
      break;
  }
}

export async function reloadBootstrap() {
  try {
    const data = await invoke("get_bootstrap_state");
    store.config = data.config;
    store.telemetry = data.telemetry;
    store.connection = data.connection;
    store.logs = data.logs || [];
    renderCurrentView();
  } catch (err) {
    showToast(`初始化失败: ${err}`, "err");
  }
}

function setupTopNav() {
  document.querySelectorAll(".nav-pill").forEach((btn) => {
    btn.addEventListener("click", () => switchTab(btn.dataset.tab));
  });

  document.getElementById("btn-quit").addEventListener("click", () => {
    const online =
      store.telemetry?.phase === "online" ||
      store.telemetry?.phase === "polling_gpu" ||
      store.telemetry?.phase === "deploying_model";
    const uploading = Boolean(store.telemetry?.gcsUpload?.active);
    const activeMachines = (store.config?.accounts || []).reduce(
      (sum, a) => sum + (a.activeMachines || 0),
      0
    );

    openModal(
      `
      <div class="card-title">退出 Colab GPU Deck</div>
      <div class="card-sub mt-6">
        ${
          uploading
            ? `<div style="color:#fbbf24;margin-bottom:6px">⚠ 后台正在上传大模型权重到云盘（${store.telemetry.gcsUpload.percent}%），立即关机将中断本次入盘上传！</div>`
            : ""
        }
        ${
          online || activeMachines > 0
            ? `检测到当前仍有活跃任务或 ${activeMachines} 台计费中机器，是否一并关机停止扣点？`
            : "确认退出程序并关闭本地 127.0.0.1:18400 代理服务吗？"
        }
      </div>
      <div class="row mt-10" style="justify-content:flex-end">
        <button class="btn" id="m-cancel">取消</button>
        ${
          online || activeMachines > 0
            ? `<button class="btn" id="m-quit-keep">仅退出（保留云端）</button>
               <button class="btn btn-danger-soft" id="m-quit-stop">关机停扣点并退出</button>`
            : `<button class="btn btn-primary" id="m-quit-only">确认退出</button>`
        }
      </div>
      `,
      (card) => {
        card.querySelector("#m-cancel").onclick = closeModal;
        const stopBtn = card.querySelector("#m-quit-stop");
        const keepBtn = card.querySelector("#m-quit-keep");
        const onlyBtn = card.querySelector("#m-quit-only");
        if (stopBtn) {
          stopBtn.onclick = () => invoke("request_quit", { stopMachines: true });
        }
        if (keepBtn) {
          keepBtn.onclick = () => invoke("request_quit", { stopMachines: false });
        }
        if (onlyBtn) {
          onlyBtn.onclick = () => invoke("request_quit", { stopMachines: false });
        }
      }
    );
  });
}

async function setupEventListeners() {
  if (!tauriListen) return;
  await tauriListen("telemetry-update", (e) => {
    const prevPhase = store.telemetry?.phase;
    store.telemetry = e.payload;
    if (store.activeTab === "console") {
      const root = document.getElementById("view-root");
      if (prevPhase === e.payload?.phase && patchConsoleTelemetry(root, store)) {
        return;
      }
      renderCurrentView();
    }
  });
  await tauriListen("config-update", (e) => {
    store.config = e.payload;
    if (store.connection) {
      store.connection.modelId = store.config.selectedModelId;
    }
    if (store.activeTab !== "logs") renderCurrentView();
  });
  await tauriListen("log-line", (e) => {
    store.logs.push(e.payload);
    if (store.logs.length > 500) store.logs.shift();
    if (store.activeTab === "logs") {
      const root = document.getElementById("view-root");
      if (!appendLogLine(root, e.payload, store.logModuleFilter)) {
        renderCurrentView();
      }
    }
  });
}

setupTopNav();
setupEventListeners();
reloadBootstrap();
