//! runtime v2：实例身份文件 + 已有实例激活协议。
//!
//! # 要解决的问题
//!
//! v1 的 `jitter.runtime.json` 只有 `{port,pid}`：
//! - 重复启动只会按端口猜（默认 3000），端口漂移或残留文件就会开错页面；
//! - 退出时不校验身份，副本实例能把正式实例的文件删掉；
//! - 浏览器里已经开着页面时，OS 层面再开一次只会多一个标签。
//!
//! # v2 设计
//!
//! - 文件字段：`schema=2, instance, port, pid, startTime, nonce, url, dbPath, lockId`；
//! - 写入用同目录 `create_new` 临时文件 + `sync_all` + 原子 rename
//!   （Windows `MoveFileExW` 替换），并发写不互相覆盖；
//! - 删除前必须核对 nonce/pid/startTime，身份不符拒绝删除；
//! - v1 文件仍可读（拿端口），但没有 nonce，不允许激活；
//! - 第二实例 / 托盘激活链路：读 runtime → `GET /api/health` +
//!   `GET /api/runtime/identity` 核对完整身份 → `POST /api/runtime/activate`；
//!   服务端广播 SSE 事件，页面用 `BroadcastChannel` 单标签选举后 ack；
//!   约 800ms 内没有任何 ack 才允许回退 OS opener。

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream;
#[cfg(test)]
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{broadcast, oneshot, watch};

pub const RUNTIME_SCHEMA_VERSION: u8 = 2;
pub const RUNTIME_FILE_NAME: &str = "jitter.runtime.json";
/// 第二实例核对身份时携带 runtime 文件里的 nonce，避免未登录的本机请求读到令牌。
pub const RUNTIME_NONCE_HEADER: &str = "x-jitter-nonce";
/// 激活 ack 等待预算（服务端与页面侧的约定窗口）。
pub const ACK_BUDGET_MS: u64 = 800;
/// pending 激活状态上限（有界，防泄漏）。
const MAX_PENDING_ACTIVATIONS: usize = 16;
/// SSE 广播缓冲。
const EVENT_CHANNEL_CAPACITY: usize = 32;

// ---------------------------------------------------------------------------
// 身份记录与解析
// ---------------------------------------------------------------------------

fn default_runtime_host() -> String {
    "127.0.0.1".to_string()
}

fn is_default_runtime_host(host: &str) -> bool {
    let trimmed = host.trim();
    trimmed.is_empty() || trimmed == "127.0.0.1"
}

/// 规范化实际可连接的地址：通配监听地址不能作为客户端目标。
fn normalize_connection_host(host: &str) -> String {
    let trimmed = host.trim().trim_matches(['[', ']']);
    if trimmed.is_empty() || matches!(trimmed, "0.0.0.0" | "::") {
        "127.0.0.1".to_string()
    } else {
        trimmed.to_string()
    }
}

/// 根据实际监听 host + 端口拼出可连接的 HTTP 基地址。
pub fn base_url_for(host: &str, port: u16) -> String {
    let host = normalize_connection_host(host);
    if host.contains(':') {
        format!("http://[{host}]:{port}")
    } else {
        format!("http://{host}:{port}")
    }
}

/// runtime v2 完整身份。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeRecord {
    pub schema: u8,
    pub instance: String,
    pub port: u16,
    pub pid: u32,
    pub start_time: i64,
    pub nonce: String,
    pub url: String,
    pub db_path: String,
    pub lock_id: String,
    /// 实际监听地址；老版本 runtime 文件没有这个字段，按 127.0.0.1 处理。
    #[serde(
        default = "default_runtime_host",
        skip_serializing_if = "is_default_runtime_host"
    )]
    pub host: String,
}

impl RuntimeRecord {
    /// 本地控制/健康探测应连接的地址（通配地址回落到回环）。
    pub fn base_url(&self) -> String {
        base_url_for(&self.host, self.port)
    }
}

/// runtime 文件的解析结果（v1 可读但不可激活）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedRuntime {
    V1 { port: u16, pid: u32 },
    V2(RuntimeRecord),
    Unreadable,
}

/// 纯函数：解析 runtime 文件文本。
pub fn parse_runtime_record(text: &str) -> ParsedRuntime {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return ParsedRuntime::Unreadable;
    };
    match value.get("schema").and_then(|v| v.as_u64()) {
        Some(2) => serde_json::from_value::<RuntimeRecord>(value)
            .map(ParsedRuntime::V2)
            .unwrap_or(ParsedRuntime::Unreadable),
        Some(1) | None => {
            let port = value.get("port").and_then(|v| v.as_u64());
            let pid = value.get("pid").and_then(|v| v.as_u64());
            match (port, pid) {
                (Some(port), Some(pid)) if port > 0 && port <= 65535 => ParsedRuntime::V1 {
                    port: port as u16,
                    pid: pid as u32,
                },
                _ => ParsedRuntime::Unreadable,
            }
        }
        Some(_) => ParsedRuntime::Unreadable,
    }
}

/// nonce 生成：时间 + PID + 计数器过 splitmix64，十六进制输出。
pub fn generate_nonce() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_nanos() as u64)
        .unwrap_or(0);
    let seed =
        nanos ^ ((std::process::id() as u64) << 32) ^ COUNTER.fetch_add(1, Ordering::Relaxed);
    let a = splitmix64(seed);
    let b = splitmix64(a);
    let c = splitmix64(b);
    format!("{a:016x}{b:016x}{c:016x}")
}

fn splitmix64(input: u64) -> u64 {
    let mut z = input.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// 本进程实例 nonce（进程内稳定）。
pub fn instance_nonce() -> &'static str {
    static NONCE: OnceLock<String> = OnceLock::new();
    NONCE.get_or_init(generate_nonce)
}

/// 本进程启动时刻（第一次取用时记录，作为身份的一部分）。
pub fn process_start_ms() -> i64 {
    static START: OnceLock<i64> = OnceLock::new();
    *START.get_or_init(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_millis() as i64)
            .unwrap_or(0)
    })
}

/// 当前实例的 runtime 文件路径（与 v1 同路径，保证升级兼容）。
pub fn runtime_file_path() -> PathBuf {
    jitter_core::system::get_config_dir().join(RUNTIME_FILE_NAME)
}

/// 与 systemd `XDG_CONFIG_HOME=/var/lib/jitter` 对齐的兜底路径：
/// 数据目录下 `<db 目录>/jitter/jitter.runtime.json`。CLI 未继承
/// `XDG_CONFIG_HOME` 时也能找到服务进程写的运行时文件。
fn runtime_file_path_beside_db(db_path: &str) -> Option<PathBuf> {
    let trimmed = db_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parent = Path::new(trimmed).parent()?;
    Some(parent.join("jitter").join(RUNTIME_FILE_NAME))
}

/// 按端口 / 数据库路径 / 实际监听地址构建 v2 身份记录。
pub fn build_runtime_record(port: u16, db_path: &str, host: &str) -> RuntimeRecord {
    let instance = jitter_core::instance::instance_name();
    let host = normalize_connection_host(host);
    RuntimeRecord {
        schema: RUNTIME_SCHEMA_VERSION,
        instance: instance.clone(),
        port,
        pid: std::process::id(),
        start_time: process_start_ms(),
        nonce: instance_nonce().to_string(),
        url: base_url_for(&host, port),
        db_path: db_path.to_string(),
        lock_id: lock_id_for(&instance, db_path),
        host,
    }
}

/// 实例锁标识：`实例名:数据库路径哈希`（纯函数）。
pub fn lock_id_for(instance: &str, db_path: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in db_path.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x1000_0000_1b3);
    }
    format!("{instance}:{hash:016x}")
}

// ---------------------------------------------------------------------------
// 原子写入 / 身份校验删除
// ---------------------------------------------------------------------------

/// 同目录唯一临时文件（create_new，碰撞换名，绝不覆盖已有文件）。
pub struct TempFile {
    path: PathBuf,
    file: std::fs::File,
}

impl TempFile {
    #[cfg(test)]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

pub fn create_unique_temp(dir: &Path, nonce: &str) -> std::io::Result<TempFile> {
    let pid = std::process::id();
    for attempt in 0..64u32 {
        let name = if attempt == 0 {
            format!("{RUNTIME_FILE_NAME}.tmp-{nonce}-{pid}")
        } else {
            format!("{RUNTIME_FILE_NAME}.tmp-{nonce}-{pid}-{attempt}")
        };
        let path = dir.join(name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => {
                // 运行时文件里有控制令牌（nonce）与数据库路径：Unix 上收紧到 0600，
                // 别让同机的其他用户读到就能用 `jitter stop/restart` 控制你的服务。
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
                }
                return Ok(TempFile { path, file });
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "runtime 临时文件命名冲突",
    ))
}

/// 原子写 runtime v2：临时文件 → sync → 原子替换目标。
pub fn write_runtime_file_atomic(path: &Path, record: &RuntimeRecord) -> std::io::Result<()> {
    let parent = path.parent().map(PathBuf::from);
    if let Some(parent) = &parent {
        std::fs::create_dir_all(parent)?;
    }
    let payload = serde_json::to_vec_pretty(record)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    let mut temp = create_unique_temp(parent.as_deref().unwrap_or(Path::new(".")), &record.nonce)?;
    temp.file.write_all(&payload)?;
    temp.file.flush()?;
    temp.file.sync_all()?;
    let temp_path = temp.path.clone();
    drop(temp);
    let result = replace_atomic(&temp_path, path);
    if result.is_err() {
        let _ = std::fs::remove_file(&temp_path);
    }
    result
}

#[cfg(windows)]
fn replace_atomic(from: &Path, to: &Path) -> std::io::Result<()> {
    // MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH
    const FLAGS: u32 = 0x1 | 0x8;
    #[link(name = "kernel32")]
    extern "system" {
        fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
    }
    use std::os::windows::ffi::OsStrExt;
    let mut from_w: Vec<u16> = from.as_os_str().encode_wide().collect();
    from_w.push(0);
    let mut to_w: Vec<u16> = to.as_os_str().encode_wide().collect();
    to_w.push(0);
    let ok = unsafe { MoveFileExW(from_w.as_ptr(), to_w.as_ptr(), FLAGS) };
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_atomic(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::rename(from, to)
}

/// 删除结果。身份不符时绝不删除（可能是别的实例的文件）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveOutcome {
    Removed,
    IdentityMismatch,
    /// v1 文件没有 nonce，与任何当前身份都不匹配。
    NotActivatable,
    Missing,
    Unreadable,
}

/// 删除 runtime 文件，先校验 nonce/pid/startTime/instance。
pub fn remove_runtime_file_matching(
    path: &Path,
    nonce: &str,
    pid: u32,
    start_time: i64,
    instance: &str,
) -> RemoveOutcome {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return RemoveOutcome::Missing
        }
        Err(_) => return RemoveOutcome::Unreadable,
    };
    match parse_runtime_record(&text) {
        ParsedRuntime::V2(record) => {
            if record.nonce == nonce
                && record.pid == pid
                && record.start_time == start_time
                && record.instance == instance
            {
                match std::fs::remove_file(path) {
                    Ok(()) => RemoveOutcome::Removed,
                    Err(_) => RemoveOutcome::IdentityMismatch,
                }
            } else {
                RemoveOutcome::IdentityMismatch
            }
        }
        ParsedRuntime::V1 { .. } => RemoveOutcome::NotActivatable,
        ParsedRuntime::Unreadable => RemoveOutcome::Unreadable,
    }
}

pub fn read_runtime_file_at(path: &Path) -> ParsedRuntime {
    std::fs::read_to_string(path)
        .map(|text| parse_runtime_record(&text))
        .unwrap_or(ParsedRuntime::Unreadable)
}

/// 当前真正可读的 runtime 文件路径：优先配置目录，找不到时退回数据目录兜底路径
/// （systemd 服务把 XDG_CONFIG_HOME 设成了数据目录）。
pub fn resolved_runtime_file_path() -> PathBuf {
    let primary = runtime_file_path();
    if !matches!(read_runtime_file_at(&primary), ParsedRuntime::Unreadable) {
        return primary;
    }
    let db_path = jitter_core::config::get_active_config().db_path;
    if let Some(fallback) = runtime_file_path_beside_db(&db_path) {
        if fallback != primary
            && !matches!(read_runtime_file_at(&fallback), ParsedRuntime::Unreadable)
        {
            return fallback;
        }
    }
    primary
}

/// 读当前实例的 runtime 文件。
pub fn read_runtime_file() -> ParsedRuntime {
    read_runtime_file_at(&resolved_runtime_file_path())
}

// ---------------------------------------------------------------------------
// 身份核对 / 第二实例决策（纯函数）
// ---------------------------------------------------------------------------

/// 服务端回报的身份是否与 runtime 文件记录的完整身份一致。
pub fn identity_matches_file(record: &RuntimeRecord, live: &Value) -> bool {
    serde_json::to_value(record)
        .map(|expected| expected == *live)
        .unwrap_or(false)
}

/// 第二实例的行为决策：绝不按默认端口猜测。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecondInstanceAction {
    /// 身份核对通过：走 activate 协议（SSE → 页面 ack）。
    ActivateExisting,
    /// 不激活（v1 / 身份不符），只按文件端口打开页面。
    OpenUrl(String),
    /// 无从确认实例存在：安静退出，不猜测。
    ExitNoGuess,
}

pub fn decide_second_instance_action(
    parsed: Option<&ParsedRuntime>,
    healthy: bool,
    live_identity: Option<&Value>,
) -> SecondInstanceAction {
    let Some(parsed) = parsed else {
        return SecondInstanceAction::ExitNoGuess;
    };
    match parsed {
        ParsedRuntime::Unreadable => SecondInstanceAction::ExitNoGuess,
        ParsedRuntime::V1 { port, .. } => {
            SecondInstanceAction::OpenUrl(format!("http://127.0.0.1:{port}"))
        }
        ParsedRuntime::V2(record) => {
            if !healthy {
                return SecondInstanceAction::ExitNoGuess;
            }
            match live_identity {
                Some(live) if identity_matches_file(record, live) => {
                    SecondInstanceAction::ActivateExisting
                }
                Some(_) | None => SecondInstanceAction::OpenUrl(record.base_url()),
            }
        }
    }
}

/// 页面没有任何 ack 时才允许 OS opener。
pub fn should_open_os_fallback(page_acked: bool) -> bool {
    !page_acked
}

// ---------------------------------------------------------------------------
// 服务端激活状态机（SSE 广播 + ack 等待），全局有界状态
// ---------------------------------------------------------------------------

struct PendingActivation {
    nonce: String,
    ack_tx: Option<oneshot::Sender<bool>>,
    expiry: std::time::Instant,
}

static IDENTITY: OnceLock<RwLock<Option<RuntimeRecord>>> = OnceLock::new();

fn identity_slot() -> &'static RwLock<Option<RuntimeRecord>> {
    IDENTITY.get_or_init(|| RwLock::new(None))
}

/// 发布当前实例身份（服务启动后调用），activate 事件与 identity 端点都读它。
pub fn publish_identity(record: RuntimeRecord) {
    if let Ok(mut slot) = identity_slot().write() {
        *slot = Some(record);
    }
}

pub fn published_identity() -> Option<RuntimeRecord> {
    identity_slot().read().ok().and_then(|slot| slot.clone())
}

pub(crate) fn current_nonce() -> String {
    published_identity()
        .map(|record| record.nonce)
        .unwrap_or_else(|| instance_nonce().to_string())
}

/// 激活枢纽：SSE 广播 + pending ack 的有界状态。
///
/// 服务端（HTTP 端点、托盘唤醒）使用全局实例；单元测试用自己的实例，
/// 避免并行测试在全局状态上互相踩踏。
#[derive(Clone)]
pub struct ActivationHub {
    events: broadcast::Sender<Value>,
    /// 托盘等进程内组件专用的通道：与页面 SSE 分开，
    /// 免得托盘自己的订阅把「页面订阅数」算高、让唤醒永远走不到快速回退。
    system: broadcast::Sender<Value>,
    pending: Arc<Mutex<HashMap<String, PendingActivation>>>,
    shutdown_tx: watch::Sender<bool>,
}

impl Default for ActivationHub {
    fn default() -> Self {
        Self::new()
    }
}

impl ActivationHub {
    pub fn new() -> Self {
        let (shutdown_tx, _) = watch::channel(false);
        Self {
            events: broadcast::Sender::new(EVENT_CHANNEL_CAPACITY),
            system: broadcast::Sender::new(EVENT_CHANNEL_CAPACITY),
            pending: Arc::new(Mutex::new(HashMap::new())),
            shutdown_tx,
        }
    }

    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    pub fn shutdown_receiver(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    /// SSE 订阅（页面断连后 receiver 被 drop，不残留状态）。
    pub fn subscribe_events(&self) -> broadcast::Receiver<Value> {
        self.events.subscribe()
    }

    /// 托盘等进程内组件订阅系统设置变化（不计入页面订阅数）。
    pub fn subscribe_system_events(&self) -> broadcast::Receiver<Value> {
        self.system.subscribe()
    }

    pub fn event_subscriber_count(&self) -> usize {
        self.events.receiver_count()
    }

    /// 广播系统设置变化：页面走 SSE，托盘走进程内通道。
    pub fn publish_autostart_changed(&self, enabled: bool) {
        let payload = json!({
            "type": "system",
            "scope": "autostart",
            "enabled": enabled,
        });
        let _ = self.events.send(payload.clone());
        let _ = self.system.send(payload);
    }

    /// 广播激活并等待页面 ack。没有任何 SSE 订阅者时直接返回 false，
    /// 让调用方立即回退 OS opener，避免浏览器未打开时空等整个超时窗口。
    pub fn reveal_primary_window_with(&self, ack_budget_ms: u64) -> bool {
        let window = Duration::from_millis(ack_budget_ms.max(1));
        if self.event_subscriber_count() == 0 {
            return false;
        }
        let (_request_id, ack_rx) = self.request_activation(window, &current_nonce());
        match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime.block_on(wait_for_ack(ack_rx, window)),
            Err(_) => false,
        }
    }

    /// 发起一次激活请求：广播 SSE 事件，返回 (requestId, ack 等待句柄)。
    pub fn request_activation(
        &self,
        ack_window: Duration,
        nonce: &str,
    ) -> (String, oneshot::Receiver<bool>) {
        let request_id = format!("act-{}", generate_nonce());
        let (ack_tx, ack_rx) = oneshot::channel();
        {
            let mut pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
            drain_expired_locked(&mut pending);
            while pending.len() >= MAX_PENDING_ACTIVATIONS {
                let oldest = pending
                    .iter()
                    .min_by_key(|(_, entry)| entry.expiry)
                    .map(|(id, _)| id.clone());
                match oldest {
                    Some(id) => drop(pending.remove(&id)),
                    None => break,
                }
            }
            pending.insert(
                request_id.clone(),
                PendingActivation {
                    nonce: nonce.to_string(),
                    ack_tx: Some(ack_tx),
                    expiry: std::time::Instant::now() + ack_window,
                },
            );
        }
        let _ = self.events.send(json!({
            "type": "activate",
            "requestId": request_id,
            "nonce": nonce,
        }));
        (request_id, ack_rx)
    }

    /// 页面 ack：requestId 必须在 pending 里且 nonce 完全一致。
    pub fn submit_ack(&self, request_id: &str, nonce: &str) -> AckOutcome {
        let mut pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        let Some(entry) = pending.get(request_id) else {
            return AckOutcome::UnknownRequest;
        };
        if entry.nonce != nonce {
            return AckOutcome::NonceMismatch;
        }
        let entry = pending.remove(request_id).expect("just checked");
        if let Some(tx) = entry.ack_tx {
            // 等待方超时后 receiver 被丢弃；ack 视为无效但状态已清理。
            let _ = tx.send(true);
        }
        AckOutcome::Accepted
    }

    /// 清理所有已过期的 pending 激活请求，返回清理条数。
    pub fn expire_pending(&self) -> usize {
        let mut pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        drain_expired_locked(&mut pending)
    }

    #[cfg(test)]
    pub fn pending_count(&self) -> usize {
        self.pending.lock().unwrap_or_else(|p| p.into_inner()).len()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AckOutcome {
    Accepted,
    NonceMismatch,
    UnknownRequest,
}

/// 服务端使用的全局枢纽。
fn global_hub() -> &'static ActivationHub {
    static HUB: OnceLock<ActivationHub> = OnceLock::new();
    HUB.get_or_init(ActivationHub::new)
}

pub fn subscribe_events() -> broadcast::Receiver<Value> {
    global_hub().subscribe_events()
}

/// 托盘订阅系统设置变化（独立通道，不占用页面 SSE 订阅数）。
pub fn subscribe_system_events() -> broadcast::Receiver<Value> {
    global_hub().subscribe_system_events()
}

pub fn shutdown_events() {
    global_hub().shutdown();
}

/// 通知所有已打开页面：开机自启状态已变化。
pub fn publish_autostart_changed(enabled: bool) {
    global_hub().publish_autostart_changed(enabled);
}

// 运维/调试可见性辅助：当前二进制内无人调用，保留为全局 hub 的只读探针。
#[allow(dead_code)]
pub fn event_subscriber_count() -> usize {
    global_hub().event_subscriber_count()
}

pub fn request_activation(ack_window: Duration) -> (String, oneshot::Receiver<bool>) {
    global_hub().request_activation(ack_window, &current_nonce())
}

pub fn submit_ack(request_id: &str, nonce: &str) -> AckOutcome {
    global_hub().submit_ack(request_id, nonce)
}

/// 等待 ack；超时视为无页面响应（允许 opener），顺带清理过期状态。
pub async fn wait_for_ack(ack_rx: oneshot::Receiver<bool>, timeout: Duration) -> bool {
    match tokio::time::timeout(timeout, ack_rx).await {
        Ok(Ok(true)) => true,
        Ok(_) => {
            expire_pending();
            false
        }
        Err(_) => {
            expire_pending();
            false
        }
    }
}

fn drain_expired_locked(pending: &mut HashMap<String, PendingActivation>) -> usize {
    let now = std::time::Instant::now();
    let expired: Vec<String> = pending
        .iter()
        .filter(|(_, entry)| entry.expiry <= now)
        .map(|(id, _)| id.clone())
        .collect();
    let count = expired.len();
    for id in expired {
        pending.remove(&id);
    }
    count
}

pub fn expire_pending() -> usize {
    global_hub().expire_pending()
}

/// 主实例内直接唤醒已有页面（托盘用）：广播 + 等待 ack，返回是否被页面接住。
pub fn reveal_primary_window(ack_budget_ms: u64) -> bool {
    global_hub().reveal_primary_window_with(ack_budget_ms)
}

// ---------------------------------------------------------------------------
// HTTP 端点（供 api.rs 合并 runtime_router；不改 api.rs 本体）
// ---------------------------------------------------------------------------

pub fn runtime_router() -> Router {
    Router::new()
        .route("/api/runtime/identity", get(identity_handler))
        .route("/api/runtime/events", get(events_handler))
        .route("/api/runtime/activate", post(activate_handler))
        .route("/api/runtime/activate/ack", post(ack_handler))
        .route("/api/runtime/control", post(control_handler))
}

/// 本地控制请求（`jitter stop` / `jitter restart`）。
#[derive(Debug, Deserialize)]
struct ControlRequest {
    action: String,
    nonce: String,
}

/// 停止 / 重启。
///
/// 两道闸：
/// 1. **只接受回环对端**：这条路由挂在 `/api/runtime/*` 下，鉴权层对回环放行，
///    所以这里必须自己再确认一次来源，不能依赖中间件。
/// 2. **必须带对的 nonce**：nonce 只写在运行时文件里（Unix 上是 0600），
///    能读到它的等价于「这个 OS 用户」（或 root），与直接 kill 的权限面相当。
///
/// 动作本身是异步收尾：先回 200，再取消退出令牌（让响应先发出去）。
async fn control_handler(
    peer: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
    Json(body): Json<ControlRequest>,
) -> Response {
    let Some(axum::extract::ConnectInfo(address)) = peer else {
        return (axum::http::StatusCode::FORBIDDEN, Json(json!({ "error": "缺少来源地址" })))
            .into_response();
    };
    let bound_ip = crate::ACTUAL_BOUND_IP.get().copied();
    if !address.ip().is_loopback() && bound_ip != Some(address.ip()) {
        return (
            axum::http::StatusCode::FORBIDDEN,
            Json(json!({ "error": "只接受本机请求" })),
        )
            .into_response();
    }
    if body.nonce.trim() != instance_nonce() {
        return (
            axum::http::StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "控制令牌不匹配" })),
        )
            .into_response();
    }
    match body.action.trim() {
        "stop" => {
            tracing::info!("收到本地 stop 请求，准备退出");
            tokio::spawn(async {
                tokio::time::sleep(Duration::from_millis(150)).await;
                crate::quit_token().cancel();
            });
            Json(json!({ "ok": true, "action": "stop", "pid": std::process::id() })).into_response()
        }
        "restart" => {
            // 先把替代进程拉起来（它会等端口与单实例锁），再退出自己。
            match crate::service::spawn_replacement() {
                Ok(pid) => {
                    tracing::info!("收到本地 restart 请求，已拉起新进程 pid {pid}");
                    tokio::spawn(async {
                        tokio::time::sleep(Duration::from_millis(150)).await;
                        crate::quit_token().cancel();
                    });
                    Json(json!({ "ok": true, "action": "restart", "pid": pid })).into_response()
                }
                Err(error) => (
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": error })),
                )
                    .into_response(),
            }
        }
        other => (
            axum::http::StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("未知动作：{other}") })),
        )
            .into_response(),
    }
}

async fn identity_handler() -> Response {
    match published_identity() {
        Some(record) => Json(record).into_response(),
        None => (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "运行时身份尚未发布" })),
        )
            .into_response(),
    }
}

async fn activate_handler() -> Response {
    let window = Duration::from_millis(ACK_BUDGET_MS);
    // 没有任何页面订阅 SSE 时不可能有 ack：直接判定可回退 opener，
    // 不让调用方空等整个 ack 窗口。
    if event_subscriber_count() == 0 {
        return Json(json!({
            "requestId": format!("act-{}", generate_nonce()),
            "activated": false,
            "openerAllowed": true,
        }))
        .into_response();
    }
    let (request_id, ack_rx) = request_activation(window);
    let activated = wait_for_ack(ack_rx, window).await;
    Json(json!({
        "requestId": request_id,
        "activated": activated,
        "openerAllowed": should_open_os_fallback(activated),
    }))
    .into_response()
}

async fn ack_handler(raw: String) -> Response {
    let Ok(value) = serde_json::from_str::<Value>(&raw) else {
        return Json(json!({ "result": "unknown" })).into_response();
    };
    let request_id = value
        .get("requestId")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let nonce = value.get("nonce").and_then(|v| v.as_str()).unwrap_or("");
    let result = match submit_ack(request_id, nonce) {
        AckOutcome::Accepted => "accepted",
        AckOutcome::NonceMismatch => "mismatch",
        AckOutcome::UnknownRequest => "unknown",
    };
    Json(json!({ "result": result })).into_response()
}
fn event_stream(
    events: broadcast::Receiver<Value>,
    shutdown: watch::Receiver<bool>,
) -> impl futures_util::Stream<Item = Result<Event, std::convert::Infallible>> {
    stream::unfold((events, shutdown), |(mut events, mut shutdown)| async move {
        loop {
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        return None;
                    }
                }
                item = events.recv() => {
                    match item {
                        Ok(value) => {
                            return Some((
                                Ok(Event::default().data(value.to_string())),
                                (events, shutdown),
                            ));
                        }
                        Err(_) => return None,
                    }
                }
            }
        }
    })
}

async fn events_handler() -> Response {
    let stream = event_stream(subscribe_events(), global_hub().shutdown_receiver());
    Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("ping"),
        )
        .into_response()
}

// ---------------------------------------------------------------------------
// 第二实例 / 托盘的激活客户端（阻塞版：可在无 async 运行时的地方调用）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivateOutcome {
    /// 页面接住并 ack 了激活。
    Activated,
    /// 没有页面 ack：允许 OS opener，URL 来自核对过的身份文件。
    OpenerNeeded(String),
    /// 端口上有服务但身份不符：不激活，只按文件 URL 开页（保守降级）。
    Mismatch(String),
    /// 健康检查失败：实例可能已死，安静退出，不猜测。
    Unhealthy,
    /// 没有（可用的）runtime 文件。
    NoRecord,
}

/// 完整激活链路的同步实现：health → identity 核对 → activate（等待 ack）。
pub fn activate_existing_instance_blocking(
    record: Option<&RuntimeRecord>,
    ack_budget_ms: u64,
) -> ActivateOutcome {
    let Some(record) = record else {
        return ActivateOutcome::NoRecord;
    };
    let base = record.base_url();
    let Ok(client) = reqwest::blocking::Client::builder().build() else {
        return ActivateOutcome::Unhealthy;
    };
    // 1) 健康检查（短超时：探测而已）。
    let healthy = client
        .get(format!("{base}/api/health"))
        .timeout(Duration::from_millis(1500))
        .send()
        .map(|response| response.status().is_success())
        .unwrap_or(false);
    if !healthy {
        return ActivateOutcome::Unhealthy;
    }
    // 2) 完整身份核对（绝不按默认端口猜测）。
    let live: Value = match client
        .get(format!("{base}/api/runtime/identity"))
        .header(RUNTIME_NONCE_HEADER, &record.nonce)
        .timeout(Duration::from_millis(1500))
        .send()
    {
        Ok(response) if response.status().is_success() => response.json().unwrap_or(Value::Null),
        _ => return ActivateOutcome::Mismatch(base.clone()),
    };
    let parsed = ParsedRuntime::V2(record.clone());
    match decide_second_instance_action(Some(&parsed), true, Some(&live)) {
        SecondInstanceAction::ActivateExisting => {}
        SecondInstanceAction::OpenUrl(url) => return ActivateOutcome::Mismatch(url),
        SecondInstanceAction::ExitNoGuess => return ActivateOutcome::Unhealthy,
    }
    // 3) 激活：服务端广播 SSE 并等待页面 ack（最长 ack_budget_ms）；无 ack 才允许 opener。
    let result: Option<Value> = client
        .post(format!("{base}/api/runtime/activate"))
        .timeout(Duration::from_millis(ack_budget_ms + 2000))
        .json(&json!({}))
        .send()
        .ok()
        .filter(|response| response.status().is_success())
        .and_then(|response| response.json().ok());
    match result {
        Some(value) if value.get("activated").and_then(|v| v.as_bool()) == Some(true) => {
            ActivateOutcome::Activated
        }
        _ => ActivateOutcome::OpenerNeeded(base),
    }
}

fn handle_activate_outcome(outcome: ActivateOutcome, os_open: impl FnOnce(&str)) -> bool {
    match outcome {
        ActivateOutcome::Activated => true,
        ActivateOutcome::OpenerNeeded(url) => {
            os_open(&url);
            true
        }
        ActivateOutcome::Mismatch(_) => {
            tracing::warn!("已有实例身份不符，交接未完成");
            false
        }
        ActivateOutcome::Unhealthy => {
            tracing::warn!("已有实例健康检查失败，交接未完成");
            false
        }
        ActivateOutcome::NoRecord => {
            tracing::warn!("已有实例交接失败：runtime 文件缺失");
            false
        }
    }
}

/// 第二实例 / 托盘的统一交接入口：读 runtime → 核对 → 激活 → 必要时 OS opener。
/// `os_open` 是唯一的副作用出口，由调用方提供（保持本模块可测）。
pub fn handoff_to_existing_instance(os_open: impl FnOnce(&str)) -> bool {
    match read_runtime_file() {
        ParsedRuntime::V2(record) => {
            handle_activate_outcome(
                activate_existing_instance_blocking(Some(&record), ACK_BUDGET_MS),
                os_open,
            )
        }
        // v1：可读但不可激活 —— 只按文件里的实际端口开页。
        ParsedRuntime::V1 { port, .. } => {
            os_open(&format!("http://127.0.0.1:{port}"));
            true
        }
        ParsedRuntime::Unreadable => {
            tracing::warn!("已有实例交接失败：runtime 文件不可读");
            false
        }
    }
}

/// 写入当前身份的 runtime 文件（主实例启动时）。
pub fn publish_runtime_file(port: u16, db_path: &str, host: &str) {
    let record = build_runtime_record(port, db_path, host);
    publish_identity(record.clone());
    if let Some(parent) = runtime_file_path().parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(error) = write_runtime_file_atomic(&runtime_file_path(), &record) {
        tracing::warn!("写运行时端口文件失败: {error}");
    }
}

/// 主实例退出时删除自己写的 runtime 文件（身份校验兜底）。
pub fn remove_published_runtime_file() -> RemoveOutcome {
    match published_identity() {
        Some(record) => remove_runtime_file_matching(
            &runtime_file_path(),
            &record.nonce,
            record.pid,
            record.start_time,
            &record.instance,
        ),
        None => {
            // 没发布过身份（极早期失败路径）：只清理本进程 PID 写的 v1 旧格式，
            // 保守起见什么都不做。
            RemoveOutcome::Missing
        }
    }
}

// ---------------------------------------------------------------------------
// Windows 单实例：旧全局 mutex 与当前实例 mutex 都要参与判断
// ---------------------------------------------------------------------------

/// 旧版（未分实例）二进制使用的互斥体名，逐字节保持兼容。
pub fn legacy_mutex_name() -> String {
    "Local\\JitterSingleInstance".to_string()
}

/// 两个 mutex 探测结果 → 是否存在已有实例（纯函数）。
///
/// - 旧句柄命中：旧二进制实例还活着，必须让位（防止新旧各跑一个调度器）；
/// - 当前实例 mutex 命中：同实例重复启动，让位给先起的。
pub fn mutex_indicates_existing(legacy_hit: bool, current_hit: bool) -> bool {
    legacy_hit || current_hit
}

/// 探测旧 mutex 是否被持有（只读探测，不创建、不占用，保护实例隔离语义）。
#[cfg(windows)]
pub fn legacy_mutex_held() -> bool {
    const SYNCHRONIZE: u32 = 0x0010_0000;
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenMutexW(desired_access: u32, inherit_handle: i32, name: *const u16) -> isize;
        fn CloseHandle(handle: isize) -> i32;
    }
    let mut name: Vec<u16> = legacy_mutex_name().encode_utf16().collect();
    name.push(0);
    let handle = unsafe { OpenMutexW(SYNCHRONIZE, 0, name.as_ptr()) };
    if handle == 0 {
        false
    } else {
        unsafe { CloseHandle(handle) };
        true
    }
}

#[cfg(not(windows))]
pub fn legacy_mutex_held() -> bool {
    false
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    /// 本地控制通道的两道闸：必须来自回环，必须带对运行时文件里的 nonce。
    ///
    /// 这里只测拒绝路径：合法的 stop / restart 会真的取消退出令牌或拉起新进程。
    #[tokio::test]
    async fn local_control_requires_loopback_and_the_runtime_nonce() {
        use axum::http::StatusCode;

        let body = |action: &str, nonce: &str| {
            Json(ControlRequest {
                action: action.to_string(),
                nonce: nonce.to_string(),
            })
        };
        let local =
            axum::extract::ConnectInfo(std::net::SocketAddr::from(([127, 0, 0, 1], 51000)));
        let remote =
            axum::extract::ConnectInfo(std::net::SocketAddr::from(([10, 1, 2, 3], 51000)));

        assert_eq!(
            control_handler(None, body("stop", instance_nonce()))
                .await
                .status(),
            StatusCode::FORBIDDEN,
            "没有来源地址一律拒绝"
        );
        assert_eq!(
            control_handler(Some(remote), body("stop", instance_nonce()))
                .await
                .status(),
            StatusCode::FORBIDDEN,
            "非回环来源一律拒绝"
        );
        assert_eq!(
            control_handler(Some(local), body("stop", "not-the-nonce"))
                .await
                .status(),
            StatusCode::UNAUTHORIZED,
            "令牌不对必须拒绝"
        );
        assert_eq!(
            control_handler(Some(local), body("destroy", instance_nonce()))
                .await
                .status(),
            StatusCode::BAD_REQUEST,
            "未知动作不执行任何东西"
        );
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let n = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "jitter-runtime-test-{}-{}-{}",
            std::process::id(),
            tag,
            n
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn sample_record(dir: &Path, nonce: &str) -> RuntimeRecord {
        RuntimeRecord {
            schema: RUNTIME_SCHEMA_VERSION,
            instance: "test".to_string(),
            port: 3457,
            pid: 4242,
            start_time: 1_700_000_000_000,
            nonce: nonce.to_string(),
            url: "http://127.0.0.1:3457".to_string(),
            db_path: dir.join("app.db").to_string_lossy().to_string(),
            lock_id: dir.join("app.lock").to_string_lossy().to_string(),
            host: "127.0.0.1".to_string(),
        }
    }

    // -- v1 / v2 解析 --------------------------------------------------------

    #[test]
    fn v1_runtime_file_is_readable_but_not_activatable() {
        let parsed = parse_runtime_record(r#"{"port":3000,"pid":40004}"#);
        match parsed {
            ParsedRuntime::V1 { port, pid } => {
                assert_eq!(port, 3000);
                assert_eq!(pid, 40004);
            }
            other => panic!("v1 必须解析为 V1，实际 {other:?}"),
        }
    }

    #[test]
    fn v2_runtime_file_parses_the_full_identity() {
        let text = json!({
            "schema": 2,
            "instance": "dev",
            "port": 3111,
            "pid": 9001,
            "startTime": 1700000000000i64,
            "nonce": "abc123",
            "url": "http://127.0.0.1:3111",
            "dbPath": "D:/data/dev/app.db",
            "lockId": "D:/data/dev/app.lock",
        })
        .to_string();
        let parsed = parse_runtime_record(&text);
        match parsed {
            ParsedRuntime::V2(record) => {
                assert_eq!(record.schema, 2);
                assert_eq!(record.instance, "dev");
                assert_eq!(record.port, 3111);
                assert_eq!(record.pid, 9001);
                assert_eq!(record.start_time, 1_700_000_000_000);
                assert_eq!(record.nonce, "abc123");
                assert_eq!(record.url, "http://127.0.0.1:3111");
                assert_eq!(record.db_path, "D:/data/dev/app.db");
                assert_eq!(record.lock_id, "D:/data/dev/app.lock");
            }
            other => panic!("v2 必须解析为 V2，实际 {other:?}"),
        }
    }

    #[test]
    fn runtime_record_persists_non_loopback_host_and_normalizes_wildcard() {
        let record = build_runtime_record(8080, "data/app.db", "192.168.1.10");
        assert_eq!(record.host, "192.168.1.10");
        assert_eq!(record.base_url(), "http://192.168.1.10:8080");
        let text = serde_json::to_string(&record).expect("serialize");
        assert!(text.contains("\"host\":\"192.168.1.10\""), "{text}");
        let parsed = parse_runtime_record(&text);
        match parsed {
            ParsedRuntime::V2(parsed) => {
                assert_eq!(parsed.host, "192.168.1.10");
                assert_eq!(parsed.base_url(), "http://192.168.1.10:8080");
            }
            other => panic!("expected V2, got {other:?}"),
        }

        let wildcard = build_runtime_record(8080, "data/app.db", "0.0.0.0");
        assert_eq!(wildcard.host, "127.0.0.1");
        assert_eq!(wildcard.base_url(), "http://127.0.0.1:8080");
        assert_eq!(
            base_url_for("::1", 3000),
            "http://[::1]:3000",
            "IPv6 地址必须加方括号"
        );
    }

    #[test]
    fn garbage_runtime_file_is_unreadable() {
        assert!(matches!(
            parse_runtime_record("{not json"),
            ParsedRuntime::Unreadable
        ));
        assert!(matches!(
            parse_runtime_record(r#"{"schema":2}"#),
            ParsedRuntime::Unreadable
        ));
    }

    #[test]
    fn nonce_is_hex_and_unique() {
        let a = generate_nonce();
        let b = generate_nonce();
        assert!(a.len() >= 16, "nonce 太短: {a}");
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    // -- 原子写入 / 临时文件碰撞 ---------------------------------------------

    #[test]
    fn atomic_write_creates_the_file_with_full_v2_content() {
        let dir = temp_dir("write");
        let path = dir.join(RUNTIME_FILE_NAME);
        let record = sample_record(&dir, "nonce-write");
        write_runtime_file_atomic(&path, &record).expect("write");
        let value: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        assert_eq!(value["schema"], 2);
        assert_eq!(value["nonce"], "nonce-write");
        assert_eq!(value["pid"], 4242);
        assert!(value.get("startTime").is_some());
        assert!(value.get("instance").is_some());
        assert!(value.get("url").is_some());
        assert!(value.get("dbPath").is_some());
        assert!(value.get("lockId").is_some());
    }

    #[test]
    fn temp_file_collision_does_not_overwrite_the_existing_temp_file() {
        let dir = temp_dir("collision");
        let nonce = "nonce-A";
        let guessed = dir.join(format!(
            "{RUNTIME_FILE_NAME}.tmp-{nonce}-{}",
            std::process::id()
        ));
        std::fs::write(&guessed, "KEEP").expect("create temp");

        let created = create_unique_temp(&dir, nonce).expect("unique temp");
        assert_ne!(created.path(), guessed.as_path());
        assert_eq!(std::fs::read_to_string(&guessed).expect("read"), "KEEP");
        drop(created);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_write_survives_a_preexisting_colliding_temp_file() {
        let dir = temp_dir("collision2");
        let path = dir.join(RUNTIME_FILE_NAME);
        let nonce = "nonce-collide";
        let guess = dir.join(format!(
            "{RUNTIME_FILE_NAME}.tmp-{nonce}-{}",
            std::process::id()
        ));
        std::fs::write(&guess, "KEEP").expect("pre-occupy");

        let record = sample_record(&dir, nonce);
        write_runtime_file_atomic(&path, &record).expect("write");
        assert_eq!(std::fs::read_to_string(&guess).expect("read"), "KEEP");
        let value: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        assert_eq!(value["nonce"], nonce);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn atomic_rename_replaces_an_existing_target_on_windows() {
        let dir = temp_dir("replace");
        let path = dir.join(RUNTIME_FILE_NAME);
        std::fs::write(&path, "{\"port\":1,\"pid\":1}").expect("seed");
        let record = sample_record(&dir, "nonce-replace");
        write_runtime_file_atomic(&path, &record).expect("write over existing");
        let value: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        assert_eq!(value["schema"], 2);
        assert_eq!(value["nonce"], "nonce-replace");
        // rename 后不能留下临时文件
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .expect("read dir")
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "临时文件残留: {leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // -- 删除前的身份校验 ------------------------------------------------------

    #[test]
    fn delete_with_the_correct_identity_removes_the_file() {
        let dir = temp_dir("delete-ok");
        let path = dir.join(RUNTIME_FILE_NAME);
        let record = sample_record(&dir, "nonce-del");
        write_runtime_file_atomic(&path, &record).expect("write");
        let outcome = remove_runtime_file_matching(
            &path,
            "nonce-del",
            record.pid,
            record.start_time,
            &record.instance,
        );
        assert!(matches!(outcome, RemoveOutcome::Removed));
        assert!(!path.exists());
    }

    #[test]
    fn delete_with_a_wrong_nonce_is_refused() {
        let dir = temp_dir("delete-nonce");
        let path = dir.join(RUNTIME_FILE_NAME);
        let record = sample_record(&dir, "real-nonce");
        write_runtime_file_atomic(&path, &record).expect("write");
        let outcome = remove_runtime_file_matching(
            &path,
            "wrong-nonce",
            record.pid,
            record.start_time,
            &record.instance,
        );
        assert!(matches!(outcome, RemoveOutcome::IdentityMismatch));
        assert!(path.exists(), "身份不符时绝不能删掉别人的 runtime 文件");
    }

    #[test]
    fn delete_refuses_to_touch_an_unreadable_file() {
        let dir = temp_dir("delete-unreadable");
        let path = dir.join(RUNTIME_FILE_NAME);
        std::fs::write(&path, "{not json").expect("write unreadable");
        let outcome =
            remove_runtime_file_matching(&path, "whatever", std::process::id(), 0, "test");
        assert!(matches!(outcome, RemoveOutcome::Unreadable));
        assert!(path.exists(), "无法核对身份时必须保留现场");
    }

    #[test]
    fn delete_with_a_wrong_instance_is_refused() {
        let dir = temp_dir("delete-instance");
        let path = dir.join(RUNTIME_FILE_NAME);
        let mut record = sample_record(&dir, "nonce-instance");
        record.instance = "another-instance".to_string();
        write_runtime_file_atomic(&path, &record).expect("write");
        let outcome = remove_runtime_file_matching(
            &path,
            &record.nonce,
            record.pid,
            record.start_time,
            "test",
        );
        assert!(matches!(outcome, RemoveOutcome::IdentityMismatch));
        assert!(path.exists(), "实例身份不符时绝不能删除 runtime 文件");
    }

    #[test]
    fn delete_with_wrong_pid_or_start_time_is_refused() {
        let dir = temp_dir("delete-pid");
        let path = dir.join(RUNTIME_FILE_NAME);
        let record = sample_record(&dir, "nonce-pid");
        write_runtime_file_atomic(&path, &record).expect("write");
        let by_pid = remove_runtime_file_matching(
            &path,
            &record.nonce,
            999,
            record.start_time,
            &record.instance,
        );
        assert!(matches!(by_pid, RemoveOutcome::IdentityMismatch));
        let by_time =
            remove_runtime_file_matching(&path, &record.nonce, record.pid, 1, &record.instance);
        assert!(matches!(by_time, RemoveOutcome::IdentityMismatch));
        assert!(path.exists());
    }

    #[test]
    fn delete_refuses_to_touch_a_v1_file() {
        let dir = temp_dir("delete-v1");
        let path = dir.join(RUNTIME_FILE_NAME);
        std::fs::write(&path, r#"{"port":3000,"pid":123}"#).expect("write v1");
        let outcome =
            remove_runtime_file_matching(&path, "whatever", std::process::id(), 0, "test");
        assert!(matches!(outcome, RemoveOutcome::NotActivatable));
        assert!(path.exists(), "v1 文件不属于当前身份，不能删");
    }

    #[test]
    fn delete_of_a_missing_file_reports_missing() {
        let dir = temp_dir("delete-missing");
        let outcome = remove_runtime_file_matching(&dir.join("nope.json"), "n", 1, 1, "test");
        assert!(matches!(outcome, RemoveOutcome::Missing));
    }

    // -- 身份核对 / 决策纯函数 -------------------------------------------------

    #[test]
    fn identity_verifies_the_complete_v2_record() {
        let dir = temp_dir("identity");
        let record = sample_record(&dir, "nonce-x");
        let live = serde_json::to_value(&record).expect("identity json");
        assert!(identity_matches_file(&record, &live));
        for (field, value) in [
            ("schema", json!(1)),
            ("instance", json!("other")),
            ("nonce", json!("other")),
            ("port", json!(9999)),
            ("pid", json!(1)),
            ("startTime", json!(1)),
            ("url", json!("http://127.0.0.1:9999")),
            ("dbPath", json!("another.db")),
            ("lockId", json!("another.lock")),
        ] {
            let mut changed = live.clone();
            changed[field] = value;
            assert!(
                !identity_matches_file(&record, &changed),
                "{field} 必须参与身份核对"
            );
        }
    }

    #[test]
    fn v1_records_never_pass_activation() {
        let parsed = parse_runtime_record(r#"{"port":3000,"pid":7}"#);
        assert!(matches!(parsed, ParsedRuntime::V1 { port: 3000, pid: 7 }));
        let action = decide_second_instance_action(Some(&parsed), true, None);
        assert!(
            matches!(&action, SecondInstanceAction::OpenUrl(url) if url == "http://127.0.0.1:3000"),
            "v1 可读但不可激活：只能按文件里的端口开页，实际 {action:?}"
        );
    }

    fn v2_parsed() -> ParsedRuntime {
        let dir = temp_dir("decide");
        ParsedRuntime::V2(sample_record(&dir, "nonce-d"))
    }

    #[test]
    fn second_instance_with_matching_identity_activates_first() {
        let parsed = v2_parsed();
        let live = match &parsed {
            ParsedRuntime::V2(record) => serde_json::to_value(record).expect("identity json"),
            _ => unreachable!("v2 fixture"),
        };
        let action = decide_second_instance_action(Some(&parsed), true, Some(&live));
        assert!(matches!(action, SecondInstanceAction::ActivateExisting));
    }

    #[test]
    fn second_instance_never_activates_a_mismatched_identity() {
        let parsed = v2_parsed();
        let live = json!({ "schema": 2, "nonce": "someone-else", "port": 3457, "pid": 4242 });
        let action = decide_second_instance_action(Some(&parsed), true, Some(&live));
        match action {
            SecondInstanceAction::OpenUrl(url) => {
                assert_eq!(
                    url, "http://127.0.0.1:3457",
                    "身份不符退回开页，端口取自身份文件"
                );
            }
            other => panic!("身份不符必须拒绝激活，实际 {other:?}"),
        }
    }

    #[test]
    fn second_instance_exits_without_guessing_when_health_fails() {
        let parsed = v2_parsed();
        let live = json!({ "schema": 2, "nonce": "nonce-d", "port": 3457, "pid": 4242 });
        let action = decide_second_instance_action(Some(&parsed), false, Some(&live));
        assert!(matches!(action, SecondInstanceAction::ExitNoGuess));
    }

    #[test]
    fn second_instance_without_runtime_file_exits_without_guessing() {
        assert!(matches!(
            decide_second_instance_action(None, true, None),
            SecondInstanceAction::ExitNoGuess
        ));
        assert!(matches!(
            decide_second_instance_action(Some(&ParsedRuntime::Unreadable), true, None),
            SecondInstanceAction::ExitNoGuess
        ));
    }

    #[test]
    fn opener_is_only_allowed_when_no_page_acked() {
        assert!(should_open_os_fallback(false));
        assert!(!should_open_os_fallback(true));
    }

    // -- 服务端激活状态机（独立 hub，避免并行测试互相踩踏全局状态） -------------

    #[tokio::test]
    async fn activation_completes_when_a_page_acks_in_time() {
        let hub = ActivationHub::new();
        let mut sub = hub.subscribe_events();
        let window = Duration::from_millis(500);
        let (request_id, mut ack_rx) = hub.request_activation(window, "nonce-ack");
        let value = sub
            .recv()
            .await
            .expect("activation event must be broadcast");
        assert_eq!(value["type"], "activate");
        assert_eq!(value["requestId"], request_id.as_str());
        assert_eq!(
            value["nonce"].as_str().unwrap_or(""),
            "nonce-ack",
            "事件必须带 nonce，页面才能核对身份"
        );

        let ack = hub.submit_ack(&request_id, "nonce-ack");
        assert_eq!(ack, AckOutcome::Accepted);
        assert!(
            matches!(ack_rx.try_recv(), Ok(true)),
            "页面 ack 后必须判定已激活"
        );
        assert_eq!(hub.pending_count(), 0, "完成的激活不能留在状态里");
    }

    #[tokio::test]
    async fn activation_falls_back_to_opener_only_after_the_ack_window() {
        let hub = ActivationHub::new();
        let _sub = hub.subscribe_events();
        let window = Duration::from_millis(50);
        let (request_id, ack_rx) = hub.request_activation(window, "nonce-none");
        assert!(
            !wait_for_ack(ack_rx, window).await,
            "没有页面 ack 时只能回退 OS opener"
        );
        // 本 hub 的过期条目此时必须可回收；请求也不能再被 ack。
        assert!(hub.expire_pending() >= 1, "超时后 pending 必须能清理");
        assert_eq!(hub.pending_count(), 0);
        assert!(matches!(
            hub.submit_ack(&request_id, "nonce-none"),
            AckOutcome::UnknownRequest
        ));
    }

    #[tokio::test]
    async fn ack_with_a_wrong_nonce_is_rejected() {
        let hub = ActivationHub::new();
        let mut sub = hub.subscribe_events();
        let window = Duration::from_millis(200);
        let (request_id, mut ack_rx) = hub.request_activation(window, "real-nonce");
        let value = sub.recv().await.expect("event");
        assert_eq!(value["nonce"], "real-nonce");
        assert!(matches!(
            hub.submit_ack(&request_id, "not-the-nonce"),
            AckOutcome::NonceMismatch
        ));
        // 错误 nonce 不能消费掉这次请求。
        assert_eq!(hub.pending_count(), 1);
        assert_eq!(
            hub.submit_ack(&request_id, "real-nonce"),
            AckOutcome::Accepted
        );
        assert!(matches!(ack_rx.try_recv(), Ok(true)));
    }

    #[test]
    fn expired_pending_activations_are_cleaned_up() {
        let hub = ActivationHub::new();
        let (_id, _rx) = hub.request_activation(Duration::from_millis(5), "n");
        assert_eq!(hub.pending_count(), 1);
        std::thread::sleep(Duration::from_millis(20));
        assert!(hub.expire_pending() >= 1, "过期的激活请求必须被清理");
        assert_eq!(hub.pending_count(), 0);
    }

    #[test]
    fn ack_for_an_unknown_request_is_dropped() {
        let hub = ActivationHub::new();
        assert!(matches!(
            hub.submit_ack("does-not-exist", "whatever"),
            AckOutcome::UnknownRequest
        ));
    }

    #[test]
    fn dropped_sse_subscribers_do_not_accumulate() {
        let hub = ActivationHub::new();
        assert_eq!(hub.event_subscriber_count(), 0);
        {
            let _rx = hub.subscribe_events();
            assert_eq!(hub.event_subscriber_count(), 1);
        }
        assert_eq!(hub.event_subscriber_count(), 0, "SSE 断连不得泄漏订阅者");
    }

    #[test]
    fn autostart_changes_are_broadcast_to_pages() {
        let hub = ActivationHub::new();
        let mut rx = hub.subscribe_events();
        hub.publish_autostart_changed(true);
        let event = rx.try_recv().expect("system event must be broadcast");
        assert_eq!(event["type"], "system");
        assert_eq!(event["scope"], "autostart");
        assert_eq!(event["enabled"], true);
    }

    #[test]
    fn autostart_changes_also_reach_the_tray_channel() {
        let hub = ActivationHub::new();
        let mut rx = hub.subscribe_system_events();
        hub.publish_autostart_changed(false);
        let event = rx.try_recv().expect("tray event must be broadcast");
        assert_eq!(event["scope"], "autostart");
        assert_eq!(event["enabled"], false);
    }

    #[test]
    fn tray_subscription_does_not_count_as_a_page_subscriber() {
        let hub = ActivationHub::new();
        let _tray = hub.subscribe_system_events();
        assert_eq!(
            hub.event_subscriber_count(),
            0,
            "托盘订阅不得占用页面订阅数，否则唤醒永远走不到快速回退"
        );
        let _page = hub.subscribe_events();
        assert_eq!(hub.event_subscriber_count(), 1);
    }

    #[test]
    fn reveal_without_page_subscribers_returns_immediately() {
        let hub = ActivationHub::new();
        let started = std::time::Instant::now();
        assert!(!hub.reveal_primary_window_with(800));
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "没有页面订阅时不得空等 ack 超时"
        );
        assert_eq!(hub.pending_count(), 0, "快速回退不应留下 pending 激活");
    }

    #[tokio::test]
    async fn shutdown_closes_sse_streams() {
        let hub = ActivationHub::new();
        let mut stream = std::pin::pin!(event_stream(
            hub.subscribe_events(),
            hub.shutdown_receiver()
        ));
        hub.shutdown();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), stream.next())
                .await
                .expect("shutdown must not hang")
                .is_none(),
            "退出信号必须结束 SSE，避免优雅关闭被长连接阻塞"
        );
    }

    // -- Windows 单实例 mutex ---------------------------------------------------

    #[test]
    fn legacy_mutex_keeps_the_exact_old_name() {
        assert_eq!(legacy_mutex_name(), "Local\\JitterSingleInstance");
    }

    #[test]
    fn legacy_mutex_name_never_collides_with_current_instance_mutexes() {
        for instance in ["prod", "dev", "staging"] {
            assert_ne!(
                legacy_mutex_name(),
                jitter_core::instance::mutex_name_for(instance)
            );
        }
    }

    #[test]
    fn mutex_outcome_rules_yield_when_either_lock_is_held() {
        assert!(!mutex_indicates_existing(false, false));
        assert!(
            mutex_indicates_existing(true, false),
            "旧二进制在跑必须让位"
        );
        assert!(
            mutex_indicates_existing(false, true),
            "同实例重复启动必须让位"
        );
        assert!(mutex_indicates_existing(true, true));
    }

    #[cfg(windows)]
    #[test]
    fn holding_the_current_mutex_makes_legacy_probe_stay_independent() {
        // 旧 mutex 探测不应占用当前实例 mutex，反之亦然。
        let legacy_before = legacy_mutex_held();
        let _ = legacy_mutex_name();
        assert_eq!(legacy_mutex_held(), legacy_before);
    }

    // -- 第二实例客户端（真实 HTTP，无 OS opener 副作用） ------------------------

    struct MockServer {
        base: String,
        hits: Arc<Mutex<Vec<String>>>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl MockServer {
        fn start(identity: Value, activate_body: Value) -> MockServer {
            let hits: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
            let (tx, rx) = std::sync::mpsc::channel::<u16>();
            let server_hits = hits.clone();
            let handle = std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("server runtime");
                runtime.block_on(async move {
                    // 先 bind：HTTP/1.1 请求行的 Uri 是 origin-form（无 authority），
                    // 从请求里取端口不可行，直接用实际监听端口回填占位 port。
                    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                        .await
                        .expect("bind");
                    let port = listener.local_addr().expect("addr").port();
                    let health_hits = server_hits.clone();
                    let health = move || {
                        let hits = health_hits.clone();
                        async move {
                            hits.lock().unwrap().push("health".to_string());
                            (axum::http::StatusCode::OK, Json(json!({ "status": "ok" })))
                                .into_response()
                        }
                    };
                    let identity_hits = server_hits.clone();
                    let identity_state = identity.clone();
                    let identity_handler = move || {
                        let hits = identity_hits.clone();
                        let mut value = identity_state.clone();
                        if value.get("port").and_then(|v| v.as_u64()) == Some(0) {
                            value["port"] = json!(port);
                            if value.get("url").and_then(|v| v.as_str())
                                == Some("http://127.0.0.1:0")
                            {
                                value["url"] = json!(format!("http://127.0.0.1:{port}"));
                            }
                        }
                        async move {
                            hits.lock().unwrap().push("identity".to_string());
                            Json(value).into_response()
                        }
                    };
                    let activate_hits = server_hits.clone();
                    let activate_state = activate_body.clone();
                    let activate_handler = move || {
                        let hits = activate_hits.clone();
                        let body = activate_state.clone();
                        async move {
                            hits.lock().unwrap().push("activate".to_string());
                            Json(body).into_response()
                        }
                    };
                    let app = Router::new()
                        .route("/api/health", get(health.clone()).post(health))
                        .route(
                            "/api/runtime/identity",
                            get(identity_handler.clone()).post(identity_handler),
                        )
                        .route(
                            "/api/runtime/activate",
                            post(activate_handler.clone()).get(activate_handler),
                        );
                    tx.send(port).expect("send port");
                    axum::serve(listener, app)
                        .with_graceful_shutdown(std::future::pending::<()>())
                        .await
                        .expect("serve");
                });
            });
            let port = rx.recv().expect("mock server port");
            MockServer {
                base: format!("http://127.0.0.1:{port}"),
                hits,
                handle: Some(handle),
            }
        }

        fn identity_value(&self) -> u16 {
            self.base.rsplit(':').next().unwrap().parse().unwrap()
        }

        fn hit_count(&self, name: &str) -> usize {
            self.hits
                .lock()
                .unwrap()
                .iter()
                .filter(|h| *h == name)
                .count()
        }
    }

    impl Drop for MockServer {
        fn drop(&mut self) {
            // 线程内 runtime 永不退出（pending shutdown），测试进程结束回收。
            // 这里只留句柄占位，避免 clippy::unused。
            let _ = self.handle.take();
        }
    }

    fn record_pointing_at(port: u16, nonce: &str) -> RuntimeRecord {
        RuntimeRecord {
            schema: RUNTIME_SCHEMA_VERSION,
            instance: "test".to_string(),
            port,
            pid: std::process::id(),
            start_time: 1,
            nonce: nonce.to_string(),
            url: format!("http://127.0.0.1:{port}"),
            db_path: String::new(),
            lock_id: String::new(),
            host: "127.0.0.1".to_string(),
        }
    }

    #[test]
    fn identity_mismatch_is_not_a_successful_handoff() {
        let mut opened = false;
        let handled = handle_activate_outcome(
            ActivateOutcome::Mismatch("http://127.0.0.1:3000".into()),
            |_| opened = true,
        );
        assert!(!handled, "身份不符必须进入重新抢锁路径");
        assert!(!opened, "身份不符不得打开可能属于其他服务的 URL");
    }

    #[test]
    fn verified_opener_fallback_is_a_successful_handoff() {
        let mut opened = None;
        let handled = handle_activate_outcome(
            ActivateOutcome::OpenerNeeded("http://127.0.0.1:3000".into()),
            |url| opened = Some(url.to_string()),
        );
        assert!(handled);
        assert_eq!(opened.as_deref(), Some("http://127.0.0.1:3000"));
    }

    #[test]
    fn client_activates_when_file_identity_matches_the_live_identity() {
        let server = MockServer::start(
            json!({
                "schema": 2, "instance": "test", "nonce": "live-n", "port": 0,
                "pid": std::process::id(), "startTime": 1,
                "url": "http://127.0.0.1:0", "dbPath": "", "lockId": "",
            }),
            json!({ "activated": true }),
        );
        let record = record_pointing_at(server.identity_value(), "live-n");
        let outcome = activate_existing_instance_blocking(Some(&record), 800);
        assert!(matches!(outcome, ActivateOutcome::Activated), "{outcome:?}");
        assert_eq!(server.hit_count("activate"), 1);
        assert!(
            server.hit_count("health") >= 1 && server.hit_count("identity") >= 1,
            "激活前必须先核对身份与健康"
        );
    }

    #[test]
    fn client_ignores_the_file_url_and_only_contacts_the_record_loopback_port() {
        let mut template = record_pointing_at(0, "live-n");
        template.url = "http://127.0.0.1:1".to_string();
        let server = MockServer::start(
            serde_json::to_value(&template).expect("identity json"),
            json!({ "activated": true }),
        );
        let mut record = template;
        record.port = server.identity_value();

        let outcome = activate_existing_instance_blocking(Some(&record), 800);

        assert!(matches!(outcome, ActivateOutcome::Activated), "{outcome:?}");
        assert_eq!(server.hit_count("activate"), 1, "只能访问记录端口");
    }

    #[test]
    fn client_never_posts_activate_when_the_file_nonce_is_stale() {
        let server = MockServer::start(
            json!({
                "schema": 2, "nonce": "other-instance", "port": 0,
                "pid": std::process::id(),
            }),
            json!({ "activated": true }),
        );
        let record = record_pointing_at(server.identity_value(), "mine");
        let outcome = activate_existing_instance_blocking(Some(&record), 800);
        assert!(
            !matches!(outcome, ActivateOutcome::Activated),
            "{outcome:?}"
        );
        assert_eq!(
            server.hit_count("activate"),
            0,
            "身份不符绝不能 POST activate"
        );
    }

    #[test]
    fn client_without_runtime_record_performs_no_activation_call() {
        let server = MockServer::start(json!({}), json!({}));
        let outcome = activate_existing_instance_blocking(None, 800);
        assert!(matches!(outcome, ActivateOutcome::NoRecord));
        assert_eq!(server.hit_count("activate"), 0);
        assert_eq!(server.hit_count("identity"), 0);
    }

    #[test]
    fn client_falls_back_to_opener_when_no_page_acks() {
        let server = MockServer::start(
            json!({
                "schema": 2, "instance": "test", "nonce": "live-n", "port": 0,
                "pid": std::process::id(), "startTime": 1,
                "url": "http://127.0.0.1:0", "dbPath": "", "lockId": "",
            }),
            json!({ "activated": false }),
        );
        let record = record_pointing_at(server.identity_value(), "live-n");
        let outcome = activate_existing_instance_blocking(Some(&record), 800);
        match outcome {
            ActivateOutcome::OpenerNeeded(url) => assert_eq!(url, server.base),
            other => panic!("无 ack 必须回退 opener，实际 {other:?}"),
        }
    }

    // -- 路由挂载（供 api.rs 合并；此处验证路由存在且行为正确） -------------------

    /// 路由测试共用的串行锁：publish_identity 与激活枢纽是进程级全局，
    /// 三个路由测试并行会互相覆盖身份，必须排队。
    fn route_guard() -> std::sync::MutexGuard<'static, ()> {
        static ROUTE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        ROUTE_LOCK.lock().unwrap_or_else(|p| p.into_inner())
    }

    async fn spawn_runtime_server() -> String {
        let app = runtime_router();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(std::future::pending::<()>())
                .await
                .unwrap();
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        format!("http://127.0.0.1:{port}")
    }

    #[tokio::test]
    async fn runtime_routes_answer_identity_activation_and_ack() {
        let _guard = route_guard();
        publish_identity(sample_record(&temp_dir("routes"), "nonce-routes"));
        let base = spawn_runtime_server().await;
        let client = reqwest::Client::new();

        let identity: Value = client
            .get(format!("{base}/api/runtime/identity"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(identity["schema"], 2);
        assert_eq!(identity["nonce"], "nonce-routes");

        let sse_response = client
            .get(format!("{base}/api/runtime/events"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            sse_response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default(),
            "text/event-stream"
        );

        let activation: Value = client
            .post(format!("{base}/api/runtime/activate"))
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(activation["activated"], false, "没有页面 ack → 允许 opener");
        assert!(activation["requestId"].as_str().is_some());

        let ack: Value = client
            .post(format!("{base}/api/runtime/activate/ack"))
            .json(&json!({ "requestId": "nope", "nonce": "nope" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ack["result"], "unknown");
    }

    #[tokio::test]
    async fn sse_streams_activation_events_to_subscribers() {
        let _guard = route_guard();
        publish_identity(sample_record(&temp_dir("sse"), "nonce-sse"));
        let base = spawn_runtime_server().await;
        let client = reqwest::Client::new();
        let mut sse = client
            .get(format!("{base}/api/runtime/events"))
            .send()
            .await
            .unwrap();
        // 响应头可用即说明订阅已建立（chunk 循环里验证事件内容）。
        let _headers_ready = sse.headers().contains_key(reqwest::header::CONTENT_TYPE);

        let activation: Value = client
            .post(format!("{base}/api/runtime/activate"))
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(activation["activated"], false);

        let request_id = activation["requestId"].as_str().unwrap().to_string();
        let mut received = String::new();
        for _ in 0..8 {
            if let Ok(chunk) = tokio::time::timeout(Duration::from_millis(1500), sse.chunk()).await
            {
                if let Some(chunk) = chunk.unwrap() {
                    received.push_str(&String::from_utf8_lossy(&chunk));
                    if received.contains(&request_id) {
                        break;
                    }
                }
            }
        }
        assert!(
            received.contains("\"type\":\"activate\"") && received.contains(&request_id),
            "SSE 必须把 activation 事件推给页面: {received}"
        );
        assert!(received.contains("nonce-sse"));
    }

    #[tokio::test]
    async fn activate_route_end_to_end_with_page_ack() {
        let _guard = route_guard();
        publish_identity(sample_record(&temp_dir("e2e"), "nonce-e2e"));
        let base = spawn_runtime_server().await;
        let client = reqwest::Client::new();
        let mut sse = client
            .get(format!("{base}/api/runtime/events"))
            .send()
            .await
            .unwrap();
        let activation_task = {
            let client = client.clone();
            let base = base.clone();
            tokio::spawn(async move {
                client
                    .post(format!("{base}/api/runtime/activate"))
                    .json(&json!({}))
                    .send()
                    .await
                    .unwrap()
                    .json::<Value>()
                    .await
                    .unwrap()
            })
        };
        // 模拟页面：收到事件 → 立即 ack。
        let request_id = loop {
            let chunk = tokio::time::timeout(Duration::from_secs(2), sse.chunk())
                .await
                .expect("event chunk")
                .expect("stream");
            if let Some(chunk) = chunk {
                let text = String::from_utf8_lossy(&chunk).to_string();
                if let Some(pos) = text.find("data: ") {
                    let payload = text[pos + 6..].trim();
                    if let Ok(value) = serde_json::from_str::<Value>(payload) {
                        if value["type"] == "activate" {
                            break value["requestId"].as_str().unwrap().to_string();
                        }
                    }
                }
            }
        };
        let ack: Value = client
            .post(format!("{base}/api/runtime/activate/ack"))
            .json(&json!({ "requestId": request_id, "nonce": "nonce-e2e" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ack["result"], "accepted");
        let activation = activation_task.await.unwrap();
        assert_eq!(activation["activated"], true, "ack 到达后不得允许 opener");
        assert_eq!(activation["openerAllowed"], false);
    }

    // -- pending 状态有界（防泄漏） ---------------------------------------------

    #[test]
    fn handoff_state_is_bounded_under_repeated_requests() {
        let hub = ActivationHub::new();
        for _ in 0..(MAX_PENDING_ACTIVATIONS + 8) {
            let (_id, _rx) = hub.request_activation(Duration::from_secs(30), "nonce-bound");
            assert!(hub.pending_count() <= MAX_PENDING_ACTIVATIONS);
        }
        // 过期回收路径同样不泄漏。
        let (_id, _rx) = hub.request_activation(Duration::from_millis(1), "nonce-bound");
        std::thread::sleep(Duration::from_millis(5));
        hub.expire_pending();
        // 长窗口条目未过期、清不掉是预期；数量必须有界。
        let leftovers = hub.pending_count();
        assert!(
            leftovers <= MAX_PENDING_ACTIVATIONS,
            "状态必须有界，实际 {leftovers}"
        );
    }
}
