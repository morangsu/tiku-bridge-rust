use crate::answer::to_array;
use crate::core::AppState;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use std::sync::Arc;
use tower_http::cors::{Any, CorsLayer};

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

async fn query_handler(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> impl IntoResponse {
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
        .layer(CorsLayer::new().allow_origin(Any).allow_headers(Any).allow_methods(Any))
        .with_state(state)
}