//! Actual package consumer: installed host, exact TCP response and closed process.
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    process::Command,
    time::{Duration, Instant},
};
#[test]
fn installed_host_serves_exact_json_and_control_shutdown_joins() {
    configured_file_entry("development");
}

#[test]
fn configured_proxy_file_entry_enforces_host_policy() {
    configured_file_entry("proxy_service");
}

fn configured_file_entry(profile: &str) {
    use std::future::Future;

    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("api.at");
    std::fs::write(&source, "fn main() int { return 0 }\n").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let config = dir.path().join("service.json");
    let fallback = TcpListener::bind("127.0.0.1:0").unwrap();
    let fallback_port = fallback.local_addr().unwrap().port();
    assert_ne!(port, fallback_port);
    let mut settings = serde_json::json!({
        "profile": profile,
        "listen": { "addr": "127.0.0.1", "port": port },
        "limits": { "drain_timeout_ms": 100 }
    });
    if profile == "proxy_service" {
        settings["allowed_hosts"] = serde_json::json!(["only.example"]);
        settings["auth"] = serde_json::json!({ "responsibility": "app" });
    }
    let settings = settings.to_string();
    let resolved = std::sync::Arc::new(
        auto_web::contract::resolve_service_config(&settings, None).unwrap(),
    );
    std::fs::write(&config, &settings).unwrap();
    drop(fallback);

    // 1. Legacy CLI runner (`auto-web run ...`) retired in PLAN-1317 (`ace.web/vm-retired`).
    let cli_out = Command::new(env!("CARGO_BIN_EXE_auto-web"))
        .args([
            "run",
            source.to_str().unwrap(),
            "--config",
            config.to_str().unwrap(),
        ])
        .env("AUTO_HTTP_PORT", fallback_port.to_string())
        .output()
        .unwrap();
    assert!(!cli_out.status.success(), "legacy CLI runner must fail closed");
    let cli_stderr = String::from_utf8_lossy(&cli_out.stderr);
    assert!(
        cli_stderr.contains("ace.web/vm-retired"),
        "expected ace.web/vm-retired refusal, got: {cli_stderr}"
    );

    // 2. Active ACE AV service + TransportConfig::from_service_runtime enforces
    //    profile host policy, control-plane shutdown, and clean listener release.
    let routes = vec![auto_web::http_server::HttpRoute {
        method: "GET".to_string(),
        path: "/text".to_string(),
        fn_name: "main".to_string(),
    }];
    let engine = auto_web::av_text_service::AvTextServiceEngine::new(
        include_str!("fixtures/ace-p983/av-text-service.at"),
        "d_main",
        routes,
    )
    .expect("compile text entry");
    let service_runtime =
        std::sync::Arc::new(auto_web::http_service_config::ServiceRuntime::new(resolved));
    let (stop, shutdown_rx) = tokio::sync::watch::channel(false);
    assert!(service_runtime.bind_shutdown(stop));
    let transport_cfg = auto_web::http_transport::TransportConfig::from_service_runtime(
        service_runtime,
    );

    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    tokio::task::LocalSet::new().block_on(&executor, async move {
        let addr = format!("127.0.0.1:{port}");
        let mut service = Box::pin(auto_web::http_server::serve_av_text(
            engine,
            &addr,
            transport_cfg,
            shutdown_rx,
        ));
        std::future::poll_fn(|cx| {
            assert!(service.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                break;
            }
            assert!(Instant::now() < deadline, "Web did not become ready");
            std::thread::sleep(Duration::from_millis(20));
        }
        let expected_profile = profile.to_string();
        let client = tokio::task::spawn_blocking(move || {
            let mut socket = TcpStream::connect(("127.0.0.1", port)).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            socket
                .write_all(
                    b"GET /text?%E4%B8%AD%E6%96%87 HTTP/1.1\r\nHost: only.example\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
            let mut response = String::new();
            socket.read_to_string(&mut response).unwrap();
            assert!(response.starts_with("HTTP/1.1 200"), "{response}");
            assert_eq!(response.split_once("\r\n\r\n").unwrap().1, "3");

            assert!(
                TcpStream::connect(("127.0.0.1", fallback_port)).is_err(),
                "configured service must not bind the environment port"
            );
            if expected_profile == "proxy_service" {
                let mut denied = TcpStream::connect(("127.0.0.1", port)).unwrap();
                denied
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                denied
                    .write_all(
                        b"GET /text?%E4%B8%AD%E6%96%87 HTTP/1.1\r\nHost: untrusted.example\r\nConnection: close\r\n\r\n",
                    )
                    .unwrap();
                let mut denied_resp = String::new();
                denied.read_to_string(&mut denied_resp).unwrap();
                assert!(denied_resp.starts_with("HTTP/1.1 400"), "{denied_resp}");
            }

            let mut control = TcpStream::connect(("127.0.0.1", port)).unwrap();
            control
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            control
                .write_all(
                    b"POST /__auto/shutdown HTTP/1.1\r\nHost: only.example\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
            let mut reply = String::new();
            control.read_to_string(&mut reply).unwrap();
            assert!(
                reply.starts_with("HTTP/1.1 200") || reply.starts_with("HTTP/1.1 202"),
                "{reply}"
            );
            assert!(reply.contains("\"shutdown\":true") || reply.starts_with("HTTP/1.1 202"), "{reply}");
        });
        tokio::select! {
            client_res = client => client_res.expect("client task"),
            _ = &mut service => panic!("service exited before client finished"),
        }
        service.await.expect("owned service exits cleanly after control shutdown");
    });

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

// ---------------------------------------------------------------------------
// PLAN-983 B-AVSERVICE：AV 真服务执行臂——既有 axum/hyper transport 原样，
// handler 经文件通道在 ACE AV 上执行（每请求一次 run_platform）。真实
// TCP 消费、隔离 DB 写读、断连、404、shutdown 端口释放。
// ---------------------------------------------------------------------------
mod av_service_p983 {
    use super::*;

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

    fn raw_request(port: u16, request: &str) -> String {
        let mut socket = TcpStream::connect(("127.0.0.1", port)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        socket.set_nodelay(true).unwrap();
        socket.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        response
    }

    #[test]
    fn av_service_engine_serves_axum_transport_over_real_tcp() {
        use std::future::Future;
        let dir = tempfile::tempdir().unwrap();
        let data_root = dir.path().join("data");
        std::fs::create_dir_all(&data_root).unwrap();
        let template = include_str!("fixtures/ace-p983/av-runtime-service.at");
        let data_root_text = data_root
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/");
        let source = template.replace("{data_root}", &data_root_text);
        let engine = auto_web::av_service::AvServiceEngine::new(&source, dir.path())
            .expect("compile + resident AV service");
        // 路由抽取：4 条 #[api] 声明进入宿主侧路由表。
        assert_eq!(engine.routes().len(), 4, "{:?}", engine.routes());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let mut config = auto_web::http_transport::TransportConfig::from_env();
        config.service = None;
        config.shutdown_drain = Duration::from_millis(200);
        let (stop, shutdown_rx) = tokio::sync::watch::channel(false);
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        tokio::task::LocalSet::new().block_on(&executor, async move {
            let addr = format!("127.0.0.1:{port}");
            let mut service = Box::pin(auto_web::http_server::serve_av(
                engine,
                &addr,
                config,
                shutdown_rx,
            ));
            std::future::poll_fn(|cx| {
                assert!(service.as_mut().poll(cx).is_pending());
                std::task::Poll::Ready(())
            })
            .await;
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                    break;
                }
                assert!(Instant::now() < deadline, "av service never listened");
                std::thread::sleep(Duration::from_millis(20));
            }
            // 客户端在阻塞线程池驱动；owner loop（本线程 LocalSet）持续
            // 被 select 轮询，二者互不饿死。
            let client = tokio::task::spawn_blocking(move || {
                // 原工程路由语义 + 独立 expected（真实 TCP）。
                let response = get(port, "/value");
                assert!(response.starts_with("HTTP/1.1 200"), "{response}");
                assert_eq!(response.split_once("\r\n\r\n").unwrap().1, "200");
                // 写 DB 再读：add(7) → get → add(3) → double → get。
                let response = post(port, "/counter/add", r#"{"delta":7}"#);
                assert_eq!(
                    response.split_once("\r\n\r\n").unwrap().1,
                    r#"{"ok":true,"err":"","value":7}"#,
                    "{response}"
                );
                let response = get(port, "/counter/get");
                assert!(
                    response
                        .split_once("\r\n\r\n")
                        .unwrap()
                        .1
                        .contains(r#""value":7"#),
                    "{response}"
                );
                let response = post(port, "/counter/add", r#"{"delta":3}"#);
                assert!(
                    response
                        .split_once("\r\n\r\n")
                        .unwrap()
                        .1
                        .contains(r#""value":10"#),
                    "{response}"
                );
                let response = post(port, "/counter/double", "{}");
                assert!(
                    response
                        .split_once("\r\n\r\n")
                        .unwrap()
                        .1
                        .contains(r#""value":20"#),
                    "{response}"
                );
                // 请求间状态精确（并发到达经 owner 串行执行，不串上下文）。
                let response = post(port, "/counter/add", r#"{"delta":100}"#);
                assert!(
                    response
                        .split_once("\r\n\r\n")
                        .unwrap()
                        .1
                        .contains(r#""value":120"#),
                    "{response}"
                );
                // 断连：半请求后关闭——不触业务状态，服务继续。
                let mut partial = TcpStream::connect(("127.0.0.1", port)).unwrap();
                partial.write_all(b"GET /counter/get HTT").unwrap();
                drop(partial);
                std::thread::sleep(Duration::from_millis(50));
                let response = get(port, "/counter/get");
                assert!(
                    response
                        .split_once("\r\n\r\n")
                        .unwrap()
                        .1
                        .contains(r#""value":120"#),
                    "disconnect must not touch business state: {response}"
                );
                // 未知路由：与 legacy 预处理 404 同形（空体 + 请求 id 头）。
                let response = get(port, "/bogus");
                assert!(response.starts_with("HTTP/1.1 404"), "{response}");
                assert!(
                    response.to_ascii_lowercase().contains("x-request-id"),
                    "{response}"
                );
                assert_eq!(response.split_once("\r\n\r\n").unwrap().1, "");
                port
            });
            let client_port = tokio::select! {
                port = client => port.expect("av service client"),
                _ = &mut service => panic!("av service exited before the client finished"),
            };
            // 独立 DB 观察：数据根文件由测试直读（不经服务）。
            assert_eq!(
                std::fs::read_to_string(dir.path().join("data/counter.txt")).unwrap(),
                "120"
            );
            // shutdown：外部停止 → 排水 → 端口释放 + service 完结。
            stop.send(true).unwrap();
            service.await.unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if TcpListener::bind(("127.0.0.1", client_port)).is_ok() {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "port never released after shutdown"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        });
    }
}

// ---------------------------------------------------------------------------
// PLAN-983（2026-11-18 用户裁定切片）：AV 文本入口生产栈——编译一次，
// 每请求把查询串（百分号解码后）+ UTF-8 体交给同一份
// `fn main(query str, body str) int`（execute_entry_text）。真实 TCP 消费；
// 等字节长度 `中文`/`日文` 按内容分流；产物复用计数；av_dispatches>0 且
// legacy_dispatches=0；shutdown 释放端口。
// ---------------------------------------------------------------------------
mod av_text_p983 {
    use super::*;
    use auto_web::http_server::HttpRoute;

    fn body_of(response: &str) -> &str {
        response
            .split_once("\r\n\r\n")
            .map(|(_, b)| b)
            .unwrap_or("")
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

    fn raw_request(port: u16, request: &str) -> String {
        let mut socket = TcpStream::connect(("127.0.0.1", port)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        socket.set_nodelay(true).unwrap();
        socket.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        response
    }

    #[test]
    fn av_text_entry_reuses_one_compiled_handler_and_branches_by_content() {
        use std::future::Future;
        // 前置事实：两个查询值等字节长度、不同内容（UTF-8 均 6 字节）。
        assert_eq!("中文".len(), 6);
        assert_eq!("日文".len(), 6);

        let source = include_str!("fixtures/ace-p983/av-text-service.at");
        let routes = vec![
            HttpRoute {
                method: "GET".to_string(),
                path: "/text".to_string(),
                fn_name: "main".to_string(),
            },
            HttpRoute {
                method: "POST".to_string(),
                path: "/text".to_string(),
                fn_name: "main".to_string(),
            },
        ];
        let engine = auto_web::av_text_service::AvTextServiceEngine::new(source, "d_main", routes)
            .expect("compile the text entry once");
        assert_eq!(engine.routes().len(), 2, "{:?}", engine.routes());
        let receipt = engine.receipt();
        let fingerprint = receipt
            .artifact_fingerprint()
            .expect("compiled artifact fingerprint")
            .to_string();
        // 构造即编译一次；后续请求只执行。
        assert_eq!(receipt.compile_count(), 1);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let mut config = auto_web::http_transport::TransportConfig::from_env();
        config.service = None;
        config.shutdown_drain = Duration::from_millis(200);
        let (stop, shutdown_rx) = tokio::sync::watch::channel(false);
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        tokio::task::LocalSet::new().block_on(&executor, async move {
            let addr = format!("127.0.0.1:{port}");
            let mut service = Box::pin(auto_web::http_server::serve_av_text(
                engine,
                &addr,
                config,
                shutdown_rx,
            ));
            std::future::poll_fn(|cx| {
                assert!(service.as_mut().poll(cx).is_pending());
                std::task::Poll::Ready(())
            })
            .await;
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                    break;
                }
                assert!(Instant::now() < deadline, "av text service never listened");
                std::thread::sleep(Duration::from_millis(20));
            }
            let client = tokio::task::spawn_blocking(move || {
                // 查询串：同字节长度、不同内容 ⇒ 3/4（原始请求目标是百分号编码的 ASCII，
                // 引擎解码后 handler 才看得到内容）。
                let response = get(port, "/text?%E4%B8%AD%E6%96%87"); // 中文
                assert!(response.starts_with("HTTP/1.1 200"), "{response}");
                assert_eq!(body_of(&response), "3", "{response}");
                let response = get(port, "/text?%E6%97%A5%E6%96%87"); // 日文
                assert!(response.starts_with("HTTP/1.1 200"), "{response}");
                assert_eq!(body_of(&response), "4", "{response}");

                // 请求体：同一字节长度、不同内容 ⇒ 1/2。
                let response = post(port, "/text", "中文");
                assert_eq!(body_of(&response), "1", "{response}");
                let response = post(port, "/text", "日文");
                assert_eq!(body_of(&response), "2", "{response}");

                // 查询串 + 体同请求：两段真实请求文本落在同一 handler 的两参上。
                let response = post(port, "/text?%E4%B8%AD%E6%96%87", "日文");
                assert_eq!(body_of(&response), "2", "{response}");

                // 受检拒绝：非法 UTF-8 在 handler 之前被拒 → 500 具名。
                let response = get(port, "/text?%FF");
                assert!(response.starts_with("HTTP/1.1 500"), "{response}");
                assert!(response.contains("not valid UTF-8"), "{response}");

                // 未声明路由：404（不派发、不计入 av_dispatches）。
                let response = get(port, "/missing");
                assert!(response.starts_with("HTTP/1.1 404"), "{response}");
                port
            });
            let client_port = tokio::select! {
                port = client => port.expect("av text service client"),
                _ = &mut service => panic!("av text service exited before the client finished"),
            };
            // 收据：5 次成功（2 查询 + 2 体 + 1 组合）+ 1 次入口内受检拒绝 =
            // 6 次 AV 派发；一次编译；产物指纹不变；legacy 派发 0（该臂无
            // legacy 路径）。
            assert_eq!(receipt.av_dispatches(), 6, "av dispatch count");
            assert_eq!(receipt.legacy_dispatches(), 0, "legacy dispatch count");
            assert_eq!(receipt.compile_count(), 1, "one compiled artifact");
            assert_eq!(
                receipt.artifact_fingerprint(),
                Some(fingerprint.as_str()),
                "requests reuse the same compiled artifact"
            );
            eprintln!(
                "✓ AV text service receipt: av_dispatches={} legacy_dispatches={} compile_count={} artifact_fingerprint={fingerprint} entry=d_main",
                receipt.av_dispatches(),
                receipt.legacy_dispatches(),
                receipt.compile_count(),
            );
            // shutdown：外部停止 → 排水 → 端口释放 + service 完结。
            stop.send(true).unwrap();
            service.await.unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if TcpListener::bind(("127.0.0.1", client_port)).is_ok() {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "port never released after shutdown"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        });
    }
}

// ---------------------------------------------------------------------------
// PLAN-983 C0-A（2026-11-18 用户指令）：jade-garden `GET /api/workspace` 的
// **可执行 AV 业务源**（auto-down 仓 `back/auto/av/workspace_service.at`）直连
// 验收——auto-web `serve_av` + 文件通道引擎，真实 TCP，字节级 JSON/失败/清理。
// 源=消费者仓唯一副本（不复制进本仓）；外部 checkout 缺失时具名失败。
// 982 CLI 接线到位后同一源再由 `auto service` 真 CLI 复验（不在本用例）。
// ---------------------------------------------------------------------------
mod c0_workspace_p983 {
    use super::*;

    fn consumer_source() -> std::path::PathBuf {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let root = std::env::var("AUTO_DOWN_ROOT")
            .ok()
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| manifest.join("../../../auto-down"));
        root.join("jade-garden/back/auto/av/workspace_service.at")
    }

    fn raw_request(port: u16, request: &str) -> String {
        let mut socket = TcpStream::connect(("127.0.0.1", port)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        socket.set_nodelay(true).unwrap();
        socket.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        response
    }

    fn body_of(response: &str) -> &str {
        response
            .split_once("\r\n\r\n")
            .map(|(_, b)| b)
            .unwrap_or("")
    }

    #[test]
    fn jade_workspace_route_serves_exact_json_from_the_consumer_av_source() {
        use std::future::Future;
        let source_path = consumer_source();
        let source = std::fs::read_to_string(&source_path).unwrap_or_else(|e| {
            panic!(
                "consumer AV source missing at {} (set AUTO_DOWN_ROOT to the auto-down checkout): {e}",
                source_path.display()
            )
        });
        // 直连验收的 grants：file（staged/响应文件）+ file.path（canonical/
        // 目录枚举/原子替换）+ mem + env（生产配置入口）。
        let scratch = tempfile::tempdir().unwrap();
        let engine = auto_web::av_service::AvServiceEngine::new_with_grants(
            &source,
            scratch.path(),
            vec![
                "platform.file".to_string(),
                "platform.file.path".to_string(),
                "platform.mem".to_string(),
                "platform.env".to_string(),
            ],
        )
        .expect("compile the consumer AV workspace source");
        // r20（982 文本路由）：两条 `#[api]` 路由——GET（0 参=文件通道）+
        // POST open（单借用 `str` 参=文本路由）。
        assert_eq!(engine.routes().len(), 2, "{:?}", engine.routes());
        assert_eq!(engine.routes()[0].method, "GET");
        assert_eq!(engine.routes()[0].path, "/api/workspace");
        assert_eq!(engine.routes()[1].method, "POST");
        assert_eq!(engine.routes()[1].path, "/api/workspace/open");
        let receipt = engine.receipt();

        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().to_string_lossy().replace('\\', "/");
        // r14 基线：POST open 的响应是 Windows canonical（`\\?\`）形态。
        let canonical = std::fs::canonicalize(workspace.path())
            .unwrap()
            .to_string_lossy()
            .to_string();
        let open_expected = serde_json::json!({
            "root": canonical,
            "wiki_dir": format!("{canonical}\\wiki"),
        })
        .to_string();
        // 期望 wire = 原 axum handler 的 serde_json 字节：wiki_dir 走 Windows
        // `PathBuf::join` ⇒ 单反斜杠分隔，JSON 里写成 `\\`。
        let wiki_dir = format!("{root}\\wiki");
        let expected = serde_json::json!({ "root": root, "wiki_dir": wiki_dir }).to_string();
        let nulls = r#"{"root":null,"wiki_dir":null}"#.to_string();
        // 生产配置入口：未设置 ⇒ null 形态（与 01-workspace.spec.ts 拦截 oracle 同形）。
        let config_file = scratch.path().with_file_name("p983-c0-config.json");
        std::env::set_var(
            "JADE_GARDEN_CONFIG",
            config_file.to_string_lossy().replace('\\', "/"),
        );
        std::env::set_var("JADE_GARDEN_DEFAULT_WORKSPACE", &root);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let mut config = auto_web::http_transport::TransportConfig::from_env();
        config.service = None;
        config.shutdown_drain = Duration::from_millis(200);
        let (stop, shutdown_rx) = tokio::sync::watch::channel(false);
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        tokio::task::LocalSet::new().block_on(&executor, async move {
            let addr = format!("127.0.0.1:{port}");
            let mut service = Box::pin(auto_web::http_server::serve_av(
                engine,
                &addr,
                config,
                shutdown_rx,
            ));
            std::future::poll_fn(|cx| {
                assert!(service.as_mut().poll(cx).is_pending());
                std::task::Poll::Ready(())
            })
            .await;
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                    break;
                }
                assert!(Instant::now() < deadline, "av service never listened");
                std::thread::sleep(Duration::from_millis(20));
            }
            let client_receipt = std::sync::Arc::clone(&receipt);
            let client_scratch = scratch.path().to_path_buf();
            let client_config = config_file.clone();
            let client = tokio::task::spawn_blocking(move || {
                // r20（PLAN-983，用户指令）：**POST 先行（文本路由）**——
                // 请求体作为借用 `str` 实参进组合入口，且此时**尚未发生任何
                // 文件通道派发**，请求暂存文件必须不存在（区分性证据）。
                let body = format!("{{\"root\":\"{root}\"}}");
                let post = format!(
                    "POST /api/workspace/open HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let response = raw_request(port, &post);
                assert!(response.starts_with("HTTP/1.1 200"), "{response}");
                assert_eq!(body_of(&response), open_expected, "{response}");
                assert_eq!(client_receipt.combined_entry_dispatches(), 1);
                assert_eq!(client_receipt.av_dispatches(), 1);
                assert!(
                    !client_scratch.join("av-service/p983-req.txt").exists(),
                    "text route must not stage the request file"
                );
                assert!(
                    client_scratch.join("av-service/p983-resp.txt").exists(),
                    "response file is the outbound face"
                );
                // POST 持久化了配置；移除后 GET 回到 env 回退形态（后续断言沿用）。
                std::fs::remove_file(&client_config).expect("config written by the POST");
                let request =
                    "GET /api/workspace HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
                let response = raw_request(port, request);
                assert!(response.starts_with("HTTP/1.1 200"), "{response}");
                assert!(
                    response
                        .to_ascii_lowercase()
                        .contains("content-type: application/json"),
                    "{response}"
                );
                assert_eq!(body_of(&response), expected, "{response}");
                // 同请求重复：字节稳定（同一已编译源的逐请求运行）。
                let again = raw_request(port, request);
                assert_eq!(body_of(&again), expected, "{again}");
                // 未配置工作区：null 形态（不是 500/空体）。
                std::env::remove_var("JADE_GARDEN_DEFAULT_WORKSPACE");
                let response = raw_request(port, request);
                assert!(response.starts_with("HTTP/1.1 200"), "{response}");
                assert_eq!(body_of(&response), nulls, "{response}");
                // 未声明路由：404 空体（不派生/不回落 d_main）。
                let response = raw_request(
                    port,
                    "GET /api/nope HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
                );
                assert!(response.starts_with("HTTP/1.1 404"), "{response}");
                assert_eq!(body_of(&response), "");
                eprintln!(
                    "✓ C0-A workspace receipt: text-route POST `{open_expected}` (no staged request); exact JSON `{expected}`; null form; 404 pre-dispatch"
                );
                port
            });
            let client_port = tokio::select! {
                port = client => port.expect("c0 workspace client"),
                _ = &mut service => panic!("av service exited before the client finished"),
            };

            stop.send(true).unwrap();
            service.await.unwrap();
            // r20 收尾核对：combined 停在 1（只有 POST 走文本路由；GET 三次
            // 都是文件通道，不增文本计数），av ≥ 4；GET 的文件通道在场
            // （请求暂存文件此时存在——它只在文件通道派发时写）。
            assert_eq!(receipt.combined_entry_dispatches(), 1);
            assert!(receipt.av_dispatches() >= 4, "av dispatches: {}", receipt.av_dispatches());
            assert_eq!(receipt.legacy_dispatches(), 0);
            assert!(
                scratch.path().join("av-service/p983-req.txt").exists(),
                "GET file channel stages the request file"
            );
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if TcpListener::bind(("127.0.0.1", client_port)).is_ok() {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "port never released after shutdown"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        });
    }
}

// ---------------------------------------------------------------------------
// PLAN-982（组合入口，2026-11-18 用户裁定）：`POST /api/workspace/open` 接到
// **文本路由**——`#[api]` 的 fn 形参恰为单个借用 `str` 时，请求体作为运行时
// 文本实参交给 `execute_program_text_platform`（授权前置 + 平台台账 + arena 归零，
// 982 通用入口）。handler 在**同一次调用**里做目录检查（`path_attrs_w16`，
// 1041 纪律：UTF-16LE 暂存在 Auto 源内）并把响应写响应文件（协议不变）。
// 真实 TCP；同一驻留产物服务两个请求（存在目录 ⇒ 200；不存在 ⇒ 404）。
// ---------------------------------------------------------------------------
mod c0_workspace_open_p982 {
    use super::*;

    const SOURCE: &str = r#"
#[api(method = "GET", path = "/api/workspace")]
fn api_workspace() int { return 0 }

#[api(method = "POST", path = "/api/workspace/open")]
fn api_workspace_open(path str) int {
    let n = path.len()
    if n <= 0 { return 1 }
    let region = mem_alloc((n * 2 + 2) * 2)
    if region <= 0 { return 2 }
    var units = 0
    var i = 0
    for i < n {
        let cp = path.char_at(i).to_codepoint()
        if cp >= 65536 {
            let v = cp - 65536
            let hi = 55296 + v / 1024
            let lo = 56320 + v % 1024
            let e1 = mem_write_u8(region, units * 2, hi % 256)
            if e1 != 0 { return 3 }
            let e2 = mem_write_u8(region, units * 2 + 1, (hi / 256) % 256)
            if e2 != 0 { return 3 }
            let e3 = mem_write_u8(region, units * 2 + 2, lo % 256)
            if e3 != 0 { return 3 }
            let e4 = mem_write_u8(region, units * 2 + 3, (lo / 256) % 256)
            if e4 != 0 { return 3 }
            units = units + 2
        } else {
            let e1 = mem_write_u8(region, units * 2, cp % 256)
            if e1 != 0 { return 3 }
            let e2 = mem_write_u8(region, units * 2 + 1, (cp / 256) % 256)
            if e2 != 0 { return 3 }
            units = units + 1
        }
        i = i + 1
    }
    let attrs = path_attrs_w16(region, 0, units)
    let f1 = mem_free(region)
    if f1 != 0 { return 4 }
    // Win32 `GetFileAttributesW` 对不存在的路径回 INVALID_FILE_ATTRIBUTES +
    // not-found 系 errno——平台层统一映射 `ERR_OS_FAILED`(-8)。业务上的
    // "没有这个目录" ⇒ 404；其它负值原样上抛（宿主映射为具名 500）。
    if attrs == -8 { return write_not_found() }
    if attrs < 0 { return attrs }
    // 存在：GetFileAttributesW 的 directory 位（bit0）。
    let is_dir = attrs - (attrs / 2) * 2
    if is_dir == 0 { return write_not_found() }
    return write_opened()
}

fn write_ascii(region int, at int, text Str) int {
    var p = at
    let n = text.len()
    var i = 0
    for i < n {
        let cp = text.char_at(i).to_codepoint()
        let _w = mem_write_u8(region, p, cp % 256)
        p = p + 1
        i = i + 1
    }
    return p
}

// ASCII 文本 → UTF-16LE 单元（w16 打开路径的 1041 纪律：每码点两字节小端）。
fn stage_ascii_w16(text Str, region int) int {
    let n = text.len()
    var i = 0
    for i < n {
        let cp = text.char_at(i).to_codepoint()
        let _a = mem_write_u8(region, i * 2, cp % 256)
        let _b = mem_write_u8(region, i * 2 + 1, (cp / 256) % 256)
        i = i + 1
    }
    return n
}

fn write_framed(status Str, body Str) int {
    let region = mem_alloc(4096)
    if region <= 0 { return 6 }
    let head Str = status + "Content-Type: application/json\r\nConnection: close\r\n\r\n"
    let hn = write_ascii(region, 0, head)
    let bn = write_ascii(region, hn, body)
    let pr = mem_alloc(256)
    let units = stage_ascii_w16("{scratch}/p983-resp.txt", pr)
    let h = file_open_w16(pr, 0, units, 14)
    let _f = mem_free(pr)
    if h <= 0 { return 7 }
    let _w1 = file_write_some(h, region, 0, hn)
    let _w2 = file_write_some(h, region, hn, bn - hn)
    let _c = file_close(h)
    let _fr = mem_free(region)
    return 0
}

fn write_opened() int {
    return write_framed("HTTP/1.1 200 OK\r\n", "{\"opened\":true}")
}

fn write_not_found() int {
    return write_framed("HTTP/1.1 404 Not Found\r\n", "{\"error\":\"no such directory\"}")
}

fn main() int { return 0 }
"#;

    fn raw_request(port: u16, request: &str) -> String {
        let mut socket = TcpStream::connect(("127.0.0.1", port)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        socket.set_nodelay(true).unwrap();
        socket.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        response
    }

    fn body_of(response: &str) -> &str {
        response
            .split_once("\r\n\r\n")
            .map(|(_, b)| b)
            .unwrap_or("")
    }

    #[test]
    fn workspace_open_receives_the_body_as_a_borrowed_str_and_answers() {
        assert_workspace_open(SOURCE);
    }

    #[test]
    fn av_routes_consume_multiline_attributes_and_checked_signatures() {
        let original = "#[api(method = \"POST\", path = \"/api/workspace/open\")]\nfn api_workspace_open(path str)";
        let changed = "#[api(\n    path = \"/api/workspace/open\",\n    method = \"POST\",\n)] pub fn api_workspace_open (path str)";
        let mut source = SOURCE.replace(original, changed);
        assert_ne!(source, SOURCE, "exercise a distinct source shape");
        source.push_str(
            "\n#[rs]\n#[api(method = \"POST\", path = \"/api/unavailable\")]\n\
             fn unavailable(path str) int { return 9 }\n",
        );
        assert_workspace_open(&source);
    }

    fn assert_workspace_open(source: &str) {
        use std::future::Future;
        let scratch = tempfile::tempdir().unwrap();
        let engine = auto_web::av_service::AvServiceEngine::new_with_grants(
            source,
            scratch.path(),
            vec![
                "platform.file".to_string(),
                "platform.file.path".to_string(),
                "platform.mem".to_string(),
            ],
        )
        .expect("the two-route source compiles (one file channel, one text route)");
        // 文本路由读取受检的借用 str 签名。
        assert_eq!(engine.routes().len(), 2, "{:?}", engine.routes());
        let receipt = engine.receipt();

        let workspace = tempfile::tempdir().unwrap();
        let ws = workspace.path().to_string_lossy().replace('\\', "/");

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let mut config = auto_web::http_transport::TransportConfig::from_env();
        config.service = None;
        config.shutdown_drain = Duration::from_millis(200);
        let (stop, shutdown_rx) = tokio::sync::watch::channel(false);
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        tokio::task::LocalSet::new().block_on(&executor, async move {
            let addr = format!("127.0.0.1:{port}");
            let mut service = Box::pin(auto_web::http_server::serve_av(
                engine,
                &addr,
                config,
                shutdown_rx,
            ));
            std::future::poll_fn(|cx| {
                assert!(service.as_mut().poll(cx).is_pending());
                std::task::Poll::Ready(())
            })
            .await;
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                    break;
                }
                assert!(Instant::now() < deadline, "av service never listened");
                std::thread::sleep(Duration::from_millis(20));
            }
            let client = tokio::task::spawn_blocking(move || {
                // (1) 存在的目录 ⇒ 200 {"opened":true}——body 作为借用 str
                // 走 path_attrs_w16 目录检查（授权 platform.file.path）。
                let open = format!(
                    "POST /api/workspace/open HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    ws.len(),
                    ws
                );
                let response = raw_request(port, &open);
                assert!(response.starts_with("HTTP/1.1 200"), "{response}");
                assert_eq!(body_of(&response), "{\"opened\":true}", "{response}");
                // (2) 同一驻留产物、第二请求：不存在的目录 ⇒ 404（按内容分流）。
                let missing = format!("{ws}/no-such-dir-p982");
                let open2 = format!(
                    "POST /api/workspace/open HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    missing.len(),
                    missing
                );
                let response2 = raw_request(port, &open2);
                assert!(response2.starts_with("HTTP/1.1 404"), "{response2}");
                assert_eq!(
                    body_of(&response2),
                    "{\"error\":\"no such directory\"}",
                    "{response2}"
                );
                // (3) 记账：两次都派发到 AV 文本路由；legacy 恒 0。
                assert_eq!(receipt.av_dispatches(), 2);
                assert_eq!(receipt.combined_entry_dispatches(), 2);
                assert_eq!(receipt.legacy_dispatches(), 0);
                assert!(!scratch.path().join("av-service/p983-req.txt").exists());
                eprintln!(
                    "✓ workspace/open receipt: body->borrowed str, dir check by grants, 200/404, av={} legacy=0",
                    receipt.av_dispatches()
                );
                port
            });
            let client_port = tokio::select! {
                port = client => port.expect("workspace open client"),
                _ = &mut service => panic!("av service exited before the client finished"),
            };

            stop.send(true).unwrap();
            service.await.unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if TcpListener::bind(("127.0.0.1", client_port)).is_ok() {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "port never released after shutdown"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        });
    }
}
