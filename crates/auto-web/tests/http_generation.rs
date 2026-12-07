//! Cold generation through the public Web entry, real Rust build and exact TCP.
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
struct Child(std::process::Child);
impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn request(port: u16, method: &str, path: &str) -> String {
    let mut socket = TcpStream::connect(("127.0.0.1", port)).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    write!(socket,"{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).unwrap();
    response
}
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn cold_generated_rust_executes_and_missing_web_preserves_workspace() {
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = EngineEnv(std::env::var_os("AUTO_WEB_A2R_ENGINE"));
    std::env::remove_var("AUTO_WEB_A2R_ENGINE");
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("web-generation-890");
    std::fs::create_dir_all(project.join("src/back")).unwrap();
    std::fs::write(
        project.join("pac.at"),
        "{ name: \"web-generation-890\", scene: \"workspace\" }",
    )
    .unwrap();
    std::fs::write(
        project.join("src/back/api.at"),
        r#"
#[api(method = "GET", path = "/value")]
pub fn value() int { 890 }
"#,
    )
    .unwrap();
    auto_web::generate_api(&project, "rust").unwrap();
    assert!(auto_web::backend_generation_is_fresh(&project));
    let workspace = auto_web::rust_workspace::resolve_rust_workspace_dir(&project);
    let member = auto_web::rust_workspace::generated_build::member_dir_name(
        &project,
        auto_web::rust_workspace::generated_build::MemberRole::Back,
    );
    let manifest = workspace.join("Cargo.toml");
    let before = std::fs::read(&manifest).unwrap();
    std::env::set_var("AUTO_WEB_ROOT", dir.path().join("absent"));
    let rejected = auto_web::generate_api(&project, "rust");
    std::env::remove_var("AUTO_WEB_ROOT");
    assert!(rejected
        .unwrap_err()
        .to_string()
        .contains("Web producer source"));
    assert_eq!(
        std::fs::read(&manifest).unwrap(),
        before,
        "missing selected source must not rewrite old workspace"
    );
    auto_web::generate_api(&project, "rust").unwrap();
    assert!(auto_web::backend_generation_is_fresh(&project));
    let member_manifest = workspace.join(&member).join("Cargo.toml");
    let document = std::fs::read_to_string(&member_manifest)
        .unwrap()
        .parse::<toml::Value>()
        .unwrap();
    let binary = document["package"]["name"].as_str().unwrap();
    let target = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target")
        .canonicalize()
        .unwrap();
    let output = Command::new("cargo")
        .args(["build", "--manifest-path"])
        .arg(&member_manifest)
        .arg("--target-dir")
        .arg(&target)
        .args(["-j", "4"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // Bind the newly materialized lock, then verify reuse against the same real artifact.
    assert!(auto_web::backend_generation_is_fresh(&project));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let config = format!(
        r#"{{"profile":"development","listen":{{"port":{port}}},"limits":{{"drain_timeout_ms":100}}}}"#
    );
    let exe = target
        .join("debug")
        .join(format!("{binary}{}", std::env::consts::EXE_SUFFIX));
    let mut child = Child(
        Command::new(exe)
            .env("AUTO_HTTP_SERVICE_JSON", config)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "generated server exited before ready"
        );
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    let response = request(port, "GET", "/value");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert_eq!(response.split_once("\r\n\r\n").unwrap().1, "890");
    let response = request(port, "POST", "/__auto/shutdown");
    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(TcpListener::bind(("127.0.0.1", port)).is_ok());
}

// ---------------------------------------------------------------------------
// PLAN-983 B-PROOF（A2R 腿）：ACE A2R 生成道——原 fixture 工程沿公开
// `generate_api` 入口经 ACE 前门 + a2x-rust 发射（AUTO_WEB_A2R_ENGINE=ace
// 显式选择），未手修生成物冷编译真实 TCP；坏源（子集外端点）具名拒绝
// 且不重写旧工程。
// ---------------------------------------------------------------------------
struct EngineEnv(Option<std::ffi::OsString>);
impl Drop for EngineEnv {
    fn drop(&mut self) {
        match self.0.take() {
            Some(v) => std::env::set_var("AUTO_WEB_A2R_ENGINE", v),
            None => std::env::remove_var("AUTO_WEB_A2R_ENGINE"),
        }
    }
}
#[test]
fn ace_lane_generated_rust_executes_and_out_of_subset_preserves_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("p983-ace-a2r");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ace-p983/a2r-service");
    for rel in ["pac.at", "src/back/api.at"] {
        let source = fixture.join(rel);
        let destination = project.join(rel);
        std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
        std::fs::copy(&source, &destination).unwrap();
    }
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = EngineEnv(std::env::var_os("AUTO_WEB_A2R_ENGINE"));
    std::env::set_var("AUTO_WEB_A2R_ENGINE", "ace");
    auto_web::generate_api(&project, "rust").unwrap();
    assert!(auto_web::backend_generation_is_fresh(&project));
    let workspace = auto_web::rust_workspace::resolve_rust_workspace_dir(&project);
    let member = auto_web::rust_workspace::generated_build::member_dir_name(
        &project,
        auto_web::rust_workspace::generated_build::MemberRole::Back,
    );
    let member_manifest = workspace.join(&member).join("Cargo.toml");
    let member_src = workspace.join(&member).join("src");
    // 未手修生成物：a2x 双模块真实在场，api.rs 是委派 glue。
    let generated_ace = std::fs::read_to_string(member_src.join("generated_ace.rs")).unwrap();
    assert!(
        generated_ace.contains("pub fn fn_value()"),
        "{generated_ace}"
    );
    assert!(std::fs::read_to_string(member_src.join("a2x_runtime.rs"))
        .unwrap()
        .contains("A2xResult"));
    let api_rs = std::fs::read_to_string(member_src.join("api.rs")).unwrap();
    assert!(api_rs.contains("generated_ace::fn_value()"), "{api_rs}");
    assert!(api_rs.contains("generated_ace::fn_big()"), "{api_rs}");
    // 坏源：子集外端点（带参 handler）→ 具名拒绝 + 旧工程不重写。
    let broken = project.join("src/back/api.at");
    let original = std::fs::read_to_string(&broken).unwrap();
    std::fs::write(
        &broken,
        format!("{original}#[api(method = \"POST\", path = \"/scale\")]\npub fn scale(v float) int {{ return 0 }}\n"),
    )
    .unwrap();
    let manifest_before = std::fs::read(&member_manifest).unwrap();
    let rejected = auto_web::generate_api(&project, "rust")
        .unwrap_err()
        .to_string();
    assert!(
        rejected.contains("outside the B subset") || rejected.contains("unsupported"),
        "{rejected}"
    );
    assert!(
        rejected.contains("scale"),
        "the named rejection must carry the offending endpoint: {rejected}"
    );
    assert_eq!(
        std::fs::read(&member_manifest).unwrap(),
        manifest_before,
        "out-of-subset source must not rewrite the old workspace"
    );
    // 冷编译（共享 target 目录；真实 cargo 子进程终态核对；--offline 用
    // 本地注册缓存——依赖版本与共享 target 一致，不走网络索引）。
    let document = std::fs::read_to_string(&member_manifest)
        .unwrap()
        .parse::<toml::Value>()
        .unwrap();
    let binary = document["package"]["name"].as_str().unwrap();
    let target = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target")
        .canonicalize()
        .unwrap();
    let output = Command::new("cargo")
        .args(["build", "--offline", "--manifest-path"])
        .arg(&member_manifest)
        .arg("--target-dir")
        .arg(&target)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let config = format!(
        r#"{{"profile":"development","listen":{{"port":{port}}},"limits":{{"drain_timeout_ms":100}}}}"#
    );
    let exe = target
        .join("debug")
        .join(format!("{binary}{}", std::env::consts::EXE_SUFFIX));
    let mut child = Child(
        Command::new(exe)
            .env("AUTO_HTTP_SERVICE_JSON", config)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        assert!(child.0.try_wait().unwrap().is_none());
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    // 独立 expected：同源值 890、独立 nonce 正文、i32 全宽大整数。
    let response = request(port, "GET", "/value");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert_eq!(response.split_once("\r\n\r\n").unwrap().1, "890");
    let response = request(port, "GET", "/nonce");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert_eq!(
        response.split_once("\r\n\r\n").unwrap().1,
        "\"p983-ace-a2r-service\""
    );
    let response = request(port, "GET", "/big");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert_eq!(response.split_once("\r\n\r\n").unwrap().1, "2147483647");
    let response = request(port, "POST", "/__auto/shutdown");
    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(TcpListener::bind(("127.0.0.1", port)).is_ok());
}

// ---------------------------------------------------------------------------
// PLAN-983 B-GENERATED 扩面：参数端点（int/str 视图/bool，body 提取器）
// 经 ACE 道生成→冷编译→真 TCP 独立 expected。独立成例以满足 ≤10s
// 新例门（每例一次冷 member 编译）。
// ---------------------------------------------------------------------------
#[test]
fn ace_lane_param_endpoints_execute_over_real_tcp() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("p983-ace-a2r-params");
    std::fs::create_dir_all(project.join("src/back")).unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ace-p983/a2r-service");
    for rel in ["pac.at", "src/back/api.at"] {
        std::fs::copy(fixture.join(rel), project.join(rel)).unwrap();
    }
    let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = EngineEnv(std::env::var_os("AUTO_WEB_A2R_ENGINE"));
    std::env::set_var("AUTO_WEB_A2R_ENGINE", "ace");
    auto_web::generate_api(&project, "rust").unwrap();
    assert!(auto_web::backend_generation_is_fresh(&project));
    let workspace = auto_web::rust_workspace::resolve_rust_workspace_dir(&project);
    let member = auto_web::rust_workspace::generated_build::member_dir_name(
        &project,
        auto_web::rust_workspace::generated_build::MemberRole::Back,
    );
    let member_manifest = workspace.join(&member).join("Cargo.toml");
    // 参数 glue 在场（Json 提取器 + a2x 调用实参编组）。
    let api_rs = std::fs::read_to_string(workspace.join(&member).join("src/api.rs")).unwrap();
    assert!(
        api_rs.contains("generated_ace::fn_echo(body[\"delta\"].as_i64()"),
        "{api_rs}"
    );
    let document = std::fs::read_to_string(&member_manifest)
        .unwrap()
        .parse::<toml::Value>()
        .unwrap();
    let binary = document["package"]["name"].as_str().unwrap();
    let target = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target")
        .canonicalize()
        .unwrap();
    let output = Command::new("cargo")
        .args(["build", "--offline", "--manifest-path"])
        .arg(&member_manifest)
        .arg("--target-dir")
        .arg(&target)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let config = format!(
        r#"{{"profile":"development","listen":{{"port":{port}}},"limits":{{"drain_timeout_ms":100}}}}"#
    );
    let exe = target
        .join("debug")
        .join(format!("{binary}{}", std::env::consts::EXE_SUFFIX));
    let mut child = Child(
        Command::new(exe)
            .env("AUTO_HTTP_SERVICE_JSON", config)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        assert!(child.0.try_wait().unwrap().is_none());
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    let post_json = |path: &str, body: &str| -> String {
        let mut socket = TcpStream::connect(("127.0.0.1", port)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write!(
            socket,
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        response
    };
    let response = post_json("/echo", r#"{"delta":41}"#);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert_eq!(response.split_once("\r\n\r\n").unwrap().1, "82");
    let response = post_json("/whisper", r#"{"name":"p983"}"#);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert_eq!(response.split_once("\r\n\r\n").unwrap().1, "\"p983\"");
    let response = post_json("/pick", r#"{"flag":true}"#);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert_eq!(response.split_once("\r\n\r\n").unwrap().1, "true");
    let response = request(port, "POST", "/__auto/shutdown");
    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(TcpListener::bind(("127.0.0.1", port)).is_ok());
}
