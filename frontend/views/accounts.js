import { esc } from "../app.js";

export function renderAccountsView(root, ctx) {
  const { store, invoke, showToast, openModal, closeModal } = ctx;
  const cfg = store.config;
  const totalBalance = cfg.accounts.reduce((acc, a) => acc + (a.balanceCcu || 0), 0);

  root.innerHTML = `
    <div class="card">
      <div class="row-between">
        <div>
          <div class="card-title">Google 多账号保险箱 (${cfg.accounts.length} 个)</div>
          <div class="card-sub">全部账号合计剩余：${totalBalance.toFixed(1)} 点 · 仅用于合规管理自有付费账号余额与防忘关机，请勿通过多号轮换绕过 Colab 限额</div>
        </div>
        <div class="row">
          <button class="btn btn-icon" id="a-refresh-all" title="刷新全部账号余额与在线状态">↻</button>
          <button class="btn btn-primary" id="a-add-btn">👤+ 添加账号</button>
        </div>
      </div>
    </div>

    ${
      cfg.accounts.length === 0
        ? `<div class="card">
             <div class="card-sub">保险箱中还没有账号。点击右上角「添加账号」完成 Google OAuth 登录或导入 Refresh Token，凭据将加密保存在 Windows 凭据管理器中。</div>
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
                        ? `<button class="btn btn-sm btn-primary" data-switch="${esc(a.id)}">切换使用</button>
                           <button class="btn btn-icon" data-del="${esc(a.id)}" title="移除账号">🗑</button>`
                        : ""
                    }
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
      <div class="card-title">添加 Google 账号到保险箱</div>
      <div class="card-sub mt-6">方式一：使用 Google 桌面应用 OAuth2 拉起系统浏览器登录（推荐）；方式二：直接导入已有 Refresh Token。</div>

      <div class="card mt-10" style="background:#121419">
        <div style="font-weight:600">方式一：浏览器 OAuth2 PKCE 登录</div>
        <div class="col mt-6">
          <input id="oa-cid" class="input" value="${esc(cfg.oauth.clientId)}" placeholder="Google OAuth Client ID (桌面应用类型)" />
          <input id="oa-csec" type="password" class="input" value="${esc(cfg.oauth.clientSecret)}" placeholder="Client Secret（可选）" />
          <button class="btn btn-primary" id="oa-login">🌐 拉起浏览器授权登录</button>
        </div>
      </div>

      <div class="card mt-8" style="background:#121419">
        <div style="font-weight:600">方式二：导入 Refresh Token</div>
        <div class="col mt-6">
          <input id="imp-email" class="input" placeholder="Gmail 邮箱地址" />
          <input id="imp-rt" type="password" class="input" placeholder="1//0gxxxxxxxxx..." />
          <button class="btn" id="imp-save">导入并写入凭据管理器</button>
        </div>
      </div>

      <div class="row mt-10" style="justify-content:flex-end">
        <button class="btn" id="oa-cancel">关闭</button>
      </div>
      `,
      (card) => {
        card.querySelector("#oa-cancel").onclick = closeModal;
        card.querySelector("#oa-login").onclick = async () => {
          const clientId = card.querySelector("#oa-cid").value.trim();
          const clientSecret = card.querySelector("#oa-csec").value.trim();
          showToast("请在打开的浏览器中完成 Google 授权...");
          try {
            const acc = await invoke("add_google_account_oauth", {
              clientId: clientId || null,
              clientSecret: clientSecret || null,
            });
            showToast(`已添加账号：${acc.email}`);
            closeModal();
          } catch (e) {
            showToast(String(e), "err");
          }
        };

        card.querySelector("#imp-save").onclick = async () => {
          const email = card.querySelector("#imp-email").value.trim();
          const refreshToken = card.querySelector("#imp-rt").value.trim();
          try {
            const acc = await invoke("import_account_refresh_token", {
              email,
              refreshToken,
            });
            showToast(`已导入账号：${acc.email}`);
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
