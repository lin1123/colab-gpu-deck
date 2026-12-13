import { esc } from "../app.js";

function formatDownloads(n) {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}K`;
  return String(n);
}

function kindBadge(kind) {
  if (kind === "llm") return `<span class="badge badge-green">💻 大语言</span>`;
  if (kind === "image") return `<span class="badge badge-cyan">🎨 图片</span>`;
  return `<span class="badge badge-purple">🎬 视频</span>`;
}

export function renderModelsView(root, ctx) {
  const { store, invoke, showToast, openModal, closeModal } = ctx;
  const cfg = store.config;

  const filteredModels =
    store.modelFilter === "all"
      ? cfg.models
      : cfg.models.filter((m) => m.kind === store.modelFilter);

  const drawerHtml = store.addDrawerOpen
    ? `
    <div class="hf-drawer">
      <div style="color:#60a5fa;font-weight:700;font-size:13px">第 1 步：选择模型类型并搜索 Hugging Face</div>
      <div class="mode-tabs mt-8" style="width:100%;display:grid;grid-template-columns:repeat(3,1fr)">
        <button class="mode-tab ${store.hfSearchKind === "llm" ? "active" : ""}" data-hf-kind="llm">💻 大语言模型 (GGUF)</button>
        <button class="mode-tab ${store.hfSearchKind === "image" ? "active" : ""}" data-hf-kind="image">🎨 图片模型 (ComfyUI)</button>
        <button class="mode-tab ${store.hfSearchKind === "video" ? "active" : ""}" data-hf-kind="video">🎬 视频模型 (ComfyUI)</button>
      </div>

      <div class="row-wrap mt-8">
        <label class="checkbox-row">
          <input type="checkbox" id="m-uncensored" ${store.hfUncensoredOnly ? "checked" : ""} />
          <span>🔥 只看无审查</span>
        </label>
        ${[
          ["hot", "🔥 热门榜单"],
          ["GLM", "GLM"],
          ["Qwen", "Qwen"],
          ["DeepSeek", "DeepSeek"],
          ["Llama", "Llama"],
        ]
          .map(
            ([val, label]) =>
              `<button class="tag-pill ${store.hfActiveTag === val ? "active" : ""}" data-hf-tag="${val}">${label}</button>`
          )
          .join("")}
      </div>

      <div class="row mt-8">
        <input id="m-hf-query" class="input flex-1" value="${esc(store.hfQuery)}" placeholder="输入如 GLM / DeepSeek（或留空直接点搜索逛热门 / 贴 HF 链接）" />
        <button class="btn btn-primary" id="m-hf-search" ${store.hfSearching ? "disabled" : ""}>${store.hfSearching ? "搜索中..." : "搜索"}</button>
      </div>

      <div class="card-sub mt-8">点击仓库自动解析文件 + 自动体检 Google Colab 显卡能不能装下：</div>
      <div class="col mt-6" id="m-hf-results">
        ${
          store.hfResults.length === 0
            ? `<div class="card-sub" style="padding:10px 0">点击「搜索」加载 Hugging Face 实时模型列表</div>`
            : store.hfResults
                .map(
                  (r) => `
                  <div class="hf-result-item" data-repo="${esc(r.repoId)}">
                    <div class="flex-1" style="min-width:0">
                      <div style="font-weight:700;white-space:nowrap;overflow:hidden;text-overflow:ellipsis">${esc(r.repoId)}</div>
                      <div class="row mt-6">
                        ${r.uncensored ? `<span class="badge badge-purple">无审查 ✓</span>` : ""}
                        <span class="card-sub">↓ ${formatDownloads(r.downloads)}</span>
                        <span class="card-sub">♥ ${r.likes.toLocaleString()}</span>
                      </div>
                    </div>
                    <div class="row">
                      <span class="card-sub">›</span>
                      <button class="btn btn-icon" data-open-repo="${esc(r.repoId)}" title="在浏览器打开">🧭</button>
                    </div>
                  </div>`
                )
                .join("")
        }
      </div>
    </div>`
    : "";

  const listHtml = `
    <div class="row-wrap">
      <button class="btn btn-sm ${store.modelFilter === "all" ? "btn-primary" : ""}" data-filter="all">全部 (${cfg.models.length})</button>
      <button class="btn btn-sm ${store.modelFilter === "llm" ? "btn-primary" : ""}" data-filter="llm">💻 大语言</button>
      <button class="btn btn-sm ${store.modelFilter === "image" ? "btn-primary" : ""}" data-filter="image">🎨 图片</button>
      <button class="btn btn-sm ${store.modelFilter === "video" ? "btn-primary" : ""}" data-filter="video">🎬 视频</button>
    </div>

    <div class="col">
      ${filteredModels
        .map((m) => {
          const isSelected = m.id === cfg.selectedModelId;
          const borderCls = isSelected
            ? "highlight-green"
            : m.kind === "video"
              ? "highlight-purple"
              : "";
          return `
          <div class="card ${borderCls}">
            <div class="row-between">
              <div class="row flex-1" style="min-width:0">
                ${kindBadge(m.kind)}
                <span class="card-title" style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap">${esc(m.name)}</span>
                ${m.builtin ? `<span class="badge badge-gray">内置</span>` : `<span class="badge badge-blue">自定义</span>`}
              </div>
              <div class="row">
                ${
                  !String(m.hfRepo || "").startsWith("gdrive://")
                    ? `<button class="btn btn-sm" data-cpu-stage="${esc(m.id)}" title="用低费率 CPU 下载并存入 Google 云盘">☁ CPU入盘</button>`
                    : ""
                }
                ${
                  isSelected
                    ? `<span class="badge badge-green" style="padding:4px 10px">已选中</span>`
                    : `<button class="btn btn-sm btn-primary" data-pick-model="${esc(m.id)}" data-pick-kind="${m.kind}">选用</button>`
                }
                ${
                  !m.builtin
                    ? `<button class="btn btn-icon" data-del-model="${esc(m.id)}" title="删除">🗑</button>`
                    : ""
                }
              </div>
            </div>
            <div class="row-between mt-8">
              <span class="card-sub" style="font-family:Consolas,monospace;overflow:hidden;text-overflow:ellipsis;white-space:nowrap">${esc(m.hfRepo)}</span>
              <div class="row">
                ${m.selectedQuant ? `<span class="badge badge-blue">${esc(m.selectedQuant)}</span>` : ""}
                <span class="card-sub">约${m.estSizeGb.toFixed(1)}GB</span>
                <span class="badge badge-amber">${esc(m.gpuBadge)}</span>
              </div>
            </div>
          </div>`;
        })
        .join("")}
    </div>
  `;

  root.innerHTML = `
    <div class="card">
      <div class="row-between">
        <div>
          <div class="card-title">自定义模型库（直连 Hugging Face）</div>
          <div class="card-sub">支持大语言 (GGUF) / 图片 / 视频模型，添加后一键申卡下载即用</div>
        </div>
        <div class="row">
          <button class="btn btn-sm" id="m-scan-gdrive" title="扫描 Google 云端硬盘已有权重">☁ 扫云盘</button>
          <button class="btn btn-sm" id="m-visit-hf">🧭 逛官网</button>
          <button class="btn btn-sm ${cfg.hfTokenConfigured ? "badge-green" : ""}" id="m-hf-token">🔑 Token ${cfg.hfTokenConfigured ? "✓" : ""}</button>
          <button class="btn btn-sm btn-primary" id="m-toggle-drawer">${store.addDrawerOpen ? "∧ 收起" : "🔍 添加模型"}</button>
        </div>
      </div>
    </div>

    ${drawerHtml}
    ${store.addDrawerOpen ? "" : listHtml}
  `;

  root.querySelector("#m-visit-hf").onclick = () =>
    invoke("open_external_url", { url: "https://huggingface.co/models" });

  root.querySelector("#m-scan-gdrive").onclick = async () => {
    showToast("正在扫描 Google 云端硬盘中的大模型权重目录...");
    try {
      const items = await invoke("scan_gdrive_models");
      openGdriveScanModal(items, ctx);
    } catch (e) {
      showToast(String(e), "err");
    }
  };

  root.querySelector("#m-toggle-drawer").onclick = () => {
    store.addDrawerOpen = !store.addDrawerOpen;
    ctx.render();
  };

  root.querySelector("#m-hf-token").onclick = () => {
    openModal(
      `
      <div class="card-title">配置 Hugging Face Token</div>
      <div class="card-sub mt-6">填入 HF Read Token（hf_...）可解锁高速下载与门控模型，密钥将加密保存在 Windows 凭据管理器。</div>
      <input id="hf-tok-input" class="input mt-10" style="width:100%" placeholder="hf_xxxxxxxxxxxxxxxxxxxxxxxx" />
      <div class="row mt-10" style="justify-content:flex-end">
        <button class="btn" id="hf-cancel">取消</button>
        <button class="btn btn-primary" id="hf-save">验证并保存</button>
      </div>
      `,
      (card) => {
        card.querySelector("#hf-cancel").onclick = closeModal;
        card.querySelector("#hf-save").onclick = async () => {
          const val = card.querySelector("#hf-tok-input").value.trim();
          if (!val) return showToast("请输入 Token", "err");
          try {
            const name = await invoke("save_hf_token", { token: val });
            showToast(`HF Token 验证通过 (${name})`);
            closeModal();
          } catch (e) {
            showToast(String(e), "err");
          }
        };
      }
    );
  };

  if (store.addDrawerOpen) {
    root.querySelectorAll("[data-hf-kind]").forEach((btn) => {
      btn.onclick = () => {
        store.hfSearchKind = btn.dataset.hfKind;
        ctx.render();
      };
    });

    root.querySelector("#m-uncensored").onchange = (e) => {
      store.hfUncensoredOnly = e.target.checked;
    };

    root.querySelectorAll("[data-hf-tag]").forEach((btn) => {
      btn.onclick = () => {
        store.hfActiveTag = btn.dataset.hfTag;
        runSearch();
      };
    });

    const queryInput = root.querySelector("#m-hf-query");
    queryInput.oninput = (e) => {
      store.hfQuery = e.target.value;
    };
    queryInput.onkeydown = (e) => {
      if (e.key === "Enter") runSearch();
    };
    root.querySelector("#m-hf-search").onclick = runSearch;

    async function runSearch() {
      store.hfSearching = true;
      ctx.render();
      try {
        store.hfResults = await invoke("search_hf_models", {
          kind: store.hfSearchKind,
          query: store.hfQuery,
          uncensoredOnly: store.hfUncensoredOnly,
          tag: store.hfActiveTag,
        });
      } catch (e) {
        showToast(`搜索失败: ${e}`, "err");
      } finally {
        store.hfSearching = false;
        ctx.render();
      }
    }

    root.querySelectorAll("[data-open-repo]").forEach((btn) => {
      btn.onclick = (e) => {
        e.stopPropagation();
        invoke("open_external_url", {
          url: `https://huggingface.co/${btn.dataset.openRepo}`,
        });
      };
    });

    root.querySelectorAll("[data-repo]").forEach((item) => {
      item.onclick = async () => {
        const repoId = item.dataset.repo;
        showToast(`正在解析 ${repoId} 并做显存体检...`);
        try {
          const report = await invoke("inspect_hf_repo", {
            repoId,
            kind: store.hfSearchKind,
          });
          openInspectModal(report, ctx);
        } catch (e) {
          showToast(`解析仓库失败: ${e}`, "err");
        }
      };
    });
  } else {
    root.querySelectorAll("[data-filter]").forEach((btn) => {
      btn.onclick = () => {
        store.modelFilter = btn.dataset.filter;
        ctx.render();
      };
    });

    root.querySelectorAll("[data-pick-model]").forEach((btn) => {
      btn.onclick = async () => {
        try {
          const data = await invoke("set_mode_and_model", {
            mode: btn.dataset.pickKind,
            modelId: btn.dataset.pickModel,
          });
          store.config = data.config;
          store.connection = data.connection;
          showToast("已选用该模型");
          ctx.render();
        } catch (e) {
          showToast(String(e), "err");
        }
      };
    });

    root.querySelectorAll("[data-cpu-stage]").forEach((btn) => {
      btn.onclick = async () => {
        try {
          const msg = await invoke("stage_model_via_cpu", {
            modelId: btn.dataset.cpuStage,
            autoSwitchToGpu: false,
          });
          showToast(msg);
          ctx.switchTab("console");
        } catch (e) {
          showToast(String(e), "err");
        }
      };
    });

    root.querySelectorAll("[data-del-model]").forEach((btn) => {
      btn.onclick = async () => {
        try {
          await invoke("delete_custom_model", { modelId: btn.dataset.delModel });
          showToast("已删除自定义模型");
        } catch (e) {
          showToast(String(e), "err");
        }
      };
    });
  }
}

function openInspectModal(report, ctx) {
  const { invoke, openModal, closeModal, showToast, store } = ctx;
  const quantsHtml =
    report.quantOptions.length > 0
      ? `<div class="mt-8">
           <div class="card-sub mb-6">${report.kind === "llm" ? "选择要收录的量化文件：" : "选择要收录的精度套装（多精度仓库自动精简）："}</div>
           <select id="ins-quant" class="select" style="width:100%">
             ${report.quantOptions
               .map((q, idx) =>
                 report.kind === "llm"
                   ? `<option value="${idx}">${esc(q.quantLabel)} · ${q.sizeGb}GB（估显存 ${q.estVramGb}GB · ${q.fitsA10080g ? "A100 80G ✓" : q.fitsG496g ? "G4 96G ✓" : "超限"}）</option>`
                   : `<option value="${idx}">${esc(q.quantLabel)} 套装 · 约 ${q.sizeGb}GB${q.quantLabel === "ALL" ? "（整仓全部精度）" : "（自动过滤其他重复精度）"}</option>`
               )
               .join("")}
           </select>
         </div>`
      : "";

  const shortName = report.repoId.split("/")[1] || report.repoId;
  openModal(
    `
    <div class="card-title">Google Colab 显存体检报告</div>
    <div class="card-sub mt-6" style="font-family:Consolas,monospace">${esc(report.repoId)}</div>
    <div class="card mt-8" style="background:#121419">
      <div class="row-between">
        <span class="badge ${report.fitsColab ? "badge-green" : "badge-red"}">${report.fitsColab ? "体检通过 ✓" : "显存告警"}</span>
        <span class="badge badge-amber">推荐显卡: ${esc(report.recommendedGpu)}</span>
      </div>
      <div class="mt-6" style="font-size:12.5px">${esc(report.summary)}</div>
      ${report.mmprojFile ? `<div class="card-sub mt-6">已自动发现看图投影文件：${esc(report.mmprojFile)} (${report.mmprojSizeGb}GB)</div>` : ""}
    </div>
    <div class="mt-8">
      <div class="card-sub mb-6">显示名称：</div>
      <input id="ins-name" class="input" style="width:100%" value="${esc(shortName)}" />
    </div>
    ${quantsHtml}
    <div class="row mt-10" style="justify-content:flex-end">
      <button class="btn" id="ins-cancel">取消</button>
      <button class="btn btn-primary" id="ins-add">加入模型库</button>
    </div>
    `,
    (card) => {
      card.querySelector("#ins-cancel").onclick = closeModal;
      card.querySelector("#ins-add").onclick = async () => {
        const displayName = card.querySelector("#ins-name").value.trim() || shortName;
        const qSelect = card.querySelector("#ins-quant");
        const chosenQuant = qSelect ? report.quantOptions[Number(qSelect.value)] : null;
        const idSlug = shortName.toLowerCase().replace(/[^a-z0-9._-]+/g, "-");

        try {
          await invoke("add_custom_model", {
            model: {
              id: idSlug,
              name: displayName,
              kind: report.kind,
              hfRepo: report.repoId,
              estSizeGb: chosenQuant ? chosenQuant.sizeGb : report.totalSizeGb,
              gpuBadge: report.recommendedGpu,
              builtin: false,
              uncensored: report.repoId.toLowerCase().includes("uncensored") ||
                report.repoId.toLowerCase().includes("abliterated"),
              selectedQuant: chosenQuant ? chosenQuant.quantLabel : null,
              ggufFile: report.kind === "llm" && chosenQuant ? chosenQuant.filename : null,
              mmprojFile: report.mmprojFile,
              paramLabel: null,
            },
          });
          store.addDrawerOpen = false;
          closeModal();
          showToast(`已收录模型：${displayName}`);
        } catch (e) {
          showToast(String(e), "err");
        }
      };
    }
  );
}

function openGdriveScanModal(items, ctx) {
  const { invoke, openModal, closeModal, showToast, store } = ctx;
  const rootFolder = store.config?.gdrive?.rootFolder || "ColabGPUDeck";
  const bodyHtml =
    items.length === 0
      ? `<div class="card mt-8" style="background:#121419">
           <div style="font-weight:600">暂未在云盘目录中发现模型文件夹</div>
           <div class="card-sub mt-6">
             自动支持两种 Google 云端硬盘目录结构：<br/>
             • 原生 ComfyUI 结构：<code>ComfyUI_Data/models/{checkpoints,diffusion_models,loras,vae,...}</code>（保留 <code>input/output/user</code> 不必移动）<br/>
             • 默认结构：<code>${esc(rootFolder)}/models/&lt;模型名&gt;/</code>（LLM）或 <code>${esc(rootFolder)}/comfy_models/&lt;模型名&gt;/</code>（ComfyUI）<br/>
             若为手动上传到网盘的文件，请确认已在「配置」页使用「完整读写 (drive)」模式重新授权绑定网盘。
           </div>
         </div>`
      : `<div class="col mt-8">
           ${items
             .map(
               (it, idx) => `
               <div class="card" style="background:#121419;padding:10px">
                 <div class="row-between">
                   <div class="row flex-1" style="min-width:0">
                     ${kindBadge(it.kind)}
                     <strong style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap">${esc(it.name || it.id)}</strong>
                   </div>
                   <div class="row">
                     ${
                       it.kind !== "llm"
                         ? `<select class="select" data-gd-kind="${idx}" style="padding:3px 6px;font-size:11.5px">
                              <option value="image" ${it.kind === "image" ? "selected" : ""}>🎨 图片 (L4)</option>
                              <option value="video" ${it.kind === "video" ? "selected" : ""}>🎬 视频 (80G+)</option>
                            </select>`
                         : ""
                     }
                     <button class="btn btn-sm btn-primary" data-gd-import="${idx}">收录</button>
                   </div>
                 </div>
                 <div class="card-sub mt-6" style="font-family:Consolas,monospace">
                   ${esc(it.drivePath)} · ${it.sizeGb.toFixed(1)}GB · ${it.fileCount} 个文件
                   ${it.ggufFile ? ` · ${esc(it.ggufFile)}` : ""}
                 </div>
               </div>`
             )
             .join("")}
         </div>`;

  openModal(
    `
    <div class="card-title">Google 云端硬盘大模型扫描结果 (${items.length})</div>
    <div class="card-sub mt-6">收录后连接显卡即可直接从云盘下载到显卡环境并自动完成安装与配置。</div>
    ${bodyHtml}
    <div class="row mt-10" style="justify-content:flex-end">
      <button class="btn" id="gd-scan-close">关闭</button>
    </div>
    `,
    (card) => {
      card.querySelector("#gd-scan-close").onclick = closeModal;
      card.querySelectorAll("[data-gd-import]").forEach((btn) => {
        btn.onclick = async () => {
          const idx = Number(btn.dataset.gdImport);
          const item = items[idx];
          const kindSel = card.querySelector(`[data-gd-kind="${idx}"]`);
          const chosenKind = kindSel ? kindSel.value : item.kind;
          const isNativeComfy = item.drivePath.endsWith("/models") && chosenKind !== "llm";
          const modelId =
            isNativeComfy && chosenKind === "video" ? `${item.id}-video` : item.id;
          const displayName = isNativeComfy
            ? `${item.id} (${chosenKind === "video" ? "视频大卡 · 云盘 ComfyUI" : "画图省点 · 云盘 ComfyUI"})`
            : item.name;
          const gpuBadge = chosenKind === "image" ? "L4" : "自动显卡";
          try {
            await invoke("add_custom_model", {
              model: {
                id: modelId,
                name: displayName,
                kind: chosenKind,
                hfRepo: `gdrive://${item.drivePath}`,
                estSizeGb: item.sizeGb,
                gpuBadge,
                builtin: false,
                uncensored: item.id.toLowerCase().includes("uncensored"),
                selectedQuant: item.ggufFile ? "GGUF" : null,
                ggufFile: item.ggufFile,
                mmprojFile: item.mmprojFile,
                paramLabel: "云盘权重",
              },
            });
            showToast(`已收录云盘模型：${displayName}`);
          } catch (e) {
            showToast(String(e), "err");
          }
        };
      });
    }
  );
}
