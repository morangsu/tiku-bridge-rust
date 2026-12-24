use crate::answer::to_array;
use crate::core::AppState;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use std::sync::Arc;

fn parse_options(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::String(s)) => to_array(s),
        Some(Value::Array(arr)) => arr.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect(),
        _ => Vec::new(),
    }
}

fn parse_images(v: Option<&Value>) -> Vec<String> {
    let Some(Value::Array(arr)) = v else { return Vec::new(); };
    let mut out = Vec::new();
    for x in arr {
        match x {
            Value::String(s) if !s.trim().is_empty() => out.push(s.trim().to_string()),
            Value::Object(m) => {
                for k in ["url", "src", "data"] {
                    if let Some(s) = m.get(k).and_then(|v| v.as_str()) {
                        if !s.trim().is_empty() { out.push(s.trim().to_string()); break; }
                    }
                }
            }
            _ => {}
        }
        if out.len() >= 12 { break; }
    }
    out
}

fn header_token(headers: &HeaderMap) -> Option<&str> {
    headers.get("x-tiku-token").and_then(|v| v.to_str().ok())
        .or_else(|| {
            headers.get("authorization").and_then(|v| v.to_str().ok())
                .and_then(|s| s.strip_prefix("Bearer "))
        })
}

async fn query_handler(State(state): State<Arc<AppState>>, headers: HeaderMap, Json(body): Json<Value>) -> impl IntoResponse {
    // 本地接口无浏览器 CORS 头，只接受携带 api-token 的请求（header 或请求体 token 字段）。
    // OCS 的 GM_xmlhttpRequest 配置由 GUI 生成并自动包含该 token。
    let supplied = header_token(&headers)
        .map(|s| s.to_string())
        .or_else(|| body.get("token").and_then(|v| v.as_str()).map(|s| s.to_string()))
        .unwrap_or_default();
    if !state.token_matches(&supplied) {
        return (StatusCode::UNAUTHORIZED, Json(json!({"code": 0, "reason": "unauthorized"})));
    }
    let title = body.get("title").or_else(|| body.get("q")).or_else(|| body.get("question"))
        .and_then(|v| v.as_str()).unwrap_or("").to_string();
    let options = parse_options(body.get("options"));
    let qtype = body.get("type").and_then(|v| v.as_str()).unwrap_or("unknown").to_lowercase();
    let images = parse_images(body.get("images"));
    let resp = crate::core::handle_query(&state, title, options, qtype, images).await;
    (StatusCode::OK, Json(resp))
}

async fn health_handler() -> impl IntoResponse {
    Json(json!({"ok": true}))
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/query", post(query_handler))
        .route("/health", get(health_handler))
        .with_state(state)
}
