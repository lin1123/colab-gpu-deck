import { esc } from "../app.js";

export function renderAccountsView(root, ctx) {
  const { store, invoke, showToast, openModal, closeModal } = ctx;
  const cfg = store.config;
  const totalBalance = cfg.accounts.reduce((acc, a) => acc + (a.balanceCcu || 0), 0);

  root.innerHTML = `
    <div class="card">
      <div class="row-between">
        <div>
          <div class="card-title">Google Colab 官方 CLI 账号 (${cfg.accounts.length} 个)</div>
          <div class="card-sub">全部账号合计剩余：${totalBalance.toFixed(1)} 点 · 由 Google 官方 <code>google-colab-cli</code> 驱动登录、查余额、申卡与 SSH 隧道</div>
        </div>
        <div class="row">
          <button class="btn btn-icon" id="a-refresh-all" title="通过官方 Colab CLI 刷新余额与在线实例">↻</button>
          <button class="btn btn-primary" id="a-add-btn">👤+ 官方 CLI 登录 / 同步</button>
        </div>
      </div>
    </div>

    ${
      cfg.accounts.length === 0
        ? `<div class="card">
             <div class="card-sub">尚未连接 Google 官方 Colab CLI。点击右上角「官方 CLI 登录 / 同步」将拉起 Google 官方浏览器授权并读取算力点余额（无需个人 GCP 私有 API）。</div>
           </div>`
        : cfg.accounts
            .map(
              (a) => `
              <div class="card ${a.isActive ? "highlight-green" : ""}">
                <div class="row-between">
                  <div class="row">
                    <span class="dot ${a.isActive ? "dot-green" : "dot-gray"}"></span>
                    <span style="font-size:14px;font-weight:700">${esc(a.email)}</span>
                    ${a.isActive ? `<span class="badge badge-green">当前使用</span>` : ""}
                  </div>
                  <div class="row">
                    ${
                      !a.isActive
                        ? `<button class="btn btn-sm btn-primary" data-switch="${esc(a.id)}">切换使用</button>`
                        : ""
                    }
                    <button class="btn btn-icon" data-del="${esc(a.id)}" title="退出官方 CLI 登录并移除">🗑</button>
                  </div>
                </div>

                <div class="row-between mt-8">
                  <div class="row-wrap">
                    <span class="badge badge-green">余额 ${a.balanceCcu.toFixed(1)} 点</span>
                    ${a.burnRatePerHour > 0 ? `<span class="badge badge-amber">${a.burnRatePerHour.toFixed(1)} 点/时</span>` : ""}
                    ${
                      a.activeMachines > 0
                        ? `<span class="badge badge-red">🔥 ${a.activeMachines} 台计费中</span>`
                        : `<span class="badge badge-gray">0 台在线</span>`
                    }
                  </div>
                  ${
                    a.activeMachines > 0 || a.isActive
                      ? `<button class="btn btn-sm btn-danger-soft" data-stop-acc="${esc(a.id)}">关停该号机器</button>`
                      : ""
                  }
                </div>
              </div>`
            )
            .join("")
    }
  `;

  root.querySelector("#a-refresh-all").onclick = async () => {
    showToast("正在同步全部账号余额与在线实例...");
    try {
      await invoke("refresh_all_accounts");
      showToast("全家账单已更新");
    } catch (e) {
      showToast(String(e), "err");
    }
  };

  root.querySelector("#a-add-btn").onclick = () => {
    openModal(
      `
      <div class="card-title">连接 Google 官方 Colab CLI 账号</div>
      <div class="card-sub mt-6">使用 Google 官方开源的 <code>google-colab-cli</code> 完成浏览器登录、算力余额查询、GPU/CPU 申卡与 SSH 端口转发（不再受个人项目 Colab Private API 403 限制）。</div>

      <div class="card mt-10" style="background:#121419">
        <div style="font-weight:600">一键授权登录 / 同步余额（推荐）</div>
        <div class="card-sub mt-6">若尚未登录，将自动拉起默认浏览器进入 Google 官方授权页；授权后凭据由官方 CLI 加密存入 Windows 凭据管理器。</div>
        <div class="col mt-8">
          <button class="btn btn-primary" id="oa-login">🌐 拉起官方 Colab CLI 登录并同步余额</button>
        </div>
      </div>

      <div class="card mt-8" style="background:#121419">
        <div style="font-weight:600">可选：自定义当前账号显示名称 / 邮箱备注</div>
        <div class="col mt-6">
          <input id="imp-email" class="input" value="${esc(cfg.accounts.find((a) => a.isActive)?.email || "")}" placeholder="如 yourname@gmail.com" />
          <button class="btn" id="imp-save">更新备注并同步余额</button>
        </div>
      </div>

      <div class="row mt-10" style="justify-content:flex-end">
        <button class="btn" id="oa-cancel">关闭</button>
      </div>
      `,
      (card) => {
        card.querySelector("#oa-cancel").onclick = closeModal;
        card.querySelector("#oa-login").onclick = async () => {
          showToast("正在通过官方 Colab CLI 验证登录（首次将拉起浏览器授权）...");
          try {
            const acc = await invoke("add_google_account_oauth", {
              clientId: null,
              clientSecret: null,
            });
            showToast(`官方 CLI 登录成功：余额 ${acc.balanceCcu.toFixed(1)} 点`);
            closeModal();
          } catch (e) {
            showToast(String(e), "err");
          }
        };

        card.querySelector("#imp-save").onclick = async () => {
          const email = card.querySelector("#imp-email").value.trim();
          try {
            const acc = await invoke("import_account_refresh_token", {
              email,
              refreshToken: "",
            });
            showToast(`已同步账号：${acc.email}（余额 ${acc.balanceCcu.toFixed(1)} 点）`);
            closeModal();
          } catch (e) {
            showToast(String(e), "err");
          }
        };
      }
    );
  };

  root.querySelectorAll("[data-switch]").forEach((btn) => {
    btn.onclick = async () => {
      try {
        await invoke("switch_active_account", { accountId: btn.dataset.switch });
        showToast("已切换当前使用账号");
      } catch (e) {
        showToast(String(e), "err");
      }
    };
  });

  root.querySelectorAll("[data-stop-acc]").forEach((btn) => {
    btn.onclick = async () => {
      try {
        const msg = await invoke("stop_account_machines", {
          accountId: btn.dataset.stopAcc,
        });
        showToast(msg);
      } catch (e) {
        showToast(String(e), "err");
      }
    };
  });

  root.querySelectorAll("[data-del]").forEach((btn) => {
    btn.onclick = async () => {
      try {
        await invoke("delete_account", { accountId: btn.dataset.del });
        showToast("账号已移除");
      } catch (e) {
        showToast(String(e), "err");
      }
    };
  });
}
