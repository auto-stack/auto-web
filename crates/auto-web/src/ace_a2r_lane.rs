//! PLAN-983 B-PROOF（A2R 腿）：沿公开 `generate_api` 入口的 ACE A2R 发射道。
//!
//! 冻结子集（B-GENERATED 扩面 2026-11-17）：`int`/`str`/`bool`
//! **参数（值传/视图 str）**与同族返回的 `#[api]` handler 经 ACE 共享前门
//! （record-text 谱面 + a2x-rust record-text 发射）→ `SemanticView` →
//! `ace_a2x_rust::lower_program` → 文件集发射；owned/mut str 参数与
//! record/list/浮点面仍具名拒；路由/装配/序列化 scaffold 与 store/db
//! 仍走既有道（后续扩面具名不冒）。引擎选择显式
//! （`AUTO_WEB_A2R_ENGINE=ace`），域外/子集外源码**具名拒绝**，绝不静默
//! 回退旧 transpiler。
//!
//! 机械预处理（lane 文档化变换，只影响发射输入，不影响路由提取）：
//! 1. 剥离 `#[api(...)]` 属性行（路由元数据由既有提取器消费，函数体执行
//!    不需要它）；
//! 2. 顶层 `pub fn` 的 `pub ` 前缀剥除（单文件前门形态）；
//! 3. 无 `fn main` 时追加占位 `fn main() int { return 0 }`（前门入口
//!    策略；占位不进任何路由，发射的 wrapper `main.rs` 被丢弃）。
//!
//! 子集契约（具名）：handler 体须用显式 `return`（裸尾表达式不在 ACE
//! source profile 内，前门以 `source.unsupported` 拒绝——不代改语义）。

use ace_a2x_core::semantic_view::Ty;

/// 生成的服务 handler 函数描述（源名 ↔ a2x Rust 名 ↔ 参数 ↔ 返回类型）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AceA2rFn {
    pub source_name: String,
    pub rust_name: String,
    pub params: Vec<AceA2rParam>,
    pub ret: AceA2rRet,
}

/// handler 参数（B-GENERATED 扩面：int/str 视图/bool 值传）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AceA2rParam {
    pub name: String,
    pub ty: AceA2rRet,
}

/// A 切片支持的返回类型（与 handler 编组 glue 一一对应）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AceA2rRet {
    Int,
    /// 借用文本视图（a2x 发射为 `&str`；零参字面量面）。
    StrView,
    /// Owned 文本缓冲（a2x 发射为 `A2xStr`；调用方显式释放）。
    StrOwned,
    Bool,
}

impl AceA2rRet {
    /// a2x 发射侧的 Rust 返回类型文本。
    pub fn rust_type(self) -> &'static str {
        match self {
            AceA2rRet::Int => "i32",
            AceA2rRet::StrView => "&str",
            AceA2rRet::StrOwned => "A2xStr",
            AceA2rRet::Bool => "bool",
        }
    }
}

/// 一次发射的产物：嵌入生成工程的两个模块 + 函数清单。
#[derive(Debug)]
pub struct AceA2rEmit {
    /// `generated.rs`（全部函数，`fn_<name>` 命名，`A2xResult<T>` 返回）。
    pub generated_rs: String,
    /// `a2x_runtime.rs`（record-text 运行时；与 generated.rs 同文件集）。
    pub runtime_rs: String,
    pub functions: Vec<AceA2rFn>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebA2rEngine {
    /// 显式 `AUTO_WEB_A2R_ENGINE=ace`（严格子集门）。
    ExplicitAce,
    /// 默认未设/空（支持 A-slice 走 ACE，域外转既有生成）。
    DefaultAuto,
}

/// 校验 `AUTO_WEB_A2R_ENGINE`（显式 `legacy`/`vm` 与未知值具名拒绝）。
pub fn validate_engine() -> Result<WebA2rEngine, String> {
    match std::env::var("AUTO_WEB_A2R_ENGINE") {
        Ok(v) => {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                Ok(WebA2rEngine::DefaultAuto)
            } else {
                match trimmed {
                    "ace" | "a2r" => Ok(WebA2rEngine::ExplicitAce),
                    "legacy" | "vm" => Err(format!(
                        "ace.web/legacy-retired: AUTO_WEB_A2R_ENGINE={trimmed} is retired on Windows; use `ace`"
                    )),
                    other => Err(format!(
                        "ace.web/unknown-engine: unknown AUTO_WEB_A2R_ENGINE `{other}` (expected `ace`)"
                    )),
                }
            }
        }
        Err(_) => Ok(WebA2rEngine::DefaultAuto),
    }
}

/// 显式引擎选择（默认/未设或 `ace`）。
pub fn engine_is_ace() -> bool {
    matches!(validate_engine(), Ok(WebA2rEngine::ExplicitAce))
}

/// 剥离 `#[api(...)]` 属性行 + 顶层 `pub fn` 前缀 + 追加占位 main。
fn preprocess_for_emit(api_content: &str) -> Result<String, String> {
    let mut out = String::with_capacity(api_content.len());
    for line in api_content.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("#[api") {
            if !trimmed.ends_with(")]") && !trimmed.ends_with("]") {
                return Err(format!(
                    "ace lane: multi-line #[api(...)] attribute is not supported in the A-slice subset: {trimmed}"
                ));
            }
            continue;
        }
        if trimmed.starts_with("#[") {
            return Err(format!(
                "ace lane: non-#[api] attribute is outside the A-slice subset: {trimmed}"
            ));
        }
        let mut line = line.to_string();
        if trimmed.starts_with("pub fn ") || trimmed.starts_with("pub fn\t") {
            let idx = line.find("pub ").expect("checked prefix");
            line.replace_range(idx..idx + 4, "");
        }
        out.push_str(&line);
        out.push('\n');
    }
    if !api_content.contains("fn main(") {
        out.push_str("\nfn main() int { return 0 }\n");
    }
    Ok(out)
}

/// 检查发射输入是否在冻结子集内（int/str 视图/bool 参数与返回）。
/// 端点模型门（api_gen）先行拒绝；本函数对发射产物做第二道独立核对
/// （防御性，失败 = 内部不一致）。
fn classify_functions(program: &ace_a2x_rust::RustProgram) -> Result<Vec<AceA2rFn>, String> {
    let mut out = Vec::new();
    for f in &program.functions {
        if f.name == "fn_main" {
            continue; // 占位入口（lane 追加），不是业务 handler。
        }
        let mut params = Vec::new();
        for param in &f.params {
            let mode_text = format!("{:?}", param.mode);
            let ty = match param.ty {
                Ty::I32 => AceA2rRet::Int,
                Ty::Str => AceA2rRet::StrView,
                Ty::StrOwned => {
                    return Err(format!(
                        "ace lane: handler `{}` param `{}` is an owned Str — only view `str` params are in the B subset (B/GENERATED widens)",
                        f.name, param.name
                    ));
                }
                Ty::Bool => AceA2rRet::Bool,
                other => {
                    return Err(format!(
                        "ace lane: handler `{}` param `{}` has unsupported type {:?} — outside the B subset (B/GENERATED widens)",
                        f.name, param.name, other
                    ));
                }
            };
            if mode_text.contains("MutBorrow") {
                return Err(format!(
                    "ace lane: handler `{}` param `{}` is mut-borrow — outside the B subset",
                    f.name, param.name
                ));
            }
            params.push(AceA2rParam {
                // a2x 局部命名 `l{idx}_{source}`——还原源参数名供 glue 取值。
                name: param
                    .name
                    .split_once('_')
                    .map(|(_, rest)| rest.to_string())
                    .unwrap_or_else(|| param.name.clone()),
                ty,
            });
        }
        let ret = match f.result {
            Ty::I32 => AceA2rRet::Int,
            Ty::Str => AceA2rRet::StrView,
            Ty::StrOwned => AceA2rRet::StrOwned,
            Ty::Bool => AceA2rRet::Bool,
            other => {
                return Err(format!(
                    "ace lane: handler `{}` returns unsupported type {:?} — outside the B subset (B/GENERATED widens)",
                    f.name, other
                ));
            }
        };
        // `fn_<sanitized>` 名还原源名：a2x `rust_fn_name` 的确定性前缀。
        let source_name = f.name.strip_prefix("fn_").unwrap_or(&f.name).to_string();
        out.push(AceA2rFn {
            source_name,
            rust_name: f.name.clone(),
            params,
            ret,
        });
    }
    Ok(out)
}

/// ACE 前门（record-text 谱面 + `ac.runtime.text.v1` 能力）：
/// `cert_rt_902`/`a2c_rt` 实证的 `compile_text_record_source` ↔
/// `assemble_record_text_file_set` 配对（文件集 schema
/// `auto.a2x.rust.record-text.fileset/1` 同族）。
fn compile_for_emit(prepared: &str) -> Result<ace_core::source::CompiledSource, String> {
    let caps = ["ac.runtime.text.v1".to_string()];
    ace_core::source::compile_text_record_source(prepared, "api.at", &caps).map_err(|ds| {
        format!(
            "ace lane: front-door diagnostics: {}",
            ds.iter()
                .map(|d| format!("{}: {} ({})", d.stage.as_str(), d.code, d.message))
                .collect::<Vec<_>>()
                .join("; ")
        )
    })
}

/// 发射一个 api 模块（A 切片子集）。失败 = 具名拒绝（调用方不得回退）。
pub fn emit_api_module(api_content: &str) -> Result<AceA2rEmit, String> {
    let prepared = preprocess_for_emit(api_content)?;
    let compiled = compile_for_emit(&prepared)?;
    let view = ace_a2x_core::SemanticView::from_checked(&compiled.checked)
        .map_err(|r| format!("ace lane: semantic view admission rejected: {r}"))?;
    let program = ace_a2x_rust::lower_program(&view, "main")
        .map_err(|r| format!("ace lane: a2x lowering rejected: {r}"))?;
    let functions = classify_functions(&program)?;
    if functions.is_empty() {
        return Err("ace lane: no business handler functions survived lowering".into());
    }
    let input_hash = ace_a2x_core::sha256::sha256_hex(prepared.as_bytes());
    let file_set =
        ace_a2x_rust::assemble_record_text_file_set(&view, &program, &input_hash, "main");
    let mut generated_rs = None;
    let mut runtime_rs = None;
    for (path, content) in &file_set.files {
        match path.as_str() {
            "generated.rs" => generated_rs = Some(content.clone()),
            "a2x_runtime.rs" => runtime_rs = Some(content.clone()),
            _ => {} // wrapper main.rs（观察协议）按 lane 设计丢弃。
        }
    }
    let (Some(generated_rs), Some(runtime_rs)) = (generated_rs, runtime_rs) else {
        return Err("ace lane: a2x file set is missing generated.rs/a2x_runtime.rs".into());
    };
    Ok(AceA2rEmit {
        generated_rs,
        runtime_rs,
        functions,
    })
}

#[cfg(test)]
mod lane_tests {
    use super::*;

    #[test]
    fn emits_zero_param_int_and_str_handlers() {
        let emit = emit_api_module(
            "#[api(method = \"GET\", path = \"/value\")]\npub fn value() int { return 890 }\n#[api(method = \"GET\", path = \"/nonce\")]\npub fn nonce() str { return \"p983\" }\n",
        )
        .expect("emit subset module");
        assert!(
            emit.generated_rs.contains("pub fn fn_value()"),
            "{}",
            emit.generated_rs
        );
        assert!(emit.runtime_rs.contains("A2xResult"), "{}", emit.runtime_rs);
        assert_eq!(
            emit.functions,
            vec![
                AceA2rFn {
                    source_name: "value".into(),
                    rust_name: "fn_value".into(),
                    params: vec![],
                    ret: AceA2rRet::Int
                },
                AceA2rFn {
                    source_name: "nonce".into(),
                    rust_name: "fn_nonce".into(),
                    params: vec![],
                    ret: AceA2rRet::StrView
                },
            ]
        );
    }

    #[test]
    fn classifies_param_handlers() {
        let emit = emit_api_module(
            "#[api(method = \"POST\", path = \"/echo\")]\npub fn echo(delta int) int { return delta * 2 }\n#[api(method = \"POST\", path = \"/whisper\")]\npub fn whisper(name str) str { return name }\n",
        )
        .expect("emit param module");
        let echo = emit
            .functions
            .iter()
            .find(|f| f.source_name == "echo")
            .unwrap();
        assert_eq!(
            echo.params,
            vec![AceA2rParam {
                name: "delta".into(),
                ty: AceA2rRet::Int
            }],
            "{:?}",
            emit.functions
        );
        let whisper = emit
            .functions
            .iter()
            .find(|f| f.source_name == "whisper")
            .unwrap();
        assert_eq!(
            whisper.params,
            vec![AceA2rParam {
                name: "name".into(),
                ty: AceA2rRet::StrView
            }],
            "{:?}",
            emit.functions
        );
        assert!(
            emit.generated_rs.contains("pub fn fn_echo"),
            "{}",
            emit.generated_rs
        );
    }

    #[test]
    fn rejects_out_of_subset_handlers_by_name() {
        let err = emit_api_module("fn bad(v float) int { return 0 }\n")
            .expect_err("unsupported param type must be rejected");
        assert!(
            err.contains("unsupported type") || err.contains("diagnostics"),
            "{err}"
        );
        let err = emit_api_module("fn thing(none Nothing) int { return 0 }\n")
            .expect_err("unknown types must be rejected");
        assert!(
            err.contains("diagnostics") || err.contains("unsupported"),
            "{err}"
        );
    }

    #[test]
    fn rejects_non_api_attributes_and_preserves_main_policy() {
        let err = emit_api_module("#[derive(Debug)]\nfn value() int { 890 }\n")
            .expect_err("non-api attribute must be rejected");
        assert!(err.contains("non-#[api] attribute"), "{err}");
    }

    #[test]
    fn validate_engine_refuses_legacy_and_unknown_values() {
        static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var_os("AUTO_WEB_A2R_ENGINE");

        std::env::remove_var("AUTO_WEB_A2R_ENGINE");
        assert_eq!(validate_engine(), Ok(WebA2rEngine::DefaultAuto));

        std::env::set_var("AUTO_WEB_A2R_ENGINE", "ace");
        assert_eq!(validate_engine(), Ok(WebA2rEngine::ExplicitAce));

        std::env::set_var("AUTO_WEB_A2R_ENGINE", "legacy");
        assert!(validate_engine()
            .unwrap_err()
            .contains("ace.web/legacy-retired"));

        std::env::set_var("AUTO_WEB_A2R_ENGINE", "vm");
        assert!(validate_engine()
            .unwrap_err()
            .contains("ace.web/legacy-retired"));

        std::env::set_var("AUTO_WEB_A2R_ENGINE", "bogus");
        assert!(validate_engine()
            .unwrap_err()
            .contains("ace.web/unknown-engine"));

        match prev {
            Some(v) => std::env::set_var("AUTO_WEB_A2R_ENGINE", v),
            None => std::env::remove_var("AUTO_WEB_A2R_ENGINE"),
        }
    }
}
