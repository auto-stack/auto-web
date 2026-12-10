//! HTTP server core for ACE AV services and Axum/Hyper transport (legacy AutoVM host retired in PLAN-1317).

pub use auto_host_runtime::host_runtime::http_service_messages::{
    ApiBody, ApiParamSig, ApiReply, ApiRequest, FileReplySeed, HttpProgramMetadata, HttpRoute,
};

static REQ_ID_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static SERVICE_SHUTDOWN_TX: std::sync::Mutex<Option<tokio::sync::watch::Sender<bool>>> =
    std::sync::Mutex::new(None);
static SERVE_FATAL: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
static SERVE_BOUND_ADDR: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub(crate) const SCOPE_QUEUED: u8 = 0;
pub(crate) const SCOPE_DONE: u8 = 3;
pub(crate) const SCOPE_CANCELLED: u8 = 4;

lazy_static::lazy_static! {
    static ref REQUEST_SCOPES: std::sync::Mutex<std::collections::HashMap<u64, std::sync::Arc<RequestScope>>> =
        std::sync::Mutex::new(std::collections::HashMap::new());
}

static SCOPE_ID_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static LIFE_PERMITS: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
    std::sync::OnceLock::new();
static SERVER_DRAIN_CUTOFFS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<u64, std::time::Instant>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));
static SERVER_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

thread_local! {
    static ACTIVE_METADATA: std::cell::RefCell<Option<std::sync::Arc<HttpProgramMetadata>>> =
        const { std::cell::RefCell::new(None) };
}

pub fn current_program_metadata() -> Option<std::sync::Arc<HttpProgramMetadata>> {
    ACTIVE_METADATA.with(|active| active.borrow().clone())
}

pub async fn with_optional_owner_metadata<F: std::future::Future>(
    metadata: Option<std::sync::Arc<HttpProgramMetadata>>,
    future: F,
) -> F::Output {
    match metadata {
        Some(metadata) => with_owner_metadata(metadata, future).await,
        None => future.await,
    }
}

pub fn with_owner_metadata_sync<R>(
    metadata: std::sync::Arc<HttpProgramMetadata>,
    call: impl FnOnce() -> R,
) -> R {
    struct Restore(Option<std::sync::Arc<HttpProgramMetadata>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            ACTIVE_METADATA.with(|active| *active.borrow_mut() = self.0.take());
        }
    }
    let previous = ACTIVE_METADATA.with(|active| active.replace(Some(metadata)));
    let _restore = Restore(previous);
    call()
}

pub async fn with_owner_metadata<F: std::future::Future>(
    metadata: std::sync::Arc<HttpProgramMetadata>,
    future: F,
) -> F::Output {
    let mut future = std::pin::pin!(future);
    std::future::poll_fn(move |cx| {
        with_owner_metadata_sync(metadata.clone(), || future.as_mut().poll(cx))
    })
    .await
}

/// Escape a string as a JSON string literal (with surrounding quotes).
pub fn json_escape_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub(crate) fn cors_header_pairs() -> Vec<(String, String)> {
    if crate::http_service_config::service_policy_active() {
        return Vec::new();
    }
    let origin = cors_origin();
    vec![
        ("Access-Control-Allow-Origin".to_string(), origin),
        (
            "Access-Control-Allow-Methods".to_string(),
            "GET, POST, PUT, DELETE, PATCH, OPTIONS".to_string(),
        ),
        (
            "Access-Control-Allow-Headers".to_string(),
            "Content-Type, Authorization".to_string(),
        ),
        ("Access-Control-Max-Age".to_string(), "86400".to_string()),
    ]
}

pub(crate) fn handle_service_control_path(
    method: &str,
    path: &str,
    peer: std::net::SocketAddr,
    service: Option<&crate::http_service_config::ServiceRuntime>,
) -> Option<axum::response::Response> {
    use crate::http_service_observability as obs;
    let observation = service
        .map(|runtime| runtime.observation.clone())
        .unwrap_or_else(obs::process_observation);
    if !path.starts_with("/__auto/") {
        return None;
    }
    let json_resp = |status: u16, body: serde_json::Value| -> axum::response::Response {
        axum::response::Response::builder()
            .status(
                axum::http::StatusCode::from_u16(status)
                    .unwrap_or(axum::http::StatusCode::INTERNAL_SERVER_ERROR),
            )
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap()
    };
    match (method, path) {
        ("GET", "/__auto/health/live") => Some(json_resp(
            200,
            serde_json::json!({ "state": observation.service_state().as_str() }),
        )),
        ("GET", "/__auto/health/ready") => {
            if observation.is_ready() {
                Some(json_resp(
                    200,
                    observation
                        .service_identity()
                        .unwrap_or_else(|| serde_json::json!({})),
                ))
            } else {
                Some(json_resp(
                    503,
                    serde_json::json!({ "state": observation.service_state().as_str() }),
                ))
            }
        }
        ("GET", "/__auto/health/snapshot") => {
            if !peer_is_loopback(peer) {
                return Some(json_resp(
                    403,
                    serde_json::json!({ "error": "loopback only" }),
                ));
            }
            Some(json_resp(
                200,
                serde_json::json!({
                    "state": observation.service_state().as_str(),
                    "identity": observation.service_identity(),
                    "counters": observation.counters().snapshot(),
                }),
            ))
        }
        ("POST", "/__auto/shutdown") => {
            if !peer_is_loopback(peer) {
                return Some(json_resp(
                    403,
                    serde_json::json!({ "error": "loopback only" }),
                ));
            }
            let sent = service
                .map(|runtime| runtime.request_shutdown())
                .unwrap_or_else(|| {
                    SERVICE_SHUTDOWN_TX
                        .lock()
                        .ok()
                        .and_then(|slot| slot.as_ref().map(|tx| tx.send(true).is_ok()))
                        .unwrap_or(false)
                });
            Some(json_resp(200, serde_json::json!({ "shutdown": sent })))
        }
        _ => None,
    }
}

pub(crate) fn next_server_generation() -> u64 {
    SERVER_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
}

pub(crate) fn set_server_drain_cutoff(server_gen: u64, cutoff: std::time::Instant) {
    if let Ok(mut m) = SERVER_DRAIN_CUTOFFS.lock() {
        m.insert(server_gen, cutoff);
    }
}

pub(crate) fn clear_server_drain_cutoff(server_gen: u64) {
    if let Ok(mut m) = SERVER_DRAIN_CUTOFFS.lock() {
        m.remove(&server_gen);
    }
}

pub(crate) fn encode_ws_text_frame(text: &str) -> Vec<u8> {
    let payload = text.as_bytes();
    let len = payload.len();
    let mut frame = Vec::new();
    frame.push(0x81);
    if len <= 125 {
        frame.push(len as u8);
    } else if len <= 65535 {
        frame.push(126);
        frame.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame.push(127);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }
    frame.extend_from_slice(payload);
    frame
}

/// PLAN-983 B-AVSERVICE：AV 真服务执行臂的 serve 入口。
pub async fn serve_av(
    engine: crate::av_service::AvServiceEngine,
    addr: &str,
    cfg: super::http_transport::TransportConfig,
    shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> crate::AutoResult<()> {
    serve_with_engine(ServiceEngine::Av(Box::new(engine)), addr, cfg, shutdown_rx).await
}

/// PLAN-983（2026-11-18 文本入口切片）：AV 文本入口生产栈的 serve 入口。
pub async fn serve_av_text(
    engine: crate::av_text_service::AvTextServiceEngine,
    addr: &str,
    cfg: super::http_transport::TransportConfig,
    shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> crate::AutoResult<()> {
    serve_with_engine(
        ServiceEngine::AvText(Box::new(engine)),
        addr,
        cfg,
        shutdown_rx,
    )
    .await
}

pub fn bind_control_plane_shutdown(tx: tokio::sync::watch::Sender<bool>) {
    register_service_shutdown_tx(tx);
}

async fn serve_with_engine(
    engine: ServiceEngine,
    addr: &str,
    cfg: super::http_transport::TransportConfig,
    shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> crate::AutoResult<()> {
    crate::http_service_config::with_service_policy(
        cfg.service.is_some(),
        serve_with_inner(engine, addr, cfg, shutdown_rx),
    )
    .await
}

pub(crate) enum ServiceEngine {
    Av(Box<crate::av_service::AvServiceEngine>),
    AvText(Box<crate::av_text_service::AvTextServiceEngine>),
}

async fn serve_with_inner(
    mut engine: ServiceEngine,
    addr: &str,
    cfg: super::http_transport::TransportConfig,
    shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> crate::AutoResult<()> {
    crate::http_upload_service::install_upload_executor_service();
    let routes: Vec<HttpRoute> = match &engine {
        ServiceEngine::Av(av) => av.routes().to_vec(),
        ServiceEngine::AvText(av) => av.routes().to_vec(),
    };
    let (req_tx, mut req_rx) = tokio::sync::mpsc::channel::<(
        ApiRequest,
        tokio::sync::oneshot::Sender<ApiReply>,
        u64,
    )>(cfg.queue_capacity);

    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<Result<String, String>>();
    let net_addr = addr.to_string();
    let net_cfg = cfg.clone();
    let (network_stop, net_shutdown) = tokio::sync::watch::channel(*shutdown_rx.borrow());
    let mut external_shutdown = shutdown_rx.clone();
    let relay_stop = network_stop.clone();
    let net_metadata = current_program_metadata();
    let spawned = std::thread::Builder::new()
        .name("auto-http-net".to_string())
        .stack_size(4 * 1024 * 1024)
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("net runtime: {e}")));
                    return;
                }
            };
            rt.block_on(async move {
                let relay = tokio::spawn(async move {
                    wait_for_service_shutdown(&mut external_shutdown).await;
                    let _ = relay_stop.send(true);
                });
                super::http_transport::serve_network(
                    net_addr,
                    net_cfg,
                    req_tx,
                    net_shutdown,
                    ready_tx,
                    net_metadata,
                )
                .await;
                relay.abort();
                let _ = relay.await;
            });
        });
    let network_thread = match spawned {
        Ok(thread) => thread,
        Err(error) => {
            eprintln!("[HTTP] failed to spawn the auto-http-net thread: {error}");
            record_serve_fatal(format!("failed to spawn the auto-http-net thread: {error}"));
            if let Some(service) = &cfg.service {
                let service = service.clone();
                tokio::task::spawn_blocking(move || {
                    let result = service.observation.finish_log_sink_blocking();
                    service.observation.set_service_state(
                        crate::http_service_observability::ServiceState::Stopped,
                    );
                    service.finish_cleanup(result.clone());
                    result
                })
                .await
                .map_err(|error| crate::error::AutoError::Msg(error.to_string()))?
                .map_err(crate::error::AutoError::Msg)?;
            }
            return Err(format!("failed to spawn HTTP network thread: {error}").into());
        }
    };
    let mut network_session =
        NetworkSession::new(network_thread, network_stop, cfg.service.clone());
    let bound_address = match ready_rx.await {
        Ok(Ok(bound)) => {
            if let Ok(mut slot) = SERVE_BOUND_ADDR.lock() {
                *slot = Some(bound.clone());
            }
            if let Some(svc) = &cfg.service {
                let c = &svc.config;
                svc.observation.set_service_identity(
                    &bound,
                    c.profile.as_str(),
                    c.effective_config_hash(),
                );
                svc.observation.set_service_state(if *shutdown_rx.borrow() {
                    crate::http_service_observability::ServiceState::Draining
                } else {
                    crate::http_service_observability::ServiceState::Ready
                });
            }
            bound
        }
        Ok(Err(e)) => {
            eprintln!("[HTTP] Async server bind failed on {}: {}", addr, e);
            record_serve_fatal(format!("bind failed on {addr}: {e}"));
            network_session.join().await?;
            return Err(format!("bind failed on {addr}: {e}").into());
        }
        Err(_) => {
            eprintln!("[HTTP] net thread died before binding");
            record_serve_fatal("net thread died before binding");
            network_session.join().await?;
            return Err("net thread died before binding".into());
        }
    };
    eprintln!(
        "[HTTP] Axum/Hyper transport listening on {} ({} route(s), AV owner thread)",
        bound_address,
        routes.len()
    );

    let mut shutdown_rx = shutdown_rx;
    let mut drain_deadline =
        (*shutdown_rx.borrow()).then(|| tokio::time::Instant::now() + cfg.shutdown_drain);
    loop {
        if drain_deadline.is_some_and(|deadline| tokio::time::Instant::now() >= deadline) {
            break;
        }
        if let Some(deadline) = drain_deadline {
            tokio::select! {
                req = req_rx.recv() => match req {
                    Some((api_req, reply_tx, scope_id)) => {
                        dispatch_owner_request_engine(&mut engine, &routes, api_req, reply_tx, scope_id);
                    }
                    None => break,
                },
                _ = tokio::time::sleep_until(deadline) => break,
            }
        } else {
            tokio::select! {
                req = req_rx.recv() => match req {
                    Some((api_req, reply_tx, scope_id)) => {
                        dispatch_owner_request_engine(&mut engine, &routes, api_req, reply_tx, scope_id);
                    }
                    None => break,
                },
                _ = wait_for_service_shutdown(&mut shutdown_rx) => {
                    let _ = network_session.stop.send(true);
                    drain_deadline = Some(tokio::time::Instant::now() + cfg.shutdown_drain);
                    if let Some(service) = &cfg.service {
                        service.observation.set_service_state(
                            crate::http_service_observability::ServiceState::Draining,
                        );
                    }
                }
            }
        }
    }
    drop(req_rx);
    let _ = network_session.stop.send(true);
    network_session.join().await?;
    if let Some(service) = &cfg.service {
        service
            .observation
            .set_service_state(crate::http_service_observability::ServiceState::Stopped);
    }
    Ok(())
}

#[path = "http_server/server_dispatch.rs"]
mod server_dispatch;
pub use server_dispatch::*;
#[path = "http_server/server_model.rs"]
mod server_model;
pub use server_model::*;
#[path = "http_server/server_route.rs"]
mod server_route;
pub use server_route::*;
#[path = "http_server/server_scope.rs"]
mod server_scope;
pub use server_scope::*;

#[cfg(test)]
mod plan326_tests {
    use super::json_escape_string;

    #[test]
    fn json_escape_basic() {
        assert_eq!(json_escape_string("hello"), r#""hello""#);
    }
    #[test]
    fn json_escape_quotes_and_backslash() {
        assert_eq!(json_escape_string(r#"a"b\c"#), r#""a\"b\\c""#);
    }

    #[test]
    fn json_escape_control_chars() {
        assert_eq!(json_escape_string("a\nb\tc"), r#""a\nb\tc""#);
    }

    #[test]
    fn json_escape_unicode_control() {
        assert_eq!(json_escape_string("\u{0001}"), r#""\u0001""#);
    }
}

#[cfg(test)]
mod plan093_catch_all_tests {
    use super::{match_route, HttpRoute};

    fn routes() -> Vec<HttpRoute> {
        vec![
            HttpRoute {
                method: "GET".into(),
                path: "/api/files/:workspace_id/*path".into(),
                fn_name: "workspace_file".into(),
            },
            HttpRoute {
                method: "GET".into(),
                path: "/api/chats/session/:id".into(),
                fn_name: "chat_get".into(),
            },
        ]
    }

    #[test]
    fn catch_all_consumes_remaining_segments() {
        let m = match_route(
            &routes(),
            "GET",
            "/api/files/default/targets/probe-a/pac.at",
        )
        .expect("multi-segment catch-all must match");
        assert_eq!(m.fn_name, "workspace_file");
        let ws = m
            .path_params
            .iter()
            .find(|(k, _)| k == "workspace_id")
            .unwrap();
        assert_eq!(ws.1, "default");
        let rest = m.path_params.iter().find(|(k, _)| k == "path").unwrap();
        assert_eq!(rest.1, "targets/probe-a/pac.at");
    }

    #[test]
    fn catch_all_still_requires_prefix() {
        assert!(match_route(&routes(), "GET", "/api/files").is_none());
    }

    #[test]
    fn catch_all_single_segment_remainder() {
        let m = match_route(&routes(), "GET", "/api/files/default/notes.md")
            .expect("single-segment remainder must match");
        let rest = m.path_params.iter().find(|(k, _)| k == "path").unwrap();
        assert_eq!(rest.1, "notes.md");
    }

    #[test]
    fn non_catch_all_still_strict_length() {
        assert!(match_route(&routes(), "GET", "/api/chats/session/a/b").is_none());
        let m = match_route(&routes(), "GET", "/api/chats/session/abc")
            .expect("exact-length param route must match");
        assert_eq!(m.fn_name, "chat_get");
    }

    #[test]
    fn catch_all_decodes_percent_encoded_remainder() {
        let m = match_route(&routes(), "GET", "/api/files/default/wiki/Hello%20World.ad")
            .expect("encoded remainder must match");
        let rest = m.path_params.iter().find(|(k, _)| k == "path").unwrap();
        assert_eq!(rest.1, "wiki/Hello World.ad");
    }
}
