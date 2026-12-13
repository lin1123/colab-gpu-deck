import { esc } from "../app.js";

export function renderSettingsView(root, ctx) {
  const { store, invoke, showToast, openModal, closeModal } = ctx;
  const cfg = store.config;
  const currentLlm =
    cfg.models.find((m) => m.id === cfg.selectedModelId && m.kind === "llm") ||
    cfg.models.find((m) => m.kind === "llm");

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
        <input id="s-poll-secs" type="number" min="30" max="600" class="input setting-control" value="${cfg.gpuPolicy.pollIntervalSecs}" />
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
        <div class="card-title">☁ GCS 模型秒装仓库（谷歌云内网极速）</div>
        <div class="row">
          <button class="btn btn-sm" id="s-gcs-refresh">刷新</button>
          <button class="btn btn-sm" id="s-gcs-edit">换仓库</button>
        </div>
      </div>

      <div class="row-wrap mt-8">
        <span class="badge badge-blue" style="font-family:Consolas,monospace">${esc(cfg.gcs.bucket || "未配置 gs:// 仓库")}</span>
        <span class="badge badge-purple">HMAC 直连</span>
        <span class="badge badge-green">已存 ${cfg.gcs.cachedCount} 个</span>
        <span class="card-sub">${cfg.gcs.cachedSizeGb.toFixed(1)}G</span>
      </div>

      <div class="mt-10">
        <label class="checkbox-row">
          <input type="checkbox" id="s-gcs-enable" ${cfg.gcs.enableCache ? "checked" : ""} />
          <span>开机启用 GCS 秒装缓存（首装满血下载并后台入库，二次约 30 秒秒开）</span>
        </label>
      </div>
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

  async function saveAll() {
    try {
      await invoke("save_settings", {
        payload: {
          gpuPolicy: {
            codingVideoStrategy: root.querySelector("#s-coding-gpu").value,
            imageStrategy: root.querySelector("#s-image-gpu").value,
            reject40gbA100: true,
            pollIntervalSecs: Number(root.querySelector("#s-poll-secs").value) || 90,
          },
          llmParams: {
            quantMode: root.querySelector("#s-quant").value,
            contextSize: Number(root.querySelector("#s-ctx").value) || 524288,
            enableVision: root.querySelector("#s-vision").checked,
          },
          gcsEnableCache: root.querySelector("#s-gcs-enable").checked,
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

  root.querySelector("#s-save-all").onclick = saveAll;
  ["#s-coding-gpu", "#s-image-gpu", "#s-quant", "#s-ctx", "#s-vision", "#s-gcs-enable"].forEach(
    (sel) => {
      root.querySelector(sel).onchange = saveAll;
    }
  );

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
