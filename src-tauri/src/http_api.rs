use crate::config::{detect_session_type, AppConfig};
use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::sync::RwLock;

pub trait ActionDispatcher: Send + Sync + 'static {
    fn trigger_solve(&self);
    fn trigger_append(&self);
    fn trigger_clear(&self);
    fn trigger_toggle(&self);
}

#[derive(Clone)]
pub struct HttpState {
    pub dispatcher: Arc<dyn ActionDispatcher>,
    pub config: Arc<RwLock<AppConfig>>,
    pub port: u16,
}

pub fn build_router(state: HttpState) -> Router {
    Router::new()
        .route("/health", get(handle_health))
        .route("/solve", get(handle_solve).post(handle_solve))
        .route("/append", get(handle_append).post(handle_append))
        .route("/clear", get(handle_clear).post(handle_clear))
        .route("/toggle", get(handle_toggle).post(handle_toggle))
        .with_state(state)
}

async fn handle_health(State(state): State<HttpState>) -> Json<Value> {
    let language = state.config.read().await.language.clone();
    Json(json!({
        "status": "ok",
        "os": std::env::consts::OS,
        "session_type": detect_session_type(),
        "port": state.port,
        "language": language
    }))
}

async fn handle_solve(State(state): State<HttpState>) -> Json<Value> {
    state.dispatcher.trigger_solve();
    Json(json!({ "ok": true, "action": "solve" }))
}

async fn handle_append(State(state): State<HttpState>) -> Json<Value> {
    state.dispatcher.trigger_append();
    Json(json!({ "ok": true, "action": "append" }))
}

async fn handle_clear(State(state): State<HttpState>) -> Json<Value> {
    state.dispatcher.trigger_clear();
    Json(json!({ "ok": true, "action": "clear" }))
}

async fn handle_toggle(State(state): State<HttpState>) -> Json<Value> {
    state.dispatcher.trigger_toggle();
    Json(json!({ "ok": true, "action": "toggle" }))
}

pub fn spawn_http_server(state: HttpState) {
    let port = state.port;
    tauri::async_runtime::spawn(async move {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let listener = match tokio::net::TcpListener::bind(addr).await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("[ScreenSolver] Failed to bind local HTTP API on {addr}: {e}");
                return;
            }
        };
        let app = build_router(state);
        if let Err(e) = axum::serve(listener, app).await {
            eprintln!("[ScreenSolver] Local HTTP API server error: {e}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    struct NoopDispatcher;
    impl ActionDispatcher for NoopDispatcher {
        fn trigger_solve(&self) {}
        fn trigger_append(&self) {}
        fn trigger_clear(&self) {}
        fn trigger_toggle(&self) {}
    }

    #[tokio::test]
    async fn health_endpoint_returns_expected_json() {
        let state = HttpState {
            dispatcher: Arc::new(NoopDispatcher),
            config: Arc::new(RwLock::new(AppConfig::default())),
            port: 18765,
        };
        let app = build_router(state);
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["status"], "ok");
        assert_eq!(json["port"], 18765);
        assert_eq!(json["language"], "C++");
    }
}
