//! Actual package consumer: installed host, exact TCP response and closed process.
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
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
#[test]
fn installed_host_serves_exact_json_and_control_shutdown_joins() {
    configured_file_entry("development");
}

#[test]
fn configured_proxy_file_entry_enforces_host_policy() {
    configured_file_entry("proxy_service");
}

fn configured_file_entry(profile: &str) {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("api.at");
    std::fs::write(
        &source,
        r#"#[api(method = "GET", path = "/nonce")]
fn nonce() str { "web-package-runtime-890" }
#[api(method = "GET", path = "/names")]
fn names() []str { return "alpha.txt,照片.png".split(",") }
#[api(method = "GET", path = "/ints")]
fn ints() []int { return [-1, -4, -5] }
"#,
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let config = dir.path().join("service.json");
    let fallback = TcpListener::bind("127.0.0.1:0").unwrap();
    let fallback_port = fallback.local_addr().unwrap().port();
    assert_ne!(port, fallback_port);
    let mut settings = serde_json::json!({"profile":profile,"listen":{"addr":"127.0.0.1","port":port},"limits":{"drain_timeout_ms":100}});
    if profile == "proxy_service" {
        settings["allowed_hosts"] = serde_json::json!(["only.example"]);
        settings["auth"] = serde_json::json!({"responsibility":"app"});
    }
    let settings = settings.to_string();
    let resolved = auto_web::contract::resolve_service_config(&settings, None).unwrap();
    let expected_hash = format!("{:016x}", resolved.effective_config_hash());
    std::fs::write(&config, settings).unwrap();
    drop(fallback);
    let mut child = Child(
        Command::new(env!("CARGO_BIN_EXE_auto-web"))
            .args([
                "run",
                source.to_str().unwrap(),
                "--config",
                config.to_str().unwrap(),
            ])
            .env("AUTO_HTTP_PORT", fallback_port.to_string())
            .env("AUTO_EXECUTION_ENGINE", "autovm")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut socket = loop {
        if let Ok(socket) = TcpStream::connect(("127.0.0.1", port)) {
            break socket;
        }
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "Web exited before ready"
        );
        assert!(Instant::now() < deadline, "Web did not become ready");
        std::thread::sleep(Duration::from_millis(20));
    };
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    socket
        .write_all(b"GET /nonce HTTP/1.1\r\nHost: only.example\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert_eq!(
        response.split_once("\r\n\r\n").unwrap().1,
        "\"web-package-runtime-890\""
    );
    for (route, expected) in [
        ("/names", serde_json::json!(["alpha.txt", "照片.png"])),
        ("/ints", serde_json::json!([-1, -4, -5])),
    ] {
        let mut socket = TcpStream::connect(("127.0.0.1", port)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write!(
            socket,
            "GET {route} HTTP/1.1\r\nHost: only.example\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        let json: serde_json::Value =
            serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(json, expected, "{route}");
    }
    assert!(
        TcpStream::connect(("127.0.0.1", fallback_port)).is_err(),
        "configured service must not bind the environment port"
    );
    if profile == "proxy_service" {
        let mut denied = TcpStream::connect(("127.0.0.1", port)).unwrap();
        denied
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        denied
            .write_all(
                b"GET /nonce HTTP/1.1\r\nHost: untrusted.example\r\nConnection: close\r\n\r\n",
            )
            .unwrap();
        let mut response = String::new();
        denied.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 400"), "{response}");
    }
    let mut control = TcpStream::connect(("127.0.0.1", port)).unwrap();
    control
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    control.write_all(b"POST /__auto/shutdown HTTP/1.1\r\nHost: only.example\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
    let mut reply = String::new();
    control.read_to_string(&mut reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 202"), "{reply}");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            assert!(status.success(), "{status}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "owned service failed to join after shutdown"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut diagnostics = String::new();
    child
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut diagnostics)
        .unwrap();
    assert!(
        diagnostics.contains(&format!(
            "on 127.0.0.1:{port} (profile: {profile}, config_hash: {expected_hash})"
        )),
        "{diagnostics}"
    );
    assert!(!diagnostics.contains("on 0.0.0.0:"), "{diagnostics}");
    assert!(
        TcpListener::bind(("127.0.0.1", port)).is_ok(),
        "listener retained after owned return"
    );
}

#[test]
fn phase_port_retains_installed_upload_limit_snapshot() {
    struct Restore(Option<std::ffi::OsString>);
    impl Drop for Restore {
        fn drop(&mut self) {
            match self.0.take() {
                Some(v) => std::env::set_var("AUTO_HTTP_UPLOAD_MAX_WIRE_BYTES", v),
                None => std::env::remove_var("AUTO_HTTP_UPLOAD_MAX_WIRE_BYTES"),
            }
        }
    }
    let _restore = Restore(std::env::var_os("AUTO_HTTP_UPLOAD_MAX_WIRE_BYTES"));
    std::env::set_var("AUTO_HTTP_UPLOAD_MAX_WIRE_BYTES", "64");
    auto_web::http_upload_service::install_upload_executor_service();
    assert_eq!(auto_web::http_upload_service::upload_session_count(), 0);
    std::env::set_var("AUTO_HTTP_UPLOAD_MAX_WIRE_BYTES", "1024");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("public");
    let staging = dir.path().join("staging");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&staging).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let make=||a2r_std::http::upload_request_from_parts("POST","/upload",vec![("content-type".into(),"application/octet-stream".into()),("content-length".into(),"100".into())],Box::pin(futures::stream::iter([Ok(vec![7u8;100])])));
        let session=a2r_std::http::server_upload::upload_receive_with_phase(make(),root.to_str().unwrap(),staging.to_str().unwrap(),r#"{"mode":"raw","max_wire_bytes":256}"#,std::sync::Arc::new(|_|{})).await;
        let admitted=session.is_received();
        let metadata=a2r_std::http::upload_metadata_json(&session);
        if admitted { a2r_std::http::upload_reject(session,400,"test cleanup").await; }
        assert!(!admitted,"phase port reread mutable environment instead of the installed executor snapshot: {metadata}");
        assert!(metadata.contains("413"),"{metadata}");
        // Ordinary facade keeps its existing per-call environment parsing.
        let ordinary=a2r_std::http::upload_receive(make(),root.to_str().unwrap(),staging.to_str().unwrap(),r#"{"mode":"raw","max_wire_bytes":256}"#).await;
        assert!(ordinary.is_received(),"ordinary facade control must retain its existing per-call environment behavior");
        a2r_std::http::upload_reject(ordinary,400,"accepted control cleanup").await;
        assert_eq!(auto_web::http_upload_service::upload_session_count(),0);
        assert_eq!(std::fs::read_dir(&staging).unwrap().count(),0);
    });
}

// ---------------------------------------------------------------------------
// PLAN-983 B-PROOF（AV 腿）：ACE AV 真服务——原 member-delivery/b API 面的
// fixture 程序（console 前门 + platform.net/file/mem grants，net974 同款
// runner）在真 TCP 上服务；独立 expected、隔离 DB 文件、断连、控制面
// shutdown、cancel 释放端口。
// ---------------------------------------------------------------------------
mod ace_av_p983 {
    use super::*;
    use ace_av_core::av::{CancelFlag, ExecLimits};
    use ace_av_core::platform_io::Win32PlatformIo;
    use std::sync::Arc;

    fn grants() -> Vec<String> {
        vec![
            "platform.net.listen".to_string(),
            "platform.net.read".to_string(),
            "platform.net.write".to_string(),
            "platform.net.close".to_string(),
            "platform.mem".to_string(),
            "platform.file".to_string(),
        ]
    }

    fn compile_fixture(
        port: u16,
        data_root: &std::path::Path,
    ) -> ace_av::console_host::ConsoleProgram {
        let template = include_str!("fixtures/ace-p983/av-service.at");
        let data_root_text = data_root
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/");
        let source = template
            .replace("{port}", &port.to_string())
            .replace("{data_root}", &data_root_text);
        ace_av::console_host::compile(&source, "d_main").unwrap_or_else(|e| {
            panic!(
                "compile AV fixture: {e:#?}
--- source ---
{source}"
            )
        })
    }

    fn free_port() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    }

    fn raw_request(port: u16, request: &str) -> String {
        let mut socket = TcpStream::connect(("127.0.0.1", port)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        socket.set_nodelay(true).unwrap();
        socket.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        response
    }

    fn get(port: u16, path: &str) -> String {
        raw_request(
            port,
            &format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"),
        )
    }

    fn post(port: u16, path: &str, body: &str) -> String {
        raw_request(
            port,
            &format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            ),
        )
    }

    fn body_of(response: &str) -> &str {
        response.split_once("\r\n\r\n").unwrap().1
    }

    #[test]
    fn ace_av_service_serves_member_delivery_routes_over_real_tcp() {
        let dir = tempfile::tempdir().unwrap();
        let data_root = dir.path().join("data");
        std::fs::create_dir_all(&data_root).unwrap();
        let port = free_port();
        let program = compile_fixture(port, &data_root);
        let server = std::thread::spawn(move || {
            let mut backend = Win32PlatformIo::default();
            let mut limits = ExecLimits::default();
            limits.wall = Duration::from_secs(30);
            let (out, _trace, _summary) = program
                .run_platform(
                    &grants(),
                    &limits,
                    &CancelFlag::new(false),
                    None,
                    &mut backend,
                )
                .expect("run AV service");
            match out {
                ace_av_core::contract::ExecOutcome::Success {
                    value: ace_av_core::contract::Value::I32(0),
                    ..
                } => backend.dispatches.net_close,
                other => panic!("AV service outcome: {other:?}"),
            }
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                break;
            }
            assert!(Instant::now() < deadline, "AV service never listened");
            std::thread::sleep(Duration::from_millis(20));
        }
        // 原工程路由语义 + 独立 expected：版本标记。
        let response = get(port, "/value");
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert_eq!(body_of(&response), "200");
        // counter：add(100) → double → get（隔离 DB 读写，请求间状态精确）。
        let response = post(port, "/counter/add", r#"{"delta":100}"#);
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert_eq!(body_of(&response), r#"{"ok":true,"err":"","value":100}"#);
        let response = post(port, "/counter/double", "{}");
        assert_eq!(body_of(&response), r#"{"ok":true,"err":"","value":200}"#);
        let response = get(port, "/counter/get");
        assert_eq!(body_of(&response), r#"{"ok":true,"err":"","value":200}"#);
        // 错方法/未知路由精确拒。
        let response = get(port, "/counter/add");
        assert!(response.starts_with("HTTP/1.1 404"), "{response}");
        // 断连：半请求后关闭——不触达业务状态，服务继续。
        let mut partial = TcpStream::connect(("127.0.0.1", port)).unwrap();
        partial.write_all(b"GET /counter/get HTT").unwrap();
        drop(partial);
        let response = get(port, "/counter/get");
        assert_eq!(body_of(&response), r#"{"ok":true,"err":"","value":200}"#);
        // 大整数不损：到 i32 全宽边界 2147483647 的精确 JSON。
        let response = post(port, "/counter/add", r#"{"delta":2147483000}"#);
        assert_eq!(
            body_of(&response),
            r#"{"ok":true,"err":"","value":2147483200}"#
        );
        let response = post(port, "/counter/add", r#"{"delta":447}"#);
        assert_eq!(
            body_of(&response),
            r#"{"ok":true,"err":"","value":2147483647}"#
        );
        // 独立 DB 观察：数据根文件由测试直接读回（不经服务）。
        assert_eq!(
            std::fs::read_to_string(data_root.join("counter.txt")).unwrap(),
            "2147483647"
        );
        // 控制面 shutdown：202 + 服务 join + 端口释放。
        let response = post(port, "/__auto/shutdown", "");
        assert!(response.starts_with("HTTP/1.1 202"), "{response}");
        let listens = server.join().expect("AV server thread");
        assert!(listens >= 1, "the service actually listened");
        assert!(TcpListener::bind(("127.0.0.1", port)).is_ok());
    }

    #[test]
    fn ace_av_service_cancel_releases_listener() {
        let dir = tempfile::tempdir().unwrap();
        let data_root = dir.path().join("data");
        std::fs::create_dir_all(&data_root).unwrap();
        let port = free_port();
        let program = compile_fixture(port, &data_root);
        let cancel = Arc::new(CancelFlag::new(false));
        let worker_cancel = cancel.clone();
        let server = std::thread::spawn(move || {
            let mut backend = Win32PlatformIo::default();
            let mut limits = ExecLimits::default();
            limits.wall = Duration::from_secs(30);
            // Cancelled 判定在闭包内完成（run 结果含 !Send 的 Rc 追踪值，
            // 不跨线程返回——net974 同款纪律）。
            let cancelled = matches!(
                program.run_platform(&grants(), &limits, &worker_cancel, None, &mut backend),
                Ok((ace_av_core::contract::ExecOutcome::Cancelled, ..))
            );
            cancelled
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                break;
            }
            assert!(Instant::now() < deadline, "AV service never listened");
            std::thread::sleep(Duration::from_millis(20));
        }
        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(
            server.join().expect("AV server thread"),
            "expected Cancelled outcome"
        );
        // 取消后端口释放（可重绑）。
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if TcpListener::bind(("127.0.0.1", port)).is_ok() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "port never released after cancel"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
