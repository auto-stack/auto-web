//! HTTP server dispatch for ACE AV engines and control-plane session coordination.
use super::*;

pub(super) fn register_service_shutdown_tx(tx: tokio::sync::watch::Sender<bool>) {
    if let Ok(mut slot) = SERVICE_SHUTDOWN_TX.lock() {
        *slot = Some(tx);
    }
}

pub(super) fn peer_is_loopback(peer: std::net::SocketAddr) -> bool {
    peer.ip().is_loopback()
}

pub(super) fn record_serve_fatal(msg: impl Into<String>) {
    if let Ok(mut slot) = SERVE_FATAL.lock() {
        *slot = Some(msg.into());
    }
}

pub(crate) async fn wait_for_service_shutdown(shutdown: &mut tokio::sync::watch::Receiver<bool>) {
    while !*shutdown.borrow_and_update() {
        if shutdown.changed().await.is_err() {
            break;
        }
    }
}

pub(super) struct NetworkSession {
    pub stop: tokio::sync::watch::Sender<bool>,
    joined: tokio::task::JoinHandle<crate::AutoResult<()>>,
}

impl NetworkSession {
    pub fn new(
        thread: std::thread::JoinHandle<()>,
        stop: tokio::sync::watch::Sender<bool>,
        runtime: Option<std::sync::Arc<crate::http_service_config::ServiceRuntime>>,
    ) -> Self {
        let joined = tokio::task::spawn_blocking(move || {
            let observation = runtime.as_ref().map(|runtime| runtime.observation.clone());
            let network = thread
                .join()
                .map_err(|_| crate::error::AutoError::Msg("HTTP network thread panicked".into()));
            if let Some(obs) = &observation {
                obs.set_service_state(crate::http_service_observability::ServiceState::Stopped);
            }
            let logging = observation
                .as_ref()
                .map(|obs| obs.finish_log_sink_blocking())
                .transpose()
                .map_err(crate::error::AutoError::Msg);
            let result = network.and(logging.map(|_| ()));
            if let Some(runtime) = runtime {
                runtime.finish_cleanup(
                    result
                        .as_ref()
                        .map(|_| ())
                        .map_err(|error| error.to_string()),
                );
            }
            if let Err(error) = &result {
                eprintln!("HTTP session cleanup failed: {error}");
            }
            result
        });
        Self { stop, joined }
    }

    pub async fn join(&mut self) -> crate::AutoResult<()> {
        (&mut self.joined).await.map_err(|error| {
            crate::error::AutoError::Msg(format!("HTTP session join failed: {error}"))
        })?
    }
}

impl Drop for NetworkSession {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

pub fn take_serve_fatal_error() -> Option<String> {
    SERVE_FATAL.lock().ok().and_then(|mut s| s.take())
}

pub fn serve_fatal_snapshot() -> Option<String> {
    SERVE_FATAL.lock().ok().and_then(|s| s.clone())
}

pub fn bound_addr_snapshot() -> Option<String> {
    SERVE_BOUND_ADDR.lock().ok().and_then(|s| s.clone())
}

pub fn reset_serve_state() {
    if let Ok(mut f) = SERVE_FATAL.lock() {
        *f = None;
    }
    if let Ok(mut b) = SERVE_BOUND_ADDR.lock() {
        *b = None;
    }
}

pub(super) fn dispatch_owner_request_engine(
    engine: &mut super::ServiceEngine,
    routes: &[HttpRoute],
    api_req: ApiRequest,
    reply_tx: tokio::sync::oneshot::Sender<ApiReply>,
    scope_id: u64,
) {
    match engine {
        super::ServiceEngine::Av(av) => {
            dispatch_owner_request_av(av, routes, api_req, reply_tx, scope_id)
        }
        super::ServiceEngine::AvText(av) => {
            dispatch_owner_request_av_text(av, routes, api_req, reply_tx, scope_id)
        }
    }
}

fn dispatch_owner_request_av(
    av: &mut crate::av_service::AvServiceEngine,
    routes: &[HttpRoute],
    api_req: ApiRequest,
    reply_tx: tokio::sync::oneshot::Sender<ApiReply>,
    _scope_id: u64,
) {
    let request_id = crate::http_server::server_route::gen_request_id();
    if !crate::av_service::middleware_chain_is_empty() {
        let _ = reply_tx.send(ApiReply::Full {
            status: 501,
            headers: cors_json_headers(&request_id),
            body: ApiBody::Text(
                br#"{"error":"middleware chain is not supported on the AV service engine (PLAN-983 B boundary)"}"#
                    .to_vec(),
            ),
        });
        return;
    }
    if api_req.raw_upload_body.is_some() {
        let _ = reply_tx.send(ApiReply::Full {
            status: 501,
            headers: cors_json_headers(&request_id),
            body: ApiBody::Text(
                br#"{"error":"upload routes are not supported on the AV service engine (PLAN-983 B boundary)"}"#
                    .to_vec(),
            ),
        });
        return;
    }
    if crate::http_server::server_route::match_route(routes, &api_req.method, &api_req.path)
        .is_none()
    {
        let mut headers = crate::http_server::cors_header_pairs();
        headers.push(("X-Request-Id".to_string(), request_id));
        let _ = reply_tx.send(ApiReply::Full {
            status: 404,
            headers,
            body: ApiBody::Text(Vec::new()),
        });
        return;
    }
    let reply = av.dispatch(&api_req);
    eprintln!(
        "[HTTP] {} {} [{}] → av-service (engine dispatch)",
        api_req.method, api_req.path, request_id
    );
    let _ = reply_tx.send(reply);
}

fn dispatch_owner_request_av_text(
    av: &mut crate::av_text_service::AvTextServiceEngine,
    routes: &[HttpRoute],
    api_req: ApiRequest,
    reply_tx: tokio::sync::oneshot::Sender<ApiReply>,
    _scope_id: u64,
) {
    let request_id = crate::http_server::server_route::gen_request_id();
    if !crate::av_service::middleware_chain_is_empty() {
        let _ = reply_tx.send(ApiReply::Full {
            status: 501,
            headers: cors_json_headers(&request_id),
            body: ApiBody::Text(
                br#"{"error":"middleware chain is not supported on the AV text service engine (PLAN-983 boundary)"}"#
                    .to_vec(),
            ),
        });
        return;
    }
    if api_req.raw_upload_body.is_some() {
        let _ = reply_tx.send(ApiReply::Full {
            status: 501,
            headers: cors_json_headers(&request_id),
            body: ApiBody::Text(
                br#"{"error":"upload routes are not supported on the AV text service engine (PLAN-983 boundary)"}"#
                    .to_vec(),
            ),
        });
        return;
    }
    if crate::http_server::server_route::match_route(routes, &api_req.method, &api_req.path)
        .is_none()
    {
        let mut headers = crate::http_server::cors_header_pairs();
        headers.push(("X-Request-Id".to_string(), request_id));
        let _ = reply_tx.send(ApiReply::Full {
            status: 404,
            headers,
            body: ApiBody::Text(Vec::new()),
        });
        return;
    }
    let reply = av.dispatch(&api_req);
    eprintln!(
        "[HTTP] {} {} [{}] → av-text-service (entry {}, engine dispatch)",
        api_req.method,
        api_req.path,
        request_id,
        av.entry()
    );
    let _ = reply_tx.send(reply);
}

#[allow(dead_code)]
pub struct PendingUpload {
    pub body: a2r_std::http::UploadBodyStream,
    pub headers: Vec<(String, String)>,
}

#[cfg(test)]
mod shutdown_tests {
    use super::wait_for_service_shutdown;

    #[test]
    fn session_cleanup_error_is_owned_and_join_does_not_block_reactor() {
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        executor.block_on(async {
            let service = std::sync::Arc::new(crate::http_service_config::ServiceRuntime::new(
                std::sync::Arc::new(
                    crate::http_service_config::resolve_service_config(
                        r#"{"profile":"development"}"#,
                        None,
                    )
                    .unwrap(),
                ),
            ));
            service.observation.install_log_sink(4);
            let (release, wait) = std::sync::mpsc::channel();
            let worker = std::thread::spawn(move || {
                wait.recv().unwrap();
                panic!("controlled network panic");
            });
            let (stop, _) = tokio::sync::watch::channel(false);
            let mut session = super::NetworkSession::new(worker, stop, Some(service.clone()));
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            release.send(()).unwrap();
            assert!(session
                .join()
                .await
                .unwrap_err()
                .to_string()
                .contains("network thread panicked"));
            assert!(service
                .wait_cleanup()
                .await
                .unwrap_err()
                .contains("network thread panicked"));
            assert_eq!(service.observation.log_threads_active(), 0);
        });
    }

    #[test]
    fn shutdown_wait_honors_initial_true_false_updates_and_sender_close() {
        futures::executor::block_on(async {
            let (_sender, mut receiver) = tokio::sync::watch::channel(true);
            wait_for_service_shutdown(&mut receiver).await;
            let (sender, mut receiver) = tokio::sync::watch::channel(false);
            let mut wait = Box::pin(wait_for_service_shutdown(&mut receiver));
            assert!(futures::poll!(wait.as_mut()).is_pending());
            sender.send(false).unwrap();
            assert!(futures::poll!(wait.as_mut()).is_pending());
            sender.send(true).unwrap();
            assert!(futures::poll!(wait.as_mut()).is_ready());
            let (sender, mut receiver) = tokio::sync::watch::channel(false);
            drop(sender);
            wait_for_service_shutdown(&mut receiver).await;
        });
    }
}
