import { esc } from "../app.js";

const MODULES = ["ALL", "抢卡", "SSH", "远端部署", "云盘", "GCS", "网关", "账号", "联动", "合规", "系统"];

export function appendLogLine(root, entry, filter) {
  const box = root?.querySelector("#log-box");
  if (!box) return false;
  if (filter !== "ALL" && entry.module !== filter) return true;

  const emptyHint = box.querySelector(".card-sub");
  if (emptyHint) emptyHint.remove();

  const nearBottom = box.scrollHeight - box.scrollTop - box.clientHeight < 40;
  const line = document.createElement("div");
  line.className = `log-line log-lvl-${entry.level || "INFO"}`;
  line.innerHTML = `<span class="log-ts">${esc(entry.timestamp)}</span><span class="log-mod">[${esc(entry.module)}]</span>${esc(entry.message)}`;
  box.appendChild(line);

  while (box.childElementCount > 500) {
    box.firstElementChild.remove();
  }
  if (nearBottom) {
    box.scrollTop = box.scrollHeight;
  }
  return true;
}

export function renderLogsView(root, ctx) {
  const { store, invoke, copyText, showToast } = ctx;
  const filtered =
    store.logModuleFilter === "ALL"
      ? store.logs
      : store.logs.filter((l) => l.module === store.logModuleFilter);

  root.innerHTML = `
    <div class="row-between">
      <div class="row-wrap">
        ${MODULES.map(
          (m) =>
            `<button class="tag-pill ${store.logModuleFilter === m ? "active" : ""}" data-lmod="${m}">${m === "ALL" ? "全部" : m}</button>`
        ).join("")}
      </div>
      <div class="row">
        <button class="btn btn-sm" id="l-copy">复制</button>
        <button class="btn btn-sm" id="l-clear">清空</button>
      </div>
    </div>

    <div class="log-box" id="log-box">
      ${
        filtered.length === 0
          ? `<div class="card-sub">暂无日志记录</div>`
          : filtered
              .map(
                (l) =>
                  `<div class="log-line log-lvl-${esc(l.level)}"><span class="log-ts">${esc(l.timestamp)}</span><span class="log-mod">[${esc(l.module)}]</span>${esc(l.message)}</div>`
              )
              .join("")
      }
    </div>
  `;

  const box = root.querySelector("#log-box");
  box.scrollTop = box.scrollHeight;

  root.querySelectorAll("[data-lmod]").forEach((btn) => {
    btn.onclick = () => {
      store.logModuleFilter = btn.dataset.lmod;
      ctx.render();
    };
  });

  root.querySelector("#l-copy").onclick = () => {
    const text = filtered
      .map((l) => `${l.timestamp} [${l.level}] [${l.module}] ${l.message}`)
      .join("\n");
    copyText(text || "(空)", "日志已复制");
  };

  root.querySelector("#l-clear").onclick = async () => {
    await invoke("clear_logs").catch(() => {});
    store.logs = [];
    showToast("日志已清空");
    ctx.render();
  };
}
