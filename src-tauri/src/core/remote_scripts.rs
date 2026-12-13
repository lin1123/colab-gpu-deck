use crate::core::gcs_store::normalize_bucket_name;
use crate::core::models::{GcsConfig, LlmParamsConfig, ModelItem};

fn shell_escape(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub struct RemoteBootstrapParams<'a> {
    pub model: &'a ModelItem,
    pub llm_params: &'a LlmParamsConfig,
    pub gcs: &'a GcsConfig,
    pub hf_token: Option<&'a str>,
    pub gcs_hmac: Option<(&'a str, &'a str)>,
}

/// Generates the remote Colab bootstrap script for LLM (`llama-server`) with:
/// 1) GCS HMAC fast intra-GCP pull via `s5cmd` (cache hit -> ~30s boot)
/// 2) HF Token full-speed fallback + immediate `llama-server` start
/// 3) Background async GCS upload writing progress lines to `/tmp/gcs_upload.log`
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
    let gcs_enabled = if params.gcs.enable_cache && params.gcs_hmac.is_some() && !params.gcs.bucket.is_empty() {
        "1"
    } else {
        "0"
    };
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
export GCS_ENABLED={gcs_enabled}
export GCS_BUCKET={gcs_bucket}
export GCS_ENDPOINT={gcs_endpoint}
export AWS_ACCESS_KEY_ID={gcs_ak_esc}
export AWS_SECRET_ACCESS_KEY={gcs_sk_esc}
export S3_ENDPOINT_URL="$GCS_ENDPOINT"
export HF_HUB_ENABLE_HF_TRANSFER=1

export WORKDIR="/content/colab_deck"
export MODEL_DIR="$WORKDIR/models/$MODEL_ID"
mkdir -p "$WORKDIR/bin" "$MODEL_DIR"
export PATH="$WORKDIR/bin:$PATH"

# 1. Ensure s5cmd binary for ultra-fast GCS HMAC transfers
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

# 3. Fetch model weights (GCS cache-first, HF fallback)
NEED_UPLOAD=0
GCS_PREFIX="s3://$GCS_BUCKET/$MODEL_ID"
if [ "$GCS_ENABLED" = "1" ] && s5cmd ls "$GCS_PREFIX/$GGUF_FILE" >/dev/null 2>&1; then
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
  if [ "$GCS_ENABLED" = "1" ]; then
    NEED_UPLOAD=1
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

# 5. Async background upload to GCS warehouse with machine-readable progress
if [ "$NEED_UPLOAD" = "1" ]; then
  rm -f /tmp/gcs_upload.log
  (
    TOTAL=1
    [ -n "$MMPROJ_FILE" ] && [ -f "$MODEL_DIR/$MMPROJ_FILE" ] && TOTAL=2
    echo "1/$TOTAL|$GGUF_FILE|15" > /tmp/gcs_upload.log
    s5cmd cp "$MODEL_DIR/$GGUF_FILE" "$GCS_PREFIX/$GGUF_FILE" >/dev/null 2>&1
    echo "1/$TOTAL|$GGUF_FILE|100" > /tmp/gcs_upload.log
    if [ "$TOTAL" = "2" ]; then
      echo "2/$TOTAL|$MMPROJ_FILE|30" > /tmp/gcs_upload.log
      s5cmd cp "$MODEL_DIR/$MMPROJ_FILE" "$GCS_PREFIX/$MMPROJ_FILE" >/dev/null 2>&1
      echo "2/$TOTAL|$MMPROJ_FILE|100" > /tmp/gcs_upload.log
    fi
    echo "DONE" > /tmp/gcs_upload.log
  ) >/dev/null 2>&1 &
fi

echo "BOOTSTRAP_LLM_READY"
"#
    )
}

/// Generates the remote Colab bootstrap script for ComfyUI (Image / Video models).
pub fn build_comfy_bootstrap_script(params: &RemoteBootstrapParams<'_>) -> String {
    let model_id = shell_escape(&params.model.id);
    let hf_repo = shell_escape(&params.model.hf_repo);
    let hf_token = shell_escape(params.hf_token.unwrap_or(""));

    format!(
        r#"#!/usr/bin/env bash
set -euo pipefail

export MODEL_ID={model_id}
export HF_REPO={hf_repo}
export HF_TOKEN={hf_token}
export HF_HUB_ENABLE_HF_TRANSFER=1

COMFY_DIR="/content/ComfyUI"
if [ ! -d "$COMFY_DIR" ]; then
  git clone --depth=1 https://github.com/comfyanonymous/ComfyUI.git "$COMFY_DIR"
  pip -q install -r "$COMFY_DIR/requirements.txt" huggingface_hub hf_transfer >/dev/null 2>&1 || true
fi

mkdir -p "$COMFY_DIR/models/checkpoints/$MODEL_ID"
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

pkill -f "ComfyUI/main.py" >/dev/null 2>&1 || true
nohup python3 "$COMFY_DIR/main.py" --listen 127.0.0.1 --port 8188 > /tmp/comfyui.log 2>&1 &
echo "BOOTSTRAP_COMFY_READY"
"#
    )
}

/// Telemetry probe command executed over the persistent SSH session every 3 seconds.
pub const TELEMETRY_PROBE_CMD: &str = r#"nvidia-smi --query-gpu=name,utilization.gpu,temperature.gpu,power.draw,memory.used,memory.total --format=csv,noheader,nounits 2>/dev/null || echo 'UNKNOWN,0,0,0,0,0'; echo '---MEM---'; free -m | awk '/Mem:/ {print $3","$2}'; echo '---DISK---'; df -BG / | awk 'NR==2 {gsub("G",""); print $3","$2}'; echo '---GCS---'; cat /tmp/gcs_upload.log 2>/dev/null || echo 'NONE'"#;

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
        let script = build_llm_bootstrap_script(&RemoteBootstrapParams {
            model: llm,
            llm_params: &llm_params,
            gcs: &gcs,
            hf_token: Some("hf_test"),
            gcs_hmac: Some(("GOOG1TEST", "SECRET")),
        });
        assert!(script.contains("GCS_ENABLED=1"));
        assert!(script.contains("colab-models-4d6feb0d"));
        assert!(script.contains("--mmproj"));
        assert!(script.contains("-c \"$CTX_SIZE\""));
        assert!(script.contains("524288"));
    }
}
