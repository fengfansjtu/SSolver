use crate::config::{detect_session_type, AppConfig};
use crate::i18n::tr;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};
use std::net::{Ipv4Addr, TcpListener};
use std::sync::Arc;
use tokio::sync::RwLock;

pub const TOKEN_HEADER: &str = "x-ssolver-token";
/// Header names of earlier releases ("SSovler" v0.1.3, "ScreenSolver" before), still accepted so
/// existing shortcut scripts keep working.
const LEGACY_TOKEN_HEADERS: [&str; 2] = ["x-ssovler-token", "x-screensolver-token"];

pub trait ActionDispatcher: Send + Sync + 'static {
    fn trigger_solve(&self);
    fn trigger_append(&self);
    fn trigger_clear(&self);
    fn trigger_toggle(&self);
    fn trigger_click_through(&self);
}

#[derive(Clone)]
pub struct HttpState {
    pub dispatcher: Arc<dyn ActionDispatcher>,
    pub config: Arc<RwLock<AppConfig>>,
    pub port: u16,
}

pub fn build_router(state: HttpState) -> Router {
    // Every action route needs the token: without it, any web page open in the user's browser could
    // fire `<img src="http://127.0.0.1:PORT/solve">` and silently capture + upload the screen.
    let actions = Router::new()
        .route("/solve", get(handle_solve).post(handle_solve))
        .route("/append", get(handle_append).post(handle_append))
        .route("/clear", get(handle_clear).post(handle_clear))
        .route("/toggle", get(handle_toggle).post(handle_toggle))
        .route(
            "/click-through",
            get(handle_click_through).post(handle_click_through),
        )
        .route_layer(middleware::from_fn_with_state(state.clone(), require_token));

    Router::new()
        .route("/health", get(handle_health))
        .merge(actions)
        .with_state(state)
}

fn token_from_query(query: Option<&str>) -> Option<&str> {
    query?
        .split('&')
        .find_map(|pair| pair.strip_prefix("token="))
}

fn token_from_headers(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(TOKEN_HEADER)
        .or_else(|| LEGACY_TOKEN_HEADERS.iter().find_map(|h| headers.get(*h)))
        .and_then(|v| v.to_str().ok())
}

/// Constant-time comparison so the token cannot be probed byte by byte.
fn tokens_match(given: &str, expected: &str) -> bool {
    let (a, b) = (given.as_bytes(), expected.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn require_token(State(state): State<HttpState>, req: Request, next: Next) -> Response {
    // Browsers attach Origin to cross-site fetch/form requests; legitimate callers (curl, desktop
    // shortcut daemons) never do. Reject those outright even if a token leaked into a page.
    if req.headers().contains_key("origin") {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "cross-origin requests are not allowed" })),
        )
            .into_response();
    }

    let expected = state.config.read().await.http_token.clone();
    let given = token_from_headers(req.headers()).or_else(|| token_from_query(req.uri().query()));
    let authorized = !expected.is_empty() && given.is_some_and(|g| tokens_match(g, &expected));
    if !authorized {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "error": "missing or invalid token: pass ?token=<http_token> or the X-SSolver-Token header (see the settings panel)"
            })),
        )
            .into_response();
    }
    next.run(req).await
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

async fn handle_click_through(State(state): State<HttpState>) -> Json<Value> {
    state.dispatcher.trigger_click_through();
    Json(json!({ "ok": true, "action": "click-through" }))
}

/// Why the local control API is not available.
#[derive(Debug)]
pub struct BindError {
    port: u16,
    error: std::io::Error,
}

/// A message for the user: without the API, system shortcuts that call it (the only ones possible on
/// Wayland) silently do nothing.
impl std::fmt::Display for BindError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let port = self.port;
        let reason = if self.error.kind() == std::io::ErrorKind::AddrInUse {
            tr!(
                "该端口已被其他程序占用",
                "the port is used by another program"
            )
        } else {
            self.error.to_string()
        };
        f.write_str(&tr!(
            "本地 HTTP 接口启动失败（端口 {port}：{reason}），通过 curl 触发的快捷键不可用。请关闭占用端口的程序，或在设置中更换端口，然后重启 SSolver",
            "The local HTTP API could not be started (port {port}: {reason}), so shortcuts that use curl do not work. Close the program that uses the port, or choose another port in the settings, then restart SSolver"
        ))
    }
}

/// Reserves the port of the local control API.
pub fn bind_local(port: u16) -> Result<TcpListener, BindError> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port)).map_err(|error| BindError { port, error })
}

pub fn spawn_http_server(state: HttpState, listener: TcpListener) {
    tauri::async_runtime::spawn(async move {
        let served = async {
            listener.set_nonblocking(true)?;
            let listener = tokio::net::TcpListener::from_std(listener)?;
            axum::serve(listener, build_router(state)).await
        };
        if let Err(e) = served.await {
            eprintln!("[SSolver] Local HTTP API server error: {e}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    #[derive(Default)]
    struct CountingDispatcher {
        solves: AtomicUsize,
    }
    impl ActionDispatcher for CountingDispatcher {
        fn trigger_solve(&self) {
            self.solves.fetch_add(1, Ordering::SeqCst);
        }
        fn trigger_append(&self) {}
        fn trigger_clear(&self) {}
        fn trigger_toggle(&self) {}
        fn trigger_click_through(&self) {}
    }

    fn router_with(dispatcher: Arc<CountingDispatcher>) -> Router {
        let cfg = AppConfig {
            http_token: TOKEN.to_string(),
            ..AppConfig::default()
        };
        build_router(HttpState {
            dispatcher,
            config: Arc::new(RwLock::new(cfg)),
            port: 18765,
        })
    }

    async fn status_of(app: Router, req: Request<Body>) -> StatusCode {
        app.oneshot(req).await.unwrap().status()
    }

    #[tokio::test]
    async fn health_endpoint_returns_expected_json() {
        let app = router_with(Arc::new(CountingDispatcher::default()));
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

    #[tokio::test]
    async fn action_routes_require_valid_token() {
        let d = Arc::new(CountingDispatcher::default());

        let no_token = Request::builder()
            .uri("/solve")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            status_of(router_with(d.clone()), no_token).await,
            StatusCode::UNAUTHORIZED
        );

        let bad = Request::builder()
            .uri("/solve?token=deadbeef")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            status_of(router_with(d.clone()), bad).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(d.solves.load(Ordering::SeqCst), 0);

        let via_query = Request::builder()
            .uri(format!("/solve?token={TOKEN}"))
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            status_of(router_with(d.clone()), via_query).await,
            StatusCode::OK
        );

        let via_header = Request::builder()
            .method("POST")
            .uri("/solve")
            .header(TOKEN_HEADER, TOKEN)
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            status_of(router_with(d.clone()), via_header).await,
            StatusCode::OK
        );

        for legacy in LEGACY_TOKEN_HEADERS {
            let via_legacy_header = Request::builder()
                .method("POST")
                .uri("/solve")
                .header(legacy, TOKEN)
                .body(Body::empty())
                .unwrap();
            assert_eq!(
                status_of(router_with(d.clone()), via_legacy_header).await,
                StatusCode::OK,
                "{legacy}"
            );
        }
        assert_eq!(d.solves.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn browser_origin_is_rejected_even_with_token() {
        let d = Arc::new(CountingDispatcher::default());
        let req = Request::builder()
            .uri(format!("/solve?token={TOKEN}"))
            .header("origin", "https://evil.example")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            status_of(router_with(d.clone()), req).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(d.solves.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn occupied_port_is_explained_to_the_user() {
        let taken = bind_local(0).unwrap();
        let port = taken.local_addr().unwrap().port();
        let msg = bind_local(port).unwrap_err().to_string();
        assert!(msg.contains(&port.to_string()), "{msg}");
        assert!(msg.contains("占用"), "{msg}");
    }
}
