//! 访问密码的 HTTP 层：Cookie、登录接口、鉴权中间件、防爆破。
//!
//! 领域逻辑（哈希、会话表）在 `jitter_core::auth`，这里只做「HTTP 上的那点事」，
//! 外加一个进程内的登录失败限速器。
//!
//! ## 设计要点
//!
//! - 只有 `authMode = enabled` 才拦人；`disabled`（默认）时中间件直接放行，
//!   所有接口的行为与没有这个功能时逐字节一致。
//! - 白名单只有三类：静态页面（登录页自己要能加载）、`/api/health`（探活用）、
//!   `/api/auth/status` + `/api/auth/login`（登录入口本身）。
//! - 失败方向：读库失败按「放行」处理（见 `require_session` 里的注释）。
//! - 密码永远不进日志、不回显、不进错误文案；错误文案统一成「密码不正确」。
//! - **所有数据库访问都走 `jitter_core::db::blocking`**：SQLite 是同步 API，
//!   直接在 handler / 中间件里调用会堵住 tokio worker（本项目只开 2 个），
//!   这是仓库既有约定，不要图省事直接调同步函数。

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{LazyLock, Mutex};

use axum::extract::{ConnectInfo, Path, Request};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json as AxumJson, Router};
use serde::Deserialize;
use serde_json::{json, Value as Json};

use jitter_core::auth::{self, AuthMode, SessionCheck};
use jitter_core::config::get_active_config;
use jitter_core::db::{self, AuthSession, DbError};

/// 会话 Cookie 名。改名等于让所有已登录的人重新登录，不要随意动。
pub const COOKIE_NAME: &str = "jitter_session";

/// Cookie 的 `Max-Age`（秒）：30 天，与 `auth::SESSION_TTL_MS` 对齐。
const SESSION_COOKIE_MAX_AGE_SECS: i64 = auth::SESSION_TTL_MS / 1000;

/// 限速表上限。超过就清理陈旧条目，避免长期运行时这张表无限涨。
const MAX_LIMITER_ENTRIES: usize = 4096;

/// 一小时没再失败过的条目视为陈旧，可回收。
const LIMITER_IDLE_MS: i64 = 60 * 60 * 1000;

/// 第几次失败开始锁、锁多久（毫秒）。
///
/// 只按 IP 计，不做全局锁：内网同事手滑输错几次不该连锁到别人。
fn lock_duration_ms(failures: u32) -> i64 {
    match failures {
        f if f >= 20 => 15 * 60 * 1000,
        f if f >= 10 => 5 * 60 * 1000,
        f if f >= 5 => 60 * 1000,
        _ => 0,
    }
}

#[derive(Debug, Clone, Copy)]
struct Attempt {
    failures: u32,
    locked_until_ms: i64,
    last_failure_ms: i64,
    /// 已经放行、正在校验密码的并发请求数。
    in_flight: u32,
}

/// 同一来源同时在途尝试 + 已失败次数达到这个数就暂缓继续校验，
/// 防止并发请求同时穿过「锁定检查」绕开五次上限。
const MAX_ATTEMPTS_WINDOW: u32 = 5;

static LIMITER: LazyLock<Mutex<HashMap<String, Attempt>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 表满了就回收一小时的陈旧条目；还是太多就整体清空。
///
/// 限速是「尽力而为」而不是账本：清空的代价只是极少数人会少锁一次，
/// 留着无限涨的代价是常驻进程慢慢吃掉内存。
fn prune_limiter(guard: &mut HashMap<String, Attempt>, now: i64) {
    if guard.len() < MAX_LIMITER_ENTRIES {
        return;
    }
    guard.retain(|_, attempt| now.saturating_sub(attempt.last_failure_ms) < LIMITER_IDLE_MS);
    if guard.len() >= MAX_LIMITER_ENTRIES {
        guard.clear();
    }
}

enum AttemptSlot {
    Reserved,
    Locked(i64),
}

/// 在验证密码之前原子占一个尝试名额。
///
/// 并发请求同时到达时，如果都先检查再验证，五次上限会被并发绕过；
/// 这里把「失败次数 + 在途次数」一起限制在 5 以内。
fn reserve_attempt(key: &str, now: i64) -> AttemptSlot {
    let mut guard = LIMITER.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    prune_limiter(&mut guard, now);
    let entry = guard.entry(key.to_string()).or_insert(Attempt {
        failures: 0,
        locked_until_ms: 0,
        last_failure_ms: now,
        in_flight: 0,
    });
    // 上一轮已经锁完、又过了一阵才来试：重新计数。
    if entry.locked_until_ms > 0 && entry.locked_until_ms <= now {
        entry.failures = 0;
        entry.locked_until_ms = 0;
    }
    if entry.locked_until_ms > now {
        return AttemptSlot::Locked(entry.locked_until_ms - now);
    }
    if entry.failures + entry.in_flight >= MAX_ATTEMPTS_WINDOW {
        // 并发名额满了：让调用方稍后重试，不把真正的锁定时间拉长。
        return AttemptSlot::Locked(1_000);
    }
    entry.in_flight = entry.in_flight.saturating_add(1);
    AttemptSlot::Reserved
}

/// 结束一次已占名额的尝试；失败时返回 (剩余可试次数, 锁定时长)。
fn finish_attempt(key: &str, now: i64, outcome: Option<bool>) -> Option<(u32, i64)> {
    let mut guard = LIMITER.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let entry = guard.get_mut(key)?;
    entry.in_flight = entry.in_flight.saturating_sub(1);
    match outcome {
        None => None,
        Some(true) => {
            entry.failures = 0;
            entry.locked_until_ms = 0;
            Some((MAX_ATTEMPTS_WINDOW, 0))
        }
        Some(false) => {
            if entry.locked_until_ms > 0 && entry.locked_until_ms <= now {
                entry.failures = 0;
                entry.locked_until_ms = 0;
            }
            entry.failures = entry.failures.saturating_add(1);
            entry.last_failure_ms = now;
            let lock_ms = lock_duration_ms(entry.failures);
            if lock_ms > 0 {
                entry.locked_until_ms = now + lock_ms;
            }
            let remaining = if entry.failures >= MAX_ATTEMPTS_WINDOW {
                0
            } else {
                MAX_ATTEMPTS_WINDOW - entry.failures
            };
            Some((remaining, lock_ms))
        }
    }
}

#[cfg(test)]
fn clear_failures(key: &str) {
    let mut guard = LIMITER.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.remove(key);
}

// ---------------------------------------------------------------------------
// 数据库访问：统一走阻塞池
// ---------------------------------------------------------------------------

/// 校验会话（含过期清理与滑动续期），在阻塞池里跑。
async fn check_session(
    token: String,
    ip: Option<String>,
    bind_ip: bool,
) -> Result<SessionCheck, DbError> {
    db::blocking(move || auth::check_session(&token, ip.as_deref(), bind_ip)).await
}

async fn verify_password(password: String) -> Result<bool, DbError> {
    // Argon2 一次约 30–80ms 的纯 CPU：必须离开 async worker。
    db::blocking(move || auth::verify_password(&password)).await
}

async fn start_session(
    ip: Option<String>,
    user_agent: Option<String>,
) -> Result<String, DbError> {
    db::blocking(move || auth::start_session(ip.as_deref(), user_agent.as_deref())).await
}

async fn set_password(password: String) -> Result<(), DbError> {
    db::blocking(move || auth::set_password(&password)).await
}

async fn end_other_sessions(token: String) -> Result<(), DbError> {
    db::blocking(move || {
        auth::end_other_sessions(&token);
        Ok(())
    })
    .await
}

async fn end_session(token: String) {
    db::blocking(move || {
        auth::end_session(&token);
        Ok(())
    })
    .await
    .ok();
}

async fn disable_password() -> Result<(), DbError> {
    db::blocking(auth::disable).await
}

async fn password_updated_at() -> Result<Option<i64>, DbError> {
    db::blocking(auth::password_updated_at).await
}

async fn auth_sessions() -> Result<Vec<AuthSession>, DbError> {
    db::blocking(auth::list_sessions).await
}

async fn delete_session(token_hash: String) -> Result<(), DbError> {
    db::blocking(move || db::delete_auth_session(&token_hash)).await
}

// ---------------------------------------------------------------------------
// Cookie 与响应
// ---------------------------------------------------------------------------

/// 对端 IP 的字符串形式。
///
/// 开了 `trustProxy` 才读 `X-Forwarded-For` 的第一段：只有在内网、且只有反代能连到
/// 本服务时这个配置才成立，否则任何人都能伪造它，IP 绑定就形同虚设。
fn peer_ip(peer: Option<ConnectInfo<SocketAddr>>, headers: &HeaderMap, trust_proxy: bool) -> Option<String> {
    if trust_proxy {
        if let Some(forwarded) = headers
            .get("x-forwarded-for")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(',').next())
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
        {
            // 只接受合法 IP，避免把任意字符串写进会话记录。
            if forwarded.parse::<IpAddr>().is_ok() {
                return Some(forwarded.to_string());
            }
        }
    }
    // ConnectInfo 缺失只发生在测试或非标准 serve 方式下：返回 None，
    // 调用方会退化成「不做 IP 绑定」而不是报错。
    peer.map(|ConnectInfo(address)| address.ip().to_string())
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    for value in headers.get_all(header::COOKIE) {
        let Ok(text) = value.to_str() else {
            continue;
        };
        for pair in text.split(';') {
            let pair = pair.trim();
            if let Some((key, value)) = pair.split_once('=') {
                if key.trim() == name {
                    let value = value.trim();
                    if !value.is_empty() {
                        return Some(value.to_string());
                    }
                }
            }
        }
    }
    None
}

fn session_cookie(token: &str) -> String {
    let config = get_active_config();
    let mut cookie = format!(
        "{COOKIE_NAME}={token}; Path=/; Max-Age={SESSION_COOKIE_MAX_AGE_SECS}; HttpOnly; SameSite=Strict"
    );
    if config.cookie_secure {
        cookie.push_str("; Secure");
    }
    cookie
}

fn expired_cookie() -> String {
    let config = get_active_config();
    let mut cookie = format!("{COOKIE_NAME}=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict");
    if config.cookie_secure {
        cookie.push_str("; Secure");
    }
    cookie
}

/// 下发 Cookie，并禁止中间层缓存认证结果。
fn with_cookie(payload: Json, cookie: String) -> Response {
    let mut response = AxumJson(payload).into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

fn unauthorized(code: &str, message: &str, hint: &str) -> Response {
    let mut response = (
        StatusCode::UNAUTHORIZED,
        AxumJson(json!({ "error": message, "code": code, "hint": hint })),
    )
        .into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    response
}

fn is_loopback(ip: &str) -> bool {
    ip.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// 是否属于本机请求：回环地址，或绑定具体非回环地址时来源等于该监听地址。
fn is_local_peer_ip(ip: &str) -> bool {
    if is_loopback(ip) {
        return true;
    }
    crate::ACTUAL_BOUND_IP.get().is_some_and(|bound| {
        !bound.is_unspecified() && ip.parse::<IpAddr>().ok().as_ref() == Some(bound)
    })
}

/// 请求头里带的 runtime nonce 是否等于给定 nonce。
fn header_nonce_matches(headers: &HeaderMap, expected: &str) -> bool {
    let Some(value) = headers
        .get(crate::runtime::RUNTIME_NONCE_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return false;
    };
    value == expected
}

/// 不需要登录就能访问的路径。
fn is_public_path(path: &str) -> bool {
    matches!(
        path,
        "/" | "/index.html" | "/api/health" | "/api/auth/status" | "/api/auth/login"
    ) || path.starts_with("/assets/")
}

/// 鉴定中间件：`authMode = enabled` 时，除白名单外一律要求有效会话。
pub async fn require_session(
    peer: Option<ConnectInfo<SocketAddr>>,
    request: Request,
    next: Next,
) -> Response {
    // 默认（disabled）状态：完全直通。这是老用户「升级后什么都没变」的保证。
    // `cached_mode` 是纯内存读（启动时预热、每次改配置都会失效），不在请求路径上碰库。
    if auth::cached_mode() == AuthMode::Disabled {
        return next.run(request).await;
    }
    let path = request.uri().path();
    if is_public_path(path) {
        return next.run(request).await;
    }
    let config = get_active_config();
    let ip = peer_ip(peer, request.headers(), config.trust_proxy);
    // 第二实例交接（`handoff_to_existing_instance`）走的是本机回环、且不带 Cookie：
    // - control / ack / activate 自己会校验 nonce 或只做无数据动作，可以放行；
    // - identity 会返回 nonce，只有携带正确 nonce 的交接方才能读；
    // - events 要求正常登录会话。
    if path.starts_with("/api/runtime/") && ip.as_deref().is_some_and(is_local_peer_ip) {
        let self_authorized = matches!(
            path,
            "/api/runtime/control" | "/api/runtime/ack" | "/api/runtime/activate"
        ) || (path == "/api/runtime/identity"
            && header_nonce_matches(request.headers(), &crate::runtime::current_nonce()));
        if self_authorized {
            return next.run(request).await;
        }
    }
    let Some(token) = cookie_value(request.headers(), COOKIE_NAME) else {
        return unauthorized("auth_required", "需要登录", "请在登录页输入访问密码");
    };
    match check_session(token.clone(), ip, config.bind_session_to_ip).await {
        Ok(SessionCheck::Valid { renew, .. }) => {
            let mut response = next.run(request).await;
            // 滑动续期：只有跨过 24 小时节流的那一次才重发 Cookie。
            if renew {
                if let Ok(value) = HeaderValue::from_str(&session_cookie(&token)) {
                    response.headers_mut().append(header::SET_COOKIE, value);
                }
            }
            response
        }
        Ok(SessionCheck::Expired) => {
            unauthorized("session_expired", "登录已过期", "请重新输入访问密码")
        }
        Ok(SessionCheck::WrongIp) => {
            tracing::warn!("会话来源 IP 与会话绑定的 IP 不一致，要求重新登录");
            unauthorized(
                "session_ip_mismatch",
                "登录状态与本机 IP 不匹配",
                "请在当前设备上重新输入访问密码",
            )
        }
        Ok(SessionCheck::Unknown) => {
            unauthorized("auth_required", "需要登录", "请在登录页输入访问密码")
        }
        // 数据库读不出来：按放行处理。理由见 `jitter_core::auth::cached_mode` 的注释——
        // 密码哈希也在同一个库里，拦住只会让所有人（包括管理员）彻底进不去。
        Err(error) => {
            tracing::error!("校验会话失败，本次按放行处理：{error}");
            next.run(request).await
        }
    }
}

// ---------------------------------------------------------------------------
// 接口
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct PasswordBody {
    password: String,
}

#[derive(Deserialize)]
struct ChangePasswordBody {
    #[serde(rename = "currentPassword")]
    current_password: String,
    #[serde(rename = "newPassword")]
    new_password: String,
}

#[derive(Deserialize)]
struct CurrentPasswordBody {
    #[serde(rename = "currentPassword")]
    current_password: String,
}

/// 该请求是否已通过访问密码；未开启密码时恒为 `true`。
///
/// `/api/health` 用它决定要不要回本机路径这类细节（它必须在登录前也能访问）。
pub async fn request_authenticated(
    peer: Option<ConnectInfo<SocketAddr>>,
    headers: &HeaderMap,
) -> bool {
    if auth::cached_mode() == AuthMode::Disabled {
        return true;
    }
    let config = get_active_config();
    let ip = peer_ip(peer, headers, config.trust_proxy);
    current_session(headers, ip).await.is_some()
}

/// 当前请求对应的会话（没登录 / 会话无效时返回 None）。
async fn current_session(headers: &HeaderMap, ip: Option<String>) -> Option<AuthSession> {
    let token = cookie_value(headers, COOKIE_NAME)?;
    let bind_ip = get_active_config().bind_session_to_ip;
    match check_session(token, ip, bind_ip).await {
        Ok(SessionCheck::Valid { session, .. }) => Some(session),
        _ => None,
    }
}

async fn status_handler(peer: Option<ConnectInfo<SocketAddr>>, headers: HeaderMap) -> Response {
    let mode = auth::cached_mode();
    let config = get_active_config();
    let ip = peer_ip(peer, &headers, config.trust_proxy);
    let session = current_session(&headers, ip).await;
    let authenticated = mode == AuthMode::Disabled || session.is_some();
    // 未登录的人不需要知道密码是什么时候改的（那是本机运维信息）。
    let updated_at = if authenticated {
        password_updated_at().await.unwrap_or(None)
    } else {
        None
    };
    let body = json!({
        "mode": mode.as_str(),
        // 未开启密码时「已登录」恒为 true：界面上不该出现任何登录痕迹。
        "authenticated": authenticated,
        "bindSessionToIp": config.bind_session_to_ip,
        "passwordUpdatedAt": updated_at,
        "session": session.map(|session| json!({
            "expiresAt": session.expires_at,
            "ip": session.ip,
        })),
    });
    let mut response = AxumJson(body).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// 首次开启密码保护是否只允许本机操作。
///
/// `disabled` 状态下没有任何身份凭证；若把 `/api/auth/enable` 对局域网开放，
/// 先到者可以抢先设置密码并拿到会话，把机主锁在外面。远程服务器可通过
/// SSH 端口转发或本机命令完成首次设置，密码开启后再正常从内网登录。
fn local_setup_allowed(ip: Option<&str>) -> bool {
    ip.is_some_and(is_local_peer_ip)
}

/// 开启密码保护（`disabled` 时仅本机可调用），或已登录时直接改密码。
async fn enable_handler(
    peer: Option<ConnectInfo<SocketAddr>>,
    headers: HeaderMap,
    AxumJson(body): AxumJson<PasswordBody>,
) -> Response {
    // 已经开启时不允许走「开启」这条路：改密码必须先证明知道旧密码
    // （走 `POST /api/auth/password`）。否则一个被盗用的会话就能直接把密码换掉、
    // 把真正的使用者锁在外面。
    if auth::cached_mode() == AuthMode::Enabled {
        return (
            StatusCode::CONFLICT,
            AxumJson(json!({
                "error": "访问密码已开启，修改请使用「修改密码」（需要当前密码）",
                "code": "auth_already_enabled",
            })),
        )
            .into_response();
    }
    let config = get_active_config();
    let request_ip = peer_ip(peer, &headers, config.trust_proxy);
    // 绑定具体非回环地址时，本机通过该地址访问的来源 IP 等于监听地址，也视为本机。
    if !local_setup_allowed(request_ip.as_deref()) {
        return (
            StatusCode::FORBIDDEN,
            AxumJson(json!({
                "error": "首次开启访问密码只能在本机操作",
                "code": "auth_enable_local_only",
                "hint": "请在本机浏览器打开，或通过 SSH 端口转发访问后再开启",
            })),
        )
            .into_response();
    }
    if let Err(message) = auth::validate_password(&body.password) {
        return (StatusCode::BAD_REQUEST, AxumJson(json!({
            "error": message,
            "code": "weak_password",
            "field": "password",
        })))
            .into_response();
    }
    // 已开启时必须先证明自己知道旧密码（经由已登录会话）：
    // 这里不再校验旧密码，因为能进入这个分支就说明中间件已经放行过会话了。
    if let Err(error) = set_password(body.password).await {
        return internal_error(&error);
    }
    auth::invalidate_mode_cache();
    let ip = request_ip;
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    match start_session(ip, user_agent).await {
        Ok(token) => {
            // 改密码后其它设备上的会话失效（当前这条是新开的，保留）。
            let _ = end_other_sessions(token.clone()).await;
            tracing::info!("访问密码已设置/修改，其它设备的会话已失效");
            with_cookie(json!({ "ok": true, "mode": "enabled" }), session_cookie(&token))
        }
        Err(error) => internal_error(&error),
    }
}

async fn login_handler(
    peer: Option<ConnectInfo<SocketAddr>>,
    headers: HeaderMap,
    AxumJson(body): AxumJson<PasswordBody>,
) -> Response {
    if auth::cached_mode() == AuthMode::Disabled {
        // 没开启密码时来登录属于「正常但无意义」：直接回成功，不当作错误。
        return AxumJson(json!({ "ok": true, "mode": "disabled" })).into_response();
    }
    let config = get_active_config();
    let ip = peer_ip(peer, &headers, config.trust_proxy);
    let key = ip.clone().unwrap_or_else(|| "unknown".to_string());
    let now = jitter_core::executor::now_ms();
    if let AttemptSlot::Locked(locked) = reserve_attempt(&key, now) {
        return too_many_attempts(locked);
    }
    let ok = match verify_password(body.password).await {
        Ok(ok) => ok,
        // 内部错误不回显细节：登录接口是未登录也能访问的，错误文案里不该出现
        // 数据库路径这类本机信息。
        Err(error) => {
            finish_attempt(&key, now, None);
            tracing::error!("校验访问密码失败：{error}");
            return server_error();
        }
    };
    if !ok {
        let (remaining, lock_ms) = finish_attempt(&key, now, Some(false)).unwrap_or((0, 0));
        tracing::warn!("访问密码校验失败（来源 {key}）");
        if lock_ms > 0 {
            return too_many_attempts(lock_ms);
        }
        return (
            StatusCode::UNAUTHORIZED,
            AxumJson(json!({
                "error": "密码不正确",
                "code": "bad_password",
                "hint": "请检查后重试",
                "remainingAttempts": remaining,
            })),
        )
            .into_response();
    }
    finish_attempt(&key, now, Some(true));
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    match start_session(ip, user_agent).await {
        Ok(token) => {
            tracing::info!("访问密码校验通过，已建立会话");
            with_cookie(json!({ "ok": true, "mode": "enabled" }), session_cookie(&token))
        }
        Err(error) => internal_error(&error),
    }
}

async fn logout_handler(headers: HeaderMap) -> Response {
    if let Some(token) = cookie_value(&headers, COOKIE_NAME) {
        end_session(token).await;
    }
    let mut response = AxumJson(json!({ "ok": true })).into_response();
    if let Ok(value) = HeaderValue::from_str(&expired_cookie()) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

/// 验证当前密码并复用登录限速；失败返回已经构造好的响应。
async fn verify_current_password_limited(
    peer: Option<ConnectInfo<SocketAddr>>,
    headers: &HeaderMap,
    password: String,
) -> Result<(), Response> {
    let config = get_active_config();
    let ip = peer_ip(peer, headers, config.trust_proxy);
    let key = ip.unwrap_or_else(|| "unknown".to_string());
    let now = jitter_core::executor::now_ms();
    if let AttemptSlot::Locked(locked) = reserve_attempt(&key, now) {
        return Err(too_many_attempts(locked));
    }
    match verify_password(password).await {
        Ok(true) => {
            finish_attempt(&key, now, Some(true));
            Ok(())
        }
        Ok(false) => {
            let (remaining, lock_ms) = finish_attempt(&key, now, Some(false)).unwrap_or((0, 0));
            if lock_ms > 0 {
                return Err(too_many_attempts(lock_ms));
            }
            Err((
                StatusCode::UNAUTHORIZED,
                AxumJson(json!({
                    "error": "当前密码不正确",
                    "code": "bad_password",
                    "field": "currentPassword",
                    "remainingAttempts": remaining,
                })),
            )
                .into_response())
        }
        Err(error) => {
            finish_attempt(&key, now, None);
            tracing::error!("校验访问密码失败：{error}");
            Err(server_error())
        }
    }
}

async fn change_password_handler(
    peer: Option<ConnectInfo<SocketAddr>>,
    headers: HeaderMap,
    AxumJson(body): AxumJson<ChangePasswordBody>,
) -> Response {
    if let Err(message) = auth::validate_password(&body.new_password) {
        return (StatusCode::BAD_REQUEST, AxumJson(json!({
            "error": message,
            "code": "weak_password",
            "field": "newPassword",
        })))
            .into_response();
    }
    // 改密码必须先证明知道旧密码：会话是「30 天内免输」，不等于「可以随便改」。
    if let Err(response) =
        verify_current_password_limited(peer, &headers, body.current_password).await
    {
        return response;
    }
    if let Err(error) = set_password(body.new_password).await {
        return internal_error(&error);
    }
    auth::invalidate_mode_cache();
    if let Some(token) = cookie_value(&headers, COOKIE_NAME) {
        let _ = end_other_sessions(token).await;
    }
    tracing::info!("访问密码已修改，其它设备的会话已失效");
    AxumJson(json!({ "ok": true })).into_response()
}

/// 关闭密码保护（恢复开放访问）。要求当前密码，并要求界面二次确认。
async fn disable_handler(
    peer: Option<ConnectInfo<SocketAddr>>,
    headers: HeaderMap,
    AxumJson(body): AxumJson<CurrentPasswordBody>,
) -> Response {
    if let Err(response) =
        verify_current_password_limited(peer, &headers, body.current_password).await
    {
        return response;
    }
    if let Err(error) = disable_password().await {
        return internal_error(&error);
    }
    auth::invalidate_mode_cache();
    tracing::warn!("访问密码已关闭，界面回到开放访问状态");
    let mut response = AxumJson(json!({ "ok": true, "mode": "disabled" })).into_response();
    if let Ok(value) = HeaderValue::from_str(&expired_cookie()) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

async fn list_sessions_handler(headers: HeaderMap) -> Response {
    let current = cookie_value(&headers, COOKIE_NAME).map(|token| auth::token_hash(&token));
    match auth_sessions().await {
        Ok(sessions) => {
            let now = jitter_core::executor::now_ms();
            let items: Vec<Json> = sessions
                .into_iter()
                .map(|session| {
                    let is_current = current.as_deref() == Some(session.token_hash.as_str());
                    json!({
                        // 只给一个稳定但不敏感的标识：token 哈希的前 8 位。
                        "id": session.token_hash.chars().take(8).collect::<String>(),
                        "createdAt": session.created_at,
                        "lastSeenAt": session.last_seen_at,
                        "expiresAt": session.expires_at,
                        "ip": session.ip,
                        "userAgent": session.user_agent,
                        "current": is_current,
                        "expired": session.expires_at <= now,
                    })
                })
                .collect();
            AxumJson(json!({ "sessions": items })).into_response()
        }
        Err(error) => internal_error(&error),
    }
}

async fn delete_session_handler(headers: HeaderMap, Path(id): Path<String>) -> Response {
    let id = id.trim().to_string();
    if id.len() < 8 || !id.chars().all(|c| c.is_ascii_hexdigit()) {
        return (StatusCode::BAD_REQUEST, AxumJson(json!({
            "error": "会话标识不合法",
            "code": "bad_session_id",
        })))
            .into_response();
    }
    let sessions = match auth_sessions().await {
        Ok(sessions) => sessions,
        Err(error) => return internal_error(&error),
    };
    let Some(target) = sessions
        .into_iter()
        .find(|session| session.token_hash.starts_with(&id))
    else {
        return (StatusCode::NOT_FOUND, AxumJson(json!({
            "error": "会话不存在",
            "code": "session_not_found",
        })))
            .into_response();
    };
    let current = cookie_value(&headers, COOKIE_NAME).map(|token| auth::token_hash(&token));
    if current.as_deref() == Some(target.token_hash.as_str()) {
        return (StatusCode::BAD_REQUEST, AxumJson(json!({
            "error": "不能踢掉当前会话，请直接退出登录",
            "code": "current_session",
        })))
            .into_response();
    }
    match delete_session(target.token_hash).await {
        Ok(()) => AxumJson(json!({ "ok": true })).into_response(),
        Err(error) => internal_error(&error),
    }
}

fn too_many_attempts(retry_after_ms: i64) -> Response {
    let seconds = (retry_after_ms / 1000).max(1);
    let mut response = (
        StatusCode::TOO_MANY_REQUESTS,
        AxumJson(json!({
            "error": format!("尝试次数过多，请 {seconds} 秒后再试"),
            "code": "too_many_attempts",
            "retryAfterMs": retry_after_ms,
        })),
    )
        .into_response();
    if let Ok(value) = HeaderValue::from_str(&seconds.to_string()) {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

/// 认证相关的内部错误：细节只进日志，响应里给一句稳定文案。
fn internal_error(error: &DbError) -> Response {
    tracing::error!("访问密码相关操作失败：{error}");
    server_error()
}

fn server_error() -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        AxumJson(json!({ "error": "服务内部错误，请稍后重试", "code": "auth_failed" })),
    )
        .into_response()
}

/// 认证相关路由。合并进 `build_router` 之后由 `require_session` 统一裁决。
pub fn auth_router() -> Router {
    Router::new()
        .route("/api/auth/status", get(status_handler))
        .route("/api/auth/login", post(login_handler))
        .route("/api/auth/enable", post(enable_handler))
        .route("/api/auth/logout", post(logout_handler))
        .route("/api/auth/password", post(change_password_handler))
        .route("/api/auth/disable", post(disable_handler))
        .route("/api/auth/sessions", get(list_sessions_handler))
        .route("/api/auth/sessions/:id", delete(delete_session_handler))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    use axum::middleware;
    use axum::routing::get;

    /// 数据库与限速器都是进程级单例：必须和 api / scheduler 的测试抢同一把锁，
    /// 否则并发跑时各自的 `init_db` 会把对方的连接换掉（表现为随机的 500）。
    static SEQ: AtomicU32 = AtomicU32::new(0);

    struct Fixture {
        base: String,
        db_path: String,
        dir: std::path::PathBuf,
        server: tokio::task::JoinHandle<()>,
        previous: jitter_core::config::AppConfig,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.server.abort();
            jitter_core::db::close_db();
            jitter_core::auth::invalidate_mode_cache();
            jitter_core::config::set_active_config(self.previous.clone());
            let _ = std::fs::remove_file(&self.db_path);
            let _ = std::fs::remove_file(format!("{}-wal", self.db_path));
            let _ = std::fs::remove_file(format!("{}-shm", self.db_path));
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    async fn fixture() -> Fixture {
        // 限速器按 IP 计数，测试全从 127.0.0.1 来，必须先从上一轮清干净。
        clear_failures("127.0.0.1");
        let previous = jitter_core::config::get_active_config();
        let mut config = previous.clone();
        config.host = "127.0.0.1".to_string();
        config.bind_session_to_ip = true;
        config.cookie_secure = false;
        config.trust_proxy = false;
        jitter_core::config::set_active_config(config);

        let dir = std::env::temp_dir().join(format!(
            "jitter-app-auth-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let db_path = dir.join("app.db").to_string_lossy().to_string();
        jitter_core::db::init_db(Some(&db_path)).expect("init db");
        jitter_core::auth::invalidate_mode_cache();

        let router = Router::new()
            .route("/api/probe", get(|| async { "ok" }))
            .route("/api/runtime/identity", get(|| async { "identity" }))
            .merge(auth_router())
            .layer(middleware::from_fn(require_session));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        Fixture {
            base: format!("http://{address}"),
            db_path,
            dir,
            server,
            previous,
        }
    }

    fn client() -> reqwest::Client {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("client")
    }

    fn set_cookie_value(response: &reqwest::Response) -> Option<String> {
        response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .find(|value| value.starts_with(COOKIE_NAME))
            .map(|value| value.split(';').next().unwrap_or_default().to_string())
    }

    #[test]
    fn runtime_nonce_header_matches_only_the_expected_nonce() {
        let mut headers = HeaderMap::new();
        assert!(!header_nonce_matches(&headers, "nonce-ok"));
        headers.insert(
            crate::runtime::RUNTIME_NONCE_HEADER,
            HeaderValue::from_str("not-the-nonce").expect("header"),
        );
        assert!(!header_nonce_matches(&headers, "nonce-ok"));
        headers.insert(
            crate::runtime::RUNTIME_NONCE_HEADER,
            HeaderValue::from_str("nonce-ok").expect("header"),
        );
        assert!(header_nonce_matches(&headers, "nonce-ok"));
        assert!(!header_nonce_matches(&headers, "another-nonce"));
    }

    #[tokio::test]
    async fn runtime_identity_requires_session_or_matching_nonce() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        let fixture = fixture().await;
        jitter_core::auth::set_password("abcd1234").expect("password");
        jitter_core::auth::invalidate_mode_cache();
        let http = client();
        let url = format!("{}/api/runtime/identity", fixture.base);

        let anonymous = http.get(&url).send().await.expect("identity");
        assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
        let wrong_nonce = http
            .get(&url)
            .header(crate::runtime::RUNTIME_NONCE_HEADER, "wrong")
            .send()
            .await
            .expect("identity wrong");
        assert_eq!(wrong_nonce.status(), StatusCode::UNAUTHORIZED);

        // 正确 nonce 放行（发布身份可能被并行测试替换，失败时用最新值重试一次）。
        let mut passed = false;
        for _ in 0..3 {
            let nonce = crate::runtime::current_nonce();
            let response = http
                .get(&url)
                .header(crate::runtime::RUNTIME_NONCE_HEADER, nonce)
                .send()
                .await
                .expect("identity nonce");
            if response.status() == StatusCode::OK {
                passed = true;
                break;
            }
        }
        assert!(passed, "携带当前实例 nonce 必须能读 identity");

        let login = http
            .post(format!("{}/api/auth/login", fixture.base))
            .json(&json!({ "password": "abcd1234" }))
            .send()
            .await
            .expect("login");
        let cookie = set_cookie_value(&login).expect("cookie");
        let with_session = http
            .get(&url)
            .header(header::COOKIE, cookie)
            .send()
            .await
            .expect("identity session");
        assert_eq!(with_session.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn disabled_mode_lets_everything_through() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        let fixture = fixture().await;
        let http = client();

        let probe = http
            .get(format!("{}/api/probe", fixture.base))
            .send()
            .await
            .expect("probe");
        assert_eq!(probe.status(), StatusCode::OK, "没开密码时行为必须和以前一样");

        let status: Json = http
            .get(format!("{}/api/auth/status", fixture.base))
            .send()
            .await
            .expect("status")
            .json()
            .await
            .expect("json");
        assert_eq!(status["mode"], "disabled");
        assert_eq!(status["authenticated"], true, "没开密码时不显示登录痕迹");
    }

    #[tokio::test]
    async fn enabled_mode_requires_a_session_and_reports_a_stable_code() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        let fixture = fixture().await;
        jitter_core::auth::set_password("abcd1234").expect("password");
        jitter_core::auth::invalidate_mode_cache();
        let http = client();

        let probe = http
            .get(format!("{}/api/probe", fixture.base))
            .send()
            .await
            .expect("probe");
        assert_eq!(probe.status(), StatusCode::UNAUTHORIZED);
        let body: Json = probe.json().await.expect("json");
        assert_eq!(body["code"], "auth_required");

        // 静态页面与 health 必须免登录（否则登录页自己都加载不出来）。
        for path in ["/api/health", "/api/auth/status"] {
            let response = http
                .get(format!("{}{path}", fixture.base))
                .send()
                .await
                .expect("public path");
            assert_ne!(
                response.status(),
                StatusCode::UNAUTHORIZED,
                "{path} 不该被鉴权挡住"
            );
        }
    }

    #[test]
    fn first_time_password_setup_is_restricted_to_loopback() {
        assert!(local_setup_allowed(Some("127.0.0.1")));
        assert!(local_setup_allowed(Some("::1")));
        assert!(!local_setup_allowed(Some("192.168.1.20")));
        assert!(!local_setup_allowed(Some("10.0.0.8")));
        assert!(!local_setup_allowed(None));
    }

    #[test]
    fn concurrent_attempts_are_bounded_before_password_verification() {
        let key = "test-concurrent-attempts";
        clear_failures(key);
        let now = 1_000;

        let mut reserved = 0usize;
        for _ in 0..5 {
            assert!(matches!(
                reserve_attempt(key, now),
                AttemptSlot::Reserved
            ));
            reserved += 1;
        }
        assert_eq!(reserved, 5);
        assert!(
            matches!(reserve_attempt(key, now), AttemptSlot::Locked(_)),
            "第 6 个并发请求必须在验证密码前被挡下"
        );

        for _ in 0..5 {
            finish_attempt(key, now, Some(false));
        }
        assert!(
            matches!(reserve_attempt(key, now), AttemptSlot::Locked(ms) if ms > 0),
            "五次失败后必须进入锁定期"
        );
        clear_failures(key);

        // 正确密码结束后会清空失败次数并释放名额。
        assert!(matches!(
            reserve_attempt(key, now),
            AttemptSlot::Reserved
        ));
        finish_attempt(key, now, Some(true));
        assert!(matches!(
            reserve_attempt(key, now),
            AttemptSlot::Reserved
        ));
        clear_failures(key);
    }

    #[tokio::test]
    async fn login_sets_a_cookie_and_logout_revokes_it() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        let fixture = fixture().await;
        jitter_core::auth::set_password("abcd1234").expect("password");
        jitter_core::auth::invalidate_mode_cache();
        let http = client();

        let login = http
            .post(format!("{}/api/auth/login", fixture.base))
            .json(&json!({ "password": "abcd1234" }))
            .send()
            .await
            .expect("login");
        assert_eq!(login.status(), StatusCode::OK);
        let cookie = set_cookie_value(&login).expect("必须下发会话 Cookie");
        assert!(cookie.starts_with(&format!("{COOKIE_NAME}=")));
        let raw_cookie = login
            .headers()
            .get(header::SET_COOKIE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(raw_cookie.contains("HttpOnly"), "会话 Cookie 必须 HttpOnly");
        assert!(raw_cookie.contains("SameSite=Strict"), "会话 Cookie 必须 SameSite=Strict");

        let probe = http
            .get(format!("{}/api/probe", fixture.base))
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .expect("probe");
        assert_eq!(probe.status(), StatusCode::OK, "带上 Cookie 必须放行");

        // 库里存的只有 token 的哈希，不存明文 token。
        let token = cookie.trim_start_matches(&format!("{COOKIE_NAME}=")).to_string();
        let sessions = jitter_core::auth::list_sessions().expect("list");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].token_hash, jitter_core::auth::token_hash(&token));
        assert!(
            !std::fs::read_to_string(&fixture.db_path)
                .unwrap_or_default()
                .contains(&token),
            "数据库文件里不该出现明文 token"
        );

        let logout = http
            .post(format!("{}/api/auth/logout", fixture.base))
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .expect("logout");
        assert_eq!(logout.status(), StatusCode::OK);
        assert!(jitter_core::auth::list_sessions().expect("list").is_empty());

        let after = http
            .get(format!("{}/api/probe", fixture.base))
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .expect("probe");
        assert_eq!(after.status(), StatusCode::UNAUTHORIZED, "退出后旧 Cookie 必须失效");
    }

    /// 已开启密码后不能再用 `enable` 改密码：那会绕开「知道旧密码」这一步。
    #[tokio::test]
    async fn enabling_again_is_refused_so_a_stolen_session_cannot_replace_the_password() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        let fixture = fixture().await;
        let http = client();

        let first = http
            .post(format!("{}/api/auth/enable", fixture.base))
            .json(&json!({ "password": "abcd1234" }))
            .send()
            .await
            .expect("enable");
        assert_eq!(first.status(), StatusCode::OK);

        // 带着有效会话再调一次「开启」，必须被拒绝。
        let cookie = set_cookie_value(&first).expect("cookie");
        let second = http
            .post(format!("{}/api/auth/enable", fixture.base))
            .header(header::COOKIE, &cookie)
            .json(&json!({ "password": "attacker-pass" }))
            .send()
            .await
            .expect("enable again");
        assert_eq!(second.status(), StatusCode::CONFLICT);
        let body: Json = second.json().await.expect("json");
        assert_eq!(body["code"], "auth_already_enabled");
        assert!(
            jitter_core::auth::verify_password("abcd1234").expect("verify"),
            "旧密码必须仍然有效"
        );
        assert!(
            !jitter_core::auth::verify_password("attacker-pass").expect("verify"),
            "被拒的请求不能改掉密码"
        );
    }

    #[tokio::test]
    async fn wrong_password_locks_the_ip_after_five_tries() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        let fixture = fixture().await;
        jitter_core::auth::set_password("abcd1234").expect("password");
        jitter_core::auth::invalidate_mode_cache();
        let http = client();
        let url = format!("{}/api/auth/login", fixture.base);

        for attempt in 1..=4 {
            let response = http
                .post(&url)
                .json(&json!({ "password": "wrong-password" }))
                .send()
                .await
                .expect("login");
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "第 {attempt} 次");
            let body: Json = response.json().await.expect("json");
            assert_eq!(body["code"], "bad_password");
            assert_eq!(body["remainingAttempts"], 5 - attempt);
        }

        let fifth = http
            .post(&url)
            .json(&json!({ "password": "wrong-password" }))
            .send()
            .await
            .expect("login");
        assert_eq!(fifth.status(), StatusCode::TOO_MANY_REQUESTS, "第 5 次必须开始锁");
        let body: Json = fifth.json().await.expect("json");
        assert_eq!(body["code"], "too_many_attempts");
        assert!(body["retryAfterMs"].as_i64().unwrap_or(0) > 0);

        // 锁着的时候连正确密码也不放行（否则限速没有意义）。
        let correct = http
            .post(&url)
            .json(&json!({ "password": "abcd1234" }))
            .send()
            .await
            .expect("login");
        assert_eq!(correct.status(), StatusCode::TOO_MANY_REQUESTS);

        // 收尾：别把锁留给同进程的其它测试。
        clear_failures("127.0.0.1");
    }

    #[tokio::test]
    async fn changing_the_password_kicks_other_devices_but_keeps_this_one() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        let fixture = fixture().await;
        jitter_core::auth::set_password("abcd1234").expect("password");
        jitter_core::auth::invalidate_mode_cache();
        let http = client();

        let login = |password: &'static str| {
            let http = http.clone();
            let url = format!("{}/api/auth/login", fixture.base);
            async move {
                http.post(url)
                    .json(&json!({ "password": password }))
                    .send()
                    .await
                    .expect("login")
            }
        };
        let this_device = set_cookie_value(&login("abcd1234").await).expect("cookie");
        let other_device = set_cookie_value(&login("abcd1234").await).expect("cookie");
        assert_ne!(this_device, other_device);
        assert_eq!(jitter_core::auth::list_sessions().expect("list").len(), 2);

        let change = http
            .post(format!("{}/api/auth/password", fixture.base))
            .header(header::COOKIE, &this_device)
            .json(&json!({
                "currentPassword": "abcd1234",
                "newPassword": "efgh5678",
            }))
            .send()
            .await
            .expect("change");
        assert_eq!(change.status(), StatusCode::OK);
        clear_failures("127.0.0.1");
        assert_eq!(
            jitter_core::auth::list_sessions().expect("list").len(),
            1,
            "改密码后其它设备必须被踢掉"
        );

        let other = http
            .get(format!("{}/api/probe", fixture.base))
            .header(header::COOKIE, &other_device)
            .send()
            .await
            .expect("probe");
        assert_eq!(other.status(), StatusCode::UNAUTHORIZED);
        let mine = http
            .get(format!("{}/api/probe", fixture.base))
            .header(header::COOKIE, &this_device)
            .send()
            .await
            .expect("probe");
        assert_eq!(mine.status(), StatusCode::OK, "当前设备不该被自己踢掉");
    }

    #[tokio::test]
    async fn disabling_needs_the_current_password() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        let fixture = fixture().await;
        jitter_core::auth::set_password("abcd1234").expect("password");
        jitter_core::auth::invalidate_mode_cache();
        let http = client();

        let login = http
            .post(format!("{}/api/auth/login", fixture.base))
            .json(&json!({ "password": "abcd1234" }))
            .send()
            .await
            .expect("login");
        let cookie = set_cookie_value(&login).expect("cookie");

        let wrong = http
            .post(format!("{}/api/auth/disable", fixture.base))
            .header(header::COOKIE, &cookie)
            .json(&json!({ "currentPassword": "nope-nope" }))
            .send()
            .await
            .expect("disable");
        assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);

        let ok = http
            .post(format!("{}/api/auth/disable", fixture.base))
            .header(header::COOKIE, &cookie)
            .json(&json!({ "currentPassword": "abcd1234" }))
            .send()
            .await
            .expect("disable");
        assert_eq!(ok.status(), StatusCode::OK);
        assert_eq!(
            jitter_core::auth::mode().expect("mode"),
            AuthMode::Disabled
        );
        clear_failures("127.0.0.1");
    }

    #[tokio::test]
    async fn changing_and_disabling_password_are_rate_limited() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        let fixture = fixture().await;
        let http = client();
        let first = http
            .post(format!("{}/api/auth/enable", fixture.base))
            .json(&json!({ "password": "abcd1234" }))
            .send()
            .await
            .expect("enable");
        let cookie = set_cookie_value(&first).expect("cookie");
        clear_failures("127.0.0.1");

        for attempt in 1..=5 {
            let response = http
                .post(format!("{}/api/auth/password", fixture.base))
                .header(header::COOKIE, &cookie)
                .json(&json!({
                    "currentPassword": "wrong-pass",
                    "newPassword": "efgh5678",
                }))
                .send()
                .await
                .expect("change");
            if attempt < 5 {
                assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "第 {attempt} 次");
            } else {
                assert_eq!(
                    response.status(),
                    StatusCode::TOO_MANY_REQUESTS,
                    "第 5 次错误后必须限速"
                );
            }
        }
        let locked = http
            .post(format!("{}/api/auth/disable", fixture.base))
            .header(header::COOKIE, &cookie)
            .json(&json!({ "currentPassword": "abcd1234" }))
            .send()
            .await
            .expect("disable");
        assert_eq!(
            locked.status(),
            StatusCode::TOO_MANY_REQUESTS,
            "锁定期间改密/关密码接口也必须拒绝"
        );
        clear_failures("127.0.0.1");
    }
}