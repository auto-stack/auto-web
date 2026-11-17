//! PLAN-983 B-PORT：后端中立、受检的 Web 宿主端口。
//!
//! 冻结的公共组合面合同（PLAN-983 §5 983/PORT）：嵌入方只用中立词汇
//! （路由声明、监听请求、协作停止、shutdown）与本端口交谈；旧 AutoVM
//! 引擎是端口后面的**内部**适配器（[`WebHostedService`] 的 legacy 臂），
//! 不是本 crate 公共签名里的参数或返回类型。owner 线程模型、协作取消、
//! File/Stream 所有权与 shutdown 语义由端口持有并原样保留（PORT 是
//! 类型面中立化 + 端口级受检准入，不是行为迁移——内部执行面迁移属
//! B/AVSERVICE 批次）。
//!
//! 端口级受检项（命名、稳定）：
//! - [`WebPortError::ControlPlaneConflict`]：业务路由占用 `/__auto/*`
//!   控制面 = 装配诊断（拒绝，不静默遮蔽控制面）；
//! - [`WebPortError::OwnerAlreadyConsumed`]：owner 被消费后再次驱动；
//! - [`WebPortError::EmptyAddress`]：空监听地址。
//!
//! 错误 handle / 取消 / late 完成不跨请求写入的运行时拒绝面沿既有
//! transport/scope/upload 机制（由既有用例覆盖），端口不复制第二套。

use crate::{error::AutoError, AutoResult};
use std::sync::{atomic::AtomicBool, Arc};

/// 一条业务路由声明（方法/路径/handler 名）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebRouteDecl {
    pub method: String,
    pub path: String,
    pub fn_name: String,
}

impl WebRouteDecl {
    pub fn new(method: &str, path: &str, fn_name: &str) -> Self {
        Self {
            method: method.to_string(),
            path: path.to_string(),
            fn_name: fn_name.to_string(),
        }
    }
}

/// 阻塞监听的监听器族（中立名；legacy 适配器将其映射到既有实现）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebListenKind {
    /// 同步 server-handle 运行时（`http_server_handle`）。
    ServerHandle,
    /// legacy stdnet 监听器（`server_legacy`）。
    LegacyStdnet,
}

impl From<crate::vm::host_capabilities::http_service::BlockingListenerKind> for WebListenKind {
    fn from(kind: crate::vm::host_capabilities::http_service::BlockingListenerKind) -> Self {
        match kind {
            crate::vm::host_capabilities::http_service::BlockingListenerKind::ServerHandle => {
                WebListenKind::ServerHandle
            }
            crate::vm::host_capabilities::http_service::BlockingListenerKind::LegacyStdnet => {
                WebListenKind::LegacyStdnet
            }
        }
    }
}

/// 保留控制面前缀：业务路由占用它是端口级装配诊断。
pub const CONTROL_PLANE_PREFIX: &str = "/__auto/";

/// 受检端口的命名准入错误。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebPortError {
    /// 业务路由与保留控制面冲突（携带冲突路径）。
    ControlPlaneConflict(Vec<String>),
    /// 服务 owner 已被消费（一次性驱动纪律）。
    OwnerAlreadyConsumed,
    /// 监听地址为空。
    EmptyAddress,
}

impl WebPortError {
    pub fn message(&self) -> String {
        match self {
            // 与端口前 serve_activated 的拒绝文本逐字一致（行为保持）。
            WebPortError::ControlPlaneConflict(paths) => format!(
                "http service: business routes conflict with the reserved control plane: {:?}",
                paths
            ),
            WebPortError::OwnerAlreadyConsumed => format!(
                "http service: owner already consumed (one activation per hosted service) [{}]",
                self.code()
            ),
            WebPortError::EmptyAddress => {
                format!(
                    "http service: listen address must not be empty [{}]",
                    self.code()
                )
            }
        }
    }
    pub fn code(&self) -> &'static str {
        match self {
            WebPortError::ControlPlaneConflict(_) => "web.port/control-plane-conflict",
            WebPortError::OwnerAlreadyConsumed => "web.port/owner-consumed",
            WebPortError::EmptyAddress => "web.port/empty-address",
        }
    }
}

impl std::fmt::Display for WebPortError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl From<WebPortError> for AutoError {
    fn from(e: WebPortError) -> Self {
        AutoError::Msg(format!("[{}] {}", e.code(), e.message()))
    }
}

/// 一次受检的中立监听请求。
#[derive(Clone, Debug)]
pub struct WebListenRequest {
    pub address: String,
    pub kind: WebListenKind,
    /// 有界嵌入探针用的协作停止标志（非慢体取消、非优雅排水保证）。
    pub stop: Option<Arc<AtomicBool>>,
}

impl WebListenRequest {
    pub fn new(address: impl Into<String>, kind: WebListenKind) -> Self {
        Self {
            address: address.into(),
            kind,
            stop: None,
        }
    }

    pub fn with_stop(mut self, stop: Arc<AtomicBool>) -> Self {
        self.stop = Some(stop);
        self
    }
}

/// 端口后面的执行引擎。legacy 臂持有借用 VM 与程序元数据；
/// B/AVSERVICE 批次在此枚举增加 ACE 适配器臂，公共面不变。
enum HostEngine {
    #[allow(dead_code)] // PORT 冻结面：metadata 由 legacy 臂持有；AVSERVICE 前仅监听道读取
    Legacy {
        vm: std::rc::Rc<crate::vm::engine::AutoVM>,
        metadata: Arc<crate::vm::host_capabilities::http_service::messages::HttpProgramMetadata>,
    },
}

/// 一个已激活、受检的中立 Web 服务 owner。
///
/// 构造目前仅由本 crate 的 legacy 语言适配器完成（`pub(crate)`）；
/// `serve_owned`/`listen_blocking` 按值/按借用消费本类型，编译期即
/// 保证一次驱动；运行期再核一次（消费后拒绝）。
pub struct WebHostedService {
    routes: Vec<WebRouteDecl>,
    engine: Option<HostEngine>,
}

impl WebHostedService {
    /// 从 legacy 语言部件构造（crate 内适配器专用）。
    pub(crate) fn from_legacy_parts(
        vm: std::rc::Rc<crate::vm::engine::AutoVM>,
        metadata: Arc<crate::vm::host_capabilities::http_service::messages::HttpProgramMetadata>,
    ) -> Self {
        let routes = metadata
            .routes
            .iter()
            .map(|r| WebRouteDecl::new(&r.method, &r.path, &r.fn_name))
            .collect();
        Self {
            routes,
            engine: Some(HostEngine::Legacy { vm, metadata }),
        }
    }

    /// 业务路由声明（中立视图）。
    pub fn routes(&self) -> &[WebRouteDecl] {
        &self.routes
    }

    /// 端口级受检准入：地址非空 + 业务路由不占用保留控制面。
    pub fn check_listen(&self, request: &WebListenRequest) -> Result<(), WebPortError> {
        WebHostedService::admit(&self.routes, request)
    }

    /// 纯路由集的静态受检准入（借用形态调用方无需构造整个服务）。
    pub fn admit(routes: &[WebRouteDecl], request: &WebListenRequest) -> Result<(), WebPortError> {
        if request.address.trim().is_empty() {
            return Err(WebPortError::EmptyAddress);
        }
        let conflicts: Vec<String> = routes
            .iter()
            .map(|r| r.path.as_str())
            .filter(|p| p.starts_with(CONTROL_PLANE_PREFIX))
            .map(str::to_string)
            .collect();
        if !conflicts.is_empty() {
            return Err(WebPortError::ControlPlaneConflict(conflicts));
        }
        Ok(())
    }

    /// 按借用驱动一次阻塞监听（owner 线程模型不变；实现族由
    /// [`WebListenKind`] 选择）。消费纪律：每个 service 只允许一个
    /// 并发驱动——owner 被消费后在运行期被命名拒绝。
    pub fn listen_blocking(&self, request: WebListenRequest) -> AutoResult<()> {
        self.check_listen(&request)?;
        if self.engine.is_none() {
            return Err(WebPortError::OwnerAlreadyConsumed.into());
        }
        let stop = request.stop.as_deref();
        match request.kind {
            WebListenKind::ServerHandle => {
                crate::http_server::server_blocking::serve_server_handle(
                    self,
                    &request.address,
                    stop,
                )
            }
            WebListenKind::LegacyStdnet => {
                let Some((vm, metadata)) = self.legacy_parts() else {
                    return Err(WebPortError::OwnerAlreadyConsumed.into());
                };
                crate::http_server::server_legacy::serve_legacy_stdnet(
                    &vm,
                    &request.address,
                    metadata,
                    stop,
                )
                .map_err(|e| AutoError::Msg(format!("{e:?}")))
            }
        }
    }

    /// Legacy 臂的借用视图（crate 内适配器专用；Rc/Arc 克隆）。
    pub(crate) fn legacy_parts(
        &self,
    ) -> Option<(
        std::rc::Rc<crate::vm::engine::AutoVM>,
        Arc<crate::vm::host_capabilities::http_service::messages::HttpProgramMetadata>,
    )> {
        match self.engine.as_ref() {
            Some(HostEngine::Legacy { vm, metadata }) => Some((vm.clone(), metadata.clone())),
            None => None,
        }
    }

    /// 按值消费 owner（异步显式装配道；`serve_owned` 入口使用）。
    pub(crate) fn into_legacy_parts(
        &mut self,
    ) -> Option<(
        std::rc::Rc<crate::vm::engine::AutoVM>,
        Arc<crate::vm::host_capabilities::http_service::messages::HttpProgramMetadata>,
    )> {
        match self.engine.take() {
            Some(HostEngine::Legacy { vm, metadata }) => Some((vm, metadata)),
            None => None,
        }
    }

    /// owner 是否仍可驱动（未被消费）。
    pub fn is_live(&self) -> bool {
        self.engine.is_some()
    }
}

#[cfg(test)]
mod port_tests {
    use super::*;

    fn legacy_service(routes: &[(&str, &str, &str)]) -> WebHostedService {
        use crate::vm::host_capabilities::http_service::messages::HttpProgramMetadata;
        let vm = std::rc::Rc::new(crate::vm::engine::AutoVM::new_without_host_snapshot(
            crate::vm::virt_memory::VirtualFlash::new(0),
            8192,
        ));
        let mut metadata = HttpProgramMetadata::default();
        metadata.routes = routes
            .iter()
            .map(
                |(m, p, f)| crate::vm::host_capabilities::http_service::messages::HttpRoute {
                    method: m.to_string(),
                    path: p.to_string(),
                    fn_name: f.to_string(),
                },
            )
            .collect();
        WebHostedService::from_legacy_parts(vm, Arc::new(metadata))
    }

    #[test]
    fn port_rejects_business_routes_on_the_control_plane() {
        let service =
            legacy_service(&[("GET", "/value", "value"), ("POST", "/__auto/evil", "evil")]);
        let err = service
            .check_listen(&WebListenRequest::new(
                "127.0.0.1:0",
                WebListenKind::ServerHandle,
            ))
            .unwrap_err();
        assert_eq!(
            err,
            WebPortError::ControlPlaneConflict(vec!["/__auto/evil".to_string()])
        );
        assert_eq!(err.code(), "web.port/control-plane-conflict");
    }

    #[test]
    fn port_rejects_empty_address_and_clean_routes_pass() {
        let service = legacy_service(&[("GET", "/value", "value")]);
        assert_eq!(
            service
                .check_listen(&WebListenRequest::new("  ", WebListenKind::ServerHandle))
                .unwrap_err(),
            WebPortError::EmptyAddress
        );
        assert!(service
            .check_listen(&WebListenRequest::new(
                "127.0.0.1:8080",
                WebListenKind::ServerHandle
            ))
            .is_ok());
    }

    #[test]
    fn port_owner_is_single_consumption() {
        let mut service = legacy_service(&[("GET", "/value", "value")]);
        assert!(service.is_live());
        assert!(service.into_legacy_parts().is_some());
        assert!(!service.is_live());
        // 消费后再驱动：命名拒绝（不再触达任何引擎面）。
        let err = service
            .listen_blocking(WebListenRequest::new(
                "127.0.0.1:0",
                WebListenKind::ServerHandle,
            ))
            .unwrap_err();
        assert!(err.to_string().contains("web.port/owner-consumed"));
        assert!(service.into_legacy_parts().is_none());
    }

    #[test]
    fn neutral_route_view_matches_declarations() {
        let service = legacy_service(&[
            ("GET", "/value", "value"),
            ("POST", "/counter/add", "counter_add"),
        ]);
        assert_eq!(
            service.routes(),
            &[
                WebRouteDecl::new("GET", "/value", "value"),
                WebRouteDecl::new("POST", "/counter/add", "counter_add"),
            ]
        );
    }
}
