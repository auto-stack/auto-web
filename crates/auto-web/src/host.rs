//! Explicit Web host composition for the language SDK (legacy AutoVM host retired in PLAN-1317).
use crate::web_host_port::{WebHostedService, WebListenRequest};
use crate::*;

#[derive(Default)]
pub struct WebHttpServiceHost;

/// Legacy VM `HttpServiceHost` registration is a retired no-op in PLAN-1317.
pub fn install_http_service_host_if_absent() -> bool {
    false
}

/// PLAN-983 B-PORT: neutral checked blocking listener entrypoint.
pub fn listen_borrowed(service: &WebHostedService, request: WebListenRequest) -> AutoResult<()> {
    service.listen_blocking(request)
}

/// Legacy AutoVM `serve_owned` is retired in PLAN-1317; use `http_server::serve_av` or `serve_av_text`.
pub async fn serve_owned(
    _service: WebHostedService,
    _address: &str,
    _config: http_transport::TransportConfig,
    _shutdown: tokio::sync::watch::Receiver<bool>,
) -> AutoResult<()> {
    Err("ace.web/vm-retired: legacy AutoVM HTTP server retired by PLAN-1317".into())
}
