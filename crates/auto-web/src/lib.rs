//! HTTP domain runtime; explicitly composed with the language SDK.
pub use auto_web_contract as contract;
extern crate self as auto_web;
pub use auto_lang_core::{error, AutoResult};
pub mod api {
    pub use crate::api_targets::{AxumGenerator, Target, TypeScriptGenerator};
    pub use auto_lang_core::api::*;
    pub mod targets {
        pub use crate::api_targets::{AxumGenerator, Target, TypeScriptGenerator};
        pub use auto_lang_core::api::targets::*;
    }
}
pub mod api_gen;
mod api_targets;
pub mod delivery;
pub use api_gen::{backend_generation_is_fresh, generate_api};
pub use auto_generation_core::{shared_generation, sidecar, source_owner};
pub mod rust_workspace;

pub mod http_file_service;
pub mod http_server;
pub mod http_service_config;
pub mod http_service_observability;
pub mod http_transport;
pub mod http_upload_service;
pub mod vm {
    pub use auto_lang_core::vm::*;
    pub mod ffi {
        pub use crate::{http_server, http_transport};
        pub use auto_lang_core::vm::ffi::*;
    }
}
pub use auto_lang_core::vm::ffi::{
    async_http, axum_adapter, http_return_resource, http_server_file, http_stream, http_transfer,
    http_upload, stdlib,
};
pub use http_service_config::ServiceRuntime;
pub fn service_launch(
    config: std::sync::Arc<contract::HttpServiceConfig>,
) -> vm::host_capabilities::http_service::HttpServiceLaunch {
    vm::host_capabilities::http_service::HttpServiceLaunch::new(config)
}

mod host;
pub use host::{
    install_http_service_host_if_absent, listen_borrowed, serve_owned, WebHttpServiceHost,
};

/// PLAN-983 B-PORT：后端中立、受检的 Web 宿主端口（公共组合面唯一
/// 词汇；legacy AutoVM 是端口后的内部适配器臂）。
pub mod web_host_port;
pub use web_host_port::{
    WebHostedService, WebListenKind, WebListenRequest, WebPortError, WebRouteDecl,
    CONTROL_PLANE_PREFIX,
};

/// PLAN-983 B-PROOF（A2R 腿）：沿公开 generate_api 的 ACE A2R 发射道
/// （显式 `AUTO_WEB_A2R_ENGINE=ace` 选择；子集外具名拒绝，无静默回退）。
pub mod ace_a2r_lane;

/// PLAN-983 B-AVSERVICE：ACE AV 真服务执行器（文件通道形态；transport
/// 原样，AV 臂同步完成）。入口 `http_server::serve_av`。
pub mod av_service;

/// PLAN-983（2026-11-18 用户裁定切片）：AV **文本入口**生产栈——编译一次、
/// 每请求把查询串 + UTF‑8 体交给同一份 `fn main(query str, body str) int`
/// （`execute_entry_text`）。入口 `http_server::serve_av_text`。
pub mod av_text_service;

#[cfg(test)]
pub(crate) fn test_language_root() -> std::path::PathBuf {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let combined = manifest.join("../..");
    let root = if combined.join("crates/auto-lang-core/Cargo.toml").is_file() {
        combined
    } else {
        manifest.join("../../../auto-lang")
    };
    assert!(root.join("crates/auto-lang-core/Cargo.toml").is_file());
    root
}

/// PLAN-983 r25（2026-11-19，用户核查）：`examples/ui/<nnn>` 的唯一受跟踪
/// 位置是 **auto-ui**（PLAN-007 迁仓）——旧读法经 `test_language_root()`
/// 依赖语言仓主检出里的未跟踪副本，干净树/组树必红。解析序：
/// `AUTO_UI_ROOT`（四仓门注入）→ 组内 sibling `auto-ui` → 语言仓旧位
/// （主检出未跟踪副本，兼容既有本地形态）。解析后断言目标存在（具名）。
#[cfg(test)]
pub(crate) fn test_examples_ui_root() -> std::path::PathBuf {
    if let Some(root) = std::env::var_os("AUTO_UI_ROOT") {
        let examples = std::path::PathBuf::from(root).join("examples/ui");
        assert!(
            examples.is_dir(),
            "AUTO_UI_ROOT has no examples/ui: {}",
            examples.display()
        );
        return examples;
    }
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let sibling = manifest.join("../../../auto-ui/examples/ui");
    if sibling.is_dir() {
        return sibling;
    }
    let legacy = crate::test_language_root().join("examples/ui");
    assert!(
        legacy.is_dir(),
        "examples/ui not found under AUTO_UI_ROOT, the auto-ui sibling, or the language root"
    );
    legacy
}

#[cfg(all(test, feature = "test-http-e2e"))]
fn run(code: &str) -> auto_lang_core::AutoResult<String> {
    install_http_service_host_if_absent();
    auto_lang_core::run(code)
}
#[cfg(all(test, feature = "test-http-e2e"))]
fn run_with_capture_and_path(
    code: &str,
    path: &str,
) -> auto_lang_core::AutoResult<(String, String)> {
    install_http_service_host_if_absent();
    auto_lang_core::run_with_capture_and_path(code, path)
}
#[cfg(test)]
use auto_lang_core::block_on_autovm_local;
