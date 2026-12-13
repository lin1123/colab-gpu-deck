use crate::core::gcs_store::normalize_bucket_name;
use crate::core::gdrive_store::{build_rclone_conf_base64, normalize_root_folder};
use crate::core::models::{GcsConfig, GoogleDriveConfig, LlmParamsConfig, ModelItem, ModelKind};

fn shell_escape(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[derive(Debug, Clone, Copy)]
pub struct GdriveRuntimeAuth<'a> {
    pub client_id: &'a str,
    pub client_secret: &'a str,
    pub access_token: &'a str,
    pub refresh_token: &'a str,
}

pub struct RemoteBootstrapParams<'a> {
    pub model: &'a ModelItem,
    pub llm_params: &'a LlmParamsConfig,
    pub storage_backend: &'a str,
    pub gcs: &'a GcsConfig,
    pub gdrive: &'a GoogleDriveConfig,
    pub hf_token: Option<&'a str>,
    pub gcs_hmac: Option<(&'a str, &'a str)>,
    pub gdrive_auth: Option<GdriveRuntimeAuth<'a>>,
}

/// Generates the remote Colab bootstrap script for LLM (`llama-server`) with:
/// 1) CUDA-enabled `llama-server` release installation preserving shared `.so` libraries via wrapper
/// 2) Google Drive (`rclone` multi-thread) or GCS HMAC (`s5cmd`) cache pull, or sharded-aware HF fallback
/// 3) Mutual stop of ComfyUI to free VRAM + strict health-check fail-fast
/// 4) Background upload with live `rclone` percentage parsing to `/tmp/gcs_upload.log`
pub fn build_llm_bootstrap_script(params: &RemoteBootstrapParams<'_>) -> String {
    let model_id = shell_escape(&params.model.id);
    let hf_repo = shell_escape(&params.model.hf_repo);
    let gguf_file = shell_escape(params.model.gguf_file.as_deref().unwrap_or(""));
    let mmproj_file = if params.llm_params.enable_vision {
        shell_escape(params.model.mmproj_file.as_deref().unwrap_or(""))
    } else {
        "''".to_string()
    };
    let enable_vision = if params.llm_params.enable_vision {
        "1"
    } else {
        "0"
    };
    let ctx_size = params.llm_params.context_size;
    let hf_token = shell_escape(params.hf_token.unwrap_or(""));

    let use_gdrive = params.storage_backend == "gdrive"
        && params.gdrive.enable_cache
        && params.gdrive_auth.is_some();
    let use_gcs = !use_gdrive
        && params.storage_backend == "gcs"
        && params.gcs.enable_cache
        && params.gcs_hmac.is_some()
        && !params.gcs.bucket.is_empty();

    let gdrive_enabled = if use_gdrive { "1" } else { "0" };
    let gdrive_root = shell_escape(&normalize_root_folder(&params.gdrive.root_folder));
    let rclone_conf_b64 = if let Some(auth) = params.gdrive_auth.filter(|_| use_gdrive) {
        shell_escape(&build_rclone_conf_base64(
            auth.client_id,
            auth.client_secret,
            auth.access_token,
            auth.refresh_token,
            &params.gdrive.scope_mode,
        ))
    } else {
        "''".to_string()
    };

    let gcs_enabled = if use_gcs { "1" } else { "0" };
    let gcs_bucket = shell_escape(&normalize_bucket_name(&params.gcs.bucket));
    let gcs_endpoint = shell_escape(&params.gcs.endpoint);
    let (gcs_ak, gcs_sk) = params.gcs_hmac.unwrap_or(("", ""));
    let gcs_ak_esc = shell_escape(gcs_ak);
    let gcs_sk_esc = shell_escape(gcs_sk);

    format!(
        r#"#!/usr/bin/env bash
set -euo pipefail

export MODEL_ID={model_id}
export HF_REPO={hf_repo}
export GGUF_FILE={gguf_file}
export MMPROJ_FILE={mmproj_file}
export ENABLE_VISION={enable_vision}
export CTX_SIZE={ctx_size}
export HF_TOKEN={hf_token}
export GDRIVE_ENABLED={gdrive_enabled}
export GDRIVE_ROOT={gdrive_root}
export RCLONE_CONF_B64={rclone_conf_b64}
export GCS_ENABLED={gcs_enabled}
export GCS_BUCKET={gcs_bucket}
export GCS_ENDPOINT={gcs_endpoint}
export AWS_ACCESS_KEY_ID={gcs_ak_esc}
export AWS_SECRET_ACCESS_KEY={gcs_sk_esc}
export S3_ENDPOINT_URL="$GCS_ENDPOINT"
export HF_XET_HIGH_PERFORMANCE=1

export WORKDIR="/content/colab_deck"
export MODEL_DIR="$WORKDIR/models/$MODEL_ID"
export RCLONE_CONF="$WORKDIR/rclone.conf"
mkdir -p "$WORKDIR/bin" "$MODEL_DIR"
export PATH="$WORKDIR/bin:$PATH"

# Free VRAM if ComfyUI was running previously on this GPU (cross-mode hot restart)
pkill -f "ComfyUI/main.py" >/dev/null 2>&1 || true

# 1. Prepare persistence binary (rclone for Google Drive or s5cmd for GCS)
if [ "$GDRIVE_ENABLED" = "1" ]; then
  if ! command -v rclone >/dev/null 2>&1; then
    curl -sSL "https://downloads.rclone.org/rclone-current-linux-amd64.zip" -o "$WORKDIR/rclone.zip"
    unzip -qo "$WORKDIR/rclone.zip" -d "$WORKDIR/rclone_bin"
    find "$WORKDIR/rclone_bin" -type f -name 'rclone' -exec cp {{}} "$WORKDIR/bin/rclone" \;
    chmod +x "$WORKDIR/bin/rclone"
  fi
  printf '%s' "$RCLONE_CONF_B64" | base64 -d > "$RCLONE_CONF"
  chmod 600 "$RCLONE_CONF"
fi

if [ "$GCS_ENABLED" = "1" ] && ! command -v s5cmd >/dev/null 2>&1; then
  curl -sSL "https://github.com/peak/s5cmd/releases/download/v2.3.0/s5cmd_2.3.0_Linux-64bit.tar.gz" \
    | tar -xz -C "$WORKDIR/bin" s5cmd
  chmod +x "$WORKDIR/bin/s5cmd"
fi

# 2. Ensure CUDA-enabled llama-server with all sibling .so libraries preserved via wrapper
if [ ! -x "$WORKDIR/bin/llama-server" ]; then
  pip -q install -U huggingface_hub hf_xet >/dev/null 2>&1 || true
  LLAMA_URL=$(python3 - <<'PY'
import json, urllib.request
req = urllib.request.Request(
    "https://api.github.com/repos/ggml-org/llama.cpp/releases/latest",
    headers={{"User-Agent": "ColabGPUDeck/0.1.1"}},
)
with urllib.request.urlopen(req, timeout=20) as resp:
    assets = json.loads(resp.read().decode("utf-8")).get("assets", [])

def score(name: str) -> int:
    n = name.lower()
    if not (n.endswith(".tar.gz") or n.endswith(".zip")):
        return -1
    if "arm64" in n or "aarch64" in n or "win-" in n or "macos" in n or "cudart-" in n:
        return -1
    if "ubuntu" not in n and "linux" not in n:
        return -1
    s = 10
    if "x64" in n or "x86_64" in n:
        s += 20
    if "cuda" in n:
        s += 100
        if "cu12" in n or "cuda-12" in n or "cuda12" in n:
            s += 30
    if n.endswith(".tar.gz"):
        s += 5
    return s

best = max(assets, key=lambda a: score(a.get("name", "")), default=None)
if best and score(best.get("name", "")) > 0:
    print(best["browser_download_url"])
PY
)
  if [ -z "$LLAMA_URL" ]; then
    echo "[部署] 错误：无法从 GitHub Releases 解析 llama-server 下载地址" >&2
    exit 1
  fi
  echo "[部署] 正在安装 llama-server：$LLAMA_URL"
  rm -rf "$WORKDIR/llama_bin" && mkdir -p "$WORKDIR/llama_bin"
  if [[ "$LLAMA_URL" == *.tar.gz ]]; then
    curl -sSL "$LLAMA_URL" -o "$WORKDIR/llama.tar.gz"
    tar -xzf "$WORKDIR/llama.tar.gz" -C "$WORKDIR/llama_bin"
    rm -f "$WORKDIR/llama.tar.gz"
  else
    curl -sSL "$LLAMA_URL" -o "$WORKDIR/llama.zip"
    unzip -qo "$WORKDIR/llama.zip" -d "$WORKDIR/llama_bin"
    rm -f "$WORKDIR/llama.zip"
  fi
  LLAMA_BIN=$(find "$WORKDIR/llama_bin" -type f -name 'llama-server' | head -n1 || true)
  if [ -z "$LLAMA_BIN" ]; then
    echo "[部署] 错误：解压包中未找到 llama-server 可执行文件" >&2
    exit 1
  fi
  chmod +x "$LLAMA_BIN"
  LLAMA_DIR=$(dirname "$LLAMA_BIN")
  cat > "$WORKDIR/bin/llama-server" <<WRAP_EOF
#!/usr/bin/env bash
export LD_LIBRARY_PATH="$LLAMA_DIR:\${{LD_LIBRARY_PATH:-}}"
exec "$LLAMA_BIN" "\$@"
WRAP_EOF
  chmod +x "$WORKDIR/bin/llama-server"
fi

"$WORKDIR/bin/llama-server" --version >/dev/null 2>&1 || {{
  echo "[部署] 错误：llama-server 动态库校验失败" >&2
  exit 1
}}

# 3. Fetch model weights (explicit gdrive:// path, Google Drive multi-thread pull, GCS, then sharded-aware HF fallback)
NEED_UPLOAD=0
UPLOAD_TARGET=""
GDRIVE_PREFIX="gdrive:$GDRIVE_ROOT/models/$MODEL_ID"
IS_EXPLICIT_GDRIVE=0
case "$HF_REPO" in
  gdrive://*)
    GDRIVE_PREFIX="gdrive:${{HF_REPO#gdrive://}}"
    IS_EXPLICIT_GDRIVE=1
    ;;
esac
GCS_PREFIX="s3://$GCS_BUCKET/$MODEL_ID"

gdrive_cache_ready() {{
  local target="$1"
  if [ "$IS_EXPLICIT_GDRIVE" = "1" ]; then
    [ -n "$(rclone lsf --config "$RCLONE_CONF" --tpslimit 6 "$target" 2>/dev/null || true)" ]
  else
    [ -n "$(rclone lsf --config "$RCLONE_CONF" --tpslimit 6 "$target/.colab_deck_complete" 2>/dev/null || true)" ]
  fi
}}

if [ "$GDRIVE_ENABLED" = "1" ] && gdrive_cache_ready "$GDRIVE_PREFIX"; then
  echo "[Google Drive] 命中网盘模型目录 ($GDRIVE_PREFIX)，正在多线程高速拉取到本地显卡环境..."
  rclone copy --config "$RCLONE_CONF" --fast-list --tpslimit 6 --tpslimit-burst 12 --transfers 4 --multi-thread-streams 4 --multi-thread-cutoff 64M --drive-chunk-size 128M "$GDRIVE_PREFIX" "$MODEL_DIR"
elif [ "$GDRIVE_ENABLED" = "1" ] && [ "$IS_EXPLICIT_GDRIVE" = "0" ] && gdrive_cache_ready "gdrive:$GDRIVE_ROOT/llm_models/$MODEL_ID"; then
  GDRIVE_PREFIX="gdrive:$GDRIVE_ROOT/llm_models/$MODEL_ID"
  echo "[Google Drive] 命中网盘 LLM 目录 ($GDRIVE_PREFIX)，正在多线程高速拉取到本地显卡环境..."
  rclone copy --config "$RCLONE_CONF" --fast-list --tpslimit 6 --tpslimit-burst 12 --transfers 4 --multi-thread-streams 4 --multi-thread-cutoff 64M --drive-chunk-size 128M "$GDRIVE_PREFIX" "$MODEL_DIR"
elif [ "$GCS_ENABLED" = "1" ] && [ -n "$GGUF_FILE" ] && s5cmd ls "$GCS_PREFIX/$GGUF_FILE" >/dev/null 2>&1; then
  echo "[GCS] 命中秒装缓存，开始内网极速拉取..."
  s5cmd cp "$GCS_PREFIX/*" "$MODEL_DIR/"
else
  case "$HF_REPO" in
    ""|gdrive://*)
      echo "[Google Drive] 错误：云盘目录 $GDRIVE_PREFIX 中未找到权重文件，请确认已上传或检查云盘权限模式" >&2
      exit 1
      ;;
  esac
  echo "[HF] 云盘未命中，开始从 Hugging Face 下载模型权重..."
  pip -q install -U huggingface_hub hf_xet >/dev/null 2>&1 || true
  python3 - <<'PY'
from huggingface_hub import hf_hub_download, snapshot_download
import os, re
token = os.environ.get("HF_TOKEN") or None
repo = os.environ["HF_REPO"]
model_dir = os.environ["MODEL_DIR"]
gguf = os.environ.get("GGUF_FILE") or "model.Q8_0.gguf"
m = re.match(r"^(.*)-\d{{5}}-of-\d{{5}}\.gguf$", gguf, re.IGNORECASE)
if m:
    prefix = m.group(1)
    snapshot_download(repo_id=repo, allow_patterns=[f"{{prefix}}-*-of-*.gguf"], local_dir=model_dir, token=token, max_workers=8)
else:
    hf_hub_download(repo_id=repo, filename=gguf, local_dir=model_dir, token=token)
if os.environ.get("MMPROJ_FILE"):
    try:
        hf_hub_download(repo_id=repo, filename=os.environ["MMPROJ_FILE"], local_dir=model_dir, token=token)
    except Exception as e:
        print("mmproj skip:", e)
PY
  if [ "$GDRIVE_ENABLED" = "1" ]; then
    if rclone lsf --config "$RCLONE_CONF" --dirs-only --tpslimit 6 "gdrive:$GDRIVE_ROOT/models" 2>/dev/null | grep -qiE '^(checkpoints|diffusion_models|loras|text_encoders|vae|upscale_models|controlnet)/$'; then
      GDRIVE_PREFIX="gdrive:$GDRIVE_ROOT/llm_models/$MODEL_ID"
    fi
    NEED_UPLOAD=1
    UPLOAD_TARGET="gdrive"
  elif [ "$GCS_ENABLED" = "1" ]; then
    NEED_UPLOAD=1
    UPLOAD_TARGET="gcs"
  fi
fi

# 4. Auto-detect primary GGUF (handles single or sharded -00001-of-*) and mmproj
MAIN_GGUF=""
if [ -n "$GGUF_FILE" ] && [ -f "$MODEL_DIR/$GGUF_FILE" ]; then
  MAIN_GGUF="$MODEL_DIR/$GGUF_FILE"
else
  MAIN_GGUF=$(find "$MODEL_DIR" -maxdepth 2 -type f -iname '*-00001-of-*.gguf' ! -iname '*mmproj*' | sort | head -n1 || true)
  if [ -z "$MAIN_GGUF" ]; then
    MAIN_GGUF=$(find "$MODEL_DIR" -maxdepth 2 -type f -iname '*.gguf' ! -iname '*mmproj*' | sort | head -n1 || true)
  fi
fi
if [ -z "$MAIN_GGUF" ] || [ ! -f "$MAIN_GGUF" ]; then
  echo "[部署] 错误：在 $MODEL_DIR 中未找到可用的 .gguf 模型权重文件" >&2
  exit 1
fi

EXTRA_ARGS=""
if [ "$ENABLE_VISION" = "1" ]; then
  FOUND_MMPROJ=""
  if [ -n "$MMPROJ_FILE" ] && [ -f "$MODEL_DIR/$MMPROJ_FILE" ]; then
    FOUND_MMPROJ="$MODEL_DIR/$MMPROJ_FILE"
  else
    FOUND_MMPROJ=$(find "$MODEL_DIR" -maxdepth 2 -type f -iname '*mmproj*.gguf' | sort | head -n1 || true)
  fi
  if [ -n "$FOUND_MMPROJ" ]; then
    EXTRA_ARGS="--mmproj $FOUND_MMPROJ"
  fi
fi

# 5. Restart llama-server and enforce HTTP health check (fail-fast if crashed)
pkill -f "llama-server" >/dev/null 2>&1 || true
nohup "$WORKDIR/bin/llama-server" \
  -m "$MAIN_GGUF" \
  $EXTRA_ARGS \
  --host 127.0.0.1 \
  --port 8080 \
  -ngl 999 \
  -c "$CTX_SIZE" \
  -fa on \
  -ctk q8_0 \
  -ctv q8_0 \
  --jinja \
  --alias "$MODEL_ID" \
  > /tmp/llama_server.log 2>&1 &

READY=0
for i in $(seq 1 60); do
  if curl -sSf http://127.0.0.1:8080/health >/dev/null 2>&1; then
    echo "[部署] llama-server 已就绪：$(basename "$MAIN_GGUF")"
    READY=1
    break
  fi
  sleep 1
done

if [ "$READY" != "1" ]; then
  echo "[部署] 错误：llama-server 在 60 秒内未能就绪，日志尾部：" >&2
  tail -n 20 /tmp/llama_server.log >&2 || true
  exit 1
fi

# 6. Async background upload with real live percentage parsing (always clears banner on exit)
if [ "$NEED_UPLOAD" = "1" ]; then
  rm -f /tmp/gcs_upload.log
  (
    trap 'echo "DONE" > /tmp/gcs_upload.log' EXIT
    BASE_NAME=$(basename "$MAIN_GGUF")
    echo "1/1|$BASE_NAME|5" > /tmp/gcs_upload.log
    if [ "$UPLOAD_TARGET" = "gdrive" ]; then
      (
        set -o pipefail
        rclone copy --config "$RCLONE_CONF" --tpslimit 6 --tpslimit-burst 12 --transfers 4 --drive-chunk-size 256M --buffer-size 64M --stats 5s --stats-one-line -v "$MODEL_DIR" "$GDRIVE_PREFIX" 2>&1 \
          | while IFS= read -r line; do
              PCT=$(printf '%s' "$line" | grep -oE '[0-9]+%' | head -n1 | tr -d '%' || true)
              if [ -n "$PCT" ]; then
                echo "1/1|$BASE_NAME|$PCT" > /tmp/gcs_upload.log
              fi
            done
        printf '{{"model_id":"%s","completed_at":"%s"}}\n' "$MODEL_ID" "$(date -u +%Y-%m-%dT%H:%M:%SZ)" > "$WORKDIR/.colab_deck_complete"
        rclone copyto --config "$RCLONE_CONF" --tpslimit 6 "$WORKDIR/.colab_deck_complete" "$GDRIVE_PREFIX/.colab_deck_complete"
        rm -f "$WORKDIR/.colab_deck_complete"
      ) || true
    else
      s5cmd cp "$MODEL_DIR/*" "$GCS_PREFIX/" >/dev/null 2>&1 || true
    fi
  ) </dev/null >/dev/null 2>&1 &
fi

echo "BOOTSTRAP_LLM_READY"
"#
    )
}

const COMFY_SMART_DOWNLOAD_PY: &str = r#"from huggingface_hub import HfApi, snapshot_download
import os

token = os.environ.get("HF_TOKEN") or None
repo = os.environ["HF_REPO"]
target_dir = os.environ.get("STAGE_DIR") or os.environ["MODEL_DIR"]
prec_req = (os.environ.get("COMFY_PRECISION") or "auto").strip().lower()
weight_exts = (".safetensors", ".ckpt", ".pt", ".pth", ".bin", ".gguf")
shared_dirs = {"vae", "loras", "embeddings", "upscale_models"}

def detect_prec(path: str):
    low = path.lower()
    top = low.split("/")[0] if "/" in low else ""
    if top in shared_dirs:
        return None
    name = low.rsplit("/", 1)[-1]
    if any(k in name for k in ("fp8", "e4m3", "e5m2")):
        return "fp8"
    if any(k in name for k in ("int8", "q8_", "_q8")):
        return "int8"
    if any(k in name for k in ("w4a8", "nvfp4", "fp4", "int4", "nf4")):
        return "w4a8"
    if any(k in name for k in ("bf16", "fp16", "_f16")):
        return "bf16"
    if any(k in name for k in ("fp32", "_f32")):
        return "fp32"
    return None

allow_patterns = None
if prec_req not in ("all", "full"):
    try:
        api = HfApi(token=token)
        tree = list(api.list_repo_tree(repo_id=repo, recursive=True))
        files = []
        for item in tree:
            p = getattr(item, "path", None)
            sz = getattr(item, "size", None)
            if p and sz is not None:
                files.append((p, int(sz)))
        weight_files = [(p, sz) for p, sz in files if p.lower().endswith(weight_exts)]
        total_bytes = sum(sz for _, sz in weight_files)
        total_gb = total_bytes / (1024 ** 3)
        families = []
        for cand in ("fp8", "int8", "w4a8", "bf16", "fp32"):
            if any(detect_prec(p) == cand for p, _ in weight_files):
                families.append(cand)
        if len(families) >= 2 and (prec_req != "auto" or total_gb > 40.0):
            chosen = prec_req if prec_req in families else next((c for c in ("fp8", "int8", "bf16", "w4a8", "fp32") if c in families), families[0])
            dirs_with_chosen = set()
            for p, _ in weight_files:
                if detect_prec(p) == chosen:
                    dirs_with_chosen.add(p.split("/")[0].lower() if "/" in p else "")
            kept = []
            kept_bytes = 0
            for p, sz in files:
                if not p.lower().endswith(weight_exts):
                    kept.append(p)
                    continue
                tag = detect_prec(p)
                top = p.split("/")[0].lower() if "/" in p else ""
                if tag is None or tag == chosen or top not in dirs_with_chosen:
                    kept.append(p)
                    kept_bytes += sz
            kept_gb = kept_bytes / (1024 ** 3)
            saved_gb = max(0.0, total_gb - kept_gb)
            print(f"[精度过滤] 检测到多精度大仓（整仓 {total_gb:.1f}GB），按 [{chosen.upper()}] 精简为 {len(kept)}/{len(files)} 个文件（约 {kept_gb:.1f}GB，省去 {saved_gb:.1f}GB）", flush=True)
            allow_patterns = kept
    except Exception as e:
        print(f"[精度过滤] 仓库目录预检跳过（回退整仓下载）: {e}", flush=True)

snapshot_download(
    repo_id=repo,
    allow_patterns=allow_patterns,
    local_dir=target_dir,
    token=token,
    max_workers=8,
)"#;

/// Generates the remote Colab bootstrap script for ComfyUI (Image / Video models) with:
/// 1) Mutual stop of llama-server to free VRAM + fast pip install (skipping Colab's preinstalled PyTorch)
/// 2) Google Drive (`rclone` multi-thread) or GCS (`s5cmd`) model pull & caching
/// 3) Clean smart symlink routing (no duplicate extra_model_paths entries!) + strict 8188 readiness fail-fast
/// 4) Race-free 15s change-detected incremental backup (tracks stable >=3s files only, checks rclone exit codes, retries on failure)
pub fn build_comfy_bootstrap_script(params: &RemoteBootstrapParams<'_>) -> String {
    let model_id = shell_escape(&params.model.id);
    let hf_repo = shell_escape(&params.model.hf_repo);
    let hf_token = shell_escape(params.hf_token.unwrap_or(""));
    let comfy_precision = shell_escape(
        params
            .model
            .selected_quant
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("auto"),
    );
    let comfy_download_py = COMFY_SMART_DOWNLOAD_PY;

    let gdrive_has_auth = params.storage_backend == "gdrive" && params.gdrive_auth.is_some();
    let gdrive_cache = gdrive_has_auth && params.gdrive.enable_cache;
    let gdrive_sync = gdrive_has_auth && params.gdrive.sync_comfy_outputs;
    let use_rclone = gdrive_cache || gdrive_sync;

    let use_gcs = !use_rclone
        && params.storage_backend == "gcs"
        && params.gcs.enable_cache
        && params.gcs_hmac.is_some()
        && !params.gcs.bucket.is_empty();

    let gdrive_cache_flag = if gdrive_cache { "1" } else { "0" };
    let gdrive_sync_flag = if gdrive_sync { "1" } else { "0" };
    let gdrive_root = shell_escape(&normalize_root_folder(&params.gdrive.root_folder));
    let rclone_conf_b64 = if let Some(auth) = params.gdrive_auth.filter(|_| use_rclone) {
        shell_escape(&build_rclone_conf_base64(
            auth.client_id,
            auth.client_secret,
            auth.access_token,
            auth.refresh_token,
            &params.gdrive.scope_mode,
        ))
    } else {
        "''".to_string()
    };

    let gcs_enabled = if use_gcs { "1" } else { "0" };
    let gcs_bucket = shell_escape(&normalize_bucket_name(&params.gcs.bucket));
    let gcs_endpoint = shell_escape(&params.gcs.endpoint);
    let (gcs_ak, gcs_sk) = params.gcs_hmac.unwrap_or(("", ""));
    let gcs_ak_esc = shell_escape(gcs_ak);
    let gcs_sk_esc = shell_escape(gcs_sk);

    format!(
        r#"#!/usr/bin/env bash
set -euo pipefail

export MODEL_ID={model_id}
export HF_REPO={hf_repo}
export HF_TOKEN={hf_token}
export COMFY_PRECISION={comfy_precision}
export GDRIVE_CACHE={gdrive_cache_flag}
export GDRIVE_SYNC_OUTPUTS={gdrive_sync_flag}
export GDRIVE_ROOT={gdrive_root}
export RCLONE_CONF_B64={rclone_conf_b64}
export GCS_ENABLED={gcs_enabled}
export GCS_BUCKET={gcs_bucket}
export GCS_ENDPOINT={gcs_endpoint}
export AWS_ACCESS_KEY_ID={gcs_ak_esc}
export AWS_SECRET_ACCESS_KEY={gcs_sk_esc}
export S3_ENDPOINT_URL="$GCS_ENDPOINT"
export HF_XET_HIGH_PERFORMANCE=1

export WORKDIR="/content/colab_deck"
export RCLONE_CONF="$WORKDIR/rclone.conf"
mkdir -p "$WORKDIR/bin" "$WORKDIR/comfy_models"
export PATH="$WORKDIR/bin:$PATH"

# Free VRAM if llama-server was running previously on this GPU (cross-mode hot restart)
pkill -f "llama-server" >/dev/null 2>&1 || true

if [ "$GDRIVE_CACHE" = "1" ] || [ "$GDRIVE_SYNC_OUTPUTS" = "1" ]; then
  if ! command -v rclone >/dev/null 2>&1; then
    curl -sSL "https://downloads.rclone.org/rclone-current-linux-amd64.zip" -o "$WORKDIR/rclone.zip"
    unzip -qo "$WORKDIR/rclone.zip" -d "$WORKDIR/rclone_bin"
    find "$WORKDIR/rclone_bin" -type f -name 'rclone' -exec cp {{}} "$WORKDIR/bin/rclone" \;
    chmod +x "$WORKDIR/bin/rclone"
  fi
  printf '%s' "$RCLONE_CONF_B64" | base64 -d > "$RCLONE_CONF"
  chmod 600 "$RCLONE_CONF"
fi

if [ "$GCS_ENABLED" = "1" ] && ! command -v s5cmd >/dev/null 2>&1; then
  curl -sSL "https://github.com/peak/s5cmd/releases/download/v2.3.0/s5cmd_2.3.0_Linux-64bit.tar.gz" \
    | tar -xz -C "$WORKDIR/bin" s5cmd
  chmod +x "$WORKDIR/bin/s5cmd"
fi

# 1. Install ComfyUI & deps fast (skip reinstalling Colab's preinstalled CUDA PyTorch)
COMFY_DIR="/content/ComfyUI"
if [ ! -d "$COMFY_DIR" ]; then
  git clone --depth=1 https://github.com/comfyanonymous/ComfyUI.git "$COMFY_DIR"
  grep -ivE '^(torch|torchvision|torchaudio)([=<>!~ ]|$)' "$COMFY_DIR/requirements.txt" > "$WORKDIR/comfy_reqs_notorch.txt" || true
  pip -q install -r "$WORKDIR/comfy_reqs_notorch.txt" huggingface_hub hf_xet imageio-ffmpeg >/dev/null 2>&1 || true
fi

export MODEL_DIR="$WORKDIR/comfy_models/$MODEL_ID"
mkdir -p "$MODEL_DIR" "$COMFY_DIR/input" "$COMFY_DIR/output" "$COMFY_DIR/user"

# Resolve Google Drive layout: supports both native ComfyUI_Data (models/input/output/user)
# and ColabGPUDeck (comfy_models/<id>, comfy_outputs, comfy_user).
GDRIVE_MODEL_PREFIX="gdrive:$GDRIVE_ROOT/comfy_models/$MODEL_ID"
GDRIVE_COMFY_BASE="$GDRIVE_ROOT"
NATIVE_COMFY_LAYOUT=0
IS_EXPLICIT_GDRIVE=0
case "$HF_REPO" in
  gdrive://*)
    GDRIVE_REL="${{HF_REPO#gdrive://}}"
    GDRIVE_MODEL_PREFIX="gdrive:$GDRIVE_REL"
    IS_EXPLICIT_GDRIVE=1
    case "$GDRIVE_REL" in
      */models)
        GDRIVE_COMFY_BASE="${{GDRIVE_REL%/models}}"
        NATIVE_COMFY_LAYOUT=1
        ;;
    esac
    ;;
esac

if [ "$GDRIVE_SYNC_OUTPUTS" = "1" ] && [ "$NATIVE_COMFY_LAYOUT" = "0" ]; then
  ROOT_DIRS=$(rclone lsf --config "$RCLONE_CONF" --dirs-only --tpslimit 6 "gdrive:$GDRIVE_COMFY_BASE" 2>/dev/null || true)
  if printf '%s\n' "$ROOT_DIRS" | grep -qE '^(output|user|input)/$' && ! printf '%s\n' "$ROOT_DIRS" | grep -qE '^comfy_outputs/$'; then
    NATIVE_COMFY_LAYOUT=1
  fi
fi

if [ "$NATIVE_COMFY_LAYOUT" = "1" ]; then
  GDRIVE_OUT_DIR="$GDRIVE_COMFY_BASE/output"
  GDRIVE_USER_DIR="$GDRIVE_COMFY_BASE/user"
  GDRIVE_INPUT_DIR="$GDRIVE_COMFY_BASE/input"
else
  GDRIVE_OUT_DIR="$GDRIVE_ROOT/comfy_outputs"
  GDRIVE_USER_DIR="$GDRIVE_ROOT/comfy_user"
  GDRIVE_INPUT_DIR=""
fi

# 2. Restore saved ComfyUI workflows (and input media for native layout) from Google Drive (if enabled)
if [ "$GDRIVE_SYNC_OUTPUTS" = "1" ]; then
  echo "[Google Drive] 正在恢复历史 ComfyUI 工作流 (gdrive:$GDRIVE_USER_DIR)..."
  rclone copy --config "$RCLONE_CONF" --fast-list --tpslimit 6 --tpslimit-burst 12 "gdrive:$GDRIVE_USER_DIR" "$COMFY_DIR/user" >/dev/null 2>&1 || true
  if [ -n "$GDRIVE_INPUT_DIR" ]; then
    echo "[Google Drive] 正在同步 ComfyUI 输入素材 (gdrive:$GDRIVE_INPUT_DIR)..."
    rclone copy --config "$RCLONE_CONF" --fast-list --tpslimit 6 --tpslimit-burst 12 "gdrive:$GDRIVE_INPUT_DIR" "$COMFY_DIR/input" >/dev/null 2>&1 || true
  fi
fi

# 3. Download model weights from Google Drive / GCS cache, or HF fallback
NEED_UPLOAD=0
UPLOAD_TARGET=""
GCS_MODEL_PREFIX="s3://$GCS_BUCKET/comfy_models/$MODEL_ID"

comfy_gdrive_ready() {{
  if [ "$IS_EXPLICIT_GDRIVE" = "1" ]; then
    [ -n "$(rclone lsf --config "$RCLONE_CONF" --tpslimit 6 "$GDRIVE_MODEL_PREFIX" 2>/dev/null || true)" ]
  else
    [ -n "$(rclone lsf --config "$RCLONE_CONF" --tpslimit 6 "$GDRIVE_MODEL_PREFIX/.colab_deck_complete" 2>/dev/null || true)" ]
  fi
}}

if [ "$GDRIVE_CACHE" = "1" ] && comfy_gdrive_ready; then
  echo "[Google Drive] 命中 ComfyUI 模型目录 ($GDRIVE_MODEL_PREFIX)，正在多线程高速下载到显卡环境..."
  rclone copy --config "$RCLONE_CONF" --fast-list --tpslimit 6 --tpslimit-burst 12 --transfers 4 --multi-thread-streams 4 --multi-thread-cutoff 64M --drive-chunk-size 128M "$GDRIVE_MODEL_PREFIX" "$MODEL_DIR"
elif [ "$GCS_ENABLED" = "1" ] && s5cmd ls "$GCS_MODEL_PREFIX/*" >/dev/null 2>&1; then
  echo "[GCS] 命中 ComfyUI 模型缓存，开始内网拉取..."
  s5cmd cp "$GCS_MODEL_PREFIX/*" "$MODEL_DIR/"
else
  case "$HF_REPO" in
    ""|gdrive://*)
      echo "[Google Drive] 错误：云盘目录 $GDRIVE_MODEL_PREFIX 中未找到权重文件，请确认已上传或检查云盘权限模式" >&2
      exit 1
      ;;
  esac
  echo "[HF] 首次下载 ComfyUI 模型权重（精度策略：$COMFY_PRECISION）..."
  python3 -u - <<'PY'
{comfy_download_py}
PY
  if [ "$GDRIVE_CACHE" = "1" ]; then
    NEED_UPLOAD=1
    UPLOAD_TARGET="gdrive"
  elif [ "$GCS_ENABLED" = "1" ]; then
    NEED_UPLOAD=1
    UPLOAD_TARGET="gcs"
  fi
fi

# 4. Route weights cleanly via symlinks only (removes extra_model_paths.yaml to prevent duplicate dropdown entries)
rm -f "$COMFY_DIR/extra_model_paths.yaml"
python3 - <<'PY'
import os
from pathlib import Path

model_dir = Path(os.environ["MODEL_DIR"])
comfy_models = Path("/content/ComfyUI/models")
weight_exts = {{".safetensors", ".ckpt", ".pt", ".pth", ".bin", ".gguf"}}
known_dirs = {{
    "checkpoints",
    "diffusion_models",
    "unet",
    "text_encoders",
    "clip",
    "vae",
    "loras",
    "clip_vision",
    "controlnet",
    "upscale_models",
    "embeddings",
    "style_models",
}}

def link_file(src: Path, category: str, rel_sub=None):
    dst = comfy_models / category / (rel_sub if rel_sub is not None else src.name)
    dst.parent.mkdir(parents=True, exist_ok=True)
    if dst.is_symlink() or dst.exists():
        try:
            dst.unlink()
        except OSError:
            return
    try:
        dst.symlink_to(src)
    except OSError:
        pass

linked = 0
for p in model_dir.rglob("*"):
    if not p.is_file() or p.suffix.lower() not in weight_exts:
        continue
    rel_path = p.relative_to(model_dir)
    rel_parts = [part.lower() for part in rel_path.parts[:-1]]
    name = p.name.lower()
    matched_idx = next((i for i, d in enumerate(rel_parts) if d in known_dirs), None)
    if matched_idx is not None:
        sub_rel = Path(*rel_path.parts[matched_idx + 1:])
        link_file(p, rel_parts[matched_idx], sub_rel)
    elif "vae" in name or "ae.s" in name:
        link_file(p, "vae")
    elif "lora" in name:
        link_file(p, "loras")
    elif "controlnet" in name:
        link_file(p, "controlnet")
    elif "clip_vision" in name or "siglip" in name:
        link_file(p, "clip_vision")
    elif any(k in name for k in ("t5xxl", "umt5", "clip_l", "clip_g", "text_encoder", "qwen_2.5")):
        link_file(p, "text_encoders")
        link_file(p, "clip")
    elif any(k in name for k in ("unet", "dit", "transformer", "flux", "wan", "hunyuan", "ltx", "minimax")):
        link_file(p, "diffusion_models")
    else:
        link_file(p, "checkpoints")
    linked += 1
print(f"[配置] 已自动挂载 {{linked}} 个权重文件到 ComfyUI 分类目录")
PY

# 5. Start ComfyUI and enforce HTTP readiness (fail-fast if crashed)
pkill -f "ComfyUI/main.py" >/dev/null 2>&1 || true
nohup python3 "$COMFY_DIR/main.py" --listen 127.0.0.1 --port 8188 > /tmp/comfyui.log 2>&1 &

READY=0
for i in $(seq 1 60); do
  if curl -sSf http://127.0.0.1:8188/system_stats >/dev/null 2>&1; then
    echo "[部署] ComfyUI 已就绪（端口 8188）"
    READY=1
    break
  fi
  sleep 1
done

if [ "$READY" != "1" ]; then
  echo "[部署] 错误：ComfyUI 在 60 秒内未能就绪，日志尾部：" >&2
  tail -n 20 /tmp/comfyui.log >&2 || true
  exit 1
fi

# 6. Async background upload of newly downloaded model weights with live percentage parsing (always clears banner on exit)
if [ "$NEED_UPLOAD" = "1" ]; then
  rm -f /tmp/gcs_upload.log
  (
    trap 'echo "DONE" > /tmp/gcs_upload.log' EXIT
    echo "1/1|$MODEL_ID|5" > /tmp/gcs_upload.log
    if [ "$UPLOAD_TARGET" = "gdrive" ]; then
      (
        set -o pipefail
        rclone copy --config "$RCLONE_CONF" --tpslimit 6 --tpslimit-burst 12 --transfers 4 --drive-chunk-size 256M --buffer-size 64M --stats 5s --stats-one-line -v "$MODEL_DIR" "$GDRIVE_MODEL_PREFIX" 2>&1 \
          | while IFS= read -r line; do
              PCT=$(printf '%s' "$line" | grep -oE '[0-9]+%' | head -n1 | tr -d '%' || true)
              if [ -n "$PCT" ]; then
                echo "1/1|$MODEL_ID|$PCT" > /tmp/gcs_upload.log
              fi
            done
        printf '{{"model_id":"%s","precision":"%s","completed_at":"%s"}}\n' "$MODEL_ID" "$COMFY_PRECISION" "$(date -u +%Y-%m-%dT%H:%M:%SZ)" > "$WORKDIR/.colab_deck_complete"
        rclone copyto --config "$RCLONE_CONF" --tpslimit 6 "$WORKDIR/.colab_deck_complete" "$GDRIVE_MODEL_PREFIX/.colab_deck_complete"
        rm -f "$WORKDIR/.colab_deck_complete"
      ) || true
    else
      s5cmd cp "$MODEL_DIR/*" "$GCS_MODEL_PREFIX/" >/dev/null 2>&1 || true
    fi
  ) </dev/null >/dev/null 2>&1 &
fi

# 7. Race-free 15s change-detected incremental backup for generated images/videos & workflows:
#    - Uses flock to prevent concurrent overlap between periodic loop, manual sync, and shutdown flush
#    - Only hashes stable files (>=3s old) on periodic runs, so files currently being written are NEVER skipped forever
#    - Checks rclone exit status before advancing STATE_FILE, guaranteeing automatic retry on transient Drive errors
if [ "$GDRIVE_SYNC_OUTPUTS" = "1" ]; then
  cat > "$WORKDIR/sync_outputs.sh" <<SYNC_EOF
#!/usr/bin/env bash
set -euo pipefail
export PATH="/content/colab_deck/bin:\$PATH"
if command -v flock >/dev/null 2>&1; then
  exec 9>/tmp/colab_deck_sync.lock
  flock -w 20 9 || exit 0
fi
STATE_FILE="/tmp/colab_deck_sync.sha"
STATUS_FILE="/tmp/gdrive_sync_status.log"
FORCE_MODE="\${{1:-}}"

SCAN_INFO=\$(python3 - "\$FORCE_MODE" <<'PY'
import hashlib, os, sys, time
force = sys.argv[1] == "--force"
now = time.time()
stable_lines = []
has_fresh = False
out_count = 0
latest_mtime = -1.0
latest_name = "暂无作品"

for root_dir, is_out in [("/content/ComfyUI/output", True), ("/content/ComfyUI/user", False)]:
    if not os.path.isdir(root_dir):
        continue
    for dp, _, fns in os.walk(root_dir):
        for fn in fns:
            fp = os.path.join(dp, fn)
            try:
                st = os.stat(fp)
            except OSError:
                continue
            if is_out:
                out_count += 1
                if st.st_mtime > latest_mtime:
                    latest_mtime = st.st_mtime
                    latest_name = fn
            if not force and (now - st.st_mtime) < 3.0:
                has_fresh = True
            else:
                stable_lines.append(f"{{st.st_mtime:.3f}}|{{st.st_size}}|{{fp}}")

stable_lines.sort()
h = hashlib.sha256("\n".join(stable_lines).encode("utf-8")).hexdigest()
print(f"{{h}}|{{1 if has_fresh else 0}}|{{out_count}}|{{latest_name}}")
PY
)

CUR_HASH=\$(printf '%s' "\$SCAN_INFO" | cut -d'|' -f1)
HAS_FRESH=\$(printf '%s' "\$SCAN_INFO" | cut -d'|' -f2)
OUT_COUNT=\$(printf '%s' "\$SCAN_INFO" | cut -d'|' -f3)
LATEST_NAME=\$(printf '%s' "\$SCAN_INFO" | cut -d'|' -f4-)
PREV_HASH=\$(cat "\$STATE_FILE" 2>/dev/null || true)

if [ "\$CUR_HASH" = "\$PREV_HASH" ] && [ "\$FORCE_MODE" != "--force" ]; then
  exit 0
fi

AGE_ARG="--min-age 3s"
if [ "\$FORCE_MODE" = "--force" ]; then
  AGE_ARG=""
fi

SYNC_OK=1
if [ -d "/content/ComfyUI/output" ]; then
  if ! rclone copy --config "/content/colab_deck/rclone.conf" --tpslimit 6 --tpslimit-burst 12 --transfers 3 \$AGE_ARG "/content/ComfyUI/output" "gdrive:$GDRIVE_OUT_DIR" >/dev/null 2>&1; then
    SYNC_OK=0
  fi
fi
if [ -d "/content/ComfyUI/user" ]; then
  if ! rclone copy --config "/content/colab_deck/rclone.conf" --tpslimit 6 --tpslimit-burst 12 --update --transfers 3 "/content/ComfyUI/user" "gdrive:$GDRIVE_USER_DIR" >/dev/null 2>&1; then
    SYNC_OK=0
  fi
fi

NOW_HM=\$(date +%H:%M:%S)
if [ "\$SYNC_OK" = "1" ]; then
  printf '%s|%s|%s\n' "\$OUT_COUNT" "\$LATEST_NAME" "\$NOW_HM" > "\$STATUS_FILE"
  if [ "\$HAS_FRESH" = "0" ] || [ "\$FORCE_MODE" = "--force" ]; then
    printf '%s' "\$CUR_HASH" > "\$STATE_FILE"
  fi
else
  printf '%s|%s|%s\n' "\$OUT_COUNT" "上传失败(将自动重试)" "\$NOW_HM" > "\$STATUS_FILE"
  exit 1
fi
SYNC_EOF
  chmod +x "$WORKDIR/sync_outputs.sh"
  pkill -f "colab_deck_sync_loop" >/dev/null 2>&1 || true
  nohup bash -c 'exec -a colab_deck_sync_loop bash -c "while true; do sleep 15; /content/colab_deck/sync_outputs.sh || true; done"' </dev/null >/dev/null 2>&1 &
fi

echo "BOOTSTRAP_COMFY_READY"
"#
    )
}

/// Telemetry probe command executed over the persistent SSH session every 5 seconds.
pub const TELEMETRY_PROBE_CMD: &str = r#"nvidia-smi --query-gpu=name,utilization.gpu,temperature.gpu,power.draw,memory.used,memory.total --format=csv,noheader,nounits 2>/dev/null || echo 'UNKNOWN,0,0,0,0,0'; echo '---MEM---'; free -m | awk '/Mem:/ {print $3","$2}'; echo '---DISK---'; df -BG / | awk 'NR==2 {gsub("G",""); print $3","$2}'; echo '---GCS---'; cat /tmp/gcs_upload.log 2>/dev/null || echo 'NONE'; echo '---SYNC---'; cat /tmp/gdrive_sync_status.log 2>/dev/null || echo 'NONE'"#;

/// Combined single-channel probe for CPU staging worker (replaces 2 separate SSH channels per 5s tick).
pub const CPU_TELEMETRY_AND_STATUS_CMD: &str = r#"echo 'CPU,0,0,0,0,0'; echo '---MEM---'; free -m | awk '/Mem:/ {print $3","$2}'; echo '---DISK---'; df -BG / | awk 'NR==2 {gsub("G",""); print $3","$2}'; echo '---GCS---'; cat /tmp/gcs_upload.log 2>/dev/null || echo 'NONE'; echo '---SYNC---'; echo 'NONE'; echo '---CPUSTAGE---'; cat /tmp/cpu_stage.status 2>/dev/null || echo 'RUNNING'; echo '---LOG---'; tail -n 3 /tmp/cpu_stage.log 2>/dev/null || true"#;

/// Flushes any pending ComfyUI outputs & workflows to Google Drive and ALWAYS wipes remote rclone.conf before unassigning the VM.
pub const FLUSH_SYNC_CMD: &str = r#"pkill -f "colab_deck_sync_loop" >/dev/null 2>&1 || true; if [ -x /content/colab_deck/sync_outputs.sh ]; then SYNC_EC=0; /content/colab_deck/sync_outputs.sh --force || SYNC_EC=$?; rm -f /content/colab_deck/rclone.conf; if [ "$SYNC_EC" = "0" ]; then echo "SYNC_FLUSH_OK"; else echo "SYNC_FLUSH_FAILED:$SYNC_EC"; fi; else rm -f /content/colab_deck/rclone.conf; echo "NO_SYNC_SCRIPT"; fi"#;

/// Triggers an immediate forced sync of ComfyUI outputs & workflows without deleting rclone.conf (used while online).
pub const MANUAL_SYNC_NOW_CMD: &str = r#"if [ -x /content/colab_deck/sync_outputs.sh ]; then /content/colab_deck/sync_outputs.sh --force && cat /tmp/gdrive_sync_status.log 2>/dev/null || echo "SYNC_NOW_OK"; else echo "NO_SYNC_SCRIPT"; fi"#;

/// Generates a foreground streaming script executed via `colab exec -s <session> --timeout 0`
/// on a low-cost Colab CPU VM so the Jupyter kernel stays continuously active (preventing Colab's
/// 15-minute idle VM reclamation):
/// 1) Checks free disk space & whether the model is already cached in Google Drive / GCS
/// 2) Downloads weights from Hugging Face via Xet high-performance transfer (supports sharded GGUF)
/// 3) Uploads them into Google Drive (`rclone` 256M chunks with live % progress) or GCS (`s5cmd`)
/// 4) Always wipes `rclone.conf` and stops the metrics heartbeat on exit
pub fn build_cpu_stage_model_script(params: &RemoteBootstrapParams<'_>) -> String {
    let model_id = shell_escape(&params.model.id);
    let hf_repo = shell_escape(&params.model.hf_repo);
    let is_llm = if params.model.kind == ModelKind::Llm {
        "1"
    } else {
        "0"
    };
    let gguf_file = shell_escape(params.model.gguf_file.as_deref().unwrap_or(""));
    let mmproj_file = if params.llm_params.enable_vision {
        shell_escape(params.model.mmproj_file.as_deref().unwrap_or(""))
    } else {
        "''".to_string()
    };
    let hf_token = shell_escape(params.hf_token.unwrap_or(""));
    let comfy_precision = shell_escape(
        params
            .model
            .selected_quant
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("auto"),
    );
    let comfy_download_py = COMFY_SMART_DOWNLOAD_PY;
    let est_size_gb = params.model.est_size_gb.ceil().max(1.0) as u64;

    let use_gdrive = params.storage_backend == "gdrive" && params.gdrive_auth.is_some();
    let use_gcs = !use_gdrive
        && params.storage_backend == "gcs"
        && params.gcs_hmac.is_some()
        && !params.gcs.bucket.is_empty();

    let gdrive_enabled = if use_gdrive { "1" } else { "0" };
    let gdrive_root = shell_escape(&normalize_root_folder(&params.gdrive.root_folder));
    let rclone_conf_b64 = if let Some(auth) = params.gdrive_auth.filter(|_| use_gdrive) {
        shell_escape(&build_rclone_conf_base64(
            auth.client_id,
            auth.client_secret,
            auth.access_token,
            auth.refresh_token,
            &params.gdrive.scope_mode,
        ))
    } else {
        "''".to_string()
    };

    let gcs_enabled = if use_gcs { "1" } else { "0" };
    let gcs_bucket = shell_escape(&normalize_bucket_name(&params.gcs.bucket));
    let gcs_endpoint = shell_escape(&params.gcs.endpoint);
    let (gcs_ak, gcs_sk) = params.gcs_hmac.unwrap_or(("", ""));
    let gcs_ak_esc = shell_escape(gcs_ak);
    let gcs_sk_esc = shell_escape(gcs_sk);

    format!(
        r#"#!/usr/bin/env bash
set -euo pipefail

export MODEL_ID={model_id}
export HF_REPO={hf_repo}
export IS_LLM={is_llm}
export GGUF_FILE={gguf_file}
export MMPROJ_FILE={mmproj_file}
export HF_TOKEN={hf_token}
export COMFY_PRECISION={comfy_precision}
export EST_SIZE_GB={est_size_gb}
export GDRIVE_ENABLED={gdrive_enabled}
export GDRIVE_ROOT={gdrive_root}
export RCLONE_CONF_B64={rclone_conf_b64}
export GCS_ENABLED={gcs_enabled}
export GCS_BUCKET={gcs_bucket}
export GCS_ENDPOINT={gcs_endpoint}
export AWS_ACCESS_KEY_ID={gcs_ak_esc}
export AWS_SECRET_ACCESS_KEY={gcs_sk_esc}
export S3_ENDPOINT_URL="$GCS_ENDPOINT"
export HF_XET_HIGH_PERFORMANCE=1

export WORKDIR="/content/colab_deck"
export STAGE_DIR="$WORKDIR/stage/$MODEL_ID"
export RCLONE_CONF="$WORKDIR/rclone.conf"
mkdir -p "$WORKDIR/bin" "$STAGE_DIR"
export PATH="$WORKDIR/bin:$PATH"

METRICS_PID=""
cleanup_on_exit() {{
  if [ -n "$METRICS_PID" ]; then
    kill "$METRICS_PID" >/dev/null 2>&1 || true
  fi
  rm -f "$RCLONE_CONF"
}}
trap cleanup_on_exit EXIT

# Emit periodic RAM/Disk/StageMB telemetry every 10s (leading newline prevents gluing onto tqdm \r lines)
(
  while true; do
    MEM=$(free -m | awk '/Mem:/ {{print $3"|"$2}}')
    DISK=$(df -BG / | awk 'NR==2 {{gsub("G",""); print $3"|"$2}}')
    STAGE_MB=$(du -sm "$STAGE_DIR" 2>/dev/null | awk '{{print $1}}' || echo 0)
    printf '\n@@METRICS|%s|%s|%s\n' "${{MEM:-0|0}}" "${{DISK:-0|0}}" "${{STAGE_MB:-0}}"
    sleep 10
  done
) &
METRICS_PID=$!

if [ "$GDRIVE_ENABLED" != "1" ] && [ "$GCS_ENABLED" != "1" ]; then
  echo "未配置 Google Drive 或 GCS 仓库，无法执行 CPU 搬运" >&2
  exit 1
fi

# 1. Install rclone or s5cmd
if [ "$GDRIVE_ENABLED" = "1" ]; then
  if ! command -v rclone >/dev/null 2>&1; then
    curl -sSL "https://downloads.rclone.org/rclone-current-linux-amd64.zip" -o "$WORKDIR/rclone.zip"
    unzip -qo "$WORKDIR/rclone.zip" -d "$WORKDIR/rclone_bin"
    find "$WORKDIR/rclone_bin" -type f -name 'rclone' -exec cp {{}} "$WORKDIR/bin/rclone" \;
    chmod +x "$WORKDIR/bin/rclone"
  fi
  printf '%s' "$RCLONE_CONF_B64" | base64 -d > "$RCLONE_CONF"
  chmod 600 "$RCLONE_CONF"
elif [ "$GCS_ENABLED" = "1" ] && ! command -v s5cmd >/dev/null 2>&1; then
  curl -sSL "https://github.com/peak/s5cmd/releases/download/v2.3.0/s5cmd_2.3.0_Linux-64bit.tar.gz" \
    | tar -xz -C "$WORKDIR/bin" s5cmd
  chmod +x "$WORKDIR/bin/s5cmd"
fi

if [ "$IS_LLM" = "1" ]; then
  if [ "$GDRIVE_ENABLED" = "1" ] && rclone lsf --config "$RCLONE_CONF" --dirs-only --tpslimit 6 "gdrive:$GDRIVE_ROOT/models" 2>/dev/null | grep -qiE '^(checkpoints|diffusion_models|loras|text_encoders|vae|upscale_models|controlnet)/$'; then
    GDRIVE_DEST="gdrive:$GDRIVE_ROOT/llm_models/$MODEL_ID"
  else
    GDRIVE_DEST="gdrive:$GDRIVE_ROOT/models/$MODEL_ID"
  fi
  GCS_DEST="s3://$GCS_BUCKET/$MODEL_ID"
else
  GDRIVE_DEST="gdrive:$GDRIVE_ROOT/comfy_models/$MODEL_ID"
  GCS_DEST="s3://$GCS_BUCKET/comfy_models/$MODEL_ID"
fi

# 2. Skip ONLY if verified complete in cloud storage (.colab_deck_complete marker prevents 0.0GB / partial folder false hits)
if [ "$GDRIVE_ENABLED" = "1" ] && [ -n "$(rclone lsf --config "$RCLONE_CONF" --tpslimit 6 "$GDRIVE_DEST/.colab_deck_complete" 2>/dev/null || true)" ]; then
  echo "[CPU 搬运] 云盘中已存在完整缓存 $GDRIVE_DEST（已通过完成标记校验），无需重复下载"
  printf '\n@@STAGE|ALREADY_CACHED\n'
  exit 0
fi
if [ "$GDRIVE_ENABLED" = "1" ] && [ -n "$(rclone lsf --config "$RCLONE_CONF" --tpslimit 6 "$GDRIVE_DEST" 2>/dev/null || true)" ]; then
  echo "[CPU 搬运] 检测到云盘目录 $GDRIVE_DEST 缺少完成标记（上次可能中断或为空目录），将自动重新校验并断点补传..."
fi
if [ "$GCS_ENABLED" = "1" ] && s5cmd ls "$GCS_DEST/*" >/dev/null 2>&1; then
  echo "[CPU 搬运] GCS 中已存在 $GCS_DEST，无需重复下载"
  printf '\n@@STAGE|ALREADY_CACHED\n'
  exit 0
fi

# 3. Check free disk space on CPU VM before downloading
FREE_GB=$(df -BG /content | awk 'NR==2 {{gsub("G",""); print $4}}')
if [ "${{FREE_GB:-0}}" -lt "$EST_SIZE_GB" ]; then
  echo "[CPU 搬运] 警告：CPU 临时盘可用空间约 ${{FREE_GB}}GB，小于模型预估 ${{EST_SIZE_GB}}GB"
fi

# 4. Download weights from Hugging Face via Xet high-performance transfer (handles sharded GGUF & ComfyUI precision filtering)
printf '\n@@PROGRESS|1/2|%s (CPU高速下载中)|15\n' "$MODEL_ID"
pip -q install -U huggingface_hub hf_xet >/dev/null 2>&1 || true

if [ "$IS_LLM" = "1" ]; then
python3 -u - <<'PY'
from huggingface_hub import hf_hub_download, snapshot_download
import os, re

token = os.environ.get("HF_TOKEN") or None
repo = os.environ["HF_REPO"]
stage_dir = os.environ["STAGE_DIR"]
gguf = os.environ.get("GGUF_FILE") or "model.Q8_0.gguf"
m = re.match(r"^(.*)-\d{{5}}-of-\d{{5}}\.gguf$", gguf, re.IGNORECASE)
if m:
    prefix = m.group(1)
    print(f"[CPU 搬运] 正在下载分片 GGUF: {{repo}} / {{prefix}}-*-of-*.gguf ...", flush=True)
    snapshot_download(repo_id=repo, allow_patterns=[f"{{prefix}}-*-of-*.gguf"], local_dir=stage_dir, token=token, max_workers=8)
else:
    print(f"[CPU 搬运] 正在下载 {{repo}} / {{gguf}} ...", flush=True)
    hf_hub_download(repo_id=repo, filename=gguf, local_dir=stage_dir, token=token)
if os.environ.get("MMPROJ_FILE"):
    try:
        hf_hub_download(repo_id=repo, filename=os.environ["MMPROJ_FILE"], local_dir=stage_dir, token=token)
    except Exception as e:
        print("mmproj skip:", e, flush=True)
PY
else
echo "[CPU 搬运] 正在分析并下载 ComfyUI 仓库 $HF_REPO（精度策略：$COMFY_PRECISION）..."
python3 -u - <<'PY'
{comfy_download_py}
PY
fi

# 5. Upload staged weights to Google Drive (256M chunks, real live percentage) or GCS
printf '\n@@PROGRESS|2/2|%s (CPU上传云盘中)|0\n' "$MODEL_ID"
if [ "$GDRIVE_ENABLED" = "1" ]; then
  echo "[CPU 搬运] 开始通过 Google 内网上传到 $GDRIVE_DEST ..."
  set -o pipefail
  rclone copy --config "$RCLONE_CONF" --tpslimit 6 --tpslimit-burst 12 --transfers 4 --drive-chunk-size 256M --buffer-size 64M --stats 5s --stats-one-line -v "$STAGE_DIR" "$GDRIVE_DEST" 2>&1 \
    | while IFS= read -r line; do
        PCT=$(printf '%s' "$line" | grep -oE '[0-9]+%' | head -n1 | tr -d '%' || true)
        if [ -n "$PCT" ]; then
          printf '\n@@PROGRESS|2/2|%s (上传云盘中)|%s\n' "$MODEL_ID" "$PCT"
        fi
      done
  printf '{{"model_id":"%s","precision":"%s","completed_at":"%s"}}\n' "$MODEL_ID" "$COMFY_PRECISION" "$(date -u +%Y-%m-%dT%H:%M:%SZ)" > "$WORKDIR/.colab_deck_complete"
  rclone copyto --config "$RCLONE_CONF" --tpslimit 6 "$WORKDIR/.colab_deck_complete" "$GDRIVE_DEST/.colab_deck_complete"
  rm -f "$WORKDIR/.colab_deck_complete"
else
  echo "[CPU 搬运] 开始上传到 $GCS_DEST ..."
  s5cmd cp "$STAGE_DIR/*" "$GCS_DEST/"
fi

printf '\n@@PROGRESS|2/2|%s (入盘完成)|100\n' "$MODEL_ID"
rm -rf "$STAGE_DIR"
printf '\n@@STAGE|DONE\n'
echo "[CPU 搬运] 全部权重已安全存入云盘并写入完成校验标记"
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::models::default_builtin_models;

    #[test]
    fn generates_llm_script_with_gcs_and_mmproj() {
        let models = default_builtin_models();
        let llm = &models[0];
        let llm_params = LlmParamsConfig::default();
        let gcs = GcsConfig {
            bucket: "gs://colab-models-4d6feb0d".to_string(),
            enable_cache: true,
            ..Default::default()
        };
        let gdrive = GoogleDriveConfig::default();
        let script = build_llm_bootstrap_script(&RemoteBootstrapParams {
            model: llm,
            llm_params: &llm_params,
            storage_backend: "gcs",
            gcs: &gcs,
            gdrive: &gdrive,
            hf_token: Some("hf_test"),
            gcs_hmac: Some(("GOOG1TEST", "SECRET")),
            gdrive_auth: None,
        });
        assert!(script.contains("GCS_ENABLED=1"));
        assert!(script.contains("GDRIVE_ENABLED=0"));
        assert!(script.contains("colab-models-4d6feb0d"));
        assert!(script.contains("--mmproj"));
        assert!(script.contains("LD_LIBRARY_PATH"));
        assert!(script.contains("-c \"$CTX_SIZE\""));
        assert!(script.contains("524288"));
    }

    #[test]
    fn generates_llm_script_with_google_drive_rclone() {
        let models = default_builtin_models();
        let llm = &models[0];
        let llm_params = LlmParamsConfig::default();
        let gcs = GcsConfig::default();
        let gdrive = GoogleDriveConfig {
            root_folder: "MyColabCache".to_string(),
            scope_mode: "drive_full".to_string(),
            enable_cache: true,
            token_configured: true,
            ..Default::default()
        };
        let script = build_llm_bootstrap_script(&RemoteBootstrapParams {
            model: llm,
            llm_params: &llm_params,
            storage_backend: "gdrive",
            gcs: &gcs,
            gdrive: &gdrive,
            hf_token: Some("hf_test"),
            gcs_hmac: None,
            gdrive_auth: Some(GdriveRuntimeAuth {
                client_id: "cid-1",
                client_secret: "csec-1",
                access_token: "acc-1",
                refresh_token: "ref-1",
            }),
        });
        assert!(script.contains("GDRIVE_ENABLED=1"));
        assert!(script.contains("GCS_ENABLED=0"));
        assert!(script.contains("MyColabCache"));
        assert!(script.contains("--multi-thread-streams 4"));
        assert!(script.contains("-00001-of-*.gguf"));
        assert!(script.contains("http://127.0.0.1:8080/health"));
    }

    #[test]
    fn generates_comfy_script_with_gdrive_cache_and_output_sync() {
        let models = default_builtin_models();
        let img = &models[1];
        let llm_params = LlmParamsConfig::default();
        let gcs = GcsConfig::default();
        let gdrive = GoogleDriveConfig {
            root_folder: "ColabGPUDeck".to_string(),
            enable_cache: true,
            sync_comfy_outputs: true,
            token_configured: true,
            ..Default::default()
        };
        let script = build_comfy_bootstrap_script(&RemoteBootstrapParams {
            model: img,
            llm_params: &llm_params,
            storage_backend: "gdrive",
            gcs: &gcs,
            gdrive: &gdrive,
            hf_token: None,
            gcs_hmac: None,
            gdrive_auth: Some(GdriveRuntimeAuth {
                client_id: "cid-1",
                client_secret: "",
                access_token: "acc-1",
                refresh_token: "ref-1",
            }),
        });
        assert!(script.contains("GDRIVE_CACHE=1"));
        assert!(script.contains("GDRIVE_SYNC_OUTPUTS=1"));
        assert!(script.contains("comfy_reqs_notorch.txt"));
        assert!(script.contains("rm -f \"$COMFY_DIR/extra_model_paths.yaml\""));
        assert!(script.contains("comfy_models"));
        assert!(script.contains("comfy_outputs"));
        assert!(script.contains("comfy_user"));
        assert!(script.contains("sync_outputs.sh"));
        assert!(script.contains("flock -w 20 9"));
        assert!(script.contains("SYNC_OK=1"));
        assert!(script.contains("--min-age 3s"));
        assert!(script.contains("gdrive_sync_status.log"));
        assert!(FLUSH_SYNC_CMD.contains("rm -f /content/colab_deck/rclone.conf"));
        assert!(FLUSH_SYNC_CMD.contains("SYNC_FLUSH_FAILED"));
    }

    #[test]
    fn generates_comfy_script_for_native_comfyui_data_layout() {
        let mut model = default_builtin_models()[1].clone();
        model.id = "ComfyUI_Data".to_string();
        model.hf_repo = "gdrive://ComfyUI_Data/models".to_string();
        let llm_params = LlmParamsConfig::default();
        let gcs = GcsConfig::default();
        let gdrive = GoogleDriveConfig {
            root_folder: "ColabGPUDeck".to_string(),
            scope_mode: "drive_full".to_string(),
            enable_cache: true,
            sync_comfy_outputs: true,
            token_configured: true,
            ..Default::default()
        };
        let script = build_comfy_bootstrap_script(&RemoteBootstrapParams {
            model: &model,
            llm_params: &llm_params,
            storage_backend: "gdrive",
            gcs: &gcs,
            gdrive: &gdrive,
            hf_token: None,
            gcs_hmac: None,
            gdrive_auth: Some(GdriveRuntimeAuth {
                client_id: "cid-1",
                client_secret: "",
                access_token: "acc-1",
                refresh_token: "ref-1",
            }),
        });
        assert!(script.contains("gdrive://ComfyUI_Data/models"));
        assert!(script.contains("GDRIVE_OUT_DIR=\"$GDRIVE_COMFY_BASE/output\""));
        assert!(script.contains("GDRIVE_USER_DIR=\"$GDRIVE_COMFY_BASE/user\""));
        assert!(script.contains("GDRIVE_INPUT_DIR=\"$GDRIVE_COMFY_BASE/input\""));
        assert!(script.contains("\"upscale_models\""));
        assert!(script.contains("gdrive:$GDRIVE_OUT_DIR"));
    }

    #[test]
    fn generates_cpu_stage_script_for_gdrive() {
        let models = default_builtin_models();
        let llm = &models[0];
        let llm_params = LlmParamsConfig::default();
        let gcs = GcsConfig::default();
        let gdrive = GoogleDriveConfig {
            root_folder: "ColabGPUDeck".to_string(),
            scope_mode: "drive_full".to_string(),
            enable_cache: true,
            token_configured: true,
            ..Default::default()
        };
        let script = build_cpu_stage_model_script(&RemoteBootstrapParams {
            model: llm,
            llm_params: &llm_params,
            storage_backend: "gdrive",
            gcs: &gcs,
            gdrive: &gdrive,
            hf_token: Some("hf_test"),
            gcs_hmac: None,
            gdrive_auth: Some(GdriveRuntimeAuth {
                client_id: "cid-1",
                client_secret: "",
                access_token: "acc-1",
                refresh_token: "ref-1",
            }),
        });
        assert!(script.contains("HF_XET_HIGH_PERFORMANCE=1"));
        assert!(script.contains("GDRIVE_ENABLED=1"));
        assert!(script.contains("--drive-chunk-size 256M"));
        assert!(script.contains("--stats-one-line"));
        assert!(script.contains(".colab_deck_complete"));
        assert!(script.contains("COMFY_PRECISION="));
        assert!(script.contains("@@STAGE|DONE"));
        assert!(script.contains("rm -f \"$RCLONE_CONF\""));
        assert!(CPU_TELEMETRY_AND_STATUS_CMD.contains("---CPUSTAGE---"));
    }
}
