//! 执行引擎：前置判断 → 主请求 → 判定 → 通知，以及全部传输层健壮性。
//!
//! 传输层的行为约定：
//! - 仅幂等请求在连接被重置时重试（最多 2 次，带抖动退避，重试时带 `Connection: close`）
//! - 环境代理探测失败可回退直连；非幂等请求仅在连接尚未建立时回退
//! - 响应体按上限截断（默认 100 KiB），截断的响应不参与正文条件判定
//! - 超时覆盖 ETIMEDOUT 等 socket 错误

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{Map as JsonMap, Value as Json};
use tokio_util::sync::CancellationToken;

use crate::condition::evaluate_condition;
use crate::config::get_active_config;
use crate::db::TaskRow;
use crate::db::{insert_log_with_content, LogContent, NewLogInput};
use crate::guard::{
    evaluate_host_guard, evaluate_local_guard_async, has_host_conditions, local_guard_of,
    HostGuardConfig,
};
use crate::host;
use crate::types::RequestOptions;

/// 传输层重试：仅对幂等请求的「连接被重置」类错误。
const FETCH_RESET_RETRIES: usize = 2;
const FETCH_RETRY_BASE_DELAY_MS: u64 = 150;

/// 环境代理的探测超时：死代理快速失败，然后回退直连。
const PROXY_PROBE_TIMEOUT_MS: u64 = 8_000;

/// 测试请求的安全超时：挂死的 URL 不能阻塞调用方。
pub const TEST_REQUEST_TIMEOUT_MS: i64 = 30_000;

/// 成功判定输入。
pub struct SuccessInput<'a> {
    pub status: Option<i64>,
    pub body: Option<&'a str>,
    pub truncated: bool,
    pub aborted: bool,
    pub error: Option<&'a str>,
    pub expect_status: Option<i64>,
    pub expect_body: Option<&'a str>,
    pub expect_expr: Option<&'a str>,
}

/// 主请求的成功判定：未配置任何条件时要求 2xx。
pub fn evaluate_success(input: &SuccessInput<'_>) -> bool {
    if input.aborted || input.error.is_some() || input.status.is_none() {
        return false;
    }
    let status = input.status.expect("checked");
    if let Some(expect) = input.expect_status {
        if status != expect {
            return false;
        }
    }
    if let Some(expect_body) = input.expect_body {
        if input.truncated {
            return false;
        }
        if input.body.unwrap_or("") != expect_body {
            return false;
        }
    }
    if let Some(expr) = input.expect_expr {
        if input.truncated {
            return false;
        }
        let json = input.body.and_then(|text| serde_json::from_str::<Json>(text).ok());
        let context = crate::condition::ConditionContext {
            json,
            status: Some(status),
            body: input.body.map(str::to_string),
        };
        if !evaluate_condition(expr, &context) {
            return false;
        }
    }
    if input.expect_status.is_none() && input.expect_body.is_none() && input.expect_expr.is_none() {
        return (200..300).contains(&status);
    }
    true
}

/// 前置判断的判定（失败原因必须能写进跳过日志）。
pub struct PrecheckInput<'a> {
    pub status: Option<i64>,
    pub body: Option<&'a str>,
    pub truncated: bool,
    pub aborted: bool,
    pub error: Option<&'a str>,
    pub expect_status: Option<i64>,
    pub expect_expr: Option<&'a str>,
}

pub struct PrecheckVerdict {
    pub passed: bool,
    pub reason: String,
}

pub fn evaluate_precheck(input: &PrecheckInput<'_>) -> PrecheckVerdict {
    if input.aborted {
        return PrecheckVerdict {
            passed: false,
            reason: "条件检查请求被中断".to_string(),
        };
    }
    if let Some(error) = input.error {
        return PrecheckVerdict {
            passed: false,
            reason: format!("条件检查请求失败：{error}"),
        };
    }
    let Some(status) = input.status else {
        return PrecheckVerdict {
            passed: false,
            reason: "条件检查请求没有拿到响应".to_string(),
        };
    };
    if let Some(expect) = input.expect_status {
        if status != expect {
            return PrecheckVerdict {
                passed: false,
                reason: format!("条件检查返回 HTTP {status}，期望 {expect}"),
            };
        }
    }
    if let Some(expr) = input.expect_expr {
        if input.truncated {
            return PrecheckVerdict {
                passed: false,
                reason: "条件检查的响应体超过上限被截断，条件表达式无法判断".to_string(),
            };
        }
        let json = input.body.and_then(|text| serde_json::from_str::<Json>(text).ok());
        let context = crate::condition::ConditionContext {
            json,
            status: Some(status),
            body: input.body.map(str::to_string),
        };
        if !evaluate_condition(expr, &context) {
            return PrecheckVerdict {
                passed: false,
                reason: format!("前置条件不满足：{expr}"),
            };
        }
        return PrecheckVerdict {
            passed: true,
            reason: format!("前置条件满足：{expr}"),
        };
    }
    if input.expect_status.is_none() && !(200..300).contains(&status) {
        return PrecheckVerdict {
            passed: false,
            reason: format!("条件检查返回 HTTP {status}（未配置条件时要求 2xx）"),
        };
    }
    PrecheckVerdict {
        passed: true,
        reason: format!("条件检查通过（HTTP {status}）"),
    }
}

fn looks_like_timeout(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("timed out") || lower.contains("timeout") || lower.contains("etimedout")
}

fn parse_stored_headers(raw: Option<&str>) -> Result<Option<JsonMap<String, Json>>, String> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    if raw.trim().is_empty() {
        return Ok(None);
    }
    let parsed: Json =
        serde_json::from_str(raw).map_err(|error| format!("请求头数据格式损坏: {error}"))?;
    let Some(map) = parsed.as_object() else {
        return Err("请求头数据格式损坏".to_string());
    };
    for (name, value) in map {
        if !value.is_string() {
            return Err(format!("请求头 {name} 的值不是字符串"));
        }
    }
    Ok(Some(map.clone()))
}

/// 从存储的 JSON 读取请求选项（坏数据一律回退默认值）。
pub fn parse_request_options(raw: Option<&str>) -> RequestOptions {
    let Some(raw) = raw else {
        return RequestOptions::default();
    };
    let Ok(Json::Object(record)) = serde_json::from_str::<Json>(raw) else {
        return RequestOptions::default();
    };
    let mut options = RequestOptions::default();
    if let Some(insecure) = record.get("insecure").and_then(|value| value.as_bool()) {
        options.insecure = Some(insecure);
    }
    match record.get("redirect").and_then(|value| value.as_str()) {
        Some("follow") => options.redirect = Some(crate::types::RedirectMode::Follow),
        Some("manual") => options.redirect = Some(crate::types::RedirectMode::Manual),
        _ => {}
    }
    if let Some(timeout) = record.get("timeoutMs").and_then(|value| value.as_i64()) {
        if timeout >= 0 {
            options.timeout_ms = Some(timeout);
        }
    }
    if let Some(proxy) = record.get("proxy").and_then(|value| value.as_str()) {
        let trimmed = proxy.trim();
        if !trimmed.is_empty() {
            options.proxy = Some(trimmed.to_string());
        }
    }
    if let Some(auth) = record
        .get("proxyAuthorization")
        .and_then(|value| value.as_str())
    {
        let trimmed = auth.trim();
        if !trimmed.is_empty() {
            options.proxy_authorization = Some(trimmed.to_string());
        }
    }
    options
}

/// 唯一的请求构造入口：任务存储字段 → `RequestSpec`。
///
/// 测试台的 build_request 产出的就是同一个 `RequestSpec` 形状，两条链路
/// （正式执行 / 试跑）都经 `execute_request` 消费同一份构造与选项逻辑，
/// 避免「正式和试跑行为漂移」。坏数据与历史行为一致：头部解析失败视为无头部、
/// 选项解析失败回退默认值。
pub fn request_spec(
    url: &str,
    method: &str,
    headers: Option<&str>,
    body: Option<&str>,
    options: Option<&str>,
) -> crate::types::RequestSpec {
    crate::types::RequestSpec {
        url: url.to_string(),
        method: method.to_string(),
        headers: parse_stored_headers(headers)
            .unwrap_or(None)
            .unwrap_or_default(),
        body: body.map(str::to_string),
        options: Some(parse_request_options(options)),
    }
}

/// 从任务行的某一组请求列构造 `RequestSpec`（主 / 前置 / 通知共用）。
pub fn request_spec_of(
    url: Option<&str>,
    method: Option<&str>,
    headers: Option<&str>,
    body: Option<&str>,
    options: Option<&str>,
) -> crate::types::RequestSpec {
    request_spec(
        url.unwrap_or(""),
        method.unwrap_or("GET"),
        headers,
        body,
        options,
    )
}

/// 通知真实性判定（纯函数）：只有拿到真实 HTTP 2xx 才算发送成功。
/// 返回 `(sent, 未发送原因)`；500 / 超时 / 网络错误 / 中断一律不算发送。
pub fn classify_notify(
    status: Option<i64>,
    error: Option<&str>,
    aborted: bool,
) -> (bool, Option<String>) {
    let sent =
        matches!(status, Some(code) if (200..300).contains(&code)) && error.is_none() && !aborted;
    if sent {
        return (true, None);
    }
    let reason = match error {
        Some(text) if is_tls_unclean_eof(text) => {
            format!("对端未发送 TLS close_notify 就断开连接（请求可能已送达，请先确认是否已收到通知）：{text}")
        }
        Some(text) => text.to_string(),
        None if aborted => "通知请求被中断".to_string(),
        None => match status {
            Some(code) => format!("通知返回 HTTP {code}"),
            None => "通知没有拿到响应".to_string(),
        },
    };
    (false, Some(reason))
}

/// 传输层执行结果（正式执行与测试台共用）。`headers_json` 保留原始 JSON 字符串，
/// 便于直接落库；需要解析后的 map 时另行反序列化。
#[derive(Debug, Clone)]
pub struct ExecutedRequest {
    pub status: Option<i64>,
    pub headers_json: Option<String>,
    pub body: String,
    pub truncated: bool,
    pub error: Option<String>,
    pub aborted: bool,
    pub duration_ms: i64,
}

fn env_proxy_snapshot() -> BTreeMap<String, String> {
    let mut snapshot = BTreeMap::new();
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
        "NO_PROXY",
        "no_proxy",
    ] {
        if let Ok(value) = std::env::var(key) {
            snapshot.insert(key.to_string(), value);
        }
    }
    if std::env::var_os("REQUEST_METHOD").is_some() {
        snapshot.insert(
            "REQUEST_METHOD".to_string(),
            std::env::var("REQUEST_METHOD").unwrap_or_default(),
        );
    }
    snapshot
}

const CLIENT_CACHE_CAPACITY: usize = 32;
const CLIENT_POOL_MAX_IDLE_PER_HOST: usize = 8;
const CLIENT_POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq)]
enum ProxyConfig {
    Environment(BTreeMap<String, String>),
    Direct,
    Explicit {
        url: String,
        authorization: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ClientKey {
    manual_redirect: bool,
    insecure: bool,
    proxy: ProxyConfig,
}

struct CachedClient {
    key: ClientKey,
    client: reqwest::Client,
}

static HTTP_CLIENT_CACHE: OnceLock<RwLock<Vec<CachedClient>>> = OnceLock::new();

// reqwest 在 send 内部跟随重定向；task-local 避免缓存 client 并发串记中间响应。
tokio::task_local! {
    static REDIRECT_RESPONSE_SEEN: Arc<AtomicBool>;
}

fn redirect_policy(attempt: reqwest::redirect::Attempt<'_>) -> reqwest::redirect::Action {
    let _ = REDIRECT_RESPONSE_SEEN.try_with(|seen| seen.store(true, Ordering::SeqCst));
    reqwest::redirect::Policy::limited(10).redirect(attempt)
}

fn is_direct_proxy_value(value: &str) -> bool {
    value.trim().eq_ignore_ascii_case("direct")
}

fn is_env_proxy_value(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "env" | "environment"
    )
}

fn proxy_config(options: &RequestOptions, env_proxy: BTreeMap<String, String>) -> ProxyConfig {
    match &options.proxy {
        // 默认直连：任务没有显式配置代理时，不读取 HTTP_PROXY/HTTPS_PROXY 等环境变量。
        // 这样可以避免本机 Clash 等代理把内网/门户请求带偏。
        None => ProxyConfig::Direct,
        Some(value) if is_direct_proxy_value(value) => ProxyConfig::Direct,
        Some(value) if is_env_proxy_value(value) => ProxyConfig::Environment(env_proxy),
        Some(url) => ProxyConfig::Explicit {
            url: url.clone(),
            authorization: options.proxy_authorization.clone(),
        },
    }
}

fn first_env_value<'a>(
    snapshot: &'a BTreeMap<String, String>,
    uppercase: &str,
    lowercase: &str,
) -> Option<&'a str> {
    snapshot
        .get(uppercase)
        .or_else(|| snapshot.get(lowercase))
        .map(String::as_str)
}

fn environment_proxy(
    snapshot: &BTreeMap<String, String>,
    uppercase: &str,
    lowercase: &str,
    https: bool,
    no_proxy: Option<reqwest::NoProxy>,
) -> Option<reqwest::Proxy> {
    let specific = first_env_value(snapshot, uppercase, lowercase).and_then(|value| {
        if https {
            reqwest::Proxy::https(value).ok()
        } else {
            reqwest::Proxy::http(value).ok()
        }
    });
    let fallback = first_env_value(snapshot, "ALL_PROXY", "all_proxy")
        .and_then(|value| reqwest::Proxy::all(value).ok());
    specific.or(fallback).map(|proxy| proxy.no_proxy(no_proxy))
}

fn environment_matcher(
    snapshot: &BTreeMap<String, String>,
) -> hyper_util::client::proxy::matcher::Matcher {
    let mut builder = hyper_util::client::proxy::matcher::Matcher::builder();
    for (uppercase, lowercase) in [
        ("ALL_PROXY", "all_proxy"),
        ("HTTP_PROXY", "http_proxy"),
        ("HTTPS_PROXY", "https_proxy"),
        ("NO_PROXY", "no_proxy"),
    ] {
        if let Some(value) = first_env_value(snapshot, uppercase, lowercase) {
            builder = match uppercase {
                "ALL_PROXY" => builder.all(value),
                "HTTP_PROXY" => builder.http(value),
                "HTTPS_PROXY" => builder.https(value),
                "NO_PROXY" => builder.no(value),
                _ => unreachable!(),
            };
        }
    }
    builder.build()
}

fn environment_has_proxy(snapshot: &BTreeMap<String, String>, url: &str) -> bool {
    if snapshot.contains_key("REQUEST_METHOD") {
        return false;
    }
    url.parse::<http::Uri>()
        .ok()
        .is_some_and(|uri| environment_matcher(snapshot).intercept(&uri).is_some())
}

/// 展开错误链：reqwest 的顶层信息只有「error sending request」，
/// 底层原因（DNS / TCP / TLS / 代理）在 source 里，逐层拼上便于排查。
fn error_text(error: &dyn std::error::Error) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let text = cause.to_string();
        if !text.is_empty() && !message.contains(&text) {
            message.push_str("：");
            message.push_str(&text);
        }
        source = cause.source();
    }
    message
}

fn build_client(key: &ClientKey) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .pool_max_idle_per_host(CLIENT_POOL_MAX_IDLE_PER_HOST)
        .pool_idle_timeout(CLIENT_POOL_IDLE_TIMEOUT);
    if key.manual_redirect {
        builder = builder.redirect(reqwest::redirect::Policy::none());
    } else {
        builder = builder.redirect(reqwest::redirect::Policy::custom(redirect_policy));
    }
    // 任务级 -k 优先；未指定时跟随全局「默认跳过 TLS 校验」设置（默认开）。
    if key.insecure {
        builder = builder.danger_accept_invalid_certs(true);
    }
    match &key.proxy {
        ProxyConfig::Environment(snapshot) => {
            builder = builder.no_proxy();
            if !snapshot.contains_key("REQUEST_METHOD") {
                let no_proxy = first_env_value(snapshot, "NO_PROXY", "no_proxy")
                    .and_then(reqwest::NoProxy::from_string);
                if let Some(proxy) = environment_proxy(
                    snapshot,
                    "HTTP_PROXY",
                    "http_proxy",
                    false,
                    no_proxy.clone(),
                ) {
                    builder = builder.proxy(proxy);
                }
                if let Some(proxy) =
                    environment_proxy(snapshot, "HTTPS_PROXY", "https_proxy", true, no_proxy)
                {
                    builder = builder.proxy(proxy);
                }
            }
        }
        ProxyConfig::Direct => {
            builder = builder.no_proxy();
        }
        ProxyConfig::Explicit { url, authorization } => {
            let proxy_url =
                reqwest::Url::parse(url).map_err(|error| format!("代理地址无效：{error}"))?;
            if !matches!(proxy_url.scheme(), "http" | "https") {
                return Err(format!(
                    "不支持的代理协议：{}（仅支持 http / https）",
                    proxy_url.scheme()
                ));
            }
            let mut proxy = reqwest::Proxy::all(proxy_url).map_err(|error| error.to_string())?;
            if let Some(authorization) = authorization {
                if let Ok(value) = reqwest::header::HeaderValue::from_str(authorization) {
                    proxy = proxy.custom_http_auth(value);
                }
            }
            builder = builder.proxy(proxy);
        }
    }
    builder.build().map_err(|error| error.to_string())
}

fn client_for(
    options: &RequestOptions,
    default_insecure: bool,
    proxy: ProxyConfig,
) -> Result<reqwest::Client, String> {
    let key = ClientKey {
        manual_redirect: matches!(options.redirect, Some(crate::types::RedirectMode::Manual)),
        insecure: options.insecure.unwrap_or(default_insecure),
        proxy,
    };
    let cache = HTTP_CLIENT_CACHE.get_or_init(|| RwLock::new(Vec::new()));
    if let Some(client) = cache
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .find(|entry| entry.key == key)
        .map(|entry| entry.client.clone())
    {
        return Ok(client);
    }

    let client = build_client(&key)?;
    let mut cache = cache
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(client) = cache
        .iter()
        .find(|entry| entry.key == key)
        .map(|entry| entry.client.clone())
    {
        return Ok(client);
    }
    if cache.len() >= CLIENT_CACHE_CAPACITY {
        cache.remove(0);
    }
    cache.push(CachedClient {
        key,
        client: client.clone(),
    });
    Ok(client)
}

fn describe_error(error: &str, aborted: bool) -> String {
    if aborted {
        return "请求已中断".to_string();
    }
    error.to_string()
}

/// 判断错误是不是「连接被重置」这一类传输层失败。
///
/// 长间隔任务（每天一次的通知）经常撞上服务端把空闲 keep-alive 连接悄悄关掉：
/// 下一次请求写进半关闭的 socket，响应头还没到就被重置。
/// 只有这一类错误才值得重试——DNS / TLS / HTTP 状态码 / 正文错误都不是传输层抖动，
/// 重试它们只会把一次失败放大成多次。
fn is_connection_reset_error(message: &str) -> bool {
    let lower = message.to_lowercase();
    // 超时是另一回事（由调用方的超时预算负责），不当作重置。
    if lower.contains("timed out") || lower.contains("timeout") || lower.contains("etimedout") {
        return false;
    }
    lower.contains("connection reset")
        || lower.contains("econnreset")
        || lower.contains("epipe")
        || lower.contains("connection closed before message completed")
        || lower.contains("socket connection was closed unexpectedly")
}

/// 对端没有按 TLS 规范发送 close_notify 就断开连接。
///
/// 一些网关/CDN/老旧服务会这样关闭连接：HTTP 层其实已经处理完请求，
/// 但 rustls 会报 unexpected EOF。对幂等请求值得重试；如果响应正文已经
/// 按 Content-Length 接收完整，或者本来就是 Connection: close 定界，也可以当作正常结束。
fn is_tls_unclean_eof(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("close_notify")
        || lower.contains("unexpected-eof")
        || lower.contains("unexpected eof")
}

fn is_retryable_transport_error(message: &str) -> bool {
    is_connection_reset_error(message) || is_tls_unclean_eof(message)
}

fn response_body_may_end_at_eof(
    headers: &serde_json::Map<String, Json>,
    buffered_len: usize,
) -> bool {
    if let Some(value) = headers.get("content-length") {
        let expected = value
            .as_str()
            .map(str::trim)
            .and_then(|text| text.parse::<u64>().ok());
        return expected.is_some_and(|length| buffered_len as u64 >= length);
    }
    // 没有长度也没分块：HTTP/1.1 由关闭连接定界，EOF 本来就是这个 body 的结尾。
    !headers.contains_key("transfer-encoding")
}

/// 0–79ms 的抖动：多个任务同时撞上重置时不要一起重试。
fn retry_jitter_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.subsec_nanos() as u64)
        .unwrap_or(0)
        % 80
}

#[allow(clippy::too_many_arguments)]
async fn perform_request(
    url: &str,
    method: &str,
    raw_headers: Option<&str>,
    body: Option<&str>,
    cancel: &CancellationToken,
    options: &RequestOptions,
    default_timeout_ms: i64,
    body_limit: usize,
    default_insecure: bool,
) -> ExecutedRequest {
    let started = Instant::now();
    let mut status: Option<i64> = None;
    let mut headers_json: Option<String> = None;
    let mut response_body = String::new();
    let mut truncated = false;
    let mut error: Option<String> = None;
    let mut aborted = false;

    let timeout_ms = options.timeout_ms.unwrap_or(default_timeout_ms);
    let headers = parse_stored_headers(raw_headers).unwrap_or(None);

    // 表单里写的是中文，发出去之前统一 percent-encode：请求行必须是纯 ASCII。
    // 任务配置与执行记录里仍然保留中文原样，用户看到的还是自己写的样子。
    let request_url = crate::curl_parser::encode_url_for_request(url);

    // 只有任务显式配置了 env/environment 代理时才读取环境变量；
    // 未配置代理的请求一律直连。
    let use_env_proxy = options
        .proxy
        .as_deref()
        .is_some_and(is_env_proxy_value);
    let env_proxy = if use_env_proxy {
        env_proxy_snapshot()
    } else {
        BTreeMap::new()
    };
    let has_env_proxy = environment_has_proxy(&env_proxy, &request_url);
    let proxy = proxy_config(options, env_proxy);
    let request_method =
        reqwest::Method::from_bytes(method.as_bytes()).unwrap_or(reqwest::Method::GET);
    let repeatable = matches!(
        request_method,
        reqwest::Method::GET
            | reqwest::Method::HEAD
            | reqwest::Method::OPTIONS
            | reqwest::Method::PUT
            | reqwest::Method::DELETE
    );
    let first_timeout_ms =
        if has_env_proxy && (timeout_ms <= 0 || timeout_ms > PROXY_PROBE_TIMEOUT_MS as i64) {
            PROXY_PROBE_TIMEOUT_MS as i64
        } else {
            timeout_ms
        };

    let mut caught: Option<String> = None;
    let mut did_proxy_fallback = false;
    let mut last_timeout_ms = first_timeout_ms;

    'rounds: for round in 0..2usize {
        if cancel.is_cancelled() {
            aborted = true;
            caught = Some("请求已中断".to_string());
            break;
        }
        let active_timeout_ms = if round == 0 {
            first_timeout_ms
        } else {
            timeout_ms
        };
        last_timeout_ms = active_timeout_ms;
        status = None;
        headers_json = None;
        response_body = String::new();
        truncated = false;
        aborted = false;

        let active_proxy = if did_proxy_fallback {
            ProxyConfig::Direct
        } else {
            proxy.clone()
        };
        let client = match client_for(options, default_insecure, active_proxy) {
            Ok(client) => client,
            Err(message) => {
                caught = Some(message);
                break;
            }
        };
        let mut request_not_sent = false;
        // 每次重试都要重建请求（RequestBuilder 不能克隆），
        // 所以把「组装请求」做成一个闭包，重试时带上 Connection: close。
        let build_request = |close: bool| {
            let mut request = client.request(request_method.clone(), request_url.as_str());
            if let Some(map) = &headers {
                for (name, value) in map {
                    if let (Ok(name), Ok(value)) = (
                        reqwest::header::HeaderName::try_from(name.as_str()),
                        reqwest::header::HeaderValue::from_str(value.as_str().unwrap_or_default()),
                    ) {
                        request = request.header(name, value);
                    }
                }
            }
            if let Some(text) = body {
                request = request.body(text.to_string());
            }
            if close {
                // 重试带 Connection: close，避免复用半关闭的 keep-alive 连接。
                request = request.header(reqwest::header::CONNECTION, "close");
            }
            request
        };

        let timeout_duration = if active_timeout_ms > 0 {
            Some(Duration::from_millis(active_timeout_ms as u64))
        } else {
            None
        };

        let redirect_response_seen = Arc::new(AtomicBool::new(false));
        let attempt = async {
            // 传输层重试：只对幂等请求的「连接被重置」这一类错误。
            // 响应头未到达不能证明请求未送达，POST/PATCH 重发可能重复执行。
            let mut send_attempt = 0usize;
            let response = loop {
                let builder = build_request(round > 0 || send_attempt > 0);
                request_not_sent = false;
                match REDIRECT_RESPONSE_SEEN
                    .scope(redirect_response_seen.clone(), builder.send())
                    .await
                {
                    Ok(response) => {
                        break response;
                    }
                    Err(error) => {
                        request_not_sent = error.is_connect();
                        let message = error_text(&error);
                        if !repeatable
                            || send_attempt >= FETCH_RESET_RETRIES
                            || redirect_response_seen.load(Ordering::SeqCst)
                            || !is_retryable_transport_error(&message)
                        {
                            return Err(message);
                        }
                        send_attempt += 1;
                        // 小幅抖动退避；等待可被中断，停止/超时仍然灵敏。
                        let delay =
                            FETCH_RETRY_BASE_DELAY_MS * send_attempt as u64 + retry_jitter_ms();
                        tracing::warn!(
                            "[jitter] 连接中断，{delay} ms 后重试（第 {send_attempt} 次）"
                        );
                        tokio::select! {
                            _ = cancel.cancelled() => return Err("cancelled".to_string()),
                            _ = tokio::time::sleep(Duration::from_millis(delay)) => {}
                        }
                    }
                }
            };
            let status_value = response.status().as_u16() as i64;
            let mut header_map = JsonMap::new();
            for (name, value) in response.headers() {
                if let Ok(text) = value.to_str() {
                    header_map.insert(name.to_string(), Json::String(text.to_string()));
                }
            }
            let headers_json_value = Json::Object(header_map.clone()).to_string();
            status = Some(status_value);
            headers_json = Some(headers_json_value.clone());

            // 按上限读正文，超出即截断并断开。
            let mut buffer: Vec<u8> = Vec::new();
            let mut stream = response.bytes_stream();
            let mut is_truncated = false;
            while let Some(next) = stream.next().await {
                let chunk = match next {
                    Ok(chunk) => chunk,
                    Err(error) => {
                        let message = error_text(&error);
                        if is_tls_unclean_eof(&message)
                            && response_body_may_end_at_eof(&header_map, buffer.len())
                        {
                            tracing::warn!(
                                "[jitter] 对端未发送 TLS close_notify，已按正常结束读取响应"
                            );
                            break;
                        }
                        return Err(message);
                    }
                };
                let remaining = body_limit.saturating_sub(buffer.len());
                if chunk.len() > remaining {
                    if remaining > 0 {
                        buffer.extend_from_slice(&chunk[..remaining]);
                    }
                    is_truncated = true;
                    break;
                }
                buffer.extend_from_slice(&chunk);
            }
            Ok::<_, String>((
                status_value,
                headers_json_value,
                String::from_utf8_lossy(&buffer).to_string(),
                is_truncated,
            ))
        };

        let outcome = tokio::select! {
            _ = cancel.cancelled() => Err("cancelled".to_string()),
            result = async {
                match timeout_duration {
                    Some(duration) => match tokio::time::timeout(duration, attempt).await {
                        Ok(inner) => inner,
                        Err(_) => Err(format!("timeout after {} ms", active_timeout_ms)),
                    },
                    None => attempt.await,
                }
            } => result,
        };

        let redirect_response_seen = redirect_response_seen.load(Ordering::SeqCst);
        match outcome {
            Ok((status_value, headers_value, text, is_truncated)) => {
                status = Some(status_value);
                headers_json = Some(headers_value);
                response_body = text;
                truncated = is_truncated;
                caught = None;
                break 'rounds;
            }
            Err(message) => {
                if message == "cancelled" {
                    aborted = true;
                    caught = Some("请求已中断".to_string());
                    break 'rounds;
                }
                caught = Some(message.clone());
                let caller_aborted = cancel.is_cancelled();
                // 环境代理是 best-effort：未拿到响应时可回退直连。
                // 非幂等请求仅在能证明连接尚未建立时回退；超时或复位都可能已送达。
                let can_fallback = round == 0
                    && has_env_proxy
                    && !caller_aborted
                    && status.is_none()
                    && !redirect_response_seen
                    && (repeatable || request_not_sent);
                if can_fallback {
                    did_proxy_fallback = true;
                    tracing::warn!("[jitter] 环境代理探测失败，已改用直连重试");
                    continue 'rounds;
                }
                break 'rounds;
            }
        }
    }

    if let Some(message) = &caught {
        error = if looks_like_timeout(message) {
            Some(format!("请求超时（{last_timeout_ms} ms）"))
        } else {
            Some(describe_error(message, aborted))
        };
    }

    ExecutedRequest {
        status,
        headers_json,
        body: response_body,
        truncated,
        error,
        aborted,
        duration_ms: started.elapsed().as_millis() as i64,
    }
}

/// 测试请求的超时上限必须压过请求自身显式配置的超时（例如 curl `-m 3600`）。
fn apply_timeout_cap(options: &mut RequestOptions, timeout_cap: Option<i64>) {
    let Some(cap) = timeout_cap.filter(|cap| *cap > 0) else {
        return;
    };
    options.timeout_ms = Some(match options.timeout_ms {
        Some(existing) if existing > 0 => existing.min(cap),
        _ => cap,
    });
}

/// 走正式传输链路发送一个 `RequestSpec`：正式执行（`timeout_cap = None`，
/// 跟随全局超时）与测试台（`timeout_cap = Some(TEST_REQUEST_TIMEOUT_MS)`）共用。
/// TLS 行为保持现状：任务级 `-k`（`options.insecure`）优先，未指定时跟随
/// 全局「默认跳过 TLS 校验」开关（`db::get_skip_tls_verify`）。
pub async fn execute_request(
    request: &crate::types::RequestSpec,
    cancel: &CancellationToken,
    timeout_cap: Option<i64>,
) -> ExecutedRequest {
    let config = get_active_config();
    execute_request_with_limit(
        request,
        cancel,
        timeout_cap,
        config.log_body_limit_bytes,
    )
    .await
}

/// 与 `execute_request` 完全同一条传输链路，只把响应体上限显式传入：
/// 正式执行/旧试跑继续用 `logBodyLimitBytes`，草稿试跑用 `debugBodyLimitBytes`。
pub async fn execute_request_with_limit(
    request: &crate::types::RequestSpec,
    cancel: &CancellationToken,
    timeout_cap: Option<i64>,
    body_limit: usize,
) -> ExecutedRequest {
    let config = get_active_config();
    let mut options = request.options.clone().unwrap_or_default();
    apply_timeout_cap(&mut options, timeout_cap);
    let headers_text = Json::Object(request.headers.clone()).to_string();
    let default_insecure = crate::db::blocking(|| Ok(crate::db::get_skip_tls_verify()))
        .await
        .unwrap_or(false);
    perform_request(
        &request.url,
        &request.method,
        Some(&headers_text),
        request.body.as_deref(),
        cancel,
        &options,
        config.request_timeout_ms,
        body_limit,
        default_insecure,
    )
    .await
}

/// 一次性探测请求：与正式执行同一条传输链路，但不写库。
#[derive(Debug, Clone, serde::Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TestRequestOutcome {
    pub status: Option<i64>,
    pub headers: Option<JsonMap<String, Json>>,
    pub body: String,
    pub truncated: bool,
    pub error: Option<String>,
    pub aborted: bool,
    pub duration_ms: i64,
}

pub async fn execute_test_request(request: &crate::types::RequestSpec) -> TestRequestOutcome {
    let result = execute_request(
        request,
        &CancellationToken::new(),
        Some(TEST_REQUEST_TIMEOUT_MS),
    )
    .await;
    let headers = result
        .headers_json
        .and_then(|text| serde_json::from_str::<JsonMap<String, Json>>(&text).ok());
    TestRequestOutcome {
        status: result.status,
        headers,
        body: result.body,
        truncated: result.truncated,
        error: result.error,
        aborted: result.aborted,
        duration_ms: result.duration_ms,
    }
}

/// 草稿试跑入口：与 `execute_test_request` 同超时上限/同传输链路，响应体上限可单独配置。
pub async fn execute_test_request_with_limit(
    request: &crate::types::RequestSpec,
    body_limit: usize,
) -> TestRequestOutcome {
    let result = execute_request_with_limit(
        request,
        &CancellationToken::new(),
        Some(TEST_REQUEST_TIMEOUT_MS),
        body_limit,
    )
    .await;
    let headers = result
        .headers_json
        .and_then(|text| serde_json::from_str::<JsonMap<String, Json>>(&text).ok());
    TestRequestOutcome {
        status: result.status,
        headers,
        body: result.body,
        truncated: result.truncated,
        error: result.error,
        aborted: result.aborted,
        duration_ms: result.duration_ms,
    }
}

struct SkipExchange {
    request_url: Option<String>,
    request_method: Option<String>,
    request_headers: Option<String>,
    request_body: Option<String>,
    status: Option<i64>,
    headers_json: Option<String>,
    body: String,
    truncated: bool,
    aborted: bool,
    duration_ms: i64,
}

fn log_content(input: &NewLogInput) -> LogContent {
    LogContent {
        request_url: input.request_url.clone(),
        request_method: input.request_method.clone(),
        request_headers: input.request_headers.clone(),
        request_body: input.request_body.clone(),
        response_headers: input.response_headers.clone(),
        response_body: input.response_body.clone(),
        ..Default::default()
    }
}

/// 一条解释「为什么跳过」的日志。写库失败不再 panic：返回 Err 由调用方
/// 把原因并进 outcome.error（此时 main_log_id 记 0）。
async fn record_skip(
    task: &TaskRow,
    reason: &str,
    exchange: Option<&SkipExchange>,
    source: crate::types::RunSource,
) -> Result<i64, String> {
    let stored_body = exchange.and_then(|exchange| {
        exchange.status.map(|_| {
            if exchange.truncated {
                format!("{}\n[truncated]", exchange.body)
            } else {
                exchange.body.clone()
            }
        })
    });
    let input = NewLogInput {
        task_id: task.id.clone(),
        executed_at: now_ms(),
        request_url: exchange
            .map(|exchange| exchange.request_url.clone())
            .flatten(),
        request_method: exchange
            .map(|exchange| exchange.request_method.clone())
            .flatten(),
        request_headers: exchange
            .map(|exchange| exchange.request_headers.clone())
            .flatten(),
        request_body: exchange
            .map(|exchange| exchange.request_body.clone())
            .flatten(),
        response_status: exchange.map(|exchange| exchange.status).flatten(),
        response_headers: exchange
            .map(|exchange| exchange.headers_json.clone())
            .flatten(),
        response_body: stored_body,
        duration_ms: Some(exchange.map(|exchange| exchange.duration_ms).unwrap_or(0)),
        error: Some(format!(
            "{reason}；已跳过主请求 {} {}",
            task.request_method, task.request_url
        )),
        aborted: exchange
            .map(|exchange| exchange.aborted)
            .unwrap_or(false)
            .into(),
        kind: Some(crate::types::LogKind::Skipped),
        parent_log_id: None,
        matched: Some(0),
        run_source: Some(source.as_str().to_string()),
    };
    let content = log_content(&input);
    crate::db::blocking(move || insert_log_with_content(&input, &content))
        .await
        .map_err(|error| format!("写入跳过日志失败：{error}"))
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// 一次完整执行的结果。
#[derive(Debug, Clone)]
pub struct RunOutcome {
    /// 主日志 id；0 = 日志写入失败（错误已并入 `error`），调用方按 0 处理即可。
    pub main_log_id: i64,
    pub status: Option<i64>,
    pub aborted: bool,
    pub matched: bool,
    /// 前置判断未通过，主请求没有发送。
    pub skipped: bool,
    pub error: Option<String>,
    pub notify_log_id: Option<i64>,
    /// 通知真实发送成功（拿到 HTTP 2xx）。500 / 超时 / 网络错误一律 false。
    pub notify_sent: bool,
    /// 通知请求拿到的 HTTP 状态码（没有响应为 None）。
    pub notify_status: Option<i64>,
    /// 通知未发送成功的原因（发送成功为 None）；含日志写入失败。
    pub notify_error: Option<String>,
    pub duration_ms: i64,
}

/// 跳过分支的 RunOutcome：日志写入失败也不 panic，把原因并进 error。
fn skipped_outcome(
    log_result: Result<i64, String>,
    reason: &str,
    status: Option<i64>,
    aborted: bool,
    duration_ms: i64,
) -> RunOutcome {
    let (main_log_id, error) = match log_result {
        Ok(id) => (id, reason.to_string()),
        Err(db_error) => (0, format!("{reason}；{db_error}")),
    };
    RunOutcome {
        main_log_id,
        status,
        aborted,
        matched: false,
        skipped: true,
        error: Some(error),
        notify_log_id: None,
        notify_sent: false,
        notify_status: None,
        notify_error: None,
        duration_ms,
    }
}

/// 执行一个任务：前置判断 → 主请求 → 判定 → 命中则通知。
///
/// 所有日志写入都不 panic：写库失败时 `main_log_id` 记 0、原因并入 `error`，
/// 通知日志写失败则原因并入 `notify_error`。
pub async fn execute_task_run(
    task: &TaskRow,
    cancel: &CancellationToken,
    source: crate::types::RunSource,
) -> RunOutcome {
    // 前置判断约束定时与开机自动执行：页面「立即执行」是人工触发，跳过所有前置条件。
    // 本地条件零成本；电源 / IP 读本机信息；guard curl 只在配置了的情况下才发。
    if task.precheck_enabled == 1 && !matches!(source, crate::types::RunSource::Manual) {
        let guard_config = local_guard_of(
            task.precheck_weekdays.as_deref(),
            task.precheck_time_start.as_deref(),
            task.precheck_time_end.as_deref(),
            task.precheck_day_type.as_deref(),
        );
        let verdict = evaluate_local_guard_async(&guard_config, now_ms()).await;
        if !verdict.passed {
            tracing::warn!(
                "[jitter] 任务「{}」跳过本次执行：{}",
                task.name,
                verdict.reason
            );
            return skipped_outcome(
                record_skip(task, &verdict.reason, None, source).await,
                &verdict.reason,
                None,
                false,
                0,
            );
        }

        let host_config = HostGuardConfig {
            require_ac_power: task.precheck_require_ac == 1,
            require_network: task.precheck_require_network == 1,
            ip_pattern: task.precheck_ip_pattern.clone(),
        };
        if has_host_conditions(&host_config) {
            let environment = host::current_environment();
            let verdict = evaluate_host_guard(
                &host_config,
                environment.on_ac_power,
                &environment.local_ips,
                &environment.networks,
            );
            if !verdict.passed {
                tracing::warn!(
                    "[jitter] 任务「{}」跳过本次执行：{}",
                    task.name,
                    verdict.reason
                );
                return skipped_outcome(
                    record_skip(task, &verdict.reason, None, source).await,
                    &verdict.reason,
                    None,
                    false,
                    0,
                );
            }
        }

        if let Some(precheck_url) = &task.precheck_url {
            let precheck = run_precheck(task, cancel).await;
            if !precheck.verdict.passed {
                let reason = precheck.verdict.reason.clone();
                tracing::warn!("[jitter] 任务「{}」跳过本次执行：{}", task.name, reason);
                return skipped_outcome(
                    record_skip(
                        task,
                        &reason,
                        Some(&SkipExchange {
                            request_url: Some(precheck_url.clone()),
                            request_method: Some(
                                task.precheck_method
                                    .clone()
                                    .unwrap_or_else(|| "GET".to_string()),
                            ),
                            request_headers: task.precheck_headers.clone(),
                            request_body: task.precheck_body.clone(),
                            status: precheck.status,
                            headers_json: precheck.headers_json,
                            body: precheck.body,
                            truncated: precheck.truncated,
                            aborted: precheck.aborted,
                            duration_ms: precheck.duration_ms,
                        }),
                        source,
                    )
                    .await,
                    &reason,
                    precheck.status,
                    precheck.aborted,
                    precheck.duration_ms,
                );
            }
        }
    }

    // 与测试台共用同一条构造 + 执行链路（request_spec / execute_request）。
    let main_spec = request_spec(
        &task.request_url,
        &task.request_method,
        task.request_headers.as_deref(),
        task.request_body.as_deref(),
        task.request_options.as_deref(),
    );
    let main_executed_at = now_ms();
    let main = execute_request(&main_spec, cancel, None).await;

    let matched = evaluate_success(&SuccessInput {
        status: main.status,
        body: Some(&main.body),
        truncated: main.truncated,
        aborted: main.aborted,
        error: main.error.as_deref(),
        expect_status: task.expect_status,
        expect_body: task.expect_body.as_deref(),
        expect_expr: task.expect_expr.as_deref(),
    });

    let stored_body = match main.status {
        None => None,
        Some(_) if main.truncated => Some(format!("{}\n[truncated]", main.body)),
        Some(_) => Some(main.body.clone()),
    };

    let main_log_input = NewLogInput {
        task_id: task.id.clone(),
        executed_at: main_executed_at,
        request_url: Some(task.request_url.clone()),
        request_method: Some(task.request_method.clone()),
        request_headers: task.request_headers.clone(),
        request_body: task.request_body.clone(),
        response_status: main.status,
        response_headers: main.headers_json.clone(),
        response_body: stored_body,
        duration_ms: Some(main.duration_ms),
        error: main.error.clone(),
        aborted: main.aborted.into(),
        kind: Some(crate::types::LogKind::Task),
        parent_log_id: None,
        matched: Some(if matched { 1 } else { 0 }),
        run_source: Some(source.as_str().to_string()),
    };
    let main_log_content = log_content(&main_log_input);
    let main_log_id = match crate::db::blocking(move || {
        insert_log_with_content(&main_log_input, &main_log_content)
    })
    .await
    {
        Ok(id) => id,
        Err(db_error) => {
            // 主日志写不进去就不发通知（通知日志失去 parent），把两个错误并起来返回。
            let db_error = format!("写入执行日志失败：{db_error}");
            tracing::error!("[jitter] 任务「{}」：{}", task.name, db_error);
            let error = Some(match main.error.as_ref() {
                Some(text) => format!("{text}；{db_error}"),
                None => db_error,
            });
            return RunOutcome {
                main_log_id: 0,
                status: main.status,
                aborted: main.aborted,
                matched,
                skipped: false,
                error,
                notify_log_id: None,
                notify_sent: false,
                notify_status: None,
                notify_error: None,
                duration_ms: main.duration_ms,
            };
        }
    };

    let mut notify_log_id: Option<i64> = None;
    let mut notify_sent = false;
    let mut notify_status: Option<i64> = None;
    let mut notify_error: Option<String> = None;
    if matched && task.notify_enabled == 1 && task.notify_url.is_some() && !cancel.is_cancelled() {
        let notify_executed_at = now_ms();
        let notify_spec = request_spec_of(
            task.notify_url.as_deref(),
            task.notify_method.as_deref(),
            task.notify_headers.as_deref(),
            task.notify_body.as_deref(),
            task.notify_options.as_deref(),
        );
        let notify = execute_request(&notify_spec, cancel, None).await;
        let (sent, reason) =
            classify_notify(notify.status, notify.error.as_deref(), notify.aborted);
        notify_sent = sent;
        notify_status = notify.status;
        notify_error = reason;
        let notify_body = match notify.status {
            None => None,
            Some(_) if notify.truncated => Some(format!("{}\n[truncated]", notify.body)),
            Some(_) => Some(notify.body.clone()),
        };
        let notify_log_input = NewLogInput {
            task_id: task.id.clone(),
            executed_at: notify_executed_at,
            request_url: task.notify_url.clone(),
            request_method: Some(
                task.notify_method
                    .clone()
                    .unwrap_or_else(|| "GET".to_string()),
            ),
            request_headers: task.notify_headers.clone(),
            request_body: task.notify_body.clone(),
            response_status: notify.status,
            response_headers: notify.headers_json.clone(),
            response_body: notify_body,
            duration_ms: Some(notify.duration_ms),
            error: notify.error.clone(),
            aborted: notify.aborted.into(),
            kind: Some(crate::types::LogKind::Notify),
            parent_log_id: Some(main_log_id),
            matched: None,
            run_source: Some(source.as_str().to_string()),
        };
        let notify_log_content = log_content(&notify_log_input);
        match crate::db::blocking(move || {
            insert_log_with_content(&notify_log_input, &notify_log_content)
        })
        .await
        {
            Ok(id) => notify_log_id = Some(id),
            Err(db_error) => {
                let db_error = format!("写入通知日志失败：{db_error}");
                tracing::error!("[jitter] 任务「{}」：{}", task.name, db_error);
                notify_error = Some(match notify_error.take() {
                    Some(text) => format!("{text}；{db_error}"),
                    None => db_error,
                });
            }
        }
    }

    RunOutcome {
        main_log_id,
        status: main.status,
        aborted: main.aborted,
        matched,
        skipped: false,
        error: main.error,
        notify_log_id,
        notify_sent,
        notify_status,
        notify_error,
        duration_ms: main.duration_ms,
    }
}

struct PrecheckRun {
    verdict: PrecheckVerdict,
    status: Option<i64>,
    headers_json: Option<String>,
    body: String,
    truncated: bool,
    aborted: bool,
    duration_ms: i64,
}

/// 前置 curl：与正常执行完全相同的构造 + 传输链路（request_spec / execute_request）。
async fn run_precheck(task: &TaskRow, cancel: &CancellationToken) -> PrecheckRun {
    let spec = request_spec_of(
        task.precheck_url.as_deref(),
        task.precheck_method.as_deref(),
        task.precheck_headers.as_deref(),
        task.precheck_body.as_deref(),
        task.precheck_options.as_deref(),
    );
    let result = execute_request(&spec, cancel, None).await;
    let verdict = evaluate_precheck(&PrecheckInput {
        status: result.status,
        body: Some(&result.body),
        truncated: result.truncated,
        aborted: result.aborted,
        error: result.error.as_deref(),
        expect_status: task.precheck_expect_status,
        expect_expr: task.precheck_expr.as_deref(),
    });
    PrecheckRun {
        verdict,
        status: result.status,
        headers_json: result.headers_json,
        body: result.body,
        truncated: result.truncated,
        aborted: result.aborted,
        duration_ms: result.duration_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 中文（含空格）的 query：代理探测与实际请求必须用同一个 URL 口径。
    ///
    /// 原始 URL 里有空格时 `http::Uri` 解析不了，环境代理会被静默跳过；
    /// 编码之后既能解析、也能命中代理，与真正发出去的请求一致。
    #[test]
    fn the_proxy_probe_uses_the_encoded_url() {
        let mut snapshot = BTreeMap::new();
        snapshot.insert("HTTP_PROXY".to_string(), "http://127.0.0.1:7890".to_string());
        let raw = "http://example.com/api?q=中文 关键词";
        let encoded = crate::curl_parser::encode_url_for_request(raw);
        assert!(
            raw.parse::<http::Uri>().is_err(),
            "带空格的原始 URL 解析不了 http::Uri"
        );
        assert!(
            encoded.parse::<http::Uri>().is_ok(),
            "编码之后必须能解析：http::Uri 只吃 ASCII"
        );
        assert!(
            environment_has_proxy(&snapshot, &encoded),
            "编码后的 URL 必须能命中环境代理"
        );
    }

    static PROXY_ENV_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct ProxyEnvRestore(Vec<(&'static str, Option<std::ffi::OsString>)>);

    impl Drop for ProxyEnvRestore {
        fn drop(&mut self) {
            for (key, value) in &self.0 {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    #[test]
    fn proxy_snapshot_preserves_empty_values_and_request_method() {
        let _lock = PROXY_ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let keys = ["HTTP_PROXY", "http_proxy", "REQUEST_METHOD"];
        let restore = ProxyEnvRestore(
            keys.iter()
                .map(|key| (*key, std::env::var_os(key)))
                .collect(),
        );
        for key in keys {
            std::env::remove_var(key);
        }
        std::env::set_var("http_proxy", "http://127.0.0.1:9");
        std::env::set_var("HTTP_PROXY", "");
        std::env::set_var("REQUEST_METHOD", "GET");

        let snapshot = env_proxy_snapshot();

        assert_eq!(snapshot.get("HTTP_PROXY").map(String::as_str), Some(""));
        assert_eq!(
            snapshot.get("REQUEST_METHOD").map(String::as_str),
            Some("GET")
        );
        drop(restore);
    }

    #[test]
    fn uppercase_proxy_values_override_lowercase_values_in_the_matcher() {
        let mut snapshot = BTreeMap::new();
        snapshot.insert(
            "HTTP_PROXY".to_string(),
            "http://upper.example:8080".to_string(),
        );
        snapshot.insert(
            "http_proxy".to_string(),
            "http://lower.example:8080".to_string(),
        );
        snapshot.insert("HTTPS_PROXY".to_string(), String::new());
        snapshot.insert(
            "https_proxy".to_string(),
            "http://lower.example:8443".to_string(),
        );

        let http_proxy = environment_matcher(&snapshot)
            .intercept(&http::Uri::from_static("http://target.example/task"))
            .unwrap();
        assert_eq!(
            http_proxy.uri().authority().unwrap().as_str(),
            "upper.example:8080"
        );
        assert!(!environment_has_proxy(
            &snapshot,
            "https://target.example/task"
        ));
    }

    #[test]
    fn uppercase_no_proxy_value_controls_bypass_matching() {
        let mut snapshot = BTreeMap::new();
        snapshot.insert(
            "HTTP_PROXY".to_string(),
            "http://proxy.example:8080".to_string(),
        );
        snapshot.insert("NO_PROXY".to_string(), "upper.example".to_string());
        snapshot.insert("no_proxy".to_string(), "lower.example".to_string());

        assert!(!environment_has_proxy(
            &snapshot,
            "http://upper.example/task"
        ));
        assert!(!environment_has_proxy(
            &snapshot,
            "http://sub.upper.example/task"
        ));
        assert!(environment_has_proxy(
            &snapshot,
            "http://lower.example/task"
        ));
    }

    #[test]
    fn no_proxy_matches_ip_networks_and_wildcards() {
        let mut snapshot = BTreeMap::new();
        snapshot.insert(
            "HTTP_PROXY".to_string(),
            "http://proxy.example:8080".to_string(),
        );
        snapshot.insert("NO_PROXY".to_string(), "127.0.0.0/8".to_string());
        assert!(!environment_has_proxy(&snapshot, "http://127.0.0.2/task"));
        assert!(environment_has_proxy(&snapshot, "http://128.0.0.1/task"));
        assert!(environment_has_proxy(&snapshot, "http://any.example/task"));

        snapshot.insert("NO_PROXY".to_string(), "*".to_string());
        assert!(!environment_has_proxy(&snapshot, "http://any.example/task"));
    }

    #[cfg(unix)]
    #[test]
    fn proxy_snapshot_records_non_utf8_request_method_presence() {
        use std::os::unix::ffi::OsStringExt;

        let _lock = PROXY_ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let restore = ProxyEnvRestore(vec![("REQUEST_METHOD", std::env::var_os("REQUEST_METHOD"))]);
        std::env::set_var("REQUEST_METHOD", std::ffi::OsString::from_vec(vec![0xff]));

        let snapshot = env_proxy_snapshot();

        assert!(snapshot.contains_key("REQUEST_METHOD"));
        assert!(!environment_has_proxy(&snapshot, "http://127.0.0.1/task"));
        drop(restore);
    }

    #[cfg(windows)]
    #[test]
    fn proxy_snapshot_records_non_utf8_request_method_presence() {
        use std::os::windows::ffi::OsStringExt;

        let _lock = PROXY_ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let restore = ProxyEnvRestore(vec![("REQUEST_METHOD", std::env::var_os("REQUEST_METHOD"))]);
        std::env::set_var("REQUEST_METHOD", std::ffi::OsString::from_wide(&[0xd800]));

        let snapshot = env_proxy_snapshot();

        assert!(snapshot.contains_key("REQUEST_METHOD"));
        assert!(!environment_has_proxy(&snapshot, "http://127.0.0.1/task"));
        drop(restore);
    }

    #[test]
    fn recognizes_connection_reset_failures() {
        assert!(is_connection_reset_error(
            "error sending request for url (https://x/): connection reset by peer"
        ));
        assert!(is_connection_reset_error("ECONNRESET"));
        assert!(is_connection_reset_error("EPIPE"));
        assert!(is_connection_reset_error(
            "connection closed before message completed"
        ));
        assert!(is_connection_reset_error(
            "socket connection was closed unexpectedly"
        ));
    }

    #[test]
    fn does_not_retry_other_failures() {
        // 超时不是重置：交给超时预算处理，不要重复打请求。
        assert!(!is_connection_reset_error("operation timed out"));
        assert!(!is_connection_reset_error("timeout after 30000 ms"));
        assert!(!is_connection_reset_error("ETIMEDOUT"));
        // DNS / TLS / 普通错误都不重试。
        assert!(!is_connection_reset_error(
            "dns error: failed to lookup address"
        ));
        assert!(!is_connection_reset_error("certificate verify failed"));
        assert!(!is_connection_reset_error(""));
    }

    #[test]
    fn retry_jitter_stays_in_range() {
        for _ in 0..50 {
            assert!(retry_jitter_ms() < 80);
        }
    }

    #[test]
    fn classify_notify_only_accepts_2xx() {
        // 2xx → 已发送。
        assert_eq!(classify_notify(Some(200), None, false), (true, None));
        assert_eq!(classify_notify(Some(204), None, false), (true, None));
        // 500 → 未发送，原因带状态码。
        let (sent, reason) = classify_notify(Some(500), None, false);
        assert!(!sent);
        assert!(reason.unwrap().contains("500"));
        // 网络/超时错误 → 未发送，原因是错误本身。
        let (sent, reason) = classify_notify(None, Some("请求超时（30000 ms）"), false);
        assert!(!sent);
        assert!(reason.unwrap().contains("请求超时"));
        let (sent, reason) = classify_notify(
            None,
            Some("peer closed connection without sending TLS close_notify: unexpected-eof"),
            false,
        );
        assert!(!sent);
        let reason = reason.unwrap();
        assert!(reason.contains("可能已送达"), "{reason}");
        assert!(reason.contains("close_notify"), "{reason}");
        // 中断 / 无响应。
        let (sent, _) = classify_notify(None, None, true);
        assert!(!sent);
        let (sent, reason) = classify_notify(None, None, false);
        assert!(!sent);
        assert!(reason.unwrap().contains("没有拿到响应"));
    }

    #[test]
    fn request_spec_falls_back_on_broken_data() {
        // 坏头部 JSON / 坏选项 JSON：与历史行为一致（忽略头部、回退默认选项）。
        let spec = request_spec("http://x", "GET", Some("{bad"), Some("b"), Some("{"));
        assert!(spec.headers.is_empty());
        assert_eq!(spec.body.as_deref(), Some("b"));
        assert_eq!(spec.options, Some(RequestOptions::default()));
        // 正常数据原样保留。
        let spec = request_spec(
            "http://x",
            "POST",
            Some(r#"{"A":"1"}"#),
            None,
            Some(r#"{"timeoutMs":1234,"insecure":true}"#),
        );
        assert_eq!(spec.headers["A"], Json::from("1"));
        let options = spec.options.unwrap();
        assert_eq!(options.timeout_ms, Some(1234));
        assert_eq!(options.insecure, Some(true));

        // 显式保存的 insecure=false 不能被忽略，否则会回落到全局跳过校验。
        let spec = request_spec(
            "http://x",
            "GET",
            None,
            None,
            Some(r#"{"insecure":false}"#),
        );
        assert_eq!(spec.options.unwrap().insecure, Some(false));
    }

    #[test]
    fn timeout_cap_clamps_explicit_request_timeout() {
        let mut options = RequestOptions {
            timeout_ms: Some(3_600_000),
            ..Default::default()
        };
        apply_timeout_cap(&mut options, Some(TEST_REQUEST_TIMEOUT_MS));
        assert_eq!(options.timeout_ms, Some(TEST_REQUEST_TIMEOUT_MS));

        let mut options = RequestOptions {
            timeout_ms: Some(1_000),
            ..Default::default()
        };
        apply_timeout_cap(&mut options, Some(TEST_REQUEST_TIMEOUT_MS));
        assert_eq!(options.timeout_ms, Some(1_000), "更短的用户超时保持不变");

        let mut options = RequestOptions {
            timeout_ms: Some(0),
            ..Default::default()
        };
        apply_timeout_cap(&mut options, Some(TEST_REQUEST_TIMEOUT_MS));
        assert_eq!(options.timeout_ms, Some(TEST_REQUEST_TIMEOUT_MS));
    }
}
