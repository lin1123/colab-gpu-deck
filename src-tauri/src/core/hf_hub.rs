use crate::core::models::ModelKind;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use thiserror::Error;

const HF_API_BASE: &str = "https://huggingface.co/api";

#[derive(Debug, Error)]
pub enum HfError {
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("Hugging Face API error (HTTP {0}): {1}")]
    Api(u16, String),
    #[error("Parse error: {0}")]
    Parse(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HfSearchResult {
    pub repo_id: String,
    pub downloads: u64,
    pub likes: u64,
    pub uncensored: bool,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HfQuantOption {
    pub filename: String,
    pub quant_label: String,
    pub size_gb: f64,
    pub est_vram_gb: f64,
    pub fits_l4_24g: bool,
    pub fits_a100_80g: bool,
    pub fits_g4_96g: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HfInspectReport {
    pub repo_id: String,
    pub kind: ModelKind,
    pub total_size_gb: f64,
    pub mmproj_file: Option<String>,
    pub mmproj_size_gb: f64,
    pub recommended_gpu: String,
    pub fits_colab: bool,
    pub summary: String,
    pub quant_options: Vec<HfQuantOption>,
}

/// Extracts `owner/repo` if the user pastes a full Hugging Face URL.
pub fn normalize_repo_input(input: &str) -> Option<String> {
    let trimmed = input.trim().trim_end_matches('/');
    if let Some(rest) = trimmed
        .strip_prefix("https://huggingface.co/")
        .or_else(|| trimmed.strip_prefix("http://huggingface.co/"))
    {
        let parts: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
        if parts.len() >= 2 {
            return Some(format!("{}/{}", parts[0], parts[1]));
        }
    }
    if trimmed.contains('/') && !trimmed.contains(' ') && trimmed.split('/').count() == 2 {
        return Some(trimmed.to_string());
    }
    None
}

pub fn is_uncensored_name_or_tags(repo_id: &str, tags: &[String]) -> bool {
    let lower = repo_id.to_lowercase();
    if lower.contains("uncensored")
        || lower.contains("abliterated")
        || lower.contains("heretic")
        || lower.contains("dolphin")
    {
        return true;
    }
    tags.iter().any(|t| {
        let tl = t.to_lowercase();
        tl.contains("uncensored") || tl.contains("abliterated")
    })
}

pub async fn verify_token(client: &Client, token: &str) -> Result<String, HfError> {
    let resp = client
        .get(format!("{HF_API_BASE}/whoami-v2"))
        .bearer_auth(token.trim())
        .send()
        .await?;
    let status = resp.status().as_u16();
    let body = resp.text().await?;
    if status != 200 {
        return Err(HfError::Api(status, body));
    }
    let val: serde_json::Value =
        serde_json::from_str(&body).map_err(|e| HfError::Parse(e.to_string()))?;
    Ok(val
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("已验证")
        .to_string())
}

pub async fn search_models(
    client: &Client,
    token: Option<&str>,
    kind: ModelKind,
    query: &str,
    uncensored_only: bool,
    tag: Option<&str>,
) -> Result<Vec<HfSearchResult>, HfError> {
    // If user pasted a direct repo URL or owner/repo, return that repo directly via model endpoint
    if let Some(repo_id) = normalize_repo_input(query) {
        let mut req = client.get(format!("{HF_API_BASE}/models/{repo_id}"));
        if let Some(t) = token.filter(|s| !s.is_empty()) {
            req = req.bearer_auth(t);
        }
        let resp = req.send().await?;
        if resp.status().is_success() {
            let val: serde_json::Value = resp.json().await?;
            let tags: Vec<String> = val
                .get("tags")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(ToString::to_string))
                        .collect()
                })
                .unwrap_or_default();
            return Ok(vec![HfSearchResult {
                uncensored: is_uncensored_name_or_tags(&repo_id, &tags),
                repo_id,
                downloads: val.get("downloads").and_then(|v| v.as_u64()).unwrap_or(0),
                likes: val.get("likes").and_then(|v| v.as_u64()).unwrap_or(0),
                tags,
            }]);
        }
    }

    let mut search_terms: Vec<String> = Vec::new();
    let q = query.trim();
    if !q.is_empty() {
        search_terms.push(q.to_string());
    }
    if let Some(t) = tag.map(str::trim).filter(|s| !s.is_empty() && *s != "hot") {
        search_terms.push(t.to_string());
    }
    match kind {
        ModelKind::Llm => {
            if !q.to_lowercase().contains("gguf") {
                search_terms.push("GGUF".to_string());
            }
        }
        ModelKind::Image => {
            if q.is_empty() {
                search_terms.push("Comfy-Org".to_string());
            }
        }
        ModelKind::Video => {
            if q.is_empty() {
                search_terms.push("video".to_string());
            }
        }
    }
    if uncensored_only {
        search_terms.push("uncensored".to_string());
    }

    let combined = search_terms.join(" ");
    let mut url = url::Url::parse(&format!("{HF_API_BASE}/models"))
        .map_err(|e| HfError::Parse(e.to_string()))?;
    url.query_pairs_mut()
        .append_pair("search", &combined)
        .append_pair("sort", "downloads")
        .append_pair("direction", "-1")
        .append_pair("limit", "25");

    let mut req = client.get(url);
    if let Some(t) = token.filter(|s| !s.is_empty()) {
        req = req.bearer_auth(t);
    }

    let resp = req.send().await?;
    let status = resp.status().as_u16();
    let body = resp.text().await?;
    if status != 200 {
        return Err(HfError::Api(status, body));
    }

    let arr: Vec<serde_json::Value> =
        serde_json::from_str(&body).map_err(|e| HfError::Parse(e.to_string()))?;

    let mut results = Vec::new();
    for item in arr {
        let Some(repo_id) = item.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        let tags: Vec<String> = item
            .get("tags")
            .and_then(|v| v.as_array())
            .map(|list| {
                list.iter()
                    .filter_map(|x| x.as_str().map(ToString::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let uncensored = is_uncensored_name_or_tags(repo_id, &tags);
        if uncensored_only && !uncensored {
            continue;
        }
        results.push(HfSearchResult {
            repo_id: repo_id.to_string(),
            downloads: item.get("downloads").and_then(|v| v.as_u64()).unwrap_or(0),
            likes: item.get("likes").and_then(|v| v.as_u64()).unwrap_or(0),
            uncensored,
            tags,
        });
    }

    Ok(results)
}

#[derive(Debug, Deserialize)]
pub struct HfTreeEntry {
    pub path: String,
    #[serde(default)]
    pub size: u64,
    #[serde(rename = "type", default)]
    pub entry_type: String,
}

pub async fn inspect_repo(
    client: &Client,
    token: Option<&str>,
    repo_id: &str,
    kind: ModelKind,
    context_size: u32,
    enable_vision: bool,
) -> Result<HfInspectReport, HfError> {
    let url = format!("{HF_API_BASE}/models/{repo_id}/tree/main?recursive=true");
    let mut req = client.get(&url);
    if let Some(t) = token.filter(|s| !s.is_empty()) {
        req = req.bearer_auth(t);
    }
    let resp = req.send().await?;
    let status = resp.status().as_u16();
    let body = resp.text().await?;
    if status != 200 {
        return Err(HfError::Api(status, body));
    }
    let entries: Vec<HfTreeEntry> =
        serde_json::from_str(&body).map_err(|e| HfError::Parse(e.to_string()))?;
    Ok(build_inspect_report(
        repo_id,
        kind,
        &entries,
        context_size,
        enable_vision,
    ))
}

pub fn extract_quant_label(filename: &str) -> String {
    let upper = filename.to_uppercase();
    for q in [
        "Q8_0", "Q6_K_L", "Q6_K", "Q5_K_M", "Q5_K_S", "Q4_K_M", "Q4_K_S", "Q3_K_M", "IQ4_XS",
        "BF16", "F16",
    ] {
        if upper.contains(q) {
            return q.to_string();
        }
    }
    "GGUF".to_string()
}

pub fn detect_comfy_precision_tag(path: &str) -> Option<&'static str> {
    let lower = path.to_lowercase();
    let first_dir = lower.split('/').next().unwrap_or("");
    if matches!(first_dir, "vae" | "loras" | "embeddings" | "upscale_models") {
        return None;
    }
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    if name.contains("fp8") || name.contains("e4m3") || name.contains("e5m2") {
        Some("fp8")
    } else if name.contains("int8") || name.contains("q8_") || name.contains("_q8") {
        Some("int8")
    } else if name.contains("w4a8")
        || name.contains("nvfp4")
        || name.contains("fp4")
        || name.contains("int4")
        || name.contains("nf4")
    {
        Some("w4a8")
    } else if name.contains("bf16") || name.contains("fp16") || name.contains("_f16") {
        Some("bf16")
    } else if name.contains("fp32") || name.contains("_f32") {
        Some("fp32")
    } else {
        None
    }
}

pub fn estimate_kv_cache_gb(context_size: u32) -> f64 {
    // Approximate quantized KV cache (q8_0) overhead for modern GQA/MoE models
    (context_size as f64 / 131_072.0) * 3.5
}

pub fn build_inspect_report(
    repo_id: &str,
    kind: ModelKind,
    entries: &[HfTreeEntry],
    context_size: u32,
    enable_vision: bool,
) -> HfInspectReport {
    let mut mmproj_file = None;
    let mut mmproj_bytes = 0_u64;
    let mut gguf_files = Vec::new();
    let mut weight_files: Vec<(String, u64)> = Vec::new();
    let mut weight_total_bytes = 0_u64;

    for e in entries {
        if e.entry_type != "file" && e.size == 0 {
            continue;
        }
        let lower = e.path.to_lowercase();
        if lower.ends_with(".gguf") {
            if lower.contains("mmproj") {
                if mmproj_file.is_none() || lower.contains("f16") {
                    mmproj_file = Some(e.path.clone());
                    mmproj_bytes = e.size;
                }
            } else {
                gguf_files.push((e.path.clone(), e.size));
                weight_files.push((e.path.clone(), e.size));
                weight_total_bytes = weight_total_bytes.saturating_add(e.size);
            }
        } else if lower.ends_with(".safetensors")
            || lower.ends_with(".ckpt")
            || lower.ends_with(".pt")
            || lower.ends_with(".bin")
        {
            weight_files.push((e.path.clone(), e.size));
            weight_total_bytes = weight_total_bytes.saturating_add(e.size);
        }
    }

    let mmproj_size_gb = if mmproj_bytes > 0 {
        mmproj_bytes as f64 / 1_073_741_824.0
    } else if enable_vision && kind == ModelKind::Llm {
        0.9
    } else {
        0.0
    };

    if kind == ModelKind::Llm {
        let kv_gb = estimate_kv_cache_gb(context_size);
        let mut options: Vec<HfQuantOption> = gguf_files
            .into_iter()
            .map(|(filename, bytes)| {
                let size_gb = bytes as f64 / 1_073_741_824.0;
                let vision_overhead = if enable_vision { mmproj_size_gb } else { 0.0 };
                let est_vram_gb = size_gb * 1.05 + vision_overhead + kv_gb;
                HfQuantOption {
                    quant_label: extract_quant_label(&filename),
                    filename,
                    size_gb: (size_gb * 10.0).round() / 10.0,
                    est_vram_gb: (est_vram_gb * 10.0).round() / 10.0,
                    fits_l4_24g: est_vram_gb <= 23.0,
                    fits_a100_80g: est_vram_gb <= 78.0,
                    fits_g4_96g: est_vram_gb <= 94.0,
                }
            })
            .collect();
        options.sort_by(|a, b| {
            b.size_gb
                .partial_cmp(&a.size_gb)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        let best_fit = options
            .iter()
            .find(|o| o.fits_a100_80g)
            .or_else(|| options.iter().find(|o| o.fits_g4_96g));

        let (fits_colab, recommended_gpu, total_size_gb, summary) = if let Some(best) = best_fit {
            let gpu = if best.fits_a100_80g {
                "自动显卡".to_string()
            } else {
                "G4 96GB".to_string()
            };
            (
                true,
                gpu,
                best.size_gb,
                format!(
                    "体检通过：最高推荐 {}（文件 {:.1}GB，估算显存 {:.1}GB）",
                    best.quant_label, best.size_gb, best.est_vram_gb
                ),
            )
        } else if options.is_empty() {
            (
                false,
                "FLAGSHIP".to_string(),
                0.0,
                "未在仓库中找到 .gguf 文件，请确认是否为 GGUF 量化仓库".to_string(),
            )
        } else {
            let smallest = options.last().unwrap();
            (
                false,
                "显存超限".to_string(),
                smallest.size_gb,
                format!(
                    "最小量化 {} 仍需约 {:.1}GB 显存，超出 96GB 大卡上限",
                    smallest.quant_label, smallest.est_vram_gb
                ),
            )
        };

        return HfInspectReport {
            repo_id: repo_id.to_string(),
            kind,
            total_size_gb,
            mmproj_file,
            mmproj_size_gb: (mmproj_size_gb * 10.0).round() / 10.0,
            recommended_gpu,
            fits_colab,
            summary,
            quant_options: options,
        };
    }

    // Image / Video ComfyUI repo sizing (with multi-precision pack detection)
    let total_gb = ((weight_total_bytes as f64 / 1_073_741_824.0) * 10.0).round() / 10.0;
    let mut present_precisions: Vec<&'static str> = Vec::new();
    for cand in ["fp8", "int8", "w4a8", "bf16", "fp32"] {
        if weight_files
            .iter()
            .any(|(p, _)| detect_comfy_precision_tag(p) == Some(cand))
        {
            present_precisions.push(cand);
        }
    }

    let mut comfy_options: Vec<HfQuantOption> = Vec::new();
    if present_precisions.len() >= 2 {
        for prec in &present_precisions {
            let mut dirs_with_prec: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            for (path, _) in &weight_files {
                if detect_comfy_precision_tag(path) == Some(*prec) {
                    let top = path
                        .split('/')
                        .next()
                        .filter(|_| path.contains('/'))
                        .unwrap_or("")
                        .to_lowercase();
                    dirs_with_prec.insert(top);
                }
            }
            let pack_bytes: u64 = weight_files
                .iter()
                .filter(|(path, _)| {
                    let tag = detect_comfy_precision_tag(path);
                    let top = path
                        .split('/')
                        .next()
                        .filter(|_| path.contains('/'))
                        .unwrap_or("")
                        .to_lowercase();
                    tag.is_none() || tag == Some(*prec) || !dirs_with_prec.contains(&top)
                })
                .map(|(_, b)| *b)
                .sum();
            let pack_gb = ((pack_bytes as f64 / 1_073_741_824.0) * 10.0).round() / 10.0;
            let est_vram = ((pack_gb * 0.65).max(8.0) * 10.0).round() / 10.0;
            comfy_options.push(HfQuantOption {
                filename: String::new(),
                quant_label: prec.to_uppercase(),
                size_gb: pack_gb,
                est_vram_gb: est_vram,
                fits_l4_24g: est_vram <= 23.0,
                fits_a100_80g: est_vram <= 78.0,
                fits_g4_96g: est_vram <= 94.0,
            });
        }
        comfy_options.push(HfQuantOption {
            filename: String::new(),
            quant_label: "ALL".to_string(),
            size_gb: total_gb,
            est_vram_gb: ((total_gb * 0.5).max(12.0) * 10.0).round() / 10.0,
            fits_l4_24g: total_gb <= 32.0,
            fits_a100_80g: true,
            fits_g4_96g: true,
        });
    }

    let effective_gb = comfy_options.first().map(|o| o.size_gb).unwrap_or(total_gb);
    let (fits_colab, recommended_gpu, summary) = if let Some(first) = comfy_options.first() {
        let gpu = if kind == ModelKind::Image && first.size_gb <= 32.0 {
            "L4".to_string()
        } else {
            "FLAGSHIP".to_string()
        };
        (
            true,
            gpu,
            format!(
                "检测到多精度仓库（整仓 {total_gb:.1}GB），默认按 {} 精简套装约 {:.1}GB（可在下方切换精度）",
                first.quant_label, first.size_gb
            ),
        )
    } else {
        match kind {
            ModelKind::Image => {
                if total_gb <= 32.0 {
                    (
                        true,
                        "L4".to_string(),
                        format!("体检通过：总权重约 {total_gb:.1}GB，推荐 L4 24GB 省点卡"),
                    )
                } else {
                    (
                        true,
                        "FLAGSHIP".to_string(),
                        format!("权重较大（约 {total_gb:.1}GB），建议大卡运行"),
                    )
                }
            }
            ModelKind::Video => (
                total_gb <= 88.0,
                "FLAGSHIP".to_string(),
                format!("视频模型约 {total_gb:.1}GB，匹配 80GB/96GB 顶级大卡"),
            ),
            ModelKind::Llm => unreachable!(),
        }
    };

    HfInspectReport {
        repo_id: repo_id.to_string(),
        kind,
        total_size_gb: effective_gb,
        mmproj_file: None,
        mmproj_size_gb: 0.0,
        recommended_gpu,
        fits_colab,
        summary,
        quant_options: comfy_options,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_full_hf_url() {
        assert_eq!(
            normalize_repo_input("https://huggingface.co/mradermacher/Qwen4-35B-GGUF/tree/main"),
            Some("mradermacher/Qwen4-35B-GGUF".to_string())
        );
        assert_eq!(
            normalize_repo_input("AtomicChat/Qwen4-35B-A3B-Uncensored-GGUF"),
            Some("AtomicChat/Qwen4-35B-A3B-Uncensored-GGUF".to_string())
        );
        assert_eq!(normalize_repo_input("Qwen 35B"), None);
    }

    #[test]
    fn inspects_gguf_repo_and_picks_best_vram_fit() {
        let gib = 1_073_741_824_u64;
        let entries = vec![
            HfTreeEntry {
                path: "Model.Q8_0.gguf".to_string(),
                size: 55 * gib,
                entry_type: "file".to_string(),
            },
            HfTreeEntry {
                path: "Model.Q4_K_M.gguf".to_string(),
                size: 22 * gib,
                entry_type: "file".to_string(),
            },
            HfTreeEntry {
                path: "mmproj-model-f16.gguf".to_string(),
                size: 950_000_000,
                entry_type: "file".to_string(),
            },
        ];
        let report =
            build_inspect_report("test/Model-GGUF", ModelKind::Llm, &entries, 524_288, true);
        assert!(report.fits_colab);
        assert_eq!(report.quant_options.len(), 2);
        assert_eq!(report.quant_options[0].quant_label, "Q8_0");
        assert!(report.quant_options[0].fits_a100_80g);
        assert_eq!(report.mmproj_file.as_deref(), Some("mmproj-model-f16.gguf"));
    }

    #[test]
    fn inspects_multiprecision_comfy_repo_and_builds_precision_packs() {
        let gib = 1_073_741_824_u64;
        let entries = vec![
            HfTreeEntry {
                path: "diffusion_models/qwen_image_2.1_bf16.safetensors".to_string(),
                size: 13 * gib,
                entry_type: "file".to_string(),
            },
            HfTreeEntry {
                path: "diffusion_models/qwen_image_2.1_int8_convrot.safetensors".to_string(),
                size: 7 * gib,
                entry_type: "file".to_string(),
            },
            HfTreeEntry {
                path: "text_encoders/qwen3vl_8b_bf16.safetensors".to_string(),
                size: 16 * gib,
                entry_type: "file".to_string(),
            },
            HfTreeEntry {
                path: "text_encoders/qwen3vl_8b_int8_convrot.safetensors".to_string(),
                size: 9 * gib,
                entry_type: "file".to_string(),
            },
            HfTreeEntry {
                path: "vae/qwen_image_2.1_vae_bf16.safetensors".to_string(),
                size: gib,
                entry_type: "file".to_string(),
            },
        ];
        let report = build_inspect_report(
            "Comfy-Org/Qwen-Image-2.1",
            ModelKind::Image,
            &entries,
            524_288,
            false,
        );
        assert!(report.fits_colab);
        assert_eq!(report.quant_options.len(), 3); // INT8, BF16, ALL
        assert_eq!(report.quant_options[0].quant_label, "INT8");
        assert!((report.quant_options[0].size_gb - 17.0).abs() < 0.2);
        assert_eq!(report.quant_options[1].quant_label, "BF16");
        assert!((report.quant_options[1].size_gb - 30.0).abs() < 0.2);
        assert_eq!(report.quant_options[2].quant_label, "ALL");
        assert!((report.quant_options[2].size_gb - 46.0).abs() < 0.2);
    }
}
