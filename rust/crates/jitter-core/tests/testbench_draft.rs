//! 草稿试跑链路回归：`run_test_bench` 旧载荷行为不变；`run_test_bench_resolved`
//! 用已展开的固定 `RequestSpec` 驱动同一执行器，支持主/前置/通知的 options，
//! 响应体上限使用 debug 限额（旧路径仍用 log 限额）。
//!
//! 只使用 127.0.0.1 临时回显服务与临时数据库/配置。

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jitter_core::config::AppConfig;
use jitter_core::db;
use jitter_core::testbench::{run_test_bench, run_test_bench_resolved, ResolvedBenchRequests};
use jitter_core::types::{RedirectMode, RequestOptions, RequestSpec};
use serde_json::{json, Value as Json};

static DB_LOCK: Mutex<()> = Mutex::new(());
static DIR_SEQ: AtomicU32 = AtomicU32::new(0);

struct TestGuard {
    path: std::path::PathBuf,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl Drop for TestGuard {
    fn drop(&mut self) {
        jitter_core::config::set_active_config(AppConfig::default());
        db::close_db();
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(format!("{}-wal", self.path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", self.path.display()));
        let _ = std::fs::remove_dir(self.path.parent().expect("parent"));
    }
}

fn setup(config: AppConfig) -> TestGuard {
    let lock = DB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    jitter_core::config::set_active_config(config);
    let dir = std::env::temp_dir().join(format!(
        "jitter-bench-draft-{}-{}",
        std::process::id(),
        DIR_SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).expect("dir");
    let path = dir.join("app.db");
    db::init_db(Some(path.to_str().unwrap())).expect("db");
    TestGuard { path, _lock: lock }
}

#[derive(Debug, Clone)]
struct Recorded {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Recorded {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == &name.to_ascii_lowercase())
            .map(|(_, value)| value.as_str())
    }
}

struct EchoServer {
    base: String,
    hits: Arc<Mutex<Vec<Recorded>>>,
}

impl EchoServer {
    fn hit_count(&self) -> usize {
        self.hits.lock().expect("hits").len()
    }

    fn requests(&self) -> Vec<Recorded> {
        self.hits.lock().expect("hits").clone()
    }
}

/// 只监听 127.0.0.1 的最小回显服务：记录原始 method/path/headers/body 并返回固定响应。
async fn spawn_echo(status: u16, body: String, delay_ms: u64) -> EchoServer {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let hits: Arc<Mutex<Vec<Recorded>>> = Arc::new(Mutex::new(Vec::new()));
    let served = hits.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let hits = served.clone();
            let body = body.clone();
            tokio::spawn(async move {
                let mut buffer: Vec<u8> = Vec::new();
                let mut temp = [0u8; 4096];
                let mut header_end: Option<usize> = None;
                loop {
                    let n = match socket.read(&mut temp).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buffer.extend_from_slice(&temp[..n]);
                    if header_end.is_none() {
                        header_end = buffer
                            .windows(4)
                            .position(|window| window == b"\r\n\r\n")
                            .map(|index| index + 4);
                    }
                    if let Some(end) = header_end {
                        let head = String::from_utf8_lossy(&buffer[..end]).to_ascii_lowercase();
                        let content_length = head
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length:"))
                            .and_then(|value| value.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if buffer.len() >= end + content_length {
                            break;
                        }
                    }
                    if buffer.len() > 1_000_000 {
                        break;
                    }
                }
                if buffer.is_empty() {
                    return;
                }
                let text = String::from_utf8_lossy(&buffer).to_string();
                let (head, request_body) = match text.split_once("\r\n\r\n") {
                    Some((head, body)) => (head.to_string(), body.to_string()),
                    None => (text.clone(), String::new()),
                };
                let mut lines = head.lines();
                let request_line = lines.next().unwrap_or_default();
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or_default().to_string();
                let path = parts.next().unwrap_or_default().to_string();
                let headers = lines
                    .filter_map(|line| {
                        line.split_once(':')
                            .map(|(key, value)| (key.trim().to_ascii_lowercase(), value.trim().to_string()))
                    })
                    .collect();
                hits.lock().expect("hits").push(Recorded {
                    method,
                    path,
                    headers,
                    body: request_body,
                });
                if delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
                let reason = match status {
                    200 => "OK",
                    403 => "Forbidden",
                    500 => "Internal Server Error",
                    _ => "Status",
                };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.flush().await;
                let _ = socket.shutdown().await;
            });
        }
    });
    EchoServer {
        base: format!("http://127.0.0.1:{port}"),
        hits,
    }
}

fn spec(url: &str, method: &str, headers: &[(&str, &str)], body: Option<&str>) -> RequestSpec {
    let mut map = serde_json::Map::new();
    for (name, value) in headers {
        map.insert((*name).to_string(), Json::String((*value).to_string()));
    }
    RequestSpec {
        url: url.to_string(),
        method: method.to_string(),
        headers: map,
        body: body.map(str::to_string),
        options: Some(RequestOptions::default()),
    }
}

fn with_options(mut request: RequestSpec, options: RequestOptions) -> RequestSpec {
    request.options = Some(options);
    request
}

fn empty_input() -> Json {
    json!({
        "precheck_enabled": false,
        "precheck_weekdays": [],
        "precheck_time_start": "",
        "precheck_time_end": "",
        "precheck_require_ac": false,
        "precheck_require_network": false,
        "precheck_day_type": "",
        "precheck_ip_pattern": "",
        "notify_enabled": false,
        "expect_status": "",
        "expect_body": "",
        "expect_expr": "",
    })
}

fn step<'a>(result: &'a jitter_core::testbench::TestBenchResult, key: &str) -> &'a jitter_core::testbench::TestStep {
    result
        .steps
        .iter()
        .find(|step| step.key == key)
        .unwrap_or_else(|| panic!("missing step {key}: {:?}", result.steps))
}

#[tokio::test]
async fn resolved_main_request_is_sent_verbatim_and_uses_debug_body_limit() {
    let _guard = setup(AppConfig {
        request_timeout_ms: 5000,
        log_body_limit_bytes: 1_000_000,
        debug_body_limit_bytes: 64,
        ..Default::default()
    });
    let target = spawn_echo(200, "A".repeat(1000), 0).await;
    let decoy = spawn_echo(200, "decoy".to_string(), 0).await;

    // 输入里故意放一个指向 decoy 的旧 curl/url：草稿模式必须忽略它们，只发固定 ResolvedRequest。
    let input = json!({
        "curl": format!("curl {}/decoy-curl", decoy.base),
        "url": format!("{}/decoy-url", decoy.base),
        "method": "GET",
        "precheck_enabled": false,
        "notify_enabled": false
    });
    let main = with_options(
        spec(
            &format!("{}/fixed?q=1", target.base),
            "POST",
            &[("X-Resolved", "yes"), ("Content-Type", "application/json")],
            Some(r#"{"fixed":true}"#),
        ),
        RequestOptions {
            timeout_ms: Some(2500),
            proxy: None,
            proxy_authorization: None,
            redirect: Some(RedirectMode::Manual),
            insecure: Some(false),
        },
    );
    let result = run_test_bench_resolved(
        &input,
        &ResolvedBenchRequests {
            main,
            precheck: None,
            notify: None,
        },
        64,
    )
    .await;

    assert_eq!(decoy.hit_count(), 0, "旧 curl/url 不得覆盖固定 ResolvedRequest");
    let requests = target.requests();
    assert_eq!(requests.len(), 1, "主请求只发一次");
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/fixed?q=1");
    assert_eq!(requests[0].header("x-resolved"), Some("yes"));
    assert_eq!(requests[0].body, r#"{"fixed":true}"#);

    assert!(result.summary.matched, "2xx 命中");
    assert_eq!(result.summary.status, Some(200));
    let main_step = step(&result, "main");
    assert_eq!(main_step.status, "ok");
    let response = main_step.response.as_ref().expect("response");
    assert!(response.truncated, "草稿试跑必须按 debugBodyLimitBytes 截断");
    assert_eq!(response.body.len(), 64, "截断后只保留 debug 限额内字节");
    assert_eq!(response.status, Some(200));
    assert_eq!(
        main_step.request.as_ref().expect("request").url,
        format!("{}/fixed?q=1", target.base)
    );
    // 解析步骤描述的是固定请求的传输配置（timeout/redirect 等 options 来自 ResolvedRequest）。
    let parse = step(&result, "parse");
    assert_eq!(parse.title, "解析请求");
    assert!(parse.detail.contains("超时 2500 ms"), "detail=${}", parse.detail);
    assert!(parse.detail.contains("不跟随重定向"), "detail=${}", parse.detail);
}

#[tokio::test]
async fn old_payload_still_uses_log_body_limit_and_curl_fields() {
    let _guard = setup(AppConfig {
        request_timeout_ms: 5000,
        log_body_limit_bytes: 64,
        debug_body_limit_bytes: 1_000_000,
        ..Default::default()
    });
    let target = spawn_echo(200, "B".repeat(1000), 0).await;

    // 旧载荷：与改之前完全相同的 JSON（curl 优先），必须仍用 logBodyLimitBytes=64。
    let input = json!({
        "curl": format!("curl -X POST {}/old -H 'X-Old: 1' --data-raw 'legacy'", target.base),
        "expect_status": 200
    });
    let result = run_test_bench(&input).await;
    let requests = target.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/old");
    assert_eq!(requests[0].header("x-old"), Some("1"));
    assert_eq!(requests[0].body, "legacy");
    let response = step(&result, "main").response.as_ref().expect("response");
    assert!(response.truncated, "旧载荷仍按 logBodyLimitBytes 截断");
    assert_eq!(response.body.len(), 64);
    assert_eq!(step(&result, "parse").title, "解析 curl", "旧载荷步骤标题不变");
    assert!(result.summary.matched);

    // 旧的结构化载荷（无 curl）仍可发送。
    let target2 = spawn_echo(200, "ok".to_string(), 0).await;
    let structured = json!({
        "url": format!("{}/structured", target2.base),
        "method": "PUT",
        "headers": { "X-Structured": "yes" },
        "body": "plain"
    });
    let result = run_test_bench(&structured).await;
    let requests = target2.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "PUT");
    assert_eq!(requests[0].path, "/structured");
    assert_eq!(requests[0].header("x-structured"), Some("yes"));
    assert_eq!(requests[0].body, "plain");
    assert!(result.summary.matched);
}

#[tokio::test]
async fn resolved_notify_is_previewed_unless_send_notify_true_and_keeps_its_own_options() {
    let _guard = setup(AppConfig {
        request_timeout_ms: 5000,
        ..Default::default()
    });
    let main = spawn_echo(200, "ok".to_string(), 0).await;
    let notify = spawn_echo(200, "notified".to_string(), 0).await;
    let decoy = spawn_echo(200, "decoy".to_string(), 0).await;

    let base_input = json!({
        "notify_enabled": true,
        "notify_curl": format!("curl {}/notify-curl", decoy.base),
        "notify_url": format!("{}/notify-url", decoy.base),
        "send_notify": false
    });
    let resolved = ResolvedBenchRequests {
        main: spec(&format!("{}/main", main.base), "GET", &[], None),
        precheck: None,
        notify: Some(with_options(
            spec(
                &format!("{}/notify", notify.base),
                "PUT",
                &[("X-Notify", "resolved")],
                Some("notify-body"),
            ),
            RequestOptions {
                timeout_ms: Some(1234),
                proxy: None,
                proxy_authorization: None,
                redirect: None,
                insecure: None,
            },
        )),
    };

    // sendNotify 缺省 / false：只演练，不发通知。
    let preview = run_test_bench_resolved(&base_input, &resolved, 1024).await;
    assert!(preview.summary.matched);
    assert!(!preview.summary.notify_sent);
    assert_eq!(notify.hit_count(), 0, "未授权时绝不真实发送通知");
    assert_eq!(decoy.hit_count(), 0);
    let notify_step = step(&preview, "notify");
    assert_eq!(notify_step.status, "skip");
    assert!(notify_step.detail.contains("演练模式"), "detail=${}", notify_step.detail);
    assert_eq!(
        notify_step.request.as_ref().expect("preview request").url,
        format!("{}/notify", notify.base),
        "演练展示的是固定通知请求，而不是旧 notify_curl"
    );

    // sendNotify=true：真实发送一次，使用固定通知请求与其自己的 options。
    let mut send_input = base_input.clone();
    send_input["send_notify"] = json!(true);
    let sent = run_test_bench_resolved(&send_input, &resolved, 1024).await;
    assert!(sent.summary.notify_sent);
    assert_eq!(sent.summary.notify_status, Some(200));
    let requests = notify.requests();
    assert_eq!(requests.len(), 1, "通知只真实发送一次");
    assert_eq!(requests[0].method, "PUT");
    assert_eq!(requests[0].path, "/notify");
    assert_eq!(requests[0].header("x-notify"), Some("resolved"));
    assert_eq!(requests[0].body, "notify-body");
    assert_eq!(decoy.hit_count(), 0, "旧 notify_curl 不得覆盖固定通知请求");
    assert_eq!(main.hit_count(), 2, "两次运行各发一次主请求");
}

#[tokio::test]
async fn resolved_precheck_runs_with_its_fixed_request_and_skips_main_when_not_passed() {
    let _guard = setup(AppConfig {
        request_timeout_ms: 5000,
        ..Default::default()
    });
    let main = spawn_echo(200, "ok".to_string(), 0).await;
    let precheck = spawn_echo(403, "denied".to_string(), 0).await;
    let decoy = spawn_echo(200, "decoy".to_string(), 0).await;

    let input = json!({
        "precheck_enabled": true,
        "precheck_curl": format!("curl {}/decoy", decoy.base),
        "precheck_url": format!("{}/decoy-url", decoy.base),
        "precheck_expect_status": 200,
        "precheck_weekdays": [],
        "precheck_time_start": "",
        "precheck_time_end": "",
        "precheck_require_ac": false,
        "precheck_require_network": false,
        "precheck_day_type": "",
        "precheck_ip_pattern": "",
        "expect_status": 200,
        "notify_enabled": false
    });
    let resolved = ResolvedBenchRequests {
        main: spec(&format!("{}/main", main.base), "GET", &[], None),
        precheck: Some(spec(
            &format!("{}/guard", precheck.base),
            "POST",
            &[("X-Precheck", "fixed")],
            Some("check"),
        )),
        notify: None,
    };
    let result = run_test_bench_resolved(&input, &resolved, 1024).await;

    assert_eq!(decoy.hit_count(), 0, "旧 precheck_curl 不得覆盖固定前置请求");
    let requests = precheck.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/guard");
    assert_eq!(requests[0].header("x-precheck"), Some("fixed"));
    assert_eq!(requests[0].body, "check");
    assert_eq!(main.hit_count(), 0, "前置 403 未命中时不得发送主请求");
    assert!(result.summary.skipped);
    assert_eq!(step(&result, "precheck").status, "fail");
    assert_eq!(step(&result, "precheck").response.as_ref().expect("resp").status, Some(403));
    assert_eq!(step(&result, "main").status, "skip");
    assert!(step(&result, "main").response.is_none());
}

#[tokio::test]
async fn resolved_precheck_runs_when_draft_has_only_conditions_and_no_legacy_precheck_fields() {
    let _guard = setup(AppConfig {
        request_timeout_ms: 5000,
        ..Default::default()
    });
    let main = spawn_echo(200, "ok".to_string(), 0).await;
    let precheck = spawn_echo(403, "denied".to_string(), 0).await;

    // 草稿只启用条件 + 固定前置请求：没有 precheck_curl/precheck_url 旧字段，
    // 也没有本地/主机条件。必须仍执行固定前置请求，不能误报「没有配置前置」。
    let input = json!({
        "precheck_enabled": true,
        "precheck_weekdays": [],
        "precheck_time_start": "",
        "precheck_time_end": "",
        "precheck_require_ac": false,
        "precheck_require_network": false,
        "precheck_day_type": "",
        "precheck_ip_pattern": "",
        "precheck_expect_status": "200",
        "precheck_expr": "",
        "expect_status": 200,
        "notify_enabled": false
    });
    let resolved = ResolvedBenchRequests {
        main: spec(&format!("{}/main", main.base), "GET", &[], None),
        precheck: Some(spec(&format!("{}/guard", precheck.base), "GET", &[], None)),
        notify: None,
    };
    let result = run_test_bench_resolved(&input, &resolved, 1024).await;

    let requests = precheck.requests();
    assert_eq!(requests.len(), 1, "固定前置请求必须被真正执行");
    assert_eq!(requests[0].path, "/guard");
    assert_eq!(main.hit_count(), 0, "前置 403 未命中时不得发送主请求");
    assert!(result.summary.skipped, "{:?}", result.summary);
    assert_eq!(step(&result, "precheck").status, "fail");
    assert_eq!(step(&result, "main").status, "skip");
    assert!(result.summary.error.is_none() || result.summary.skipped);
}

#[tokio::test]
async fn resolved_draft_outcome_helpers_and_connection_failure() {
    let _guard = setup(AppConfig {
        request_timeout_ms: 2000,
        ..Default::default()
    });
    // 主请求连接失败：仍算「已尝试发送」，exit 为 failed 而不是 skipped。
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    drop(listener); // 释放端口，连接会被拒绝。
    let resolved = ResolvedBenchRequests {
        main: spec(&format!("http://127.0.0.1:{port}/closed"), "GET", &[], None),
        precheck: None,
        notify: None,
    };
    let result = run_test_bench_resolved(&empty_input(), &resolved, 1024).await;
    let main_step = step(&result, "main");
    assert_eq!(main_step.status, "fail");
    let response = main_step.response.as_ref().expect("尝试发送后有响应对象");
    assert!(response.error.is_some());
    assert!(response.status.is_none());
    assert!(!result.summary.skipped);
    assert!(!result.summary.matched);
    assert!(result.summary.error.is_some());
}
