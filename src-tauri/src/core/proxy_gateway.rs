use crate::core::logger::AppLogger;
use crate::core::models::SpeedTestResult;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use reqwest::Client;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::net::TcpListener;
use tower_http::cors::{Any, CorsLayer};

#[derive(Debug, Clone)]
pub struct GatewayMetrics {
    pub last_latency_ms: Option<u64>,
    pub last_tokens_per_sec: Option<f64>,
    pub last_prompt_tokens: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct GatewayRuntimeConfig {
    pub api_key: String,
    pub model_id: String,
    pub upstream_base_url: Option<String>,
}

pub struct GatewayState {
    pub config: RwLock<GatewayRuntimeConfig>,
    pub metrics: RwLock<GatewayMetrics>,
    pub logger: Arc<AppLogger>,
    pub http: Client,
    last_activity_epoch: AtomicU64,
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl GatewayState {
    pub fn new(api_key: String, model_id: String, logger: Arc<AppLogger>) -> Self {
        let http = Client::builder()
            .no_proxy()
            .pool_idle_timeout(Duration::from_secs(90))
            .timeout(Duration::from_secs(600))
            .build()
            .expect("build local gateway reqwest client");
        Self {
            config: RwLock::new(GatewayRuntimeConfig {
                api_key,
                model_id,
                upstream_base_url: None,
            }),
            metrics: RwLock::new(GatewayMetrics {
                last_latency_ms: None,
                last_tokens_per_sec: None,
                last_prompt_tokens: None,
            }),
            logger,
            http,
            last_activity_epoch: AtomicU64::new(now_epoch_secs()),
        }
    }

    pub fn touch_activity(&self) {
        self.last_activity_epoch
            .store(now_epoch_secs(), Ordering::Relaxed);
    }

    pub fn last_activity_epoch_secs(&self) -> u64 {
        self.last_activity_epoch.load(Ordering::Relaxed)
    }

    fn read_config(&self) -> GatewayRuntimeConfig {
        self.config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_upstream(&self, upstream: Option<String>, model_id: Option<String>) {
        if let Ok(mut guard) = self.config.write() {
            guard.upstream_base_url = upstream;
            if let Some(m) = model_id {
                guard.model_id = m;
            }
        }
    }

    pub fn set_model_id(&self, model_id: String) {
        if let Ok(mut guard) = self.config.write() {
            guard.model_id = model_id;
        }
    }

    pub fn get_metrics(&self) -> GatewayMetrics {
        self.metrics
            .read()
            .map(|g| g.clone())
            .unwrap_or(GatewayMetrics {
                last_latency_ms: None,
                last_tokens_per_sec: None,
                last_prompt_tokens: None,
            })
    }

    pub fn record_metrics(
        &self,
        latency_ms: u64,
        tokens_per_sec: Option<f64>,
        prompt_tokens: Option<u64>,
    ) {
        if let Ok(mut g) = self.metrics.write() {
            g.last_latency_ms = Some(latency_ms);
            if let Some(tps) = tokens_per_sec {
                g.last_tokens_per_sec = Some(tps);
            }
            if let Some(pt) = prompt_tokens {
                g.last_prompt_tokens = Some(pt);
            }
        }
    }
}

pub fn build_gateway_router(state: Arc<GatewayState>) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    Router::new()
        .route("/health", get(handle_health))
        .route("/v1/models", get(handle_models))
        .route("/v1/chat/completions", post(handle_chat_completions))
        .route("/v1/responses", post(handle_responses))
        .layer(cors)
        .with_state(state)
}

pub async fn start_gateway_server(
    port: u16,
    state: Arc<GatewayState>,
) -> Result<u16, std::io::Error> {
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    let bound = listener.local_addr()?.port();
    let app = build_gateway_router(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(bound)
}

fn check_bearer_auth(headers: &HeaderMap, expected_key: &str) -> bool {
    if expected_key.is_empty() {
        return true;
    }
    let Some(auth) = headers.get("authorization").and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let token = auth.strip_prefix("Bearer ").unwrap_or(auth).trim();
    token == expected_key
}

/// Adapts Codex `reasoning_effort` (`low`/`high`/`xhigh`) into llama-server compatible parameters.
pub fn normalize_chat_payload(mut payload: Value, active_model_id: &str) -> Value {
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("model".to_string(), Value::String(active_model_id.to_string()));
        if let Some(effort) = obj
            .get("reasoning_effort")
            .and_then(|v| v.as_str())
            .map(ToString::to_string)
        {
            let budget = match effort.as_str() {
                "low" => 1024,
                "high" => 8192,
                "xhigh" => 24576,
                _ => 4096,
            };
            obj.insert("reasoning_budget".to_string(), json!(budget));
        }
    }
    payload
}

/// Translates OpenAI `/v1/responses` payloads (used by Codex CLI) into `/v1/chat/completions`.
pub fn translate_responses_to_chat(payload: &Value, active_model_id: &str) -> Value {
    let mut messages = Vec::new();
    if let Some(instr) = payload.get("instructions").and_then(|v| v.as_str()) {
        messages.push(json!({"role": "system", "content": instr}));
    }
    if let Some(input) = payload.get("input") {
        if let Some(s) = input.as_str() {
            messages.push(json!({"role": "user", "content": s}));
        } else if let Some(arr) = input.as_array() {
            for item in arr {
                if let Some(role) = item.get("role").and_then(|v| v.as_str()) {
                    let content = item.get("content").cloned().unwrap_or(json!(""));
                    messages.push(json!({"role": role, "content": content}));
                } else if let Some(s) = item.as_str() {
                    messages.push(json!({"role": "user", "content": s}));
                }
            }
        }
    }
    let mut chat = json!({
        "model": active_model_id,
        "messages": messages,
        "stream": payload.get("stream").and_then(|v| v.as_bool()).unwrap_or(false),
    });
    if let Some(effort) = payload.pointer("/reasoning/effort").and_then(|v| v.as_str()) {
        chat["reasoning_effort"] = json!(effort);
    }
    if let Some(tools) = payload.get("tools") {
        chat["tools"] = tools.clone();
    }
    normalize_chat_payload(chat, active_model_id)
}

async fn handle_health(State(state): State<Arc<GatewayState>>) -> impl IntoResponse {
    let cfg = state.read_config();
    Json(json!({
        "status": "ok",
        "upstreamOnline": cfg.upstream_base_url.is_some(),
        "modelId": cfg.model_id,
    }))
}

async fn handle_models(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
) -> Response {
    let cfg = state.read_config();
    if !check_bearer_auth(&headers, &cfg.api_key) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": {"message": "Invalid API Key"}})),
        )
            .into_response();
    }
    Json(json!({
        "object": "list",
        "data": [{
            "id": cfg.model_id,
            "object": "model",
            "owned_by": "colab-gpu-deck",
        }]
    }))
    .into_response()
}

pub fn extract_usage_from_sse_chunk(chunk: &[u8]) -> Option<(Option<u64>, Option<u64>)> {
    let text = std::str::from_utf8(chunk).ok()?;
    if !text.contains("\"usage\"") {
        return None;
    }
    let mut found = None;
    for line in text.lines() {
        let trimmed = line.trim();
        let Some(data) = trimmed.strip_prefix("data:") else {
            continue;
        };
        let payload = data.trim();
        if payload.is_empty() || payload == "[DONE]" {
            continue;
        }
        if let Ok(val) = serde_json::from_str::<Value>(payload) {
            let prompt = val.pointer("/usage/prompt_tokens").and_then(|v| v.as_u64());
            let completion = val
                .pointer("/usage/completion_tokens")
                .and_then(|v| v.as_u64());
            if prompt.is_some() || completion.is_some() {
                found = Some((prompt, completion));
            }
        }
    }
    found
}

pub fn format_responses_sse(resp_obj: &Value, output_text: &str) -> String {
    let resp_id = resp_obj
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("resp_local");
    let created = json!({
        "type": "response.created",
        "response": {
            "id": resp_id,
            "object": "response",
            "status": "in_progress",
            "model": resp_obj.get("model").cloned().unwrap_or(json!("")),
        }
    });
    let delta = json!({
        "type": "response.output_text.delta",
        "output_index": 0,
        "content_index": 0,
        "delta": output_text,
    });
    let done = json!({
        "type": "response.output_text.done",
        "output_index": 0,
        "content_index": 0,
        "text": output_text,
    });
    let completed = json!({
        "type": "response.completed",
        "response": resp_obj,
    });
    format!(
        "event: response.created\ndata: {created}\n\nevent: response.output_text.delta\ndata: {delta}\n\nevent: response.output_text.done\ndata: {done}\n\nevent: response.completed\ndata: {completed}\n\n"
    )
}

async fn handle_chat_completions(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let cfg = state.read_config();
    if !check_bearer_auth(&headers, &cfg.api_key) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": {"message": "Invalid API Key"}})),
        )
            .into_response();
    }
    state.touch_activity();
    let Some(upstream) = cfg.upstream_base_url else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": {"message": "Colab GPU 实例未在线，请先在控制台抢卡启动"}})),
        )
            .into_response();
    };

    let is_stream = payload
        .get("stream")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let mut normalized = normalize_chat_payload(payload, &cfg.model_id);
    if is_stream {
        if let Some(obj) = normalized.as_object_mut() {
            obj.entry("stream_options".to_string())
                .or_insert_with(|| json!({"include_usage": true}));
        }
    }
    let url = format!("{}/v1/chat/completions", upstream.trim_end_matches('/'));
    let started = Instant::now();

    let upstream_resp = match state.http.post(&url).json(&normalized).send().await {
        Ok(r) => r,
        Err(e) => {
            state
                .logger
                .error("网关", format!("转发上游失败: {e}"));
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error": {"message": format!("上游隧道不可达: {e}")}})),
            )
                .into_response();
        }
    };

    let status = StatusCode::from_u16(upstream_resp.status().as_u16())
        .unwrap_or(StatusCode::BAD_GATEWAY);
    let elapsed_ms = started.elapsed().as_millis() as u64;

    if is_stream {
        state.record_metrics(elapsed_ms, None, None);
        let state_for_stream = Arc::clone(&state);
        let stream = upstream_resp.bytes_stream().map(move |chunk| {
            if let Ok(ref bytes) = chunk {
                if let Some((prompt_tokens, completion_tokens)) =
                    extract_usage_from_sse_chunk(bytes)
                {
                    let total_secs = started.elapsed().as_secs_f64();
                    let tps = completion_tokens.and_then(|c| {
                        if total_secs > 0.01 && c > 0 {
                            Some(((c as f64 / total_secs) * 10.0).round() / 10.0)
                        } else {
                            None
                        }
                    });
                    state_for_stream.record_metrics(elapsed_ms, tps, prompt_tokens);
                }
            }
            chunk
        });
        let body = Body::from_stream(stream);
        return Response::builder()
            .status(status)
            .header("content-type", "text/event-stream")
            .header("cache-control", "no-cache")
            .body(body)
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    let text = upstream_resp.text().await.unwrap_or_default();
    if let Ok(json_val) = serde_json::from_str::<Value>(&text) {
        let prompt_tokens = json_val.pointer("/usage/prompt_tokens").and_then(|v| v.as_u64());
        let completion_tokens = json_val
            .pointer("/usage/completion_tokens")
            .and_then(|v| v.as_u64());
        let tps = completion_tokens.and_then(|c| {
            let secs = started.elapsed().as_secs_f64();
            if secs > 0.01 && c > 0 {
                Some(((c as f64 / secs) * 10.0).round() / 10.0)
            } else {
                None
            }
        });
        state.record_metrics(elapsed_ms, tps, prompt_tokens);
        return (status, Json(json_val)).into_response();
    }

    state.record_metrics(elapsed_ms, None, None);
    (status, text).into_response()
}

async fn handle_responses(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let cfg = state.read_config();
    if !check_bearer_auth(&headers, &cfg.api_key) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": {"message": "Invalid API Key"}})),
        )
            .into_response();
    }
    state.touch_activity();
    let Some(upstream) = cfg.upstream_base_url else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": {"message": "Colab GPU 实例未在线，请先在控制台抢卡启动"}})),
        )
            .into_response();
    };

    let want_stream = payload
        .get("stream")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let mut chat_payload = translate_responses_to_chat(&payload, &cfg.model_id);
    // Always fetch JSON from upstream chat/completions, then adapt to SSE if the caller requested stream=true.
    chat_payload["stream"] = json!(false);
    let url = format!("{}/v1/chat/completions", upstream.trim_end_matches('/'));
    let started = Instant::now();

    let resp = match state.http.post(&url).json(&chat_payload).send().await {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error": {"message": format!("上游隧道不可达: {e}")}})),
            )
                .into_response();
        }
    };

    let elapsed_ms = started.elapsed().as_millis() as u64;
    let body_text = resp.text().await.unwrap_or_default();
    let parsed: Value = serde_json::from_str(&body_text).unwrap_or_else(|_| json!({}));
    let prompt_tokens = parsed.pointer("/usage/prompt_tokens").and_then(|v| v.as_u64());
    let completion_tokens = parsed
        .pointer("/usage/completion_tokens")
        .and_then(|v| v.as_u64());
    let tps = completion_tokens.and_then(|c| {
        let secs = started.elapsed().as_secs_f64();
        if secs > 0.01 && c > 0 {
            Some(((c as f64 / secs) * 10.0).round() / 10.0)
        } else {
            None
        }
    });
    let output_text = parsed
        .pointer("/choices/0/message/content")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    state.record_metrics(elapsed_ms, tps, prompt_tokens);

    let resp_obj = json!({
        "id": format!("resp_{}", uuid::Uuid::new_v4().simple()),
        "object": "response",
        "status": "completed",
        "model": cfg.model_id,
        "output": [{
            "type": "message",
            "role": "assistant",
            "content": [{"type": "output_text", "text": output_text}]
        }],
        "usage": {
            "input_tokens": prompt_tokens.unwrap_or(0),
            "output_tokens": completion_tokens.unwrap_or(0)
        }
    });

    if want_stream {
        let sse = format_responses_sse(&resp_obj, &output_text);
        return Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "text/event-stream")
            .header("cache-control", "no-cache")
            .body(Body::from(sse))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    Json(resp_obj).into_response()
}

pub async fn run_speed_test(state: &Arc<GatewayState>, port: u16) -> SpeedTestResult {
    let cfg = state.read_config();
    if cfg.upstream_base_url.is_none() {
        return SpeedTestResult {
            ok: false,
            latency_ms: 0,
            tokens_per_sec: None,
            prompt_tokens: None,
            message: "当前未连接云端 GPU 实例，请先开机后再测速".to_string(),
        };
    }

    let url = format!("http://127.0.0.1:{port}/v1/chat/completions");
    let started = Instant::now();
    let resp = state
        .http
        .post(&url)
        .bearer_auth(&cfg.api_key)
        .json(&json!({
            "model": cfg.model_id,
            "messages": [{"role": "user", "content": "Reply with OK"}],
            "max_tokens": 8,
            "stream": false
        }))
        .send()
        .await;

    match resp {
        Ok(r) if r.status().is_success() => {
            let latency_ms = started.elapsed().as_millis() as u64;
            let body: Value = r.json().await.unwrap_or_else(|_| json!({}));
            let prompt_tokens = body.pointer("/usage/prompt_tokens").and_then(|v| v.as_u64());
            let metrics = state.get_metrics();
            SpeedTestResult {
                ok: true,
                latency_ms,
                tokens_per_sec: metrics.last_tokens_per_sec,
                prompt_tokens,
                message: format!("连接正常 · 延迟 {latency_ms}ms"),
            }
        }
        Ok(r) => SpeedTestResult {
            ok: false,
            latency_ms: started.elapsed().as_millis() as u64,
            tokens_per_sec: None,
            prompt_tokens: None,
            message: format!("测速返回异常 HTTP {}", r.status().as_u16()),
        },
        Err(e) => SpeedTestResult {
            ok: false,
            latency_ms: started.elapsed().as_millis() as u64,
            tokens_per_sec: None,
            prompt_tokens: None,
            message: format!("测速请求失败: {e}"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn gateway_enforces_auth_and_tracks_usage() {
        // Start a mock upstream llama-server
        let mock_app = Router::new().route(
            "/v1/chat/completions",
            post(|| async {
                Json(json!({
                    "id": "chatcmpl-test",
                    "object": "chat.completion",
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": "OK"}}],
                    "usage": {"prompt_tokens": 13, "completion_tokens": 4}
                }))
            }),
        );
        let up_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_port = up_listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = axum::serve(up_listener, mock_app).await;
        });

        let logger = Arc::new(AppLogger::new());
        let state = Arc::new(GatewayState::new(
            "sk-colab-test123".to_string(),
            "qwen4-35b-a3b-uncensored".to_string(),
            logger,
        ));
        state.set_upstream(Some(format!("http://127.0.0.1:{up_port}")), None);

        let gw_port = start_gateway_server(0, Arc::clone(&state)).await.unwrap();
        let client = Client::builder().no_proxy().build().unwrap();

        // Unauthorized request must be rejected
        let unauth = client
            .get(format!("http://127.0.0.1:{gw_port}/v1/models"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        // Authorized speed test succeeds and records 13 prompt tokens
        let speed = run_speed_test(&state, gw_port).await;
        assert!(speed.ok);
        assert_eq!(speed.prompt_tokens, Some(13));
        assert_eq!(state.get_metrics().last_prompt_tokens, Some(13));
    }

    #[test]
    fn translates_codex_responses_and_reasoning_effort() {
        let req = json!({
            "input": "Fix main.rs",
            "reasoning": {"effort": "xhigh"}
        });
        let chat = translate_responses_to_chat(&req, "qwen4-35b-a3b-uncensored");
        assert_eq!(chat["model"], "qwen4-35b-a3b-uncensored");
        assert_eq!(chat["reasoning_budget"], 24576);
        assert_eq!(chat["messages"][0]["content"], "Fix main.rs");
    }

    #[test]
    fn extracts_usage_from_sse_chunk_and_formats_responses_sse() {
        let chunk = b"data: {\"choices\":[],\"usage\":{\"prompt_tokens\":42,\"completion_tokens\":18}}\n\ndata: [DONE]\n\n";
        assert_eq!(
            extract_usage_from_sse_chunk(chunk),
            Some((Some(42), Some(18)))
        );
        let obj = json!({"id": "resp_1", "model": "test"});
        let sse = format_responses_sse(&obj, "hello");
        assert!(sse.contains("event: response.output_text.delta"));
        assert!(sse.contains("\"delta\":\"hello\""));
        assert!(sse.contains("event: response.completed"));
    }
}
