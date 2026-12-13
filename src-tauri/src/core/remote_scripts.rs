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
/// 1) Google Drive (`rclone`) or GCS HMAC (`s5cmd`) directory pull (supports single & sharded GGUF + mmproj)
/// 2) HF Token fallback + immediate `llama-server` configuration & health check
/// 3) Background async upload writing progress lines to `/tmp/gcs_upload.log`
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
export HF_HUB_ENABLE_HF_TRANSFER=1

export WORKDIR="/content/colab_deck"
export MODEL_DIR="$WORKDIR/models/$MODEL_ID"
export RCLONE_CONF="$WORKDIR/rclone.conf"
mkdir -p "$WORKDIR/bin" "$MODEL_DIR"
export PATH="$WORKDIR/bin:$PATH"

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

# 2. Ensure llama-server (prebuilt CUDA release or local fallback)
if ! command -v llama-server >/dev/null 2>&1; then
  pip -q install -U huggingface_hub hf_transfer >/dev/null 2>&1 || true
  LLAMA_URL=$(curl -sS https://api.github.com/repos/ggml-org/llama.cpp/releases/latest \
    | grep -oE 'https://[^"]+ubuntu-x64\.zip' | head -n1 || true)
  if [ -n "$LLAMA_URL" ]; then
    curl -sSL "$LLAMA_URL" -o "$WORKDIR/llama.zip"
    unzip -qo "$WORKDIR/llama.zip" -d "$WORKDIR/llama_bin"
    find "$WORKDIR/llama_bin" -type f -name 'llama-server' -exec cp {{}} "$WORKDIR/bin/llama-server" \;
    chmod +x "$WORKDIR/bin/llama-server" || true
  fi
fi

# 3. Fetch model weights (Google Drive directory-first, GCS, then HF fallback)
NEED_UPLOAD=0
UPLOAD_TARGET=""
GDRIVE_PREFIX="gdrive:$GDRIVE_ROOT/models/$MODEL_ID"
GCS_PREFIX="s3://$GCS_BUCKET/$MODEL_ID"

if [ "$GDRIVE_ENABLED" = "1" ] && [ -n "$(rclone lsf --config "$RCLONE_CONF" --tpslimit 4 "$GDRIVE_PREFIX" 2>/dev/null || true)" ]; then
  echo "[Google Drive] 命中网盘模型目录，正在高速拉取权重到本地显卡环境..."
  rclone copy --config "$RCLONE_CONF" --tpslimit 4 --tpslimit-burst 8 --transfers 4 --drive-chunk-size 128M "$GDRIVE_PREFIX" "$MODEL_DIR"
elif [ "$GCS_ENABLED" = "1" ] && [ -n "$GGUF_FILE" ] && s5cmd ls "$GCS_PREFIX/$GGUF_FILE" >/dev/null 2>&1; then
  echo "[GCS] 命中秒装缓存，开始内网极速拉取..."
  s5cmd cp "$GCS_PREFIX/$GGUF_FILE" "$MODEL_DIR/$GGUF_FILE"
  if [ -n "$MMPROJ_FILE" ] && s5cmd ls "$GCS_PREFIX/$MMPROJ_FILE" >/dev/null 2>&1; then
    s5cmd cp "$GCS_PREFIX/$MMPROJ_FILE" "$MODEL_DIR/$MMPROJ_FILE"
  fi
else
  case "$HF_REPO" in
    ""|gdrive://*)
      echo "[Google Drive] 错误：云盘目录 $GDRIVE_PREFIX 中未找到权重文件，请确认已上传或检查云盘权限模式" >&2
      exit 1
      ;;
  esac
  echo "[HF] 云盘未命中，开始从 Hugging Face 下载模型权重..."
  python3 - <<PY
from huggingface_hub import hf_hub_download
import os
token = os.environ.get("HF_TOKEN") or None
gguf = os.environ.get("GGUF_FILE") or "model.Q8_0.gguf"
hf_hub_download(repo_id=os.environ["HF_REPO"], filename=gguf, local_dir=os.environ["MODEL_DIR"], token=token)
if os.environ.get("MMPROJ_FILE"):
    try:
        hf_hub_download(repo_id=os.environ["HF_REPO"], filename=os.environ["MMPROJ_FILE"], local_dir=os.environ["MODEL_DIR"], token=token)
    except Exception as e:
        print("mmproj skip:", e)
PY
  if [ "$GDRIVE_ENABLED" = "1" ]; then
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

# 5. Restart llama-server and wait until HTTP health check passes
pkill -f "llama-server" >/dev/null 2>&1 || true
nohup llama-server \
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

for i in $(seq 1 30); do
  if curl -sSf http://127.0.0.1:8080/health >/dev/null 2>&1; then
    echo "[部署] llama-server 已就绪：$(basename "$MAIN_GGUF")"
    break
  fi
  sleep 1
done

# 6. Async background upload to Google Drive or GCS with machine-readable progress
if [ "$NEED_UPLOAD" = "1" ]; then
  rm -f /tmp/gcs_upload.log
  (
    BASE_NAME=$(basename "$MAIN_GGUF")
    echo "1/1|$BASE_NAME|15" > /tmp/gcs_upload.log
    if [ "$UPLOAD_TARGET" = "gdrive" ]; then
      rclone copy --config "$RCLONE_CONF" --tpslimit 4 --tpslimit-burst 8 --transfers 3 --drive-chunk-size 128M "$MODEL_DIR" "$GDRIVE_PREFIX" >/dev/null 2>&1
    else
      s5cmd cp "$MODEL_DIR/*" "$GCS_PREFIX/" >/dev/null 2>&1
    fi
    echo "1/1|$BASE_NAME|100" > /tmp/gcs_upload.log
    echo "DONE" > /tmp/gcs_upload.log
  ) </dev/null >/dev/null 2>&1 &
fi

echo "BOOTSTRAP_LLM_READY"
"#
    )
}

/// Generates the remote Colab bootstrap script for ComfyUI (Image / Video models) with:
/// 1) Google Drive (`rclone`) or GCS (`s5cmd`) model weight download & caching
/// 2) Automatic installation of ComfyUI + ffmpeg video deps + `extra_model_paths.yaml` + smart symlink routing
/// 3) Automatic restore of saved workflows (`comfy_user/`) on boot & HTTP readiness check
/// 4) 15s change-detected incremental backup (`--min-age 3s`) of generated images/videos to Google Drive
///    writing live status to `/tmp/gdrive_sync_status.log`, plus pre-shutdown forced flush.
pub fn build_comfy_bootstrap_script(params: &RemoteBootstrapParams<'_>) -> String {
    let model_id = shell_escape(&params.model.id);
    let hf_repo = shell_escape(&params.model.hf_repo);
    let hf_token = shell_escape(params.hf_token.unwrap_or(""));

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
export HF_HUB_ENABLE_HF_TRANSFER=1

export WORKDIR="/content/colab_deck"
export RCLONE_CONF="$WORKDIR/rclone.conf"
mkdir -p "$WORKDIR/bin" "$WORKDIR/comfy_models"
export PATH="$WORKDIR/bin:$PATH"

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

# 1. Install ComfyUI & video/image runtime dependencies
COMFY_DIR="/content/ComfyUI"
if [ ! -d "$COMFY_DIR" ]; then
  git clone --depth=1 https://github.com/comfyanonymous/ComfyUI.git "$COMFY_DIR"
  pip -q install -r "$COMFY_DIR/requirements.txt" huggingface_hub hf_transfer imageio-ffmpeg >/dev/null 2>&1 || true
fi

export MODEL_DIR="$WORKDIR/comfy_models/$MODEL_ID"
mkdir -p "$MODEL_DIR" "$COMFY_DIR/output" "$COMFY_DIR/user"

# 2. Restore saved ComfyUI workflows from Google Drive (if enabled)
if [ "$GDRIVE_SYNC_OUTPUTS" = "1" ]; then
  echo "[Google Drive] 正在恢复历史 ComfyUI 工作流..."
  rclone copy --config "$RCLONE_CONF" --tpslimit 4 --tpslimit-burst 8 "gdrive:$GDRIVE_ROOT/comfy_user" "$COMFY_DIR/user" >/dev/null 2>&1 || true
fi

# 3. Download model weights from Google Drive / GCS cache, or HF fallback
NEED_UPLOAD=0
UPLOAD_TARGET=""
GDRIVE_MODEL_PREFIX="gdrive:$GDRIVE_ROOT/comfy_models/$MODEL_ID"
GCS_MODEL_PREFIX="s3://$GCS_BUCKET/comfy_models/$MODEL_ID"

if [ "$GDRIVE_CACHE" = "1" ] && [ -n "$(rclone lsf --config "$RCLONE_CONF" --tpslimit 4 "$GDRIVE_MODEL_PREFIX" 2>/dev/null || true)" ]; then
  echo "[Google Drive] 命中 ComfyUI 模型目录，正在高速下载到显卡环境..."
  rclone copy --config "$RCLONE_CONF" --tpslimit 4 --tpslimit-burst 8 --transfers 4 --drive-chunk-size 128M "$GDRIVE_MODEL_PREFIX" "$MODEL_DIR"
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
  echo "[HF] 首次下载 ComfyUI 模型权重..."
  python3 - <<PY
from huggingface_hub import snapshot_download
import os
snapshot_download(
    repo_id=os.environ["HF_REPO"],
    local_dir=os.environ["MODEL_DIR"],
    token=os.environ.get("HF_TOKEN") or None,
    max_workers=8,
)
PY
  if [ "$GDRIVE_CACHE" = "1" ]; then
    NEED_UPLOAD=1
    UPLOAD_TARGET="gdrive"
  elif [ "$GCS_ENABLED" = "1" ]; then
    NEED_UPLOAD=1
    UPLOAD_TARGET="gcs"
  fi
fi

# 4. Configure ComfyUI extra_model_paths.yaml and route weight files into standard ComfyUI categories
cat > "$COMFY_DIR/extra_model_paths.yaml" <<YAML_EOF
colab_gpu_deck:
  base_path: $MODEL_DIR
  checkpoints: |
    .
    checkpoints
  diffusion_models: |
    .
    diffusion_models
    unet
  unet: |
    .
    unet
    diffusion_models
  text_encoders: |
    .
    text_encoders
    clip
  clip: |
    .
    clip
    text_encoders
  vae: |
    .
    vae
  loras: |
    .
    loras
  clip_vision: |
    .
    clip_vision
  controlnet: |
    .
    controlnet
YAML_EOF

python3 - <<PY
import os
from pathlib import Path

model_dir = Path(os.environ["MODEL_DIR"])
comfy_models = Path("/content/ComfyUI/models")
weight_exts = {{".safetensors", ".ckpt", ".pt", ".pth", ".bin", ".gguf"}}
known_dirs = {{"checkpoints", "diffusion_models", "unet", "text_encoders", "clip", "vae", "loras", "clip_vision", "controlnet"}}

def link_file(src: Path, category: str):
    dst_dir = comfy_models / category
    dst_dir.mkdir(parents=True, exist_ok=True)
    dst = dst_dir / src.name
    if dst.exists() or dst.is_symlink():
        return
    try:
        dst.symlink_to(src)
    except OSError:
        pass

linked = 0
for p in model_dir.rglob("*"):
    if not p.is_file() or p.suffix.lower() not in weight_exts:
        continue
    rel_parts = [part.lower() for part in p.relative_to(model_dir).parts[:-1]]
    name = p.name.lower()
    matched = next((d for d in rel_parts if d in known_dirs), None)
    if matched:
        link_file(p, matched)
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
    else:
        link_file(p, "checkpoints")
        link_file(p, "diffusion_models")
    linked += 1
print(f"[配置] 已自动挂载 {{linked}} 个权重文件到 ComfyUI 目录")
PY

# 5. Start ComfyUI and wait until HTTP server is ready
pkill -f "ComfyUI/main.py" >/dev/null 2>&1 || true
nohup python3 "$COMFY_DIR/main.py" --listen 127.0.0.1 --port 8188 > /tmp/comfyui.log 2>&1 &

for i in $(seq 1 45); do
  if curl -sSf http://127.0.0.1:8188/system_stats >/dev/null 2>&1; then
    echo "[部署] ComfyUI 已就绪（端口 8188）"
    break
  fi
  sleep 1
done

# 6. Async background upload of newly downloaded model weights
if [ "$NEED_UPLOAD" = "1" ]; then
  rm -f /tmp/gcs_upload.log
  (
    echo "1/1|$MODEL_ID|15" > /tmp/gcs_upload.log
    if [ "$UPLOAD_TARGET" = "gdrive" ]; then
      rclone copy --config "$RCLONE_CONF" --tpslimit 4 --tpslimit-burst 8 --transfers 3 --drive-chunk-size 128M "$MODEL_DIR" "$GDRIVE_MODEL_PREFIX" >/dev/null 2>&1
    else
      s5cmd cp "$MODEL_DIR/*" "$GCS_MODEL_PREFIX/" >/dev/null 2>&1
    fi
    echo "1/1|$MODEL_ID|100" > /tmp/gcs_upload.log
    echo "DONE" > /tmp/gcs_upload.log
  ) </dev/null >/dev/null 2>&1 &
fi

# 7. Setup 15s change-detected incremental backup for generated images/videos & workflows
#    Uses --min-age 3s on periodic runs to avoid uploading half-written videos; --force flushes everything on shutdown.
if [ "$GDRIVE_SYNC_OUTPUTS" = "1" ]; then
  cat > "$WORKDIR/sync_outputs.sh" <<SYNC_EOF
#!/usr/bin/env bash
set -euo pipefail
export PATH="/content/colab_deck/bin:\$PATH"
STATE_FILE="/tmp/colab_deck_sync.sha"
STATUS_FILE="/tmp/gdrive_sync_status.log"
FORCE_MODE="\${{1:-}}"
CUR_HASH=\$(find /content/ComfyUI/output /content/ComfyUI/user -type f -printf '%T@ %s %p\n' 2>/dev/null | sort | sha256sum | awk '{{print \$1}}')
PREV_HASH=\$(cat "\$STATE_FILE" 2>/dev/null || true)
if [ "\$CUR_HASH" = "\$PREV_HASH" ] && [ "\$FORCE_MODE" != "--force" ]; then
  exit 0
fi
AGE_ARG="--min-age 3s"
if [ "\$FORCE_MODE" = "--force" ]; then
  AGE_ARG=""
fi
if [ -d "/content/ComfyUI/output" ]; then
  rclone copy --config "/content/colab_deck/rclone.conf" --tpslimit 4 --tpslimit-burst 8 --transfers 3 \$AGE_ARG "/content/ComfyUI/output" "gdrive:$GDRIVE_ROOT/comfy_outputs" >/dev/null 2>&1 || true
fi
if [ -d "/content/ComfyUI/user" ]; then
  rclone copy --config "/content/colab_deck/rclone.conf" --tpslimit 4 --tpslimit-burst 8 --update --transfers 3 "/content/ComfyUI/user" "gdrive:$GDRIVE_ROOT/comfy_user" >/dev/null 2>&1 || true
fi
OUT_COUNT=\$(find /content/ComfyUI/output -type f 2>/dev/null | wc -l | tr -d ' ')
LATEST_PATH=\$(find /content/ComfyUI/output -type f -printf '%T@ %p\n' 2>/dev/null | sort -nr | head -n1 | cut -d' ' -f2- || true)
LATEST_NAME=\$(basename "\${{LATEST_PATH:-暂无作品}}")
NOW_HM=\$(date +%H:%M:%S)
printf '%s|%s|%s\n' "\$OUT_COUNT" "\$LATEST_NAME" "\$NOW_HM" > "\$STATUS_FILE"
printf '%s' "\$CUR_HASH" > "\$STATE_FILE"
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

/// Flushes any pending ComfyUI outputs & workflows to Google Drive and wipes remote rclone.conf before unassigning the VM.
pub const FLUSH_SYNC_CMD: &str = r#"if [ -x /content/colab_deck/sync_outputs.sh ]; then /content/colab_deck/sync_outputs.sh --force && rm -f /content/colab_deck/rclone.conf && echo "SYNC_FLUSH_OK"; else rm -f /content/colab_deck/rclone.conf; echo "NO_SYNC_SCRIPT"; fi"#;

/// Triggers an immediate forced sync of ComfyUI outputs & workflows without deleting rclone.conf (used while online).
pub const MANUAL_SYNC_NOW_CMD: &str = r#"if [ -x /content/colab_deck/sync_outputs.sh ]; then /content/colab_deck/sync_outputs.sh --force && cat /tmp/gdrive_sync_status.log 2>/dev/null || echo "SYNC_NOW_OK"; else echo "NO_SYNC_SCRIPT"; fi"#;

/// Polls the background CPU staging job status and latest log line.
pub const CPU_STAGE_STATUS_CMD: &str = r#"cat /tmp/cpu_stage.status 2>/dev/null || echo 'RUNNING'; echo '---LOG---'; tail -n 3 /tmp/cpu_stage.log 2>/dev/null || true"#;

/// Generates a background script launched on a low-cost Colab CPU VM that:
/// 1) Checks free disk space & whether the model is already cached in Google Drive / GCS
/// 2) Downloads weights from Hugging Face via `hf_transfer`
/// 3) Uploads them into Google Drive (`rclone`) or GCS (`s5cmd`), updating `/tmp/gcs_upload.log`
/// 4) Wipes `rclone.conf` and writes `DONE` / `ALREADY_CACHED` / `FAILED:<reason>` to `/tmp/cpu_stage.status`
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

export WORKDIR="/content/colab_deck"
mkdir -p "$WORKDIR/bin" "$WORKDIR/stage"
rm -f /tmp/cpu_stage.status /tmp/cpu_stage.log /tmp/gcs_upload.log
echo "RUNNING" > /tmp/cpu_stage.status

cat > "$WORKDIR/run_cpu_stage.sh" <<'STAGE_INNER_EOF'
#!/usr/bin/env bash
set -euo pipefail

cleanup_on_exit() {{
  local ec=$?
  rm -f /content/colab_deck/rclone.conf
  if [ "$ec" -ne 0 ]; then
    echo "FAILED:exit=$ec" > /tmp/cpu_stage.status
    echo "DONE" > /tmp/gcs_upload.log
  fi
}}
trap cleanup_on_exit EXIT

export MODEL_ID={model_id}
export HF_REPO={hf_repo}
export IS_LLM={is_llm}
export GGUF_FILE={gguf_file}
export MMPROJ_FILE={mmproj_file}
export HF_TOKEN={hf_token}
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
export HF_HUB_ENABLE_HF_TRANSFER=1

export WORKDIR="/content/colab_deck"
export STAGE_DIR="$WORKDIR/stage/$MODEL_ID"
export RCLONE_CONF="$WORKDIR/rclone.conf"
mkdir -p "$WORKDIR/bin" "$STAGE_DIR"
export PATH="$WORKDIR/bin:$PATH"

if [ "$GDRIVE_ENABLED" != "1" ] && [ "$GCS_ENABLED" != "1" ]; then
  echo "未配置 Google Drive 或 GCS 仓库，无法执行 CPU 搬运" >&2
  echo "FAILED:未配置云盘仓库" > /tmp/cpu_stage.status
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
  GDRIVE_DEST="gdrive:$GDRIVE_ROOT/models/$MODEL_ID"
  GCS_DEST="s3://$GCS_BUCKET/$MODEL_ID"
else
  GDRIVE_DEST="gdrive:$GDRIVE_ROOT/comfy_models/$MODEL_ID"
  GCS_DEST="s3://$GCS_BUCKET/comfy_models/$MODEL_ID"
fi

# 2. Skip if already cached in cloud storage
if [ "$GDRIVE_ENABLED" = "1" ] && [ -n "$(rclone lsf --config "$RCLONE_CONF" --tpslimit 4 "$GDRIVE_DEST" 2>/dev/null || true)" ]; then
  echo "[CPU 搬运] 云盘中已存在 $GDRIVE_DEST，无需重复下载"
  echo "DONE" > /tmp/gcs_upload.log
  echo "ALREADY_CACHED" > /tmp/cpu_stage.status
  exit 0
fi
if [ "$GCS_ENABLED" = "1" ] && s5cmd ls "$GCS_DEST/*" >/dev/null 2>&1; then
  echo "[CPU 搬运] GCS 中已存在 $GCS_DEST，无需重复下载"
  echo "DONE" > /tmp/gcs_upload.log
  echo "ALREADY_CACHED" > /tmp/cpu_stage.status
  exit 0
fi

# 3. Check free disk space on CPU VM before downloading
FREE_GB=$(df -BG /content | awk 'NR==2 {{gsub("G",""); print $4}}')
if [ "${{FREE_GB:-0}}" -lt "$EST_SIZE_GB" ]; then
  echo "[CPU 搬运] 警告：CPU 临时盘可用空间约 ${{FREE_GB}}GB，小于模型预估 ${{EST_SIZE_GB}}GB，仍尝试继续或请改用更小量化"
fi

# 4. Download weights from Hugging Face via hf_transfer
echo "1/2|$MODEL_ID (CPU高速下载中)|20" > /tmp/gcs_upload.log
pip -q install -U huggingface_hub hf_transfer >/dev/null 2>&1 || true

python3 - <<PY
from huggingface_hub import hf_hub_download, snapshot_download
import os

token = os.environ.get("HF_TOKEN") or None
repo = os.environ["HF_REPO"]
stage_dir = os.environ["STAGE_DIR"]

if os.environ["IS_LLM"] == "1":
    gguf = os.environ.get("GGUF_FILE") or "model.Q8_0.gguf"
    print(f"[CPU 搬运] 正在下载 {{repo}} / {{gguf}} ...")
    hf_hub_download(repo_id=repo, filename=gguf, local_dir=stage_dir, token=token)
    if os.environ.get("MMPROJ_FILE"):
        try:
            hf_hub_download(repo_id=repo, filename=os.environ["MMPROJ_FILE"], local_dir=stage_dir, token=token)
        except Exception as e:
            print("mmproj skip:", e)
else:
    print(f"[CPU 搬运] 正在下载 ComfyUI 仓库 {{repo}} ...")
    snapshot_download(repo_id=repo, local_dir=stage_dir, token=token, max_workers=8)
PY

# 5. Upload staged weights to Google Drive or GCS
echo "2/2|$MODEL_ID (CPU上传云盘中)|65" > /tmp/gcs_upload.log
if [ "$GDRIVE_ENABLED" = "1" ]; then
  echo "[CPU 搬运] 开始通过 Google 内网上传到 $GDRIVE_DEST ..."
  rclone copy --config "$RCLONE_CONF" --tpslimit 4 --tpslimit-burst 8 --transfers 3 --drive-chunk-size 128M "$STAGE_DIR" "$GDRIVE_DEST"
else
  echo "[CPU 搬运] 开始上传到 $GCS_DEST ..."
  s5cmd cp "$STAGE_DIR/*" "$GCS_DEST/"
fi

echo "2/2|$MODEL_ID (入盘完成)|100" > /tmp/gcs_upload.log
echo "DONE" > /tmp/gcs_upload.log
rm -rf "$STAGE_DIR"
echo "DONE" > /tmp/cpu_stage.status
echo "[CPU 搬运] 全部权重已安全存入云盘"
STAGE_INNER_EOF

chmod +x "$WORKDIR/run_cpu_stage.sh"
nohup "$WORKDIR/run_cpu_stage.sh" </dev/null > /tmp/cpu_stage.log 2>&1 &
echo "CPU_STAGE_LAUNCHED"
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
        assert!(script.contains("rclone copy --config \"$RCLONE_CONF\" --tpslimit 4"));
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
        assert!(script.contains("extra_model_paths.yaml"));
        assert!(script.contains("comfy_models"));
        assert!(script.contains("comfy_outputs"));
        assert!(script.contains("comfy_user"));
        assert!(script.contains("sync_outputs.sh"));
        assert!(script.contains("--tpslimit 4"));
        assert!(script.contains("--min-age 3s"));
        assert!(script.contains("gdrive_sync_status.log"));
        assert!(FLUSH_SYNC_CMD.contains("rm -f /content/colab_deck/rclone.conf"));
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
        assert!(script.contains("run_cpu_stage.sh"));
        assert!(script.contains("GDRIVE_ENABLED=1"));
        assert!(script.contains("rclone copy --config \"$RCLONE_CONF\" --tpslimit 4"));
        assert!(script.contains("/tmp/cpu_stage.status"));
        assert!(script.contains("rm -f /content/colab_deck/rclone.conf"));
    }
}
