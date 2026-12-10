//! PLAN-983（2026-11-18 用户裁定切片）：AV **文本入口**生产栈。
//!
//! 与 B-AVSERVICE 的**文件通道**形态并列：同样的 axum/hyper transport、同样
//! 的 owner 线程纪律；区别只在执行面——服务启动时按 `SourceProfile::Text`
//! + `ac.runtime.text.v1` **编译一次**（lower → MIR verify → ABC 往返准入），
//! 每请求把**查询串（百分号解码后）+ UTF‑8 请求体**作为运行时文本交给
//! `fn main(query str, body str) int`（`execute_entry_text`，982 受检文本入口）。
//!
//! 口径：
//! - **同一份已编译产物**服务全部请求（`compile_count` 恒为 1，指纹固定）；
//! - 文本只在本次执行的 arena 内借用（请求内借用），不跨请求驻留；
//! - handler 返回 `int`，响应体为其十进制文本；其余终态映射具名 4xx/5xx；
//! - 本切片**不接平台 I/O**：文本参数 + 平台 I/O 的组合调用仍归 982 共享入口
//!   缺口（具名未触发，见计划 §9 收据）；也不做完整 JSON 解析。
//!
//! `legacy_dispatches` 是该引擎的**结构常量 0**：文本臂不持有 `Rc<AutoVM>`，
//! 没有 legacy 派发路径（`ServiceEngine::legacy()` 对文本臂返回 `None`）。

use auto_host_runtime::host_runtime::http_service_messages::{
    ApiBody, ApiReply, ApiRequest, HttpRoute,
};
use ace_av_core::av::{execute_entry_text, CancelFlag, ExecLimits};
use ace_av_core::contract::{fnv1a64, ExecOutcome, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

/// 文本入口生产栈的共享收据（serve 期间由宿主/测试持有克隆）。
#[derive(Debug, Default)]
pub struct AvTextReceipt {
    compile_count: AtomicU64,
    av_dispatches: AtomicU64,
    legacy_dispatches: AtomicU64,
    artifact_fingerprint: OnceLock<String>,
}

impl AvTextReceipt {
    /// 服务生命周期内的编译次数（本切片恒为 1——请求只执行，不重编译）。
    pub fn compile_count(&self) -> u64 {
        self.compile_count.load(Ordering::SeqCst)
    }

    /// 交到 AV 文本入口的请求数（含入口内的受检拒绝；派发前闸门不计）。
    pub fn av_dispatches(&self) -> u64 {
        self.av_dispatches.load(Ordering::SeqCst)
    }

    /// legacy 派发数：文本臂没有 legacy 路径，恒为 0。
    pub fn legacy_dispatches(&self) -> u64 {
        self.legacy_dispatches.load(Ordering::SeqCst)
    }

    /// 已编译产物（ABC 字节）指纹；请求复用同一产物时保持不变。
    pub fn artifact_fingerprint(&self) -> Option<&str> {
        self.artifact_fingerprint.get().map(|s| s.as_str())
    }
}

/// AV 文本入口执行引擎（owner 线程驻留；`LoadedModule`/文本 arena 语义与
/// `Rc<AutoVM>` 同律不受跨线程约束——引擎本身不跨线程移动）。
pub struct AvTextServiceEngine {
    entry: String,
    loaded: ace_av_core::LoadedModule,
    limits: ExecLimits,
    routes: Vec<HttpRoute>,
    receipt: Arc<AvTextReceipt>,
}

impl AvTextServiceEngine {
    /// 编译**一次**并驻留：Text profile（`ac.runtime.text.v1`）→ 受检
    /// lowering → MIR 验证 → ABC 编码/解码/准入。之后每个请求只走
    /// [`ace_av_core::av::execute_entry_text`]。
    pub fn new(source: &str, entry: &str, routes: Vec<HttpRoute>) -> Result<Self, String> {
        if routes.is_empty() {
            return Err("av text service: no routes declared".into());
        }
        let caps = vec!["ac.runtime.text.v1".to_string()];
        let compiled = ace_core::source::compile_text_source(source, "p983-av-text.at", &caps)
            .map_err(|diags| match diags.first() {
                Some(d) => format!("av text service compile: {}: {}", d.code, d.message),
                None => "av text service compile: no diagnostic".to_string(),
            })?;
        let mir = ace_lowering::hir_adapter::lower_checked_owned(
            &compiled.checked,
            entry,
            fnv1a64(source.as_bytes()),
        )
        .map_err(|e| format!("av text service lower: {}: {e:?}", e.code()))?;
        ace_av_core::mir_verify::verify_mir(&mir)
            .map_err(|e| format!("av text service verify: {e:?}"))?;
        let flat = ace_av_core::abc::encode_abc(&mir)
            .map_err(|e| format!("av text service encode: {e:?}"))?
            .to_flat();
        let fingerprint = format!("{:016x}", fnv1a64(&flat));
        let decoded = ace_av_core::abc::decode_abc(&flat)
            .map_err(|e| format!("av text service decode: {e:?}"))?;
        let loaded = ace_av_core::abc_verify::verify_abc(decoded, &mir.owner)
            .map_err(|e| format!("av text service admit: {e:?}"))?;
        let receipt = Arc::new(AvTextReceipt::default());
        receipt.compile_count.store(1, Ordering::SeqCst);
        let _ = receipt.artifact_fingerprint.set(fingerprint);
        Ok(Self {
            entry: entry.to_string(),
            loaded,
            limits: service_limits(),
            routes,
            receipt,
        })
    }

    /// 服务自身的路由表（宿主侧 404/405 与 legacy 预处理同形）。
    pub fn routes(&self) -> &[HttpRoute] {
        &self.routes
    }

    /// 入口 def id（诊断/收据用）。
    pub fn entry(&self) -> &str {
        &self.entry
    }

    /// 共享收据：需在引擎被 serve 消费前克隆。
    pub fn receipt(&self) -> Arc<AvTextReceipt> {
        Arc::clone(&self.receipt)
    }

    /// 派发一个已路由匹配的请求：查询串 + UTF‑8 体 → 同一份已编译 handler。
    pub(crate) fn dispatch(&mut self, request: &ApiRequest) -> ApiReply {
        self.receipt.av_dispatches.fetch_add(1, Ordering::SeqCst);
        let query = decode_query(query_of(&request.path));
        let cancel = CancelFlag::new(false);
        let (outcome, _trace) = execute_entry_text(
            &self.loaded,
            &self.limits,
            &cancel,
            &[&query, &request.body],
        );
        match outcome {
            ExecOutcome::Success {
                value: Value::I32(code),
                ..
            } => ApiReply::Full {
                status: 200,
                headers: text_headers(),
                body: ApiBody::Text(code.to_string().into_bytes()),
            },
            ExecOutcome::Success { value, .. } => self.failure_reply(
                500,
                &format!("ace.service/entry-result: expected int, got {value:?}"),
            ),
            ExecOutcome::Cancelled => self.failure_reply(504, "ace.service/timeout"),
            ExecOutcome::Resource { kind, message } => self.failure_reply(
                504,
                &format!("ace.service/budget-exhausted: {kind:?} {message}"),
            ),
            ExecOutcome::Trap { kind, .. } => {
                self.failure_reply(500, &format!("ace.service/handler-trap: {kind:?}"))
            }
            ExecOutcome::Error { message, .. } => {
                self.failure_reply(500, &format!("ace.service/handler-error: {message}"))
            }
            ExecOutcome::Infra(message) => {
                self.failure_reply(500, &format!("ace.service/infra: {message}"))
            }
            ExecOutcome::Exit { code } => {
                self.failure_reply(500, &format!("ace.service/entry-exit: {code}"))
            }
        }
    }

    fn failure_reply(&self, status: u16, message: &str) -> ApiReply {
        let detail = message.replace('"', "\\\"").replace('\n', " ");
        ApiReply::Full {
            status,
            headers: crate::http_server::cors_json_headers(""),
            body: ApiBody::Text(
                format!("{{\"error\":\"av text service failure\",\"detail\":\"{detail}\"}}")
                    .into_bytes(),
            ),
        }
    }
}

/// 单请求执行预算（文本 handler 为纯计算；与文件通道臂同量级）。
fn service_limits() -> ExecLimits {
    let mut limits = ExecLimits::default();
    limits.wall = std::time::Duration::from_secs(10);
    limits
}

fn text_headers() -> Vec<(String, String)> {
    let mut headers = vec![(
        "Content-Type".to_string(),
        "text/plain; charset=utf-8".to_string(),
    )];
    headers.extend(crate::http_server::cors_header_pairs());
    headers
}

/// 原始请求目标（path + query）→ 查询串；无查询串为空文本。
fn query_of(target: &str) -> &str {
    target.split_once('?').map(|(_, query)| query).unwrap_or("")
}

/// HTTP 查询串的最小百分号解码（`%XX` 与 `+`→空格；非法转义原样保留）。
///
/// 传输层给出的是**原始**请求目标（`parts.uri.to_string()`，百分号编码后的
/// ASCII）；文本入口的契约是**内容**（`query == "中文"`），因此在交给 handler
/// 前解码。非法 UTF‑8 不在本函数拒绝——`execute_entry_text` 在执行前具名拒绝。
fn decode_query(raw: &str) -> Vec<u8> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                match (hex_digit(bytes[i + 1]), hex_digit(bytes[i + 2])) {
                    (Some(hi), Some(lo)) => {
                        out.push(hi * 16 + lo);
                        i += 3;
                    }
                    _ => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    out
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
