//! PLAN-983 B-AVSERVICE：ACE AV 真服务执行器（文件通道形态）。
//!
//! 冻结形态（§5 983/AVSERVICE，B 切片）：既有 axum/hyper transport 原样；
//! handler 执行换到 ACE AV——每个 HTTP 请求把**原始请求字节**staged 到
//! scratch 请求文件，AV 程序（普通 Auto 前门编译）
//! `execute_program_platform` 一次运行读请求→路由→业务→DB→写**原始 HTTP 响应字节**
//! 到响应文件，宿主读回并编组为 `ApiReply::Full`。
//!
//! 为什么是文件通道（现值接口边界，具名）：**默认路由**的 handler 是零参
//! `fn main`——每请求 staged 文件 + `execute_program_platform`（grants 逐调用核、每调用
//! mint 新 ledger、强制关文件句柄；av-core av.rs/平台纪律）。
//! PLAN-982（组合入口，2026-11-18 用户裁定）：该边界**已补上**联合入口——
//! `#[api]` 路由的 fn 形参恰为单个借用 `str` 时走**文本路由**：请求体作为
//! 运行时文本实参交给 `execute_program_text_platform`（同一份驻留产物、授权
//! 前置、平台台账、arena 归零），响应仍从响应文件读回（协议不变）。
//!
//! 线程纪律：受检模块和 `Win32PlatformIo` 由同一 owner 持有
//! （!Send/Sync），驻留 owner 线程（serve future 所在线程），绝不跨线程。
//! 具名未支持面（B 切片边界，见计划/规范）：认证/权限/中间件链、上传/
//! 下载/stream/SSE 凭据消费、`~T` future、axum closure 路由——语言侧
//! 通道缺位，AV 臂按 501 具名拒绝，不静默回退 legacy。

use crate::vm::host_capabilities::http_service::messages::{
    ApiBody, ApiReply, ApiRequest, HttpRoute,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ace_av_core::function_code::FunctionCode;
use ace_av_core::program_snapshot::ProgramSnapshot;
use ace_av_core::{encode_abc, verify_abc_bytes, verify_mir};
use ace_core::hir::{BuiltinType, DefKind, TypeKind, TypeUse};
use ace_core::source::cst::SourceAnnotationKind;

/// PLAN-983 C0 CLI 切片：AV 服务收据——宿主/嵌入方在 serve 前克隆句柄，
/// 服务结束后核对 `av_dispatches` / `legacy_dispatches` /（983 r20）
/// `combined_entry_dispatches`（legacy 是结构常量 0：本臂不持有
/// `Rc<AutoVM>`；combined 计**文本路由**派发——证明请求体走了
/// `execute_program_text_platform` 而非文件通道暂存）。
#[derive(Debug, Default)]
pub struct AvServiceReceipt {
    av_dispatches: std::sync::atomic::AtomicU64,
    legacy_dispatches: std::sync::atomic::AtomicU64,
    combined_entry_dispatches: std::sync::atomic::AtomicU64,
}

impl AvServiceReceipt {
    /// 交到 AV 执行器的请求数（含执行失败；路由 miss 在派发前拒绝不计）。
    pub fn av_dispatches(&self) -> u64 {
        self.av_dispatches.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// legacy 派发数：文件通道臂无 legacy 路径，恒为 0。
    pub fn legacy_dispatches(&self) -> u64 {
        self.legacy_dispatches
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// 经 982 组合文本入口（`execute_program_text_platform`）执行的**文本
    /// 路由**派发数（983 r20）：请求体作为借用 `str` 实参进入，**不写
    /// `p983-req.txt`**（文件通道专属）。0 参路由（GET 等）仍走文件通道。
    pub fn combined_entry_dispatches(&self) -> u64 {
        self.combined_entry_dispatches
            .load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// AV 服务执行器（owner 线程驻留；!Send）。
pub struct AvServiceEngine {
    program: ProgramSnapshot,
    backend: ace_av_core::platform_io::Win32PlatformIo,
    limits: ace_av_core::av::ExecLimits,
    grants: Vec<String>,
    scratch: PathBuf,
    routes: Vec<HttpRoute>,
    receipt: std::sync::Arc<AvServiceReceipt>,
    /// PLAN-982（组合入口，用户裁定 2026-11-18）：**文本路由**——`#[api]` 的
    /// fn 形参恰为单个借用 `str` 时，该路由的请求体作为运行时文本实参交给
    /// [`ace_av_core::av::execute_program_text_platform`]（授权前置 + 平台台账）。
    /// 每个文本路由一个驻留模块，复用同一份受检源码。
    text_modules: Vec<(HttpRoute, ProgramSnapshot)>,
}

/// 进程全局中间件链是否为空（AV 臂具名边界检查；表在 legacy
/// codegen 注册，AV 服务不注册中间件）。
pub fn middleware_chain_is_empty() -> bool {
    crate::vm::ffi::stdlib::MIDDLEWARE_CHAIN
        .lock()
        .map(|chain| chain.is_empty())
        .unwrap_or(true)
}

/// Staged 文件名（scratch 目录内；每请求覆写）。
const REQUEST_FILE: &str = "p983-req.txt";
const RESPONSE_FILE: &str = "p983-resp.txt";

impl AvServiceEngine {
    /// 编译并驻留一个 AV 服务程序。`source` 中 `{scratch}` 占位符由本函数
    /// 注入 scratch 目录（程序以绝对路径 open 请求/响应文件；Win32 面路径
    /// 走 `file_open_w16`，scratch 由调用方保证 ASCII——同 A 腿约束）。
    pub fn new(source: &str, scratch_root: &Path) -> Result<Self, String> {
        Self::new_with_grants(
            source,
            scratch_root,
            vec!["platform.file".to_string(), "platform.mem".to_string()],
        )
    }

    /// PLAN-983 C0-A：显式授权面——嵌入方按真实业务源声明 grants
    /// （如读取生产 env 配置需要 `platform.env`）。授权在每次运行前由
    /// `execute_program_platform` 重新核对，结构字符不携带权限。
    pub fn new_with_grants(
        source: &str,
        scratch_root: &Path,
        grants: Vec<String>,
    ) -> Result<Self, String> {
        let scratch = scratch_root.join("av-service");
        std::fs::create_dir_all(&scratch).map_err(|e| format!("av service scratch dir: {e}"))?;
        let scratch_text = scratch
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/");
        if !scratch_text.is_ascii() {
            return Err(
                "av service: scratch path must be ASCII in the B-slice (w16 staging constraint)"
                    .into(),
            );
        }
        let prepared = source.replace("{scratch}", &scratch_text);
        let snapshot = ace_av_core::contract::fnv1a64(prepared.as_bytes());
        let caps = vec![ace_core::source::AUTO_SOURCE_ADMISSION_CAP.into()];
        let (compiled, metadata) =
            ace_core::source::adapter::compile_language_source_with_metadata(
                &prepared,
                "service.at",
                &caps,
                |_, _, _| Ok(()),
            )
            .map_err(|ds| format!("av service compile: {ds:?}"))?;
        let mut routes = Vec::new();
        let mut text_modules = Vec::new();
        for annotation in metadata.annotations {
            if !annotation.av_visible {
                continue;
            }
            let SourceAnnotationKind::Api { method, path } = annotation.kind else {
                continue;
            };
            let route = HttpRoute {
                method,
                path,
                fn_name: annotation.declaration,
            };
            let entry = format!("d_{}", route.fn_name);
            if is_text_entry(&compiled.checked, &entry)? {
                let mut checked = compiled.checked.clone();
                checked.require_capability("ac.runtime.text.v1");
                let loaded = load_entry(&checked, &entry, snapshot)?;
                text_modules.push((route.clone(), loaded));
            }
            routes.push(route);
        }
        if routes.is_empty() {
            return Err("av service: no #[api] endpoints found in source".into());
        }
        let program = load_entry(&compiled.checked, "d_main", snapshot)?;
        Ok(Self {
            program,
            backend: ace_av_core::platform_io::Win32PlatformIo::default(),
            limits: Self::service_limits(),
            grants,
            scratch,
            routes,
            receipt: std::sync::Arc::new(AvServiceReceipt::default()),
            text_modules,
        })
    }

    /// 服务自身的路由声明（宿主侧 404/405 与 legacy 预处理同形）。
    pub fn routes(&self) -> &[HttpRoute] {
        &self.routes
    }

    /// 共享收据：需在引擎被 serve 消费前克隆（服务结束核对派发计数）。
    pub fn receipt(&self) -> std::sync::Arc<AvServiceReceipt> {
        std::sync::Arc::clone(&self.receipt)
    }

    /// 单请求执行预算（B 切片冻结值：handler 为纯计算+文件 IO；实测
    /// member-delivery 语义请求 ≪1M 步）。
    fn service_limits() -> ace_av_core::av::ExecLimits {
        let mut limits = ace_av_core::av::ExecLimits::default();
        limits.wall = std::time::Duration::from_secs(10);
        limits
    }

    /// 派发一个已路由匹配的请求：stage → run → 读回。文本路由（fn 收单个
    /// 借用 `str`）走**组合入口**：请求体 ⇒ `str` 实参 + 显式授权 + 平台台账
    ///（[`ace_av_core::av::execute_program_text_platform`]，982 通用入口）。
    pub(crate) fn dispatch(&mut self, request: &ApiRequest) -> ApiReply {
        self.receipt
            .av_dispatches
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // 文本路由匹配先取**下标**（避免跨方法持有 `&self` 借用）。
        let path_only = request.path.split('?').next().unwrap_or("");
        let text_idx = self
            .text_modules
            .iter()
            .position(|(route, _)| route.method == request.method && route.path == path_only);
        if let Some(idx) = text_idx {
            return self.dispatch_text(idx, request);
        }
        if let Err(message) = self.stage_request(request) {
            return self.failure_reply(500, &message);
        }
        // 每次运行前清响应文件（读回时以文件存在+非空为完成证据）。
        let _ = std::fs::remove_file(self.scratch.join(RESPONSE_FILE));
        let cancel = ace_av_core::av::CancelFlag::new(false);
        let outcome = ace_av_core::av::execute_program_platform(
            &self.program,
            &self.limits,
            &cancel,
            &self.grants,
            None,
            &mut self.backend,
        );
        match outcome {
            Ok((ace_av_core::contract::ExecOutcome::Success { value, .. }, _trace, _summary)) => {
                match self.read_response() {
                    Ok(reply) => reply,
                    Err(message) => self.failure_reply(500, &message),
                }
                // `value`：程序约定 main 返回 0（非 0 记入诊断回复）。
                .with_program_exit(value)
            }
            Ok((other, _trace, _summary)) => {
                let message = format!("av service execution outcome: {other:?}");
                self.failure_reply(500, &message)
            }
            Err(stage) => {
                let message = format!("av service platform stage: {stage:?}");
                self.failure_reply(500, &message)
            }
        }
    }

    /// PLAN-982（组合入口）：一次调用收**借用 `str`**（请求体）+ **受检平台
    /// I/O**（授权前置）+ 响应（响应文件读回，同文件通道臂）。缺授权在执行前
    /// 具名拒绝；非法 UTF-8 体、执行失败都映射为具名 500。
    fn dispatch_text(&mut self, idx: usize, request: &ApiRequest) -> ApiReply {
        self.receipt
            .combined_entry_dispatches
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let _ = std::fs::remove_file(self.scratch.join(RESPONSE_FILE));
        let module = &self.text_modules[idx].1;
        let cancel = ace_av_core::av::CancelFlag::new(false);
        let outcome = ace_av_core::av::execute_program_text_platform(
            module,
            &self.limits,
            &cancel,
            &self.grants,
            &[&request.body],
            None,
            &mut self.backend,
        );
        match outcome {
            Ok((ace_av_core::contract::ExecOutcome::Success { value, .. }, _trace, _summary)) => {
                match self.read_response() {
                    Ok(reply) => reply.with_program_exit(value),
                    // 诊断质量：响应缺失时带上程序退出码（哪条早退支一目了然）。
                    Err(message) => {
                        let detail = format!("{message}; program exit: {value:?}");
                        self.failure_reply(500, &detail)
                    }
                }
            }
            Ok((other, _trace, _summary)) => {
                let message = format!("av text-route execution outcome: {other:?}");
                self.failure_reply(500, &message)
            }
            Err(stage) => {
                let message = format!("av text-route platform stage: {stage:?}");
                self.failure_reply(500, &message)
            }
        }
    }

    /// 把请求重 staged 成原始 HTTP 字节（A 腿解析器同形输入）。
    fn stage_request(&mut self, request: &ApiRequest) -> Result<(), String> {
        let mut staged = format!(
            "{} {} HTTP/1.1\r\nHost: av-service\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            request.method,
            request.path,
            request.body.len()
        )
        .into_bytes();
        staged.extend_from_slice(&request.body);
        std::fs::write(self.scratch.join(REQUEST_FILE), staged)
            .map_err(|e| format!("av service stage request: {e}"))
    }

    /// 读回响应文件（原始 HTTP 响应字节）→ ApiReply::Full。
    fn read_response(&self) -> Result<ApiReply, String> {
        let bytes = std::fs::read(self.scratch.join(RESPONSE_FILE))
            .map_err(|e| format!("av service response missing: {e}"))?;
        let text = String::from_utf8_lossy(&bytes);
        let (head, body) = text
            .split_once("\r\n\r\n")
            .ok_or_else(|| "av service response is not a framed HTTP reply".to_string())?;
        let status: u16 = head
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse().ok())
            .ok_or_else(|| format!("av service response status line: {head}"))?;
        let mut headers = Vec::new();
        for line in head.lines().skip(1) {
            if let Some((name, value)) = line.split_once(':') {
                headers.push((name.trim().to_string(), value.trim().to_string()));
            }
        }
        Ok(ApiReply::Full {
            status,
            headers,
            body: ApiBody::Text(body.as_bytes().to_vec()),
        })
    }

    fn failure_reply(&self, status: u16, message: &str) -> ApiReply {
        let detail = message.replace('"', "\\\"").replace('\n', " ");
        ApiReply::Full {
            status,
            headers: crate::http_server::cors_json_headers(""),
            body: ApiBody::Text(
                format!("{{\"error\":\"av service failure\",\"detail\":\"{detail}\"}}")
                    .into_bytes(),
            ),
        }
    }
}

/// 程序退出码非 0 → 覆盖为 500 诊断（程序自身的命名失败面）。
trait WithProgramExit {
    fn with_program_exit(self, value: ace_av_core::contract::Value) -> ApiReply;
}
impl WithProgramExit for ApiReply {
    fn with_program_exit(self, value: ace_av_core::contract::Value) -> ApiReply {
        match (self, value) {
            (
                ApiReply::Full {
                    status,
                    headers,
                    body: _,
                },
                ace_av_core::contract::Value::I32(code),
            ) if code != 0 => {
                let detail = format!("av service program exit: {code}");
                ApiReply::Full {
                    status: if status == 200 { 500 } else { status },
                    headers,
                    body: ApiBody::Text(
                        format!("{{\"error\":\"av service failure\",\"detail\":\"{detail}\"}}")
                            .into_bytes(),
                    ),
                }
            }
            (reply, _) => reply,
        }
    }
}

/// The route selects the combined text entry only for a checked, borrowed str
/// parameter. Other signatures keep the existing main/file channel.
fn is_text_entry(checked: &ace_core::verify::CheckedModule, entry: &str) -> Result<bool, String> {
    let module = &checked.bundle().modules[0];
    let def = module
        .defs
        .iter()
        .find(|def| def.id_text == entry)
        .ok_or_else(|| format!("av service: route entry {entry} is missing from checked source"))?;
    let DefKind::Function { ty, .. } = def.kind else {
        return Err(format!(
            "av service: route entry {entry} must be a source function"
        ));
    };
    let TypeKind::Function(signature) = &module.types[ty.0 as usize].kind else {
        return Err(format!(
            "av service: route entry {entry} has no checked signature"
        ));
    };
    Ok(match signature.params.as_slice() {
        [TypeUse::Builtin(BuiltinType::StrSlice)] => true,
        [TypeUse::Ref(ty)] => matches!(module.types[ty.0 as usize].kind, TypeKind::Str),
        _ => false,
    })
}

fn load_entry(
    checked: &ace_core::verify::CheckedModule,
    entry: &str,
    snapshot: u64,
) -> Result<ProgramSnapshot, String> {
    let mir = ace_lowering::lower_checked_auto_language(checked, entry, snapshot)
        .map_err(|error| format!("av service lower {entry}: {error:?}"))?;
    verify_mir(&mir).map_err(|error| format!("av service verify {entry}: {error:?}"))?;
    let mut code = Vec::new();
    for unit in ace_av::cache::split_units(&mir)? {
        let wire = encode_abc(&unit)
            .map_err(|error| format!("av service encode {entry}: {error:?}"))?
            .to_flat();
        let loaded = verify_abc_bytes(&wire, &unit.owner)
            .map_err(|error| format!("av service admit {entry}: {error}"))?;
        code.push(Arc::new(FunctionCode::admit_unit(loaded, snapshot)?));
    }
    ProgramSnapshot::link(code, entry, snapshot)
}
