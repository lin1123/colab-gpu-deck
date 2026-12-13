use crate::core::gcs_store::normalize_bucket_name;
use crate::core::gdrive_store::{build_rclone_conf_base64, normalize_root_folder};
use crate::core::models::{GcsConfig, GoogleDriveConfig, LlmParamsConfig, ModelItem};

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
/// 1) Google Drive (`rclone`) or GCS HMAC (`s5cmd`) cache-first pull to local NVMe SSD
/// 2) HF Token full-speed fallback + immediate `llama-server` start
/// 3) Background async upload writing progress lines to `/tmp/gcs_upload.log`
pub fn build_llm_bootstrap_script(params: &RemoteBootstrapParams<'_>) -> String {
    let model_id = shell_escape(&params.model.id);
    let hf_repo = shell_escape(&params.model.hf_repo);
    let gguf_file = shell_escape(
        params
            .model
            .gguf_file
            .as_deref()
            .unwrap_or("model.Q8_0.gguf"),
    );
    let mmproj_file = if params.llm_params.enable_vision {
        shell_escape(params.model.mmproj_file.as_deref().unwrap_or(""))
    } else {
        "''".to_string()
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

# 3. Fetch model weights (Google Drive / GCS cache-first, HF fallback)
NEED_UPLOAD=0
UPLOAD_TARGET=""
GDRIVE_PREFIX="gdrive:$GDRIVE_ROOT/models/$MODEL_ID"
GCS_PREFIX="s3://$GCS_BUCKET/$MODEL_ID"

if [ "$GDRIVE_ENABLED" = "1" ] && [ -n "$(rclone lsf --config "$RCLONE_CONF" --tpslimit 4 "$GDRIVE_PREFIX/$GGUF_FILE" 2>/dev/null || true)" ]; then
  echo "[Google Drive] 命中网盘缓存，开始高速拉取到本地盘..."
  rclone copy --config "$RCLONE_CONF" --tpslimit 4 --tpslimit-burst 8 --transfers 4 --drive-chunk-size 128M "$GDRIVE_PREFIX/$GGUF_FILE" "$MODEL_DIR/"
  if [ -n "$MMPROJ_FILE" ] && [ -n "$(rclone lsf --config "$RCLONE_CONF" --tpslimit 4 "$GDRIVE_PREFIX/$MMPROJ_FILE" 2>/dev/null || true)" ]; then
    rclone copy --config "$RCLONE_CONF" --tpslimit 4 --tpslimit-burst 8 --transfers 2 --drive-chunk-size 128M "$GDRIVE_PREFIX/$MMPROJ_FILE" "$MODEL_DIR/"
  fi
elif [ "$GCS_ENABLED" = "1" ] && s5cmd ls "$GCS_PREFIX/$GGUF_FILE" >/dev/null 2>&1; then
  echo "[GCS] 命中秒装缓存，开始内网极速拉取..."
  s5cmd cp "$GCS_PREFIX/$GGUF_FILE" "$MODEL_DIR/$GGUF_FILE"
  if [ -n "$MMPROJ_FILE" ] && s5cmd ls "$GCS_PREFIX/$MMPROJ_FILE" >/dev/null 2>&1; then
    s5cmd cp "$GCS_PREFIX/$MMPROJ_FILE" "$MODEL_DIR/$MMPROJ_FILE"
  fi
else
  echo "[HF] 首次下载模型权重..."
  python3 - <<PY
from huggingface_hub import hf_hub_download
import os
token = os.environ.get("HF_TOKEN") or None
hf_hub_download(repo_id=os.environ["HF_REPO"], filename=os.environ["GGUF_FILE"], local_dir=os.environ["MODEL_DIR"], token=token)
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

# 4. Restart llama-server immediately so user can start coding right away
pkill -f "llama-server" >/dev/null 2>&1 || true
EXTRA_ARGS=""
if [ -n "$MMPROJ_FILE" ] && [ -f "$MODEL_DIR/$MMPROJ_FILE" ]; then
  EXTRA_ARGS="--mmproj $MODEL_DIR/$MMPROJ_FILE"
fi

nohup llama-server \
  -m "$MODEL_DIR/$GGUF_FILE" \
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

# 5. Async background upload to Google Drive or GCS with machine-readable progress
if [ "$NEED_UPLOAD" = "1" ]; then
  rm -f /tmp/gcs_upload.log
  (
    TOTAL=1
    [ -n "$MMPROJ_FILE" ] && [ -f "$MODEL_DIR/$MMPROJ_FILE" ] && TOTAL=2
    echo "1/$TOTAL|$GGUF_FILE|15" > /tmp/gcs_upload.log
    if [ "$UPLOAD_TARGET" = "gdrive" ]; then
      rclone copy --config "$RCLONE_CONF" --tpslimit 4 --tpslimit-burst 8 --drive-chunk-size 128M "$MODEL_DIR/$GGUF_FILE" "$GDRIVE_PREFIX/" >/dev/null 2>&1
    else
      s5cmd cp "$MODEL_DIR/$GGUF_FILE" "$GCS_PREFIX/$GGUF_FILE" >/dev/null 2>&1
    fi
    echo "1/$TOTAL|$GGUF_FILE|100" > /tmp/gcs_upload.log
    if [ "$TOTAL" = "2" ]; then
      echo "2/$TOTAL|$MMPROJ_FILE|30" > /tmp/gcs_upload.log
      if [ "$UPLOAD_TARGET" = "gdrive" ]; then
        rclone copy --config "$RCLONE_CONF" --tpslimit 4 --tpslimit-burst 8 --drive-chunk-size 128M "$MODEL_DIR/$MMPROJ_FILE" "$GDRIVE_PREFIX/" >/dev/null 2>&1
      else
        s5cmd cp "$MODEL_DIR/$MMPROJ_FILE" "$GCS_PREFIX/$MMPROJ_FILE" >/dev/null 2>&1
      fi
      echo "2/$TOTAL|$MMPROJ_FILE|100" > /tmp/gcs_upload.log
    fi
    echo "DONE" > /tmp/gcs_upload.log
  ) </dev/null >/dev/null 2>&1 &
fi

echo "BOOTSTRAP_LLM_READY"
"#
    )
}

/// Generates the remote Colab bootstrap script for ComfyUI (Image / Video models) with:
/// 1) Google Drive (`rclone`) or GCS (`s5cmd`) model weight cache
/// 2) Automatic restore of saved workflows (`comfy_user/`) on boot
/// 3) Background 30s incremental backup (`rclone copy`) of `/content/ComfyUI/output/` & `user/`
///    plus reusable `/content/colab_deck/sync_outputs.sh` invoked right before shutdown.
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
mkdir -p "$WORKDIR/bin"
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

COMFY_DIR="/content/ComfyUI"
if [ ! -d "$COMFY_DIR" ]; then
  git clone --depth=1 https://github.com/comfyanonymous/ComfyUI.git "$COMFY_DIR"
  pip -q install -r "$COMFY_DIR/requirements.txt" huggingface_hub hf_transfer >/dev/null 2>&1 || true
fi

MODEL_DIR="$COMFY_DIR/models/checkpoints/$MODEL_ID"
mkdir -p "$MODEL_DIR" "$COMFY_DIR/output" "$COMFY_DIR/user"

# 1. Restore saved ComfyUI workflows from Google Drive (if enabled)
if [ "$GDRIVE_SYNC_OUTPUTS" = "1" ]; then
  echo "[Google Drive] 正在恢复历史 ComfyUI 工作流..."
  rclone copy --config "$RCLONE_CONF" --tpslimit 4 --tpslimit-burst 8 "gdrive:$GDRIVE_ROOT/comfy_user" "$COMFY_DIR/user" >/dev/null 2>&1 || true
fi

# 2. Fetch model weights (Google Drive / GCS cache-first, HF fallback)
NEED_UPLOAD=0
UPLOAD_TARGET=""
GDRIVE_MODEL_PREFIX="gdrive:$GDRIVE_ROOT/comfy_models/$MODEL_ID"
GCS_MODEL_PREFIX="s3://$GCS_BUCKET/comfy_models/$MODEL_ID"

if [ "$GDRIVE_CACHE" = "1" ] && [ -n "$(rclone lsf --config "$RCLONE_CONF" --tpslimit 4 "$GDRIVE_MODEL_PREFIX" 2>/dev/null || true)" ]; then
  echo "[Google Drive] 命中 ComfyUI 模型缓存，开始高速拉取..."
  rclone copy --config "$RCLONE_CONF" --tpslimit 4 --tpslimit-burst 8 --transfers 4 --drive-chunk-size 128M "$GDRIVE_MODEL_PREFIX" "$MODEL_DIR"
elif [ "$GCS_ENABLED" = "1" ] && s5cmd ls "$GCS_MODEL_PREFIX/*" >/dev/null 2>&1; then
  echo "[GCS] 命中 ComfyUI 模型缓存，开始内网拉取..."
  s5cmd cp "$GCS_MODEL_PREFIX/*" "$MODEL_DIR/"
else
  echo "[HF] 首次下载 ComfyUI 模型权重..."
  python3 - <<PY
from huggingface_hub import snapshot_download
import os
snapshot_download(
    repo_id=os.environ["HF_REPO"],
    local_dir=f"/content/ComfyUI/models/checkpoints/{{os.environ['MODEL_ID']}}",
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

# 3. Start ComfyUI immediately
pkill -f "ComfyUI/main.py" >/dev/null 2>&1 || true
nohup python3 "$COMFY_DIR/main.py" --listen 127.0.0.1 --port 8188 > /tmp/comfyui.log 2>&1 &

# 4. Async background upload of newly downloaded model weights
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

# 5. Setup change-detected incremental output & workflow backup (0 API calls when idle, never deletes history!)
if [ "$GDRIVE_SYNC_OUTPUTS" = "1" ]; then
  cat > "$WORKDIR/sync_outputs.sh" <<SYNC_EOF
#!/usr/bin/env bash
set -euo pipefail
export PATH="/content/colab_deck/bin:\$PATH"
STATE_FILE="/tmp/colab_deck_sync.sha"
CUR_HASH=\$(find /content/ComfyUI/output /content/ComfyUI/user -type f -printf '%T@ %s %p\n' 2>/dev/null | sort | sha256sum | awk '{{print \$1}}')
PREV_HASH=\$(cat "\$STATE_FILE" 2>/dev/null || true)
if [ "\$CUR_HASH" = "\$PREV_HASH" ] && [ "\${{1:-}}" != "--force" ]; then
  exit 0
fi
if [ -d "/content/ComfyUI/output" ]; then
  rclone copy --config "/content/colab_deck/rclone.conf" --tpslimit 4 --tpslimit-burst 8 --transfers 3 "/content/ComfyUI/output" "gdrive:$GDRIVE_ROOT/comfy_outputs" >/dev/null 2>&1 || true
fi
if [ -d "/content/ComfyUI/user" ]; then
  rclone copy --config "/content/colab_deck/rclone.conf" --tpslimit 4 --tpslimit-burst 8 --update --transfers 3 "/content/ComfyUI/user" "gdrive:$GDRIVE_ROOT/comfy_user" >/dev/null 2>&1 || true
fi
printf '%s' "\$CUR_HASH" > "\$STATE_FILE"
SYNC_EOF
  chmod +x "$WORKDIR/sync_outputs.sh"
  pkill -f "colab_deck_sync_loop" >/dev/null 2>&1 || true
  nohup bash -c 'exec -a colab_deck_sync_loop bash -c "while true; do sleep 60; /content/colab_deck/sync_outputs.sh || true; done"' </dev/null >/dev/null 2>&1 &
fi

echo "BOOTSTRAP_COMFY_READY"
"#
    )
}

/// Telemetry probe command executed over the persistent SSH session every 3 seconds.
pub const TELEMETRY_PROBE_CMD: &str = r#"nvidia-smi --query-gpu=name,utilization.gpu,temperature.gpu,power.draw,memory.used,memory.total --format=csv,noheader,nounits 2>/dev/null || echo 'UNKNOWN,0,0,0,0,0'; echo '---MEM---'; free -m | awk '/Mem:/ {print $3","$2}'; echo '---DISK---'; df -BG / | awk 'NR==2 {gsub("G",""); print $3","$2}'; echo '---GCS---'; cat /tmp/gcs_upload.log 2>/dev/null || echo 'NONE'"#;

/// Flushes any pending ComfyUI outputs & workflows to Google Drive and wipes remote rclone.conf before unassigning the VM.
pub const FLUSH_SYNC_CMD: &str = r#"if [ -x /content/colab_deck/sync_outputs.sh ]; then /content/colab_deck/sync_outputs.sh --force && rm -f /content/colab_deck/rclone.conf && echo "SYNC_FLUSH_OK"; else rm -f /content/colab_deck/rclone.conf; echo "NO_SYNC_SCRIPT"; fi"#;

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
        assert!(script.contains("/tmp/gcs_upload.log"));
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
        assert!(script.contains("comfy_models"));
        assert!(script.contains("comfy_outputs"));
        assert!(script.contains("comfy_user"));
        assert!(script.contains("sync_outputs.sh"));
        assert!(script.contains("--tpslimit 4"));
        assert!(script.contains("colab_deck_sync.sha"));
        assert!(FLUSH_SYNC_CMD.contains("rm -f /content/colab_deck/rclone.conf"));
    }
}
