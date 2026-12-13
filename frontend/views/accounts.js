import { esc } from "../app.js";

export function renderAccountsView(root, ctx) {
  const { store, invoke, showToast, copyText, openModal, closeModal } = ctx;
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
    let currentAuthUrl = "";
    openModal(
      `
      <div class="card-title">连接 Google 官方 Colab CLI 账号</div>
      <div class="card-sub mt-6">使用 Google 官方 <code>google-colab-cli</code> 在软件内完成授权登录、算力余额查询、GPU/CPU 申卡与 SSH 端口转发，无需打开命令行。</div>

      <div class="card mt-10" style="background:#121419">
        <div style="font-weight:600">第 1 步：拉起 Google 官方授权页</div>
        <div class="card-sub mt-6">点击下方按钮会自动用浏览器打开 Google 官方授权页（若已登录则直接同步余额）。</div>
        <div class="col mt-8">
          <button class="btn btn-primary" id="oa-login">🌐 打开 Google 官方授权页（或一键同步）</button>
        </div>
      </div>

      <div class="card mt-8 hidden" id="oa-code-box" style="background:#121419;border-color:rgba(22,119,255,0.5)">
        <div style="font-weight:600;color:#60a5fa">第 2 步：粘贴 Google 页面显示的授权码</div>
        <div class="card-sub mt-6">在浏览器中点击同意后，复制页面显示的 Authorization Code 粘贴到下方并提交：</div>
        <div class="row mt-6">
          <button class="btn btn-sm" id="oa-reopen-url">🧭 重新打开授权页</button>
          <button class="btn btn-sm" id="oa-copy-url">📋 复制授权链接</button>
        </div>
        <div class="col mt-8">
          <input id="oa-code-input" class="input" placeholder="粘贴 Google 授权码（如 4/0Axxxxxxxx...）" />
          <button class="btn btn-primary" id="oa-code-submit">✅ 提交授权码并完成登录</button>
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
        const loginBtn = card.querySelector("#oa-login");
        const codeBox = card.querySelector("#oa-code-box");
        const codeInput = card.querySelector("#oa-code-input");
        const submitBtn = card.querySelector("#oa-code-submit");

        card.querySelector("#oa-cancel").onclick = () => {
          invoke("cancel_colab_cli_auth").catch(() => {});
          closeModal();
        };

        card.querySelector("#oa-reopen-url").onclick = () => {
          if (currentAuthUrl) {
            invoke("open_external_url", { url: currentAuthUrl }).catch((e) =>
              showToast(String(e), "err")
            );
          }
        };

        card.querySelector("#oa-copy-url").onclick = () => {
          if (currentAuthUrl) copyText(currentAuthUrl, "已复制授权链接");
        };

        loginBtn.onclick = async () => {
          loginBtn.disabled = true;
          loginBtn.textContent = "⏳ 正在准备 Google 官方授权页...";
          try {
            const res = await invoke("start_colab_cli_auth");
            if (res.status === "authenticated" && res.account) {
              showToast(`官方 CLI 已登录：余额 ${res.account.balanceCcu.toFixed(1)} 点`);
              closeModal();
            } else if (res.status === "needs_code" && res.authUrl) {
              currentAuthUrl = res.authUrl;
              codeBox.classList.remove("hidden");
              showToast("已自动打开 Google 授权页，请复制授权码粘贴到弹窗中");
              setTimeout(() => codeInput.focus(), 50);
            }
          } catch (e) {
            showToast(String(e), "err");
          } finally {
            loginBtn.disabled = false;
            loginBtn.textContent = "🌐 重新打开 Google 官方授权页";
          }
        };

        async function doSubmitCode() {
          const code = codeInput.value.trim();
          if (!code) {
            showToast("请先粘贴 Google 页面显示的授权码", "err");
            return;
          }
          submitBtn.disabled = true;
          submitBtn.textContent = "⏳ 正在验证授权码并同步余额...";
          try {
            const acc = await invoke("submit_colab_cli_auth_code", { code });
            showToast(`官方 CLI 登录成功：余额 ${acc.balanceCcu.toFixed(1)} 点`);
            closeModal();
          } catch (e) {
            showToast(String(e), "err");
          } finally {
            submitBtn.disabled = false;
            submitBtn.textContent = "✅ 提交授权码并完成登录";
          }
        }

        submitBtn.onclick = doSubmitCode;
        codeInput.onkeydown = (e) => {
          if (e.key === "Enter") doSubmitCode();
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
