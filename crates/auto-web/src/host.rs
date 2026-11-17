//! Explicit Web host composition for the language SDK.
//!
//! PLAN-983 B-PORT：本 crate 的公共组合面（[`listen_borrowed`] /
//! [`serve_owned`] / `http_server_handle::serve_server_handle`）只用
//! 中立受检端口类型（[`WebHostedService`]），不再暴露 `Rc<AutoVM>`/
//! 旧 native 签名；core 的 legacy `HttpServiceHost` trait 实现是桥接
//! 适配器，内部经同一端口准入面。
use crate::*;
use crate::web_host_port::{WebHostedService, WebListenKind, WebListenRequest};
use auto_lang_core::vm::host_capabilities::http_service::{
    self, BlockingListenerKind, HttpServiceFuture, HttpServiceHost, HttpVmOwner, VmHttpBridge,
};
use std::sync::Arc;

#[derive(Default)]
pub struct WebHttpServiceHost;
impl HttpServiceHost for WebHttpServiceHost {
    fn serve(&self, owner: HttpVmOwner) -> HttpServiceFuture {
        Box::pin(serve_activated(owner))
    }
    fn listen_blocking(
        &self,
        vm: &vm::engine::AutoVM,
        address: &str,
        metadata: Arc<http_service::messages::HttpProgramMetadata>,
        kind: BlockingListenerKind,
    ) -> AutoResult<()> {
        // 签名由 core 的 legacy trait 固定；实现先过中立端口的静态受检
        // 准入（控制面冲突/空地址），再走 legacy 借用监听臂。
        let routes: Vec<crate::web_host_port::WebRouteDecl> = metadata
            .routes
            .iter()
            .map(|r| crate::web_host_port::WebRouteDecl::new(&r.method, &r.path, &r.fn_name))
            .collect();
        WebHostedService::admit(
            &routes,
            &WebListenRequest::new(address, WebListenKind::from(kind)),
        )
        .map_err(crate::error::AutoError::from)?;
        listen_borrowed_legacy(vm, address, metadata, kind, None)
    }
}
pub fn install_http_service_host_if_absent() -> bool {
    http_service::install_process_http_service_host_if_absent(Arc::new(WebHttpServiceHost))
}

/// PLAN-983 B-PORT：中立受检端口的公共阻塞监听入口（按借用 owner；
/// owner 线程/取消/资源语义由端口持有并原样保留）。
pub fn listen_borrowed(service: &WebHostedService, request: WebListenRequest) -> AutoResult<()> {
    service.listen_blocking(request)
}

/// Legacy 桥（crate 内）：core trait 的借用 VM 面到既有监听实现的适配。
fn listen_borrowed_legacy(
    vm: &vm::engine::AutoVM,
    address: &str,
    metadata: Arc<http_service::messages::HttpProgramMetadata>,
    kind: BlockingListenerKind,
    stop: Option<&std::sync::atomic::AtomicBool>,
) -> AutoResult<()> {
    let result = match kind {
        BlockingListenerKind::ServerHandle => {
            http_server::server_blocking::serve_server_handle_legacy(vm, address, metadata, stop)
        }
        BlockingListenerKind::LegacyStdnet => {
            http_server::server_legacy::serve_legacy_stdnet(vm, address, metadata, stop)
        }
    };
    result.map_err(|e| error::AutoError::Msg(format!("{e:?}")))
}

/// Explicit embedding assembly with an owned stop receiver and transport
/// settings. The framework owns network/log completion; the engine stays
/// behind the neutral checked port (single consumption enforced).
pub async fn serve_owned(
    service: WebHostedService,
    address: &str,
    config: http_transport::TransportConfig,
    shutdown: tokio::sync::watch::Receiver<bool>,
) -> AutoResult<()> {
    let mut service = service;
    let Some((vm, metadata)) = service.into_legacy_parts() else {
        return Err(crate::web_host_port::WebPortError::OwnerAlreadyConsumed.into());
    };
    http_server::with_owner_metadata(
        metadata,
        http_server::serve_with(vm, address, config, shutdown),
    )
    .await
}
async fn serve_activated(owner: HttpVmOwner) -> AutoResult<()> {
    let (vm, metadata) = owner.into_local_parts();
    // PLAN-983 B-PORT：激活即建中立受检端口——控制面冲突等装配诊断
    // 由端口统一拒绝（与端口前同一拒绝语义/消息形态）；内部执行沿
    // 既有 legacy 面，owner 线程模型不变。
    let port = WebHostedService::from_legacy_parts(vm.clone(), metadata.clone());
    let routes: Vec<_> = port
        .routes()
        .iter()
        .map(|r| (r.method.clone(), r.path.clone(), r.fn_name.clone()))
        .collect();
    http_server::with_owner_metadata(metadata, async move {
        // PLAN-736 AC-01: 显式服务配置面（`auto serve`/run_file 服务装配）——
        // listen 取自解析后的 HttpServiceConfig（默认 loopback），不再读 env；
        // Compatibility input was already snapshotted at invocation entry;
        // activation never takes process-global deployment config.
        let configured = VmHttpBridge::launch(&vm)
            .map(|launch| {
                launch
                    .settings::<crate::http_service_config::HttpServiceConfig>()
                    .ok_or_else(|| {
                        crate::error::AutoError::Msg("unsupported HTTP launch settings type".into())
                    })
            })
            .transpose()?;
        if let Some(svc) = configured {
            // PLAN-736 T-05/AC-02：业务路由占用 /__auto/* 控制面 = 装配诊断
            // （非零退出；不静默遮蔽控制面）。PLAN-983 B-PORT：检查经中立
            // 端口 `check_listen`（配置臂地址非空，等价覆盖原判定）。
            port.check_listen(&WebListenRequest::new(
                format!("{}:{}", svc.listen_addr, svc.listen_port),
                WebListenKind::ServerHandle,
            ))
            .map_err(crate::error::AutoError::from)?;
            let addr = format!("{}:{}", svc.listen_addr, svc.listen_port);
            let runtime =
                std::sync::Arc::new(crate::http_service_config::ServiceRuntime::new(svc.clone()));
            // PLAN-736 AC-03/05: 预算与观测由服务配置驱动（env 不参与该面）。
            runtime
                .observation
                .install_log_sink(svc.observability.log_sink_capacity);
            runtime.observation.emit_event(serde_json::json!({
                "event": "startup",
                "profile": svc.profile.as_str(),
                "addr": addr,
                "config_hash": format!("{:016x}", svc.effective_config_hash()),
            }));
            eprintln!(
                "[HTTP] Auto-starting server with {} route(s) on {} (profile: {}, config_hash: {:016x})",
                routes.len(), addr, svc.profile.as_str(), svc.effective_config_hash()
            );
            let transport = crate::http_transport::TransportConfig::from_service_runtime(
                runtime.clone(),
            );
            crate::http_server::serve_async_with(vm, &addr, transport).await?;
            return Ok(());
        }
        let port = std::env::var("AUTO_HTTP_PORT").unwrap_or_else(|_| "8080".to_string());
        let addr = format!("0.0.0.0:{}", port);
        eprintln!(
            "[HTTP] Auto-starting server with {} route(s) on {}",
            routes.len(), addr
        );

        crate::http_server::serve_async(vm, &addr).await?;

        Ok(())
    })
    .await
}
