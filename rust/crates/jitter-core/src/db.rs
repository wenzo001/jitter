//! SQLite 数据层：schema、增量迁移、任务/日志/测试留档/设置的读写、保留清理。
//!
//! 与 TypeScript 版（`src/db.ts`）使用**同一个** schema 与迁移规则，
//! 所以现有数据库文件可以直接被 Rust 版接管，无需任何转换。

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as Json};

use crate::content;
use crate::types::{LogKind, TaskStatus};

pub const LOG_RETENTION_SETTING: &str = "logRetentionDays";
pub const SCHEMA_VERSION: i64 = 1;
/// 全局「默认跳过 TLS 证书校验」开关；新安装默认验证，旧库迁移时显式保留旧值。
pub const SKIP_TLS_VERIFY_SETTING: &str = "skipTlsVerify";
/// 接通电源时防止系统休眠（默认关闭）。
pub const PREVENT_SLEEP_ON_AC_SETTING: &str = "preventSleepOnAc";

/// 一轮保留清理最多删多少行：无上限的 DELETE 会把服务冻住，积压分批消化。
pub const PRUNE_BATCH_ROWS: i64 = 5000;

/// 每个任务保留多少条测试台留档。
pub const TEST_RUN_KEEP: i64 = 10;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// 暴露给 UI 的保留天数选项。
pub const LOG_CLEANUP_DAYS: [i64; 4] = [10, 30, 180, 365];

fn cleanup_label(days: i64) -> String {
    match days {
        10 => "10 天".to_string(),
        30 => "30 天".to_string(),
        180 => "半年".to_string(),
        365 => "一年".to_string(),
        other => format!("{other} 天"),
    }
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS tasks (
  id               TEXT PRIMARY KEY,
  name             TEXT NOT NULL,
  curl_command     TEXT,
  request_url      TEXT NOT NULL,
  request_method   TEXT NOT NULL DEFAULT 'GET',
  request_headers  TEXT,
  request_body     TEXT,
  request_options  TEXT NOT NULL DEFAULT '{}',
  window_start     TEXT NOT NULL,
  window_end       TEXT NOT NULL,
  daily_jitter_minutes INTEGER NOT NULL DEFAULT 0,
  schedule_kind    TEXT NOT NULL DEFAULT 'daily',
  interval_seconds INTEGER,
  interval_jitter_seconds INTEGER NOT NULL DEFAULT 0,
  interval_start_at INTEGER,
  status           TEXT NOT NULL DEFAULT 'active',
  next_run_at      INTEGER,
  paused_from      INTEGER,
  paused_until     INTEGER,
  created_at       INTEGER NOT NULL,
  updated_at       INTEGER NOT NULL,
  sort_order       INTEGER NOT NULL DEFAULT 0,
  notify_enabled   INTEGER NOT NULL DEFAULT 0,
  notify_curl_command TEXT,
  notify_url       TEXT,
  notify_method    TEXT,
  notify_headers   TEXT,
  notify_body      TEXT,
  notify_options   TEXT NOT NULL DEFAULT '{}',
  precheck_enabled INTEGER NOT NULL DEFAULT 0,
  precheck_curl_command TEXT,
  precheck_url     TEXT,
  precheck_method  TEXT,
  precheck_headers TEXT,
  precheck_body    TEXT,
  precheck_options TEXT NOT NULL DEFAULT '{}',
  precheck_expect_status INTEGER,
  precheck_expr    TEXT,
  precheck_weekdays TEXT,
  precheck_time_start TEXT,
  precheck_time_end TEXT,
  precheck_require_ac INTEGER NOT NULL DEFAULT 0,
  precheck_ip_pattern TEXT,
  run_on_startup   INTEGER NOT NULL DEFAULT 0,
  expect_status    INTEGER,
  expect_body      TEXT,
  expect_expr      TEXT
);

CREATE TABLE IF NOT EXISTS logs (
  id               INTEGER PRIMARY KEY AUTOINCREMENT,
  task_id          TEXT NOT NULL REFERENCES tasks(id),
  executed_at      INTEGER NOT NULL,
  request_url      TEXT,
  request_method   TEXT,
  request_headers  TEXT,
  request_body     TEXT,
  response_status  INTEGER,
  response_headers TEXT,
  response_body    TEXT,
  duration_ms      INTEGER,
  error            TEXT,
  aborted          INTEGER DEFAULT 0,
  kind             TEXT NOT NULL DEFAULT 'task',
  parent_log_id    INTEGER,
  matched          INTEGER,
  run_source       TEXT
);

CREATE TABLE IF NOT EXISTS test_runs (
  id               INTEGER PRIMARY KEY AUTOINCREMENT,
  task_id          TEXT NOT NULL REFERENCES tasks(id),
  created_at       INTEGER NOT NULL,
  ok               INTEGER NOT NULL,
  summary          TEXT NOT NULL,
  steps            TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_logs_task_time ON logs(task_id, executed_at DESC);
CREATE INDEX IF NOT EXISTS idx_logs_task_id ON logs(task_id, id DESC);
CREATE INDEX IF NOT EXISTS idx_logs_notify_parent ON logs(kind, parent_log_id, executed_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_logs_time ON logs(executed_at);
CREATE INDEX IF NOT EXISTS idx_test_runs_task ON test_runs(task_id, id DESC);
CREATE INDEX IF NOT EXISTS idx_logs_summary
  ON logs(task_id, executed_at DESC, id DESC, response_status, duration_ms, error, aborted, kind, parent_log_id, matched);
CREATE INDEX IF NOT EXISTS idx_logs_metrics
  ON logs(executed_at, kind, response_status, error, duration_ms);

CREATE TABLE IF NOT EXISTS settings (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

-- 访问密码：单行表（CHECK id = 1）。
-- 只存 Argon2id 的 PHC 串（`$argon2id$v=19$m=...`），不可逆：库被拷走也算不出原密码。
-- 服务端永远不回传这个字段。
CREATE TABLE IF NOT EXISTS auth_credential (
  id         INTEGER PRIMARY KEY CHECK (id = 1),
  hash       TEXT    NOT NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);

-- 登录会话：只存 token 的 SHA-256。
-- 明文 token 只存在于浏览器 Cookie 里，库被拷走也换不回可用会话。
CREATE TABLE IF NOT EXISTS auth_sessions (
  token_hash   TEXT PRIMARY KEY,
  created_at   INTEGER NOT NULL,
  last_seen_at INTEGER NOT NULL,
  expires_at   INTEGER NOT NULL,
  ip           TEXT,
  user_agent   TEXT
);
CREATE INDEX IF NOT EXISTS idx_auth_sessions_expires ON auth_sessions(expires_at);
CREATE INDEX IF NOT EXISTS idx_auth_sessions_ip ON auth_sessions(ip, last_seen_at DESC);

CREATE TABLE IF NOT EXISTS startup_task_runs (
  boot_id    TEXT NOT NULL,
  task_id    TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  claimed_at INTEGER NOT NULL,
  PRIMARY KEY (boot_id, task_id)
);

CREATE TABLE IF NOT EXISTS holiday_years (
  year       INTEGER PRIMARY KEY,
  days       TEXT NOT NULL,
  fetched_at INTEGER NOT NULL,
  day_count  INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS request_versions (
  id                 INTEGER PRIMARY KEY AUTOINCREMENT,
  hash               TEXT NOT NULL UNIQUE,
  url                TEXT,
  method             TEXT,
  headers_json       TEXT,
  request_body_hash  TEXT,
  options_json       TEXT
);

CREATE TABLE IF NOT EXISTS body_blobs (
  hash        TEXT PRIMARY KEY,
  byte_len    INTEGER NOT NULL,
  encoding    TEXT NOT NULL DEFAULT 'utf8',
  data        BLOB NOT NULL,
  -- 深校验（逐 blob 重算 SHA-256）通过时记录时刻；NULL = 从未校验。
  -- 有缓存后对账可以随日志增长接近 O(1) 摊销，10000 条库也不再逐行重哈希。
  verified_at INTEGER
);

-- 阶段 9：分块正文。
-- content_chunks 存全局唯一的正文块（同一段字节只落一份）；
-- blob_chunks 记录「整份正文 → 块序列」；content_blobs 是分块正文的目录。
CREATE TABLE IF NOT EXISTS content_chunks (
  hash        TEXT PRIMARY KEY,
  byte_len    INTEGER NOT NULL,
  data        BLOB NOT NULL,
  verified_at INTEGER
);

CREATE TABLE IF NOT EXISTS blob_chunks (
  blob_hash  TEXT NOT NULL,
  seq        INTEGER NOT NULL,
  chunk_hash TEXT NOT NULL,
  PRIMARY KEY (blob_hash, seq)
);

CREATE TABLE IF NOT EXISTS content_blobs (
  hash        TEXT PRIMARY KEY,
  byte_len    INTEGER NOT NULL,
  encoding    TEXT NOT NULL DEFAULT 'utf8',
  verified_at INTEGER
);

-- 内容组合：请求体 + 响应头 + 响应体三者都一样的日志共享同一份引用，
-- 于是「每条日志只存自己不同的内容」，重复组合只占一行。
CREATE TABLE IF NOT EXISTS content_sets (
  id                    INTEGER PRIMARY KEY AUTOINCREMENT,
  request_body_hash     TEXT NOT NULL,
  response_headers_hash TEXT NOT NULL,
  response_body_hash    TEXT NOT NULL,
  UNIQUE (request_body_hash, response_headers_hash, response_body_hash)
);

CREATE INDEX IF NOT EXISTS idx_blob_chunks_chunk ON blob_chunks(chunk_hash);

-- 数据展示模板库：任务通过 view_template_id 引用，保存时另存一份快照。
CREATE TABLE IF NOT EXISTS view_templates (
  id          TEXT PRIMARY KEY,
  name        TEXT NOT NULL,
  description TEXT,
  builtin     INTEGER NOT NULL DEFAULT 0,
  template    TEXT NOT NULL,
  created_at  INTEGER NOT NULL,
  updated_at  INTEGER NOT NULL
);

-- 接口调试工作区（2026-12-21）：只做加法。旧表 tasks / logs / test_runs 结构不变，
-- 新历史表与 logs 完全隔离（调试不写正式日志，删除任务也不删独立调试历史）。
CREATE TABLE IF NOT EXISTS request_collections (
  id         TEXT PRIMARY KEY,
  name       TEXT NOT NULL,
  sort_order INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS saved_requests (
  id            TEXT PRIMARY KEY,
  collection_id TEXT,
  name          TEXT NOT NULL,
  notes         TEXT NOT NULL DEFAULT '',
  method        TEXT NOT NULL,
  url           TEXT NOT NULL,
  draft_json    TEXT NOT NULL,
  version       INTEGER NOT NULL DEFAULT 1,
  created_at    INTEGER NOT NULL,
  updated_at    INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_saved_requests_collection_updated
  ON saved_requests(collection_id, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_saved_requests_updated
  ON saved_requests(updated_at DESC, id DESC);

CREATE TABLE IF NOT EXISTS request_environments (
  id         TEXT PRIMARY KEY,
  name       TEXT NOT NULL,
  version    INTEGER NOT NULL DEFAULT 1,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS request_variables (
  id             TEXT PRIMARY KEY,
  scope          TEXT NOT NULL CHECK(scope IN ('global','environment')),
  environment_id TEXT,
  name           TEXT NOT NULL,
  value          TEXT NOT NULL,
  value_type     TEXT NOT NULL DEFAULT 'string',
  sort_order     INTEGER NOT NULL DEFAULT 0,
  created_at     INTEGER NOT NULL,
  updated_at     INTEGER NOT NULL
);
-- 名称唯一性：全局 (scope='global') 与每个环境分别唯一。SQLite 的 NULL 不参与唯一，
-- 所以用表达式索引把 environment_id 的 NULL 归一成空串（与 TS 端约定一致）。
CREATE UNIQUE INDEX IF NOT EXISTS idx_request_variables_unique
  ON request_variables(scope, COALESCE(environment_id,''), name);
CREATE INDEX IF NOT EXISTS idx_request_variables_scope
  ON request_variables(scope, environment_id, sort_order, created_at);

CREATE TABLE IF NOT EXISTS request_history (
  id                      TEXT PRIMARY KEY,
  attempt_id              TEXT NOT NULL UNIQUE,
  created_at              INTEGER NOT NULL,
  finished_at             INTEGER,
  source                  TEXT NOT NULL,
  task_id                 TEXT,
  saved_request_id        TEXT,
  name                    TEXT NOT NULL DEFAULT '',
  method                  TEXT NOT NULL DEFAULT '',
  url                     TEXT NOT NULL DEFAULT '',
  status                  INTEGER,
  duration_ms             INTEGER,
  sent                    INTEGER NOT NULL DEFAULT 0,
  matched                 INTEGER,
  skipped                 INTEGER NOT NULL DEFAULT 0,
  outcome                 TEXT NOT NULL DEFAULT 'pending',
  error                   TEXT,
  pinned_at               INTEGER,
  draft_json              TEXT NOT NULL DEFAULT '{}',
  variable_snapshot_json  TEXT NOT NULL DEFAULT '{}',
  resolved_json           TEXT NOT NULL DEFAULT '{}',
  summary_json            TEXT NOT NULL DEFAULT '{}',
  steps_json              TEXT NOT NULL DEFAULT '[]',
  response_body           TEXT,
  response_headers_json   TEXT,
  request_headers_json    TEXT,
  request_body            TEXT,
  truncated               INTEGER NOT NULL DEFAULT 0,
  body_bytes              INTEGER NOT NULL DEFAULT 0,
  steps_bytes             INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_request_history_created
  ON request_history(created_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_request_history_pinned
  ON request_history(pinned_at DESC, created_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_request_history_task
  ON request_history(task_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_request_history_saved_request
  ON request_history(saved_request_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_request_history_source
  ON request_history(source, created_at DESC);
"#;

// ---------------------------------------------------------------------------
// 行类型
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRow {
    pub id: String,
    pub name: String,
    pub curl_command: Option<String>,
    pub request_url: String,
    pub request_method: String,
    pub request_headers: Option<String>,
    pub request_body: Option<String>,
    pub request_options: Option<String>,
    pub window_start: String,
    pub window_end: String,
    pub daily_jitter_minutes: i64,
    pub schedule_kind: String,
    pub interval_seconds: Option<i64>,
    pub interval_jitter_seconds: i64,
    pub interval_start_at: Option<i64>,
    pub status: String,
    pub next_run_at: Option<i64>,
    pub paused_from: Option<i64>,
    pub paused_until: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
    pub sort_order: i64,
    pub notify_enabled: i64,
    pub notify_curl_command: Option<String>,
    pub notify_url: Option<String>,
    pub notify_method: Option<String>,
    pub notify_headers: Option<String>,
    pub notify_body: Option<String>,
    pub notify_options: Option<String>,
    pub precheck_enabled: i64,
    pub precheck_curl_command: Option<String>,
    pub precheck_url: Option<String>,
    pub precheck_method: Option<String>,
    pub precheck_headers: Option<String>,
    pub precheck_body: Option<String>,
    pub precheck_options: Option<String>,
    pub precheck_expect_status: Option<i64>,
    pub precheck_expr: Option<String>,
    pub precheck_weekdays: Option<String>,
    pub precheck_time_start: Option<String>,
    pub precheck_time_end: Option<String>,
    pub precheck_require_ac: i64,
    pub precheck_ip_pattern: Option<String>,
    /// 工作日 / 休息日条件：`workday` / `offday`；NULL 表示不限制。
    pub precheck_day_type: Option<String>,
    /// 必须已连接网络（WiFi / 网线）才执行；0 = 不限制。
    pub precheck_require_network: i64,
    /// 这个任务的日志保留天数；NULL = 跟随全局设置，0 = 永久保留。
    pub log_retention_days: Option<i64>,
    pub run_on_startup: i64,
    pub expect_status: Option<i64>,
    pub expect_body: Option<String>,
    pub expect_expr: Option<String>,
    /// 数据展示：开启后任务卡显示指标徽标、右栏显示看板。
    pub view_enabled: i64,
    pub view_template_id: Option<String>,
    /// 引用模板的快照（模板被删时兜底）。
    pub view_template: Option<String>,
    /// 任务卡上显示哪几个指标（JSON 数组）。
    pub view_card_fields: Option<String>,
}

fn map_task(row: &Row<'_>) -> rusqlite::Result<TaskRow> {
    Ok(TaskRow {
        id: row.get("id")?,
        name: row.get("name")?,
        curl_command: row.get("curl_command")?,
        request_url: row.get("request_url")?,
        request_method: row.get("request_method")?,
        request_headers: row.get("request_headers")?,
        request_body: row.get("request_body")?,
        request_options: row.get("request_options")?,
        window_start: row.get("window_start")?,
        window_end: row.get("window_end")?,
        daily_jitter_minutes: row.get("daily_jitter_minutes")?,
        schedule_kind: row.get("schedule_kind")?,
        interval_seconds: row.get("interval_seconds")?,
        interval_jitter_seconds: row.get("interval_jitter_seconds")?,
        interval_start_at: row.get("interval_start_at")?,
        status: row.get("status")?,
        next_run_at: row.get("next_run_at")?,
        paused_from: row.get("paused_from")?,
        paused_until: row.get("paused_until")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
        sort_order: row.get("sort_order")?,
        notify_enabled: row.get("notify_enabled")?,
        notify_curl_command: row.get("notify_curl_command")?,
        notify_url: row.get("notify_url")?,
        notify_method: row.get("notify_method")?,
        notify_headers: row.get("notify_headers")?,
        notify_body: row.get("notify_body")?,
        notify_options: row.get("notify_options")?,
        precheck_enabled: row.get("precheck_enabled")?,
        precheck_curl_command: row.get("precheck_curl_command")?,
        precheck_url: row.get("precheck_url")?,
        precheck_method: row.get("precheck_method")?,
        precheck_headers: row.get("precheck_headers")?,
        precheck_body: row.get("precheck_body")?,
        precheck_options: row.get("precheck_options")?,
        precheck_expect_status: row.get("precheck_expect_status")?,
        precheck_expr: row.get("precheck_expr")?,
        precheck_weekdays: row.get("precheck_weekdays")?,
        precheck_time_start: row.get("precheck_time_start")?,
        precheck_time_end: row.get("precheck_time_end")?,
        precheck_require_ac: row.get("precheck_require_ac")?,
        precheck_ip_pattern: row.get("precheck_ip_pattern")?,
        precheck_day_type: row.get("precheck_day_type")?,
        precheck_require_network: row.get("precheck_require_network")?,
        log_retention_days: row.get("log_retention_days")?,
        run_on_startup: row.get("run_on_startup")?,
        expect_status: row.get("expect_status")?,
        expect_body: row.get("expect_body")?,
        expect_expr: row.get("expect_expr")?,
        view_enabled: row.get("view_enabled")?,
        view_template_id: row.get("view_template_id")?,
        view_template: row.get("view_template")?,
        view_card_fields: row.get("view_card_fields")?,
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogRow {
    pub id: i64,
    pub task_id: String,
    pub executed_at: i64,
    pub request_url: Option<String>,
    pub request_method: Option<String>,
    pub request_headers: Option<String>,
    pub request_body: Option<String>,
    pub response_status: Option<i64>,
    pub response_headers: Option<String>,
    pub response_body: Option<String>,
    pub duration_ms: Option<i64>,
    pub error: Option<String>,
    pub aborted: i64,
    pub kind: String,
    pub parent_log_id: Option<i64>,
    pub matched: Option<i64>,
    /// 触发来源：scheduled（定时）/ manual（立即执行）；历史数据为 NULL。
    pub run_source: Option<String>,
}

const LOG_FULL_COLUMNS: &str = "id, task_id, executed_at, request_url, request_method, request_headers, request_body, response_status, response_headers, response_body, duration_ms, error, aborted, kind, parent_log_id, matched, run_source";

fn map_log(row: &Row<'_>) -> rusqlite::Result<LogRow> {
    Ok(LogRow {
        id: row.get(0)?,
        task_id: row.get(1)?,
        executed_at: row.get(2)?,
        request_url: row.get(3)?,
        request_method: row.get(4)?,
        request_headers: row.get(5)?,
        request_body: row.get(6)?,
        response_status: row.get(7)?,
        response_headers: row.get(8)?,
        response_body: row.get(9)?,
        duration_ms: row.get(10)?,
        error: row.get(11)?,
        aborted: row.get(12)?,
        kind: row.get(13)?,
        parent_log_id: row.get(14)?,
        matched: row.get(15)?,
        run_source: row.get(16)?,
    })
}

/// 日志列表用的轻量行（不带请求/响应正文）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogSummary {
    pub id: i64,
    pub task_id: String,
    pub executed_at: i64,
    pub request_url: Option<String>,
    pub request_method: Option<String>,
    pub response_status: Option<i64>,
    pub duration_ms: Option<i64>,
    pub error: Option<String>,
    pub aborted: i64,
    pub kind: String,
    pub parent_log_id: Option<i64>,
    pub matched: Option<i64>,
    /// 触发来源：scheduled（定时）/ manual（立即执行）；历史数据为 NULL。
    pub run_source: Option<String>,
}

/// 列表用的轻量列：请求地址/方法优先取内容寻址里的请求版本，
/// 旧列还有值时以旧列兜底（迁移中间态也能正常显示）。
const LOG_SUMMARY_COLUMNS_JOINED: &str = "l.id, l.task_id, l.executed_at, COALESCE(rv.url, l.request_url), COALESCE(rv.method, l.request_method), l.response_status, l.duration_ms, l.error, l.aborted, l.kind, l.parent_log_id, l.matched, l.run_source";

/// 列表查询统一带上请求版本 JOIN：旧列被压缩清空后，地址仍在版本表里。
const LOG_SUMMARY_FROM: &str =
    "FROM logs l LEFT JOIN request_versions rv ON rv.id = l.request_version_id";

fn map_log_summary(row: &Row<'_>) -> rusqlite::Result<LogSummary> {
    Ok(LogSummary {
        id: row.get(0)?,
        task_id: row.get(1)?,
        executed_at: row.get(2)?,
        request_url: row.get(3)?,
        request_method: row.get(4)?,
        response_status: row.get(5)?,
        duration_ms: row.get(6)?,
        error: row.get(7)?,
        aborted: row.get(8)?,
        kind: row.get(9)?,
        parent_log_id: row.get(10)?,
        matched: row.get(11)?,
        run_source: row.get(12)?,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestRunRow {
    pub id: i64,
    pub task_id: String,
    pub created_at: i64,
    pub ok: i64,
    pub summary: String,
    pub steps: String,
}

// ---------------------------------------------------------------------------
// 输入类型
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct RequestParts {
    pub url: String,
    pub method: String,
    pub headers: Option<String>,
    pub body: Option<String>,
    pub options: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct NewTaskInput {
    pub name: String,
    pub status: Option<String>,
    pub curl_command: Option<String>,
    pub request: RequestParts,
    pub window_start: String,
    pub window_end: String,
    pub daily_jitter_minutes: Option<i64>,
    pub schedule_kind: Option<String>,
    pub interval_seconds: Option<i64>,
    pub interval_jitter_seconds: Option<i64>,
    pub interval_start_at: Option<i64>,
    pub notify_enabled: bool,
    pub notify_curl_command: Option<String>,
    pub notify_request: Option<RequestParts>,
    pub expect_status: Option<i64>,
    pub expect_body: Option<String>,
    pub expect_expr: Option<String>,
    pub precheck_enabled: bool,
    pub precheck_curl_command: Option<String>,
    pub precheck_request: Option<RequestParts>,
    pub precheck_expect_status: Option<i64>,
    pub precheck_expr: Option<String>,
    pub precheck_weekdays: Option<Vec<i64>>,
    pub precheck_time_start: Option<String>,
    pub precheck_time_end: Option<String>,
    pub precheck_require_ac: bool,
    /// 必须已连接网络（WiFi 或网线）才执行。
    pub precheck_require_network: bool,
    /// 这个任务的日志保留天数：None = 跟随全局设置，Some(0) = 永久保留。
    pub log_retention_days: Option<i64>,
    pub precheck_ip_pattern: Option<String>,
    /// `workday`（仅工作日）/ `offday`（仅休息日）；None 表示不限制。
    pub precheck_day_type: Option<String>,
    /// Jitter 启动后自动执行一次（单任务配置，默认关闭）。
    pub run_on_startup: bool,
    /// 数据展示：开启后任务卡显示指标徽标、右栏显示看板。
    pub view_enabled: bool,
    pub view_template_id: Option<String>,
    /// 引用模板的快照（服务端在保存时按 id 查出写入，客户端不直接传）。
    pub view_template: Option<String>,
    /// 任务卡上显示哪几个指标（对应模板 card.items 的 label）。
    pub view_card_fields: Option<Vec<String>>,
}

/// 创建/更新任务共用的列值计算（guard 开关的判定逻辑与 TS 版一致）。
struct TaskColumns {
    notify_enabled: i64,
    notify: Option<RequestParts>,
    precheck: Option<RequestParts>,
    guard_enabled: bool,
    weekdays: Option<String>,
    require_ac: bool,
    require_network: bool,
    ip_pattern: Option<String>,
    day_type: Option<String>,
    log_retention_days: Option<i64>,
}

fn task_columns(input: &NewTaskInput) -> TaskColumns {
    let notify_enabled = if input.notify_enabled { 1 } else { 0 };
    let notify = if notify_enabled == 1 {
        input.notify_request.clone()
    } else {
        None
    };
    let precheck = if input.precheck_enabled {
        input.precheck_request.clone()
    } else {
        None
    };
    let local_guard = input
        .precheck_weekdays
        .as_ref()
        .map(|days| !days.is_empty())
        .unwrap_or(false)
        || input.precheck_time_start.is_some()
        || input.precheck_time_end.is_some()
        || input.precheck_day_type.is_some();
    let host_guard = input.precheck_require_ac
        || input.precheck_require_network
        || input
            .precheck_ip_pattern
            .as_ref()
            .map_or(false, |pattern| !pattern.is_empty());
    let guard_enabled = input.precheck_enabled && (precheck.is_some() || local_guard || host_guard);
    let weekdays = if guard_enabled {
        input
            .precheck_weekdays
            .as_ref()
            .filter(|days| !days.is_empty())
            .map(|days| {
                days.iter()
                    .map(|day| day.to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            })
    } else {
        None
    };
    let ip_pattern = if guard_enabled {
        input
            .precheck_ip_pattern
            .clone()
            .filter(|pattern| !pattern.is_empty())
    } else {
        None
    };
    let day_type = if guard_enabled {
        input
            .precheck_day_type
            .clone()
            .filter(|value| value == "workday" || value == "offday")
    } else {
        None
    };
    TaskColumns {
        notify_enabled,
        notify,
        precheck,
        guard_enabled,
        weekdays,
        require_ac: guard_enabled && input.precheck_require_ac,
        require_network: guard_enabled && input.precheck_require_network,
        ip_pattern,
        day_type,
        // 只接受 0（永久）或 1–3650 天，其余按“跟随全局”处理。
        log_retention_days: input
            .log_retention_days
            .filter(|days| (0..=3650).contains(days)),
    }
}

// ---------------------------------------------------------------------------
// 全局连接
// ---------------------------------------------------------------------------

pub struct Db {
    conn: Connection,
    path: PathBuf,
}

static DB: OnceLock<Mutex<Option<Db>>> = OnceLock::new();
static BLOCKING_GATE: LazyLock<Arc<tokio::sync::Mutex<()>>> =
    LazyLock::new(|| Arc::new(tokio::sync::Mutex::const_new(())));

fn db_slot() -> &'static Mutex<Option<Db>> {
    DB.get_or_init(|| Mutex::new(None))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbError(pub String);

impl std::fmt::Display for DbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DbError {}

impl From<rusqlite::Error> for DbError {
    fn from(error: rusqlite::Error) -> Self {
        DbError(error.to_string())
    }
}

pub(crate) fn with_db<T>(
    callback: impl FnOnce(&mut Connection, &Path) -> Result<T, DbError>,
) -> Result<T, DbError> {
    let mut guard = db_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let db = guard
        .as_mut()
        .ok_or_else(|| DbError("数据库尚未初始化，请先调用 initDb()".into()))?;
    let path = db.path.clone();
    callback(&mut db.conn, &path)
}

/// 兼容直接要连接的调用方（备份模块的 VACUUM INTO 等）。
pub fn with_connection<T>(
    callback: impl FnOnce(&Connection) -> Result<T, DbError>,
) -> Result<T, DbError> {
    let mut guard = db_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let db = guard
        .as_mut()
        .ok_or_else(|| DbError("数据库尚未初始化，请先调用 initDb()".into()))?;
    callback(&db.conn)
}

pub async fn blocking<T>(
    callback: impl FnOnce() -> Result<T, DbError> + Send + 'static,
) -> Result<T, DbError>
where
    T: Send + 'static,
{
    // 门必须活到阻塞闭包结束；外层 future 取消不会撤掉已经启动的数据库工作。
    let gate = BLOCKING_GATE.clone().lock_owned().await;
    tokio::task::spawn_blocking(move || {
        let _gate = gate;
        callback()
    })
    .await
    .map_err(|error| DbError(format!("数据库后台任务执行失败：{error}")))?
}

pub fn close_db() {
    let mut guard = db_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = None;
}

/// 解析数据库路径：显式参数 > 环境变量 > 默认 data/app.db。
pub fn resolve_db_path(path: Option<&str>, env: Option<&str>) -> PathBuf {
    let candidate = path
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| env.map(str::trim).filter(|value| !value.is_empty()));
    match candidate {
        Some(value) => PathBuf::from(value),
        None => PathBuf::from("data").join("app.db"),
    }
}

/// 追加列；返回 true 表示该列是本次新增的（需要回填的列据此只回填一次）。
fn ensure_column(
    conn: &Connection,
    table: &str,
    column: &str,
    definition: &str,
) -> Result<bool, DbError> {
    let mut statement = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let columns: Vec<String> = statement
        .query_map([], |row| row.get::<_, String>(1))?
        .filter_map(|result| result.ok())
        .collect();
    if !columns.iter().any(|name| name == column) {
        conn.execute(
            &format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"),
            [],
        )?;
        return Ok(true);
    }
    Ok(false)
}

/// 本地零点，可按整自然日偏移（DST 安全）。
pub fn local_day_start(timestamp: i64, offset_days: i64) -> i64 {
    crate::window::start_of_local_day(timestamp, offset_days)
}

/// 旧版只存 `paused_until`，会让「明天开始暂停」变成「立即开始」；
/// 升级时用确定规则补 `paused_from`（详见 TS 版注释）。
fn backfill_pause_from(conn: &Connection) -> Result<(), DbError> {
    let mut rows: Vec<(String, i64)> = {
        let mut statement = conn.prepare(
            "SELECT id, paused_until FROM tasks WHERE paused_until IS NOT NULL AND paused_from IS NULL",
        )?;
        let mapped = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?
            .filter_map(|result| result.ok())
            .collect();
        mapped
    };
    if rows.is_empty() {
        return Ok(());
    }
    let now = chrono::Utc::now().timestamp_millis();
    let today = local_day_start(now, 0);
    let mut inferred = 0usize;
    for (id, paused_until) in rows.drain(..) {
        if paused_until <= now {
            conn.execute(
                "UPDATE tasks SET paused_from = NULL, paused_until = NULL WHERE id = ?1",
                params![id],
            )?;
            continue;
        }
        conn.execute(
            "UPDATE tasks SET paused_from = ?1, next_run_at = NULL WHERE id = ?2",
            params![today, id],
        )?;
        inferred += 1;
    }
    tracing::warn!(
        "[jitter] 已迁移 {} 条旧版暂停记录（{} 条按「升级当天 00:00 起继续暂停至原恢复时刻」处理）；如有需要请重新设置一次暂停",
        rows.len(),
        inferred
    );
    Ok(())
}

fn is_hhmm(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 5
        && bytes[2] == b':'
        && bytes[0].is_ascii_digit()
        && bytes[1].is_ascii_digit()
        && bytes[3].is_ascii_digit()
        && bytes[4].is_ascii_digit()
        && bytes[0] <= b'2'
        && (bytes[0] < b'2' || bytes[1] <= b'3')
        && bytes[3] <= b'5'
}

/// 旧调度（含已移除的 Cron）修复为每天窗口。
fn backfill_schedule_kind(conn: &Connection) -> Result<(), DbError> {
    let broken: Vec<(String, String, Option<String>, String, String)> = {
        let mut statement = conn.prepare(
            "SELECT id, name, schedule_kind, window_start, window_end
               FROM tasks
              WHERE schedule_kind IS NULL OR schedule_kind NOT IN ('daily', 'interval')",
        )?;
        let mapped: Vec<(String, String, Option<String>, String, String)> = statement
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })?
            .filter_map(|result| result.ok())
            .collect();
        mapped
    };
    if broken.is_empty() {
        return Ok(());
    }
    for (id, name, _, window_start, window_end) in broken {
        let has_window =
            is_hhmm(&window_start) && is_hhmm(&window_end) && window_start != window_end;
        if has_window {
            conn.execute(
                "UPDATE tasks SET schedule_kind = 'daily', daily_jitter_minutes = 0,
                        interval_seconds = NULL, interval_jitter_seconds = 0,
                        interval_start_at = NULL WHERE id = ?1",
                params![id],
            )?;
        } else {
            conn.execute(
                "UPDATE tasks SET schedule_kind = 'daily', daily_jitter_minutes = 0,
                        interval_seconds = NULL, interval_jitter_seconds = 0,
                        interval_start_at = NULL, window_start = ?1, window_end = ?2,
                        next_run_at = NULL WHERE id = ?3",
                params!["00:00", "00:05", id],
            )?;
        }
        tracing::warn!("[jitter] 已把旧调度「{name}」改为「每天窗口」；请到页面确认执行时间");
    }
    Ok(())
}

/// 给每个任务一个显式位置，保持「最新在前」的可见顺序。
fn backfill_sort_order(conn: &Connection) -> Result<(), DbError> {
    let ids: Vec<String> = {
        let mut statement =
            conn.prepare("SELECT id FROM tasks ORDER BY created_at DESC, rowid DESC")?;
        let mapped: Vec<String> = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        mapped
    };
    for (index, id) in ids.iter().enumerate() {
        conn.execute(
            "UPDATE tasks SET sort_order = ?1 WHERE id = ?2",
            params![index as i64, id],
        )?;
    }
    Ok(())
}

fn preserve_legacy_tls(conn: &Connection) -> Result<(), DbError> {
    let skip_verify = conn
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            params![SKIP_TLS_VERIFY_SETTING],
            |row| row.get::<_, String>(0),
        )
        .ok()
        .map_or(true, |value| value.trim() != "0");
    if skip_verify {
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, '1')
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![SKIP_TLS_VERIFY_SETTING],
        )?;
    }
    let mut statement =
        conn.prepare("SELECT id, request_options, precheck_options, notify_options FROM tasks")?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, request, precheck, notify) in rows {
        if !skip_verify {
            continue;
        }
        for (column, raw) in [
            ("request_options", request),
            ("precheck_options", precheck),
            ("notify_options", notify),
        ] {
            let Some(mut options) = raw
                .as_deref()
                .and_then(|text| serde_json::from_str::<Json>(text).ok())
            else {
                continue;
            };
            let Some(object) = options.as_object_mut() else {
                continue;
            };
            if !object.contains_key("insecure") {
                object.insert("insecure".to_string(), Json::Bool(true));
                conn.execute(
                    &format!("UPDATE tasks SET {column} = ?1 WHERE id = ?2"),
                    params![options.to_string(), id],
                )?;
            }
        }
    }
    Ok(())
}

fn migrate(conn: &Connection, legacy: bool) -> Result<(), DbError> {
    ensure_column(
        conn,
        "tasks",
        "request_options",
        "TEXT NOT NULL DEFAULT '{}'",
    )?;
    ensure_column(
        conn,
        "tasks",
        "notify_options",
        "TEXT NOT NULL DEFAULT '{}'",
    )?;
    ensure_column(conn, "tasks", "paused_until", "INTEGER")?;
    ensure_column(conn, "tasks", "paused_from", "INTEGER")?;
    ensure_column(conn, "tasks", "expect_expr", "TEXT")?;
    ensure_column(
        conn,
        "tasks",
        "schedule_kind",
        "TEXT NOT NULL DEFAULT 'daily'",
    )?;
    ensure_column(
        conn,
        "tasks",
        "daily_jitter_minutes",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    ensure_column(conn, "tasks", "interval_seconds", "INTEGER")?;
    ensure_column(
        conn,
        "tasks",
        "interval_jitter_seconds",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    ensure_column(conn, "tasks", "interval_start_at", "INTEGER")?;
    ensure_column(
        conn,
        "tasks",
        "precheck_enabled",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    ensure_column(conn, "tasks", "precheck_curl_command", "TEXT")?;
    ensure_column(conn, "tasks", "precheck_url", "TEXT")?;
    ensure_column(conn, "tasks", "precheck_method", "TEXT")?;
    ensure_column(conn, "tasks", "precheck_headers", "TEXT")?;
    ensure_column(conn, "tasks", "precheck_body", "TEXT")?;
    ensure_column(
        conn,
        "tasks",
        "precheck_options",
        "TEXT NOT NULL DEFAULT '{}'",
    )?;
    ensure_column(conn, "tasks", "precheck_expect_status", "INTEGER")?;
    ensure_column(conn, "tasks", "precheck_expr", "TEXT")?;
    ensure_column(conn, "tasks", "precheck_weekdays", "TEXT")?;
    ensure_column(conn, "tasks", "precheck_time_start", "TEXT")?;
    ensure_column(conn, "tasks", "precheck_time_end", "TEXT")?;
    ensure_column(
        conn,
        "tasks",
        "precheck_require_ac",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    ensure_column(conn, "tasks", "precheck_ip_pattern", "TEXT")?;
    ensure_column(conn, "tasks", "precheck_day_type", "TEXT")?;
    ensure_column(
        conn,
        "tasks",
        "precheck_require_network",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    ensure_column(conn, "tasks", "log_retention_days", "INTEGER")?;
    ensure_column(
        conn,
        "tasks",
        "run_on_startup",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    ensure_column(conn, "logs", "run_source", "TEXT")?;
    // 阶段 8：日志内容寻址的加法列。旧列一律保留，旧版程序仍可直接读。
    // content_state：0=待回填，1=已迁移并可解析，2=明确失败。
    ensure_column(conn, "logs", "request_version_id", "INTEGER")?;
    ensure_column(conn, "logs", "request_body_hash", "TEXT")?;
    ensure_column(
        conn,
        "logs",
        "request_body_present",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    ensure_column(conn, "logs", "response_headers_hash", "TEXT")?;
    ensure_column(
        conn,
        "logs",
        "response_headers_present",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    ensure_column(conn, "logs", "response_body_hash", "TEXT")?;
    ensure_column(
        conn,
        "logs",
        "response_body_present",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    ensure_column(conn, "logs", "content_state", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_column(conn, "logs", "content_error", "TEXT")?;
    // 阶段 9：分块去重。
    // content_set_id 指向 content_sets：整条日志的内容引用只占一个整数。
    // compacted=1 表示旧正文列已经清空（内容只存在于内容寻址结构里）。
    ensure_column(conn, "logs", "content_set_id", "INTEGER")?;
    ensure_column(conn, "logs", "compacted", "INTEGER NOT NULL DEFAULT 0")?;
    // 数据展示（看板）：默认关闭，旧任务行为不变。
    ensure_column(
        conn,
        "tasks",
        "view_enabled",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    ensure_column(conn, "tasks", "view_template_id", "TEXT")?;
    ensure_column(conn, "tasks", "view_template", "TEXT")?;
    ensure_column(conn, "tasks", "view_card_fields", "TEXT")?;
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_logs_content_state ON logs(content_state, id);
         CREATE INDEX IF NOT EXISTS idx_logs_notify_parent ON logs(kind, parent_log_id, executed_at DESC, id DESC);
         CREATE INDEX IF NOT EXISTS idx_logs_request_version ON logs(request_version_id);
         CREATE INDEX IF NOT EXISTS idx_logs_request_body_hash ON logs(request_body_hash);
         CREATE INDEX IF NOT EXISTS idx_logs_response_headers_hash ON logs(response_headers_hash);
         CREATE INDEX IF NOT EXISTS idx_logs_response_body_hash ON logs(response_body_hash);
         CREATE INDEX IF NOT EXISTS idx_logs_content_set ON logs(content_set_id);
         CREATE INDEX IF NOT EXISTS idx_logs_compacted ON logs(compacted, id);
         CREATE INDEX IF NOT EXISTS idx_request_versions_body_hash ON request_versions(request_body_hash);",
    )?;
    let sort_order_added =
        ensure_column(conn, "tasks", "sort_order", "INTEGER NOT NULL DEFAULT 0")?;
    // 只在列刚加时按创建时间回填一次；之后必须尊重用户拖动后的顺序。
    if sort_order_added {
        backfill_sort_order(conn)?;
    }
    backfill_schedule_kind(conn)?;
    backfill_pause_from(conn)?;
    if legacy {
        preserve_legacy_tls(conn)?;
    } else {
        // 新库必须留下显式标记，否则下次打开会被误判为旧库。
        conn.execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES (?1, '0')",
            params![SKIP_TLS_VERIFY_SETTING],
        )?;
    }
    Ok(())
}

fn enable_incremental_auto_vacuum(conn: &mut Connection) -> rusqlite::Result<()> {
    conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
    conn.execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")
}

/// 打开（或复用）数据库连接。
pub fn init_db(path: Option<&str>) -> Result<(), DbError> {
    let target = resolve_db_path(path, std::env::var("JITTER_DB_PATH").ok().as_deref());
    let mut guard = db_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(existing) = guard.as_ref() {
        if existing.path == target {
            return Ok(());
        }
    }
    *guard = None;

    if target != Path::new(":memory:") {
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                DbError(format!("无法创建数据目录 {}: {error}", parent.display()))
            })?;
        }
    }

    let mut conn = Connection::open(&target)?;
    conn.pragma_update(None, "busy_timeout", 5000)?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version > SCHEMA_VERSION {
        return Err(DbError(format!(
            "数据库版本 {version} 高于当前支持的版本 {SCHEMA_VERSION}，请使用新版 Jitter 打开"
        )));
    }
    let legacy: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'tasks')",
        [],
        |row| row.get(0),
    )?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    // 必须在第一次建表之前设置：新库会以小块回收页，而不是等一次全量 VACUUM。
    let auto_vacuum: i64 = conn.query_row("PRAGMA auto_vacuum", [], |row| row.get(0))?;
    if auto_vacuum != 2 {
        if let Err(error) = enable_incremental_auto_vacuum(&mut conn) {
            tracing::warn!("数据库 auto-vacuum 模式迁移失败，将继续使用当前模式: {error}");
        }
    }
    {
        let tx = conn.transaction()?;
        tx.execute_batch(SCHEMA)?;
        migrate(&tx, legacy)?;
        // 内置展示模板：只补缺，不覆盖用户改动（INSERT OR IGNORE）。
        seed_builtin_templates(&tx)?;
        // 上次进程异常退出时尚未收尾的调试历史：标为 interrupted，绝不自动补发。
        recover_interrupted_request_history(&tx, chrono::Utc::now().timestamp_millis())?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
    }
    let check: String = conn.pragma_query_value(None, "quick_check", |row| row.get(0))?;
    if check != "ok" {
        return Err(DbError(format!("数据库完整性检查失败: {check}")));
    }

    *guard = Some(Db { conn, path: target });
    Ok(())
}

pub fn claim_startup_task(boot_id: &str, task_id: &str) -> Result<bool, DbError> {
    if boot_id.trim().is_empty() || task_id.trim().is_empty() {
        return Ok(false);
    }
    with_db(|conn, _| {
        let changed = conn.execute(
            "INSERT OR IGNORE INTO startup_task_runs (boot_id, task_id, claimed_at) VALUES (?1, ?2, ?3)",
            params![boot_id, task_id, chrono::Utc::now().timestamp_millis()],
        )?;
        Ok(changed == 1)
    })
}

pub fn get_schema_version() -> Result<i64, DbError> {
    with_connection(|conn| {
        conn.pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(DbError::from)
    })
}

/// 新任务的位置：比当前最靠前的还要靠前（历史行为「最新在前」）。
pub fn next_sort_order() -> Result<i64, DbError> {
    with_db(|conn, _| {
        let value: Option<i64> = conn
            .query_row("SELECT MIN(sort_order) FROM tasks", [], |row| row.get(0))
            .unwrap_or(None);
        Ok(value.map_or(0, |min| min - 1))
    })
}

/// 保存任务列表的新顺序（ids 必须是现有任务的完整排列）。
pub fn reorder_tasks(ids: &[String]) -> Result<(), DbError> {
    with_db(|conn, _| {
        let tx = conn.transaction()?;
        for (index, id) in ids.iter().enumerate() {
            tx.execute(
                "UPDATE tasks SET sort_order = ?1 WHERE id = ?2",
                params![index as i64, id],
            )?;
        }
        tx.commit()?;
        Ok(())
    })
}

pub fn create_task(input: &NewTaskInput, id: &str, now: i64) -> Result<TaskRow, DbError> {
    let columns = task_columns(input);
    let sort_order = next_sort_order()?;
    let notify = columns.notify.as_ref();
    let precheck = columns.precheck.as_ref();
    with_db(|conn, _| {
        conn.execute(
            "INSERT INTO tasks (
              id, name, curl_command, request_url, request_method, request_headers, request_body, request_options,
              window_start, window_end, daily_jitter_minutes, schedule_kind, interval_seconds, interval_jitter_seconds,
              interval_start_at,
              status, next_run_at, paused_from, paused_until, created_at, updated_at, sort_order,
              notify_enabled, notify_curl_command, notify_url, notify_method, notify_headers, notify_body, notify_options,
              precheck_enabled, precheck_curl_command, precheck_url, precheck_method, precheck_headers,
              precheck_body, precheck_options, precheck_expect_status, precheck_expr,
              precheck_weekdays, precheck_time_start, precheck_time_end,
              precheck_require_ac, precheck_require_network, precheck_ip_pattern, precheck_day_type,
              expect_status, expect_body, expect_expr, log_retention_days, run_on_startup,
              view_enabled, view_template_id, view_template, view_card_fields
            ) VALUES (
              ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,
              ?23,?24,?25,?26,?27,?28,?29,?30,?31,?32,?33,?34,?35,?36,?37,?38,?39,?40,?41,?42,?43,?44,?45,?46,?47,?48,?49,?50,
              ?51,?52,?53,?54
            )",
            params![
                id,
                input.name,
                input.curl_command,
                input.request.url,
                input.request.method,
                input.request.headers.clone().unwrap_or_else(|| "{}".into()),
                input.request.body,
                input.request.options.clone().unwrap_or_else(|| "{}".into()),
                input.window_start,
                input.window_end,
                input.daily_jitter_minutes.unwrap_or(0),
                input.schedule_kind.clone().unwrap_or_else(|| "daily".into()),
                input.interval_seconds,
                input.interval_jitter_seconds.unwrap_or(0),
                input.interval_start_at,
                input.status.as_deref().filter(|status| *status == "stopped").unwrap_or("active"),
                None::<i64>,
                None::<i64>,
                None::<i64>,
                now,
                now,
                sort_order,
                columns.notify_enabled,
                if columns.notify_enabled == 1 { input.notify_curl_command.clone() } else { None },
                notify.map(|request| request.url.clone()),
                notify.map(|request| request.method.clone()),
                notify.map(|request| request.headers.clone().unwrap_or_else(|| "{}".into())),
                notify.and_then(|request| request.body.clone()),
                notify.map(|request| request.options.clone().unwrap_or_else(|| "{}".into()))
                    .unwrap_or_else(|| "{}".into()),
                if columns.guard_enabled { 1 } else { 0 },
                precheck.and_then(|_| input.precheck_curl_command.clone()),
                precheck.map(|request| request.url.clone()),
                precheck.map(|request| request.method.clone()),
                precheck.map(|request| request.headers.clone().unwrap_or_else(|| "{}".into())),
                precheck.and_then(|request| request.body.clone()),
                precheck.map(|request| request.options.clone().unwrap_or_else(|| "{}".into()))
                    .unwrap_or_else(|| "{}".into()),
                precheck.and(input.precheck_expect_status),
                precheck.and(input.precheck_expr.clone()),
                columns.weekdays,
                if columns.guard_enabled { input.precheck_time_start.clone() } else { None },
                if columns.guard_enabled { input.precheck_time_end.clone() } else { None },
                if columns.require_ac { 1 } else { 0 },
                if columns.require_network { 1 } else { 0 },
                columns.ip_pattern,
                columns.day_type,
                input.expect_status,
                input.expect_body,
                input.expect_expr,
                columns.log_retention_days,
                if input.run_on_startup { 1 } else { 0 },
                if input.view_enabled { 1 } else { 0 },
                input.view_template_id.clone(),
                input.view_template.clone(),
                input
                    .view_card_fields
                    .as_ref()
                    .map(|fields| serde_json::to_string(fields).unwrap_or_else(|_| "[]".into())),
            ],
        )?;
        Ok(())
    })?;
    get_task(id)?.ok_or_else(|| DbError("任务写入后无法读取".into()))
}

/// 覆盖任务的可编辑配置，保留 id/status/next_run_at/paused_*/created_at。
pub fn update_task_config(
    id: &str,
    input: &NewTaskInput,
    now: i64,
) -> Result<Option<TaskRow>, DbError> {
    with_db(|conn, _| update_task_row(conn, id, input, now))?;
    get_task(id)
}

/// 任务更新共用的 UPDATE（保持旧 `update_task_config` 的列集合与写入语义）。
/// 调用方必须已持有数据库连接锁。
fn update_task_row(
    conn: &Connection,
    id: &str,
    input: &NewTaskInput,
    now: i64,
) -> Result<(), DbError> {
    // updated_at 单调：同一毫秒内的多次更新也必须严格递增（客户端用旧值同步时会立即冲突）。
    let updated_at = next_task_updated_at(conn, id, now)?;
    let columns = task_columns(input);
    let notify = columns.notify.as_ref();
    let precheck = columns.precheck.as_ref();
    conn.execute(
        "UPDATE tasks SET
              name = ?1, curl_command = ?2, request_url = ?3, request_method = ?4, request_headers = ?5,
              request_body = ?6, request_options = ?7, window_start = ?8, window_end = ?9,
              daily_jitter_minutes = ?10, schedule_kind = ?11, interval_seconds = ?12,
              interval_jitter_seconds = ?13, interval_start_at = ?14,
              notify_enabled = ?15, notify_curl_command = ?16, notify_url = ?17, notify_method = ?18,
              notify_headers = ?19, notify_body = ?20, notify_options = ?21,
              precheck_enabled = ?22, precheck_curl_command = ?23, precheck_url = ?24, precheck_method = ?25,
              precheck_headers = ?26, precheck_body = ?27, precheck_options = ?28,
              precheck_expect_status = ?29, precheck_expr = ?30,
              precheck_weekdays = ?31, precheck_time_start = ?32, precheck_time_end = ?33,
              precheck_require_ac = ?34, precheck_require_network = ?35,
              precheck_ip_pattern = ?36, precheck_day_type = ?37,
              expect_status = ?38, expect_body = ?39, expect_expr = ?40,
              log_retention_days = ?41, run_on_startup = ?42,
              view_enabled = ?43, view_template_id = ?44, view_template = ?45, view_card_fields = ?46,
              updated_at = ?47
             WHERE id = ?48",
        params![
            input.name,
            input.curl_command,
            input.request.url,
            input.request.method,
            input.request.headers.clone().unwrap_or_else(|| "{}".into()),
            input.request.body,
            input.request.options.clone().unwrap_or_else(|| "{}".into()),
            input.window_start,
            input.window_end,
            input.daily_jitter_minutes.unwrap_or(0),
            input.schedule_kind.clone().unwrap_or_else(|| "daily".into()),
            input.interval_seconds,
            input.interval_jitter_seconds.unwrap_or(0),
            input.interval_start_at,
            columns.notify_enabled,
            if columns.notify_enabled == 1 { input.notify_curl_command.clone() } else { None },
            notify.map(|request| request.url.clone()),
            notify.map(|request| request.method.clone()),
            notify.map(|request| request.headers.clone().unwrap_or_else(|| "{}".into())),
            notify.and_then(|request| request.body.clone()),
            notify.map(|request| request.options.clone().unwrap_or_else(|| "{}".into()))
                .unwrap_or_else(|| "{}".into()),
            if columns.guard_enabled { 1 } else { 0 },
            precheck.and_then(|_| input.precheck_curl_command.clone()),
            precheck.map(|request| request.url.clone()),
            precheck.map(|request| request.method.clone()),
            precheck.map(|request| request.headers.clone().unwrap_or_else(|| "{}".into())),
            precheck.and_then(|request| request.body.clone()),
            precheck.map(|request| request.options.clone().unwrap_or_else(|| "{}".into()))
                .unwrap_or_else(|| "{}".into()),
            precheck.and(input.precheck_expect_status),
            precheck.and(input.precheck_expr.clone()),
            columns.weekdays,
            if columns.guard_enabled { input.precheck_time_start.clone() } else { None },
            if columns.guard_enabled { input.precheck_time_end.clone() } else { None },
            if columns.require_ac { 1 } else { 0 },
            if columns.require_network { 1 } else { 0 },
            columns.ip_pattern,
            columns.day_type,
            input.expect_status,
            input.expect_body,
            input.expect_expr,
            columns.log_retention_days,
            if input.run_on_startup { 1 } else { 0 },
            if input.view_enabled { 1 } else { 0 },
            input.view_template_id.clone(),
            input.view_template.clone(),
            input
                .view_card_fields
                .as_ref()
                .map(|fields| serde_json::to_string(fields).unwrap_or_else(|_| "[]".into())),
            updated_at,
            id,
        ],
    )?;
    Ok(())
}

/// 任务 `updated_at` 的严格单调值：`max(now, current + 1)`（任务不存在时用 `now`）。
/// 供任务配置更新与调度器写回（next_run_at / 暂停 / 启停）共用，避免同毫秒写回把版本写回旧值。
fn next_task_updated_at(conn: &Connection, id: &str, now: i64) -> Result<i64, DbError> {
    let current: Option<i64> = conn
        .query_row(
            "SELECT updated_at FROM tasks WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(match current {
        Some(current) => now.max(current.saturating_add(1)),
        None => now,
    })
}

pub fn get_task(id: &str) -> Result<Option<TaskRow>, DbError> {
    with_db(|conn, _| {
        let mut statement = conn.prepare("SELECT * FROM tasks WHERE id = ?1")?;
        let mut rows = statement.query_map(params![id], map_task)?;
        Ok(rows.next().transpose()?)
    })
}

pub fn list_tasks() -> Result<Vec<TaskRow>, DbError> {
    with_db(|conn, _| {
        let mut statement =
            conn.prepare("SELECT * FROM tasks ORDER BY sort_order ASC, created_at DESC")?;
        let rows = statement.query_map([], map_task)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
pub struct DeleteTaskOutcome {
    pub deleted: bool,
    pub deleted_logs: i64,
    pub deleted_test_runs: i64,
}

/// 立刻清理不再被引用的内容（供迁移 worker 在压缩之后调用）。
pub fn collect_unreferenced_content_now() -> Result<(), DbError> {
    with_db(|conn, _| {
        let tx = conn.transaction()?;
        collect_unreferenced_content(&tx)?;
        tx.commit()?;
        Ok(())
    })
}

/// 清理不再被任何日志引用的内容。
///
/// 引用来源有三个：内容组合（content_sets）、请求版本（request_versions）
/// 和尚未压缩的旧列残留引用。顺序有讲究：先删分块正文的目录，再删块序列，
/// 最后删块本身；内联正文只有在「没人引用」或「已经有分块副本」时才删。
///
/// `NOT IN (SELECT …)` 遇到子查询里的 NULL 会让整个条件变成 NULL（永远不成立），
/// 所以每个可空列的子查询都要显式排除 NULL，否则谁都不会被回收。
fn collect_unreferenced_content(conn: &Connection) -> Result<(), DbError> {
    conn.execute(
        "DELETE FROM request_versions
          WHERE NOT EXISTS (
            SELECT 1 FROM logs WHERE logs.request_version_id = request_versions.id
          )",
        [],
    )?;
    conn.execute(
        "DELETE FROM content_sets
          WHERE NOT EXISTS (
            SELECT 1 FROM logs WHERE logs.content_set_id = content_sets.id
          )",
        [],
    )?;
    // 分块正文：没人引用就删目录。
    conn.execute(
        "DELETE FROM content_blobs
          WHERE hash NOT IN (SELECT request_body_hash FROM content_sets)
            AND hash NOT IN (SELECT response_headers_hash FROM content_sets)
            AND hash NOT IN (SELECT response_body_hash FROM content_sets)
            AND hash NOT IN (
              SELECT request_body_hash FROM request_versions WHERE request_body_hash IS NOT NULL
            )
            AND hash NOT IN (SELECT request_body_hash FROM logs WHERE request_body_hash IS NOT NULL)
            AND hash NOT IN (SELECT response_headers_hash FROM logs WHERE response_headers_hash IS NOT NULL)
            AND hash NOT IN (SELECT response_body_hash FROM logs WHERE response_body_hash IS NOT NULL)",
        [],
    )?;
    // 块序列：目录没了，序列也就没有意义。
    conn.execute(
        "DELETE FROM blob_chunks
          WHERE blob_hash NOT IN (SELECT hash FROM content_blobs)",
        [],
    )?;
    // 块本身：没有任何正文序列引用才删。
    conn.execute(
        "DELETE FROM content_chunks
          WHERE hash NOT IN (SELECT chunk_hash FROM blob_chunks)",
        [],
    )?;
    // 内联正文：没人引用就删；已经有分块副本的（同一份内容的冗余副本）也删。
    conn.execute(
        "DELETE FROM body_blobs
          WHERE hash IN (SELECT hash FROM content_blobs)
             OR (hash NOT IN (SELECT request_body_hash FROM content_sets)
            AND hash NOT IN (SELECT response_headers_hash FROM content_sets)
            AND hash NOT IN (SELECT response_body_hash FROM content_sets)
            AND hash NOT IN (
              SELECT request_body_hash FROM request_versions WHERE request_body_hash IS NOT NULL
            )
            AND hash NOT IN (SELECT request_body_hash FROM logs WHERE request_body_hash IS NOT NULL)
            AND hash NOT IN (SELECT response_headers_hash FROM logs WHERE response_headers_hash IS NOT NULL)
            AND hash NOT IN (SELECT response_body_hash FROM logs WHERE response_body_hash IS NOT NULL))",
        [],
    )?;
    Ok(())
}

/// 删除任务连带全部日志与测试留档（一个事务里完成）。
pub fn delete_task(id: &str) -> Result<DeleteTaskOutcome, DbError> {
    with_db(|conn, _| {
        let tx = conn.transaction()?;
        let tests = tx.execute("DELETE FROM test_runs WHERE task_id = ?1", params![id])? as i64;
        let logs = tx.execute("DELETE FROM logs WHERE task_id = ?1", params![id])? as i64;
        let task = tx.execute("DELETE FROM tasks WHERE id = ?1", params![id])? as i64;
        collect_unreferenced_content(&tx)?;
        tx.commit()?;
        Ok(DeleteTaskOutcome {
            deleted: task > 0,
            deleted_logs: logs,
            deleted_test_runs: tests,
        })
    })
}

pub fn update_task_next_run(id: &str, next_run_at: Option<i64>, now: i64) -> Result<(), DbError> {
    with_db(|conn, _| {
        let updated_at = next_task_updated_at(conn, id, now)?;
        conn.execute(
            "UPDATE tasks SET next_run_at = ?1, updated_at = ?2 WHERE id = ?3",
            params![next_run_at, updated_at, id],
        )?;
        Ok(())
    })
}

pub fn update_task_next_run_if(
    id: &str,
    expected_next_run_at: Option<i64>,
    next_run_at: Option<i64>,
    now: i64,
) -> Result<bool, DbError> {
    with_db(|conn, _| {
        let updated_at = next_task_updated_at(conn, id, now)?;
        let updated = conn.execute(
            "UPDATE tasks SET next_run_at = ?1, updated_at = ?2
             WHERE id = ?3 AND next_run_at IS ?4",
            params![next_run_at, updated_at, id, expected_next_run_at],
        )?;
        Ok(updated > 0)
    })
}

pub fn record_missed_and_update_next_run_if(
    id: &str,
    expected_next_run_at: Option<i64>,
    next_run_at: Option<i64>,
    now: i64,
    missed: &NewLogInput,
) -> Result<bool, DbError> {
    with_db(|conn, _| {
        let tx = conn.transaction()?;
        let updated_at = next_task_updated_at(&tx, id, now)?;
        let updated = tx.execute(
            "UPDATE tasks SET next_run_at = ?1, updated_at = ?2
             WHERE id = ?3 AND next_run_at IS ?4",
            params![next_run_at, updated_at, id, expected_next_run_at],
        )?;
        if updated == 0 {
            return Ok(false);
        }
        let mode = resolve_content_write_mode(&tx)?;
        let log_id = insert_log_row(&tx, missed, mode)?;
        if mode != ContentWriteMode::Legacy {
            store_log_content(&tx, log_id, &log_content_of(missed))?;
        }
        tx.commit()?;
        Ok(true)
    })
}

/// 持久化暂停区间（`None` 清除）与下一次执行。
pub fn set_task_pause(
    id: &str,
    pause: Option<(i64, i64)>,
    next_run_at: Option<i64>,
    now: i64,
) -> Result<(), DbError> {
    with_db(|conn, _| {
        let updated_at = next_task_updated_at(conn, id, now)?;
        conn.execute(
            "UPDATE tasks SET paused_from = ?1, paused_until = ?2, next_run_at = ?3, updated_at = ?4 WHERE id = ?5",
            params![pause.map(|pair| pair.0), pause.map(|pair| pair.1), next_run_at, updated_at, id],
        )?;
        Ok(())
    })
}

/// 切换任务启停状态并清空暂停区间（单条 UPDATE，避免半途失败留下不一致状态）。
pub fn update_task_status_and_clear_pause(
    id: &str,
    status: TaskStatus,
    next_run_at: Option<i64>,
    now: i64,
) -> Result<(), DbError> {
    let text = match status {
        TaskStatus::Active => "active",
        TaskStatus::Stopped => "stopped",
    };
    with_db(|conn, _| {
        let updated_at = next_task_updated_at(conn, id, now)?;
        conn.execute(
            "UPDATE tasks
                SET status = ?1,
                    next_run_at = ?2,
                    paused_from = NULL,
                    paused_until = NULL,
                    updated_at = ?3
              WHERE id = ?4",
            params![text, next_run_at, updated_at, id],
        )?;
        Ok(())
    })
}

#[derive(Debug, Clone, Default)]
pub struct NewLogInput {
    pub task_id: String,
    pub executed_at: i64,
    pub request_url: Option<String>,
    pub request_method: Option<String>,
    pub request_headers: Option<String>,
    pub request_body: Option<String>,
    pub response_status: Option<i64>,
    pub response_headers: Option<String>,
    pub response_body: Option<String>,
    pub duration_ms: Option<i64>,
    pub error: Option<String>,
    pub aborted: i64,
    pub kind: Option<LogKind>,
    pub parent_log_id: Option<i64>,
    pub matched: Option<i64>,
    /// 触发来源：scheduled（定时）/ manual（立即执行）。
    pub run_source: Option<String>,
}

pub fn insert_log(input: &NewLogInput) -> Result<i64, DbError> {
    let content = log_content_of(input);
    insert_log_inner(input, Some(&content))
}

/// 从 `NewLogInput` 抽出内容寻址需要的六个正文字段（纯函数）。
pub fn log_content_of(input: &NewLogInput) -> LogContent {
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

/// 日志正文的写入模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentWriteMode {
    /// 只写旧列：内容寻址还没启用时的新库行为。
    Legacy,
    /// 旧列 + 内容寻址引用：迁移期双写，任何时候旧列都能读。
    Dual,
    /// 只写内容寻址引用：旧列留空，正文只存在于内容寻址结构里。
    V2,
}

/// 读日志内容时的写入模式（迁移完成后就是 V2）。
fn resolve_content_write_mode(conn: &Connection) -> Result<ContentWriteMode, DbError> {
    let stored: Option<String> = conn
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            params![CONTENT_MODE_SETTING],
            |row| row.get(0),
        )
        .ok();
    match stored.as_deref().map(str::trim) {
        Some("v2") => Ok(ContentWriteMode::V2),
        Some("dual") => Ok(ContentWriteMode::Dual),
        Some("legacy") => Ok(ContentWriteMode::Legacy),
        _ => {
            if content_storage_settings(conn)?.dual_write_enabled {
                Ok(ContentWriteMode::Dual)
            } else {
                Ok(ContentWriteMode::Legacy)
            }
        }
    }
}

fn insert_log_inner(input: &NewLogInput, content: Option<&LogContent>) -> Result<i64, DbError> {
    with_db(|conn, _| {
        let tx = conn.transaction()?;
        let mode = resolve_content_write_mode(&tx)?;
        let log_id = insert_log_row(&tx, input, mode)?;
        if mode != ContentWriteMode::Legacy {
            let content = content.map(LogContent::clone).unwrap_or_default();
            match store_log_content(&tx, log_id, &content) {
                Ok(()) => {}
                Err(error) => {
                    // 内容寻址写入失败必须让整笔事务回滚，宁可少一条记录也不留不一致的引用。
                    tracing::warn!("日志内容寻址写入失败，回滚本次写入: {error}");
                    return Err(error);
                }
            }
        }
        tx.commit()?;
        Ok(log_id)
    })
}

/// 写日志行。`V2` 模式下旧正文列一律留空：正文只存在于内容寻址结构里，
/// 这样每条日志只保存「与别的日志不同」的那部分引用。
fn insert_log_row(
    conn: &Connection,
    input: &NewLogInput,
    mode: ContentWriteMode,
) -> Result<i64, DbError> {
    let legacy = mode != ContentWriteMode::V2;
    let url = if legacy { input.request_url.clone() } else { None };
    let method = if legacy {
        input.request_method.clone()
    } else {
        None
    };
    let headers = if legacy {
        input.request_headers.clone()
    } else {
        None
    };
    let body = if legacy { input.request_body.clone() } else { None };
    let response_headers = if legacy {
        input.response_headers.clone()
    } else {
        None
    };
    let response_body = if legacy {
        input.response_body.clone()
    } else {
        None
    };
    conn.execute(
        "INSERT INTO logs (
          task_id, executed_at, request_url, request_method, request_headers, request_body,
          response_status, response_headers, response_body, duration_ms, error, aborted,
          kind, parent_log_id, matched, run_source
        ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
        params![
            input.task_id,
            input.executed_at,
            url,
            method,
            headers,
            body,
            input.response_status,
            response_headers,
            response_body,
            input.duration_ms,
            input.error,
            input.aborted,
            input.kind.map(|kind| kind.as_str()).unwrap_or("task"),
            input.parent_log_id,
            input.matched,
            input.run_source,
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

// ---------------------------------------------------------------------------
// 阶段 8：日志内容寻址（request_versions / body_blobs）
// ---------------------------------------------------------------------------

/// 一条日志的可寻址内容。缺省字段表示该部分没有内容（NULL 与空串严格区分）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogContent {
    pub request_url: Option<String>,
    pub request_method: Option<String>,
    pub request_headers: Option<String>,
    pub request_body: Option<String>,
    /// 请求选项不参与本阶段版本身份哈希（日志行不携带），仅预留存储。
    pub options_json: Option<String>,
    pub response_headers: Option<String>,
    pub response_body: Option<String>,
}

/// 内容寻址迁移的开关与进度快照（settings 表持久化）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContentStorageSettings {
    pub dual_write_enabled: bool,
    pub reads_enabled: bool,
    pub backfill_complete: bool,
}

/// 内容寻址状态与对账口径（列表 slim 读不依赖这些，也不受影响）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
pub struct ContentStorageStatus {
    pub dual_write_enabled: bool,
    pub reads_enabled: bool,
    /// 全部行迁移完成且深校验通过（且从未被失败重置）。
    pub reads_ready: bool,
    /// 读切换开关（必须 reads_ready 才真正生效）。
    pub reads_active: bool,
    pub total: i64,
    pub backfilled: i64,
    pub failed: i64,
    pub pending: i64,
    pub cursor: i64,
    /// 当前写入模式：legacy / dual / v2。
    pub write_mode: &'static str,
    /// 已经把旧正文列清空的行数（正文只存在于内容寻址结构里）。
    pub compacted: i64,
    /// 还留着旧正文副本的行数。
    pub uncompacted: i64,
}

/// 单批回填的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
pub struct ContentBackfillBatch {
    pub processed: i64,
    pub failed: i64,
    /// 还剩多少行没迁移（含失败行）。
    pub remaining: i64,
    /// 还剩多少行没迁移（不含失败行）。
    ///
    /// 失败行会保留旧列原文、照样可读，所以它不阻塞后面的对账与压缩，
    /// 只是每轮继续重试。
    pub pending: i64,
}

/// 对账报告：`total = backfillable + mismatches + pending`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
pub struct ContentReconcileReport {
    pub total: i64,
    /// 迁移完成且深校验通过的行数。
    pub backfillable: i64,
    pub mismatches: i64,
    /// 还没尝试迁移的行数。
    pub pending: i64,
    /// 迁移失败、保留旧列原文的行数。
    pub failed: i64,
    pub ready: bool,
}

/// 正文哈希：对**实际存储的 UTF-8 字节**求 SHA-256（小写十六进制）。
/// 同一个函数用于写入、回填与校验，保证三处口径一致。
pub fn content_blob_hash(bytes: &[u8]) -> String {
    crate::updater::sha256_hex(bytes)
}

/// 「没有正文」的哨兵哈希（缓存值，避免每次读日志都重算 SHA-256）。
fn absent_hash() -> &'static str {
    content::absent_hash()
}

/// 请求版本身份哈希：对版本五个字段的长度前缀编码求 SHA-256。
/// 长度前缀避免字段拼接歧义；`present` 标记区分 NULL 与空串。
fn canonical_request_hash(content: &LogContent, request_body_hash: &str) -> String {
    let mut buffer: Vec<u8> = Vec::new();
    push_field(&mut buffer, content.request_url.as_deref());
    push_field(&mut buffer, content.request_method.as_deref());
    push_field(&mut buffer, content.request_headers.as_deref());
    push_bytes(&mut buffer, request_body_hash.as_bytes());
    push_field(&mut buffer, content.options_json.as_deref());
    content_blob_hash(&buffer)
}

fn push_field(buffer: &mut Vec<u8>, value: Option<&str>) {
    match value {
        None => buffer.push(0),
        Some(value) => {
            buffer.push(1);
            push_bytes(buffer, value.as_bytes());
        }
    }
}

fn push_bytes(buffer: &mut Vec<u8>, bytes: &[u8]) {
    buffer.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    buffer.extend_from_slice(bytes);
}

fn content_storage_settings(conn: &Connection) -> Result<ContentStorageSettings, DbError> {
    let read = |key: &str| -> bool {
        conn.query_row(
            "SELECT value FROM settings WHERE key = ?1",
            params![key],
            |row| row.get::<_, String>(0),
        )
        .unwrap_or_else(|_| "0".to_string())
            == "1"
    };
    Ok(ContentStorageSettings {
        dual_write_enabled: read(CONTENT_DUAL_WRITE_SETTING),
        reads_enabled: read(CONTENT_READS_SETTING),
        backfill_complete: read(CONTENT_BACKFILL_DONE_SETTING),
    })
}

const CONTENT_DUAL_WRITE_SETTING: &str = "contentStorageDualWrite";
const CONTENT_READS_SETTING: &str = "contentStorageReads";
const CONTENT_BACKFILL_DONE_SETTING: &str = "contentStorageBackfillDone";
const CONTENT_BACKFILL_CURSOR_SETTING: &str = "contentStorageBackfillCursor";
/// 写入模式：legacy（只写旧列）/ dual（旧列 + 内容寻址）/ v2（只写内容寻址）。
const CONTENT_MODE_SETTING: &str = "contentStorageMode";
/// 是否允许压缩旧列（清空历史正文副本）。
const CONTENT_COMPACT_SETTING: &str = "contentStorageCompact";
/// 压缩游标：按 logs.id 升序续跑。
const CONTENT_COMPACT_CURSOR_SETTING: &str = "contentStorageCompactCursor";

/// 打开/关闭双写（默认关闭，保持旧写入语义直到显式启用）。
pub fn content_dual_write_enable(enable: bool) -> Result<(), DbError> {
    set_setting(
        CONTENT_DUAL_WRITE_SETTING,
        Some(if enable { "1" } else { "0" }),
    )
}

/// 读切换开关。只有对账就绪时才允许真正生效；未就绪时调用等于关闭，不报错。
pub fn content_reads_enable(enable: bool) -> Result<(), DbError> {
    with_db(|conn, _| {
        let effective = enable && content_reads_ready(conn)?;
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![CONTENT_READS_SETTING, if effective { "1" } else { "0" }],
        )?;
        Ok(())
    })
}

fn content_reads_ready(conn: &Connection) -> Result<bool, DbError> {
    if !reconciled_ready(conn)? {
        return Ok(false);
    }
    // 迁移失败行保留旧列原文，仍然可读，不算「没迁移完」。
    Ok(conn.query_row(
        "SELECT NOT EXISTS (
            SELECT 1 FROM logs
             WHERE content_set_id IS NULL AND content_state != 2
             LIMIT 1
        )",
        [],
        |row| row.get(0),
    )?)
}

fn reconciled_ready(conn: &Connection) -> Result<bool, DbError> {
    Ok(conn
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            params![CONTENT_BACKFILL_DONE_SETTING],
            |row| row.get::<_, String>(0),
        )
        .unwrap_or_else(|_| "0".to_string())
        == "1")
}

/// 在**调用方事务**内写入版本 + 正文 + 内容组合引用。
/// 任一步失败返回 Err，由调用方回滚整个事务（logs 行也一起消失，不留孤儿引用）。
fn store_log_content(conn: &Connection, log_id: i64, content: &LogContent) -> Result<(), DbError> {
    let request_body_hash = store_body(conn, content.request_body.as_deref())?;
    let version_hash = canonical_request_hash(content, &request_body_hash);
    let version_id: i64 = upsert_request_version(conn, &version_hash, content, &request_body_hash)?;
    let headers_hash = store_body(conn, content.response_headers.as_deref())?;
    let body_hash = store_body(conn, content.response_body.as_deref())?;
    let set_id: i64 = upsert_content_set(conn, &request_body_hash, &headers_hash, &body_hash)?;
    conn.execute(
        "UPDATE logs
            SET request_version_id = ?1,
                content_set_id = ?2,
                content_state = 1,
                content_error = NULL
          WHERE id = ?3",
        params![version_id, set_id, log_id],
    )?;
    Ok(())
}

/// 正文存储：小正文整体内联一份，大正文拆块存储。
///
/// 返回整份正文的哈希（整体 SHA-256）；没有正文时返回缺失哨兵哈希。
fn store_body(conn: &Connection, value: Option<&str>) -> Result<String, DbError> {
    let Some(text) = value else {
        return Ok(absent_hash().to_string());
    };
    let bytes = text.as_bytes();
    let hash = content_blob_hash(bytes);
    if content::should_chunk(bytes.len()) {
        store_chunked_body(conn, &hash, bytes)?;
    } else {
        store_inline_body(conn, &hash, bytes)?;
    }
    Ok(hash)
}

/// 内联正文（内容寻址、不可变）。同哈希已存在时**必须逐字节一致**，
/// 否则视为内容库损坏并报错——绝不覆盖旧正文。
fn store_inline_body(conn: &Connection, hash: &str, bytes: &[u8]) -> Result<(), DbError> {
    let existing: Option<(i64, Vec<u8>)> = conn
        .query_row(
            "SELECT byte_len, data FROM body_blobs WHERE hash = ?1",
            params![hash],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .ok();
    match existing {
        Some((byte_len, data)) => {
            if byte_len as usize != bytes.len() || data.as_slice() != bytes {
                return Err(DbError(format!(
                    "body_blobs 内容冲突：哈希 {hash} 已存在但字节不同，拒绝覆盖"
                )));
            }
        }
        None => {
            // 刚写下的字节必然与哈希一致，直接标记已校验：读取时不用再算哈希。
            conn.execute(
                "INSERT INTO body_blobs (hash, byte_len, encoding, data, verified_at)
                 VALUES (?1, ?2, 'utf8', ?3, ?4)",
                params![
                    hash,
                    bytes.len() as i64,
                    bytes,
                    chrono::Utc::now().timestamp_millis()
                ],
            )?;
        }
    }
    Ok(())
}

/// 分块正文：正文切成内容定义分块，块全局唯一，块序列记录在 blob_chunks。
///
/// 幂等：同一份正文重复写入只会命中已有分块，不会产生第二份。
fn store_chunked_body(conn: &Connection, hash: &str, bytes: &[u8]) -> Result<(), DbError> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM content_blobs WHERE hash = ?1",
            params![hash],
            |row| row.get(0),
        )
        .ok();
    if exists.is_some() {
        return Ok(());
    }
    let now = chrono::Utc::now().timestamp_millis();
    for (seq, chunk) in content::split_chunks(bytes).into_iter().enumerate() {
        let chunk_hash = content_blob_hash(chunk);
        conn.execute(
            "INSERT OR IGNORE INTO content_chunks (hash, byte_len, data, verified_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![chunk_hash, chunk.len() as i64, chunk, now],
        )?;
        conn.execute(
            "INSERT OR REPLACE INTO blob_chunks (blob_hash, seq, chunk_hash) VALUES (?1, ?2, ?3)",
            params![hash, seq as i64, chunk_hash],
        )?;
    }
    conn.execute(
        "INSERT OR REPLACE INTO content_blobs (hash, byte_len, encoding, verified_at)
         VALUES (?1, ?2, 'utf8', ?3)",
        params![hash, bytes.len() as i64, now],
    )?;
    Ok(())
}

/// 内容组合：请求体 + 响应头 + 响应体三者都一样的日志共享同一份引用。
///
/// 这样「每条日志只存自己不同的内容」：完全重复的一批记录在库里只占一行引用。
fn upsert_content_set(
    conn: &Connection,
    request_body_hash: &str,
    headers_hash: &str,
    body_hash: &str,
) -> Result<i64, DbError> {
    let existing: Option<i64> = conn
        .query_row(
            "SELECT id FROM content_sets
              WHERE request_body_hash = ?1
                AND response_headers_hash = ?2
                AND response_body_hash = ?3",
            params![request_body_hash, headers_hash, body_hash],
            |row| row.get(0),
        )
        .ok();
    if let Some(id) = existing {
        return Ok(id);
    }
    conn.execute(
        "INSERT INTO content_sets
            (request_body_hash, response_headers_hash, response_body_hash)
         VALUES (?1, ?2, ?3)",
        params![request_body_hash, headers_hash, body_hash],
    )?;
    Ok(conn.last_insert_rowid())
}


fn upsert_request_version(
    conn: &Connection,
    hash: &str,
    content: &LogContent,
    request_body_hash: &str,
) -> Result<i64, DbError> {
    let existing: Option<i64> = conn
        .query_row(
            "SELECT id FROM request_versions WHERE hash = ?1",
            params![hash],
            |row| row.get(0),
        )
        .ok();
    if let Some(id) = existing {
        return Ok(id);
    }
    conn.execute(
        "INSERT INTO request_versions
            (hash, url, method, headers_json, request_body_hash, options_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            hash,
            content.request_url,
            content.request_method,
            content.request_headers,
            request_body_hash,
            content.options_json,
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// 双写版插入：日志行 + 版本/blob 引用在同一事务里落库，失败整体回滚。
pub fn insert_log_with_content(input: &NewLogInput, content: &LogContent) -> Result<i64, DbError> {
    insert_log_inner(input, Some(content))
}

/// 分批把旧日志迁移到内容寻址结构（可重入、可中断续跑）。
///
/// 迁移做三件事：把旧列正文写进内容寻址结构（正文按需拆块）、
/// 建好「内容组合」引用、回读校验与旧列**逐字相等**。
/// 校验通过才算迁移成功；失败行标记为 content_state=2 并保留旧列原文，
/// 永远不会被压缩掉。
pub fn content_backfill_batch(limit: Option<i64>) -> Result<ContentBackfillBatch, DbError> {
    let limit = limit.unwrap_or(500).clamp(1, 50_000);
    with_db(|conn, _| {
        let mut cursor = setting_int(conn, CONTENT_BACKFILL_CURSOR_SETTING).unwrap_or(0);
        let mut rows = select_unmigrated_rows(conn, cursor, limit)?;
        let mut retrying = false;
        if rows.is_empty() && cursor > 0 {
            // 游标之前可能还留着没迁完的行（例如历史版本只推进游标、没写 content_set_id）。
            // 不能因为 id > 游标为空就认定全部迁完，回头从 0 再扫一遍。
            cursor = 0;
            rows = select_unmigrated_rows(conn, cursor, limit)?;
        }
        let mut processed = 0i64;
        let mut failed = 0i64;
        if rows.is_empty() {
            // 没有待迁移行时先修复「已有内容引用但被历史误标为失败」的行：
            // 不能拿它们已经清空的旧列重新回填，否则会把完好的正文覆盖成空内容。
            let repaired = repair_failed_migrated_rows(conn, limit)?;
            processed += repaired;
            if repaired == 0 {
                // 没有可修复行时再重试只有旧列的失败行，避免一次失败就永久卡住。
                rows = select_failed_rows(conn, limit)?;
            }
            retrying = !rows.is_empty();
        }
        let mut last_id = cursor;
        for (log_id, content) in &rows {
            if !retrying {
                last_id = *log_id;
            }
            let outcome = (|| -> Result<(), DbError> {
                let tx = conn.transaction()?;
                store_log_content(&tx, *log_id, content)?;
                let resolved = load_log_content(&tx, *log_id)?;
                if !content_matches_legacy(content, &resolved) {
                    return Err(DbError(format!(
                        "日志 {log_id} 迁移后内容与旧列不一致，已回滚"
                    )));
                }
                tx.commit()?;
                Ok(())
            })();
            match outcome {
                Ok(()) => processed += 1,
                Err(error) => {
                    failed += 1;
                    conn.execute(
                        "UPDATE logs SET content_state = 2, content_error = ?1 WHERE id = ?2",
                        params![error.to_string(), log_id],
                    )?;
                }
            }
        }
        if !retrying {
            set_setting_in(conn, CONTENT_BACKFILL_CURSOR_SETTING, &last_id.to_string())?;
        }
        let remaining: i64 = conn.query_row(
            "SELECT COUNT(*) FROM logs WHERE content_set_id IS NULL",
            [],
            |row| row.get(0),
        )?;
        let pending: i64 = conn.query_row(
            "SELECT COUNT(*) FROM logs WHERE content_set_id IS NULL AND content_state != 2",
            [],
            |row| row.get(0),
        )?;
        if pending == 0 && failed == 0 && processed > 0 {
            // 有新完成的行：就绪标记必须重新走对账才能恢复。
            set_setting_in(conn, CONTENT_BACKFILL_DONE_SETTING, "0")?;
        }
        Ok(ContentBackfillBatch {
            processed,
            failed,
            remaining,
            pending,
        })
    })
}

/// 选出还没迁移的行（没有内容组合引用），按 id 升序。
fn select_unmigrated_rows(
    conn: &Connection,
    cursor: i64,
    limit: i64,
) -> Result<Vec<(i64, LogContent)>, DbError> {
    let mut statement = conn.prepare(
        "SELECT id, request_url, request_method, request_headers, request_body,
                response_headers, response_body
           FROM logs
          WHERE content_set_id IS NULL
            AND content_state != 2
            AND id > ?1
          ORDER BY id ASC
          LIMIT ?2",
    )?;
    let rows = statement
        .query_map(params![cursor, limit], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                LogContent {
                    request_url: row.get(1)?,
                    request_method: row.get(2)?,
                    request_headers: row.get(3)?,
                    request_body: row.get(4)?,
                    response_headers: row.get(5)?,
                    response_body: row.get(6)?,
                    options_json: None,
                },
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// 修复历史上被误标为失败、但内容寻址引用已经存在的行。
///
/// 只校验现有引用是否完整可读、且与仍存在的旧列一致；成功就把状态改回 1。
/// 绝不从旧列重新写入，因为 V2 行的旧列本来就是 NULL。
fn repair_failed_migrated_rows(conn: &Connection, limit: i64) -> Result<i64, DbError> {
    let ids: Vec<i64> = {
        let mut statement = conn.prepare(
            "SELECT id FROM logs
              WHERE content_state = 2 AND content_set_id IS NOT NULL
              ORDER BY id ASC
              LIMIT ?1",
        )?;
        let ids = statement
            .query_map(params![limit], |row| row.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        ids
    };
    let mut repaired = 0i64;
    for log_id in ids {
        let Ok(resolved) = load_log_content_inner(conn, log_id, true, false) else {
            continue;
        };
        let legacy: Option<(i64, LogContent)> = conn
            .query_row(
                "SELECT compacted, request_url, request_method, request_headers, request_body,
                        response_headers, response_body
                   FROM logs WHERE id = ?1",
                params![log_id],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        LogContent {
                            request_url: row.get(1)?,
                            request_method: row.get(2)?,
                            request_headers: row.get(3)?,
                            request_body: row.get(4)?,
                            response_headers: row.get(5)?,
                            response_body: row.get(6)?,
                            options_json: None,
                        },
                    ))
                },
            )
            .optional()?;
        let Some((compacted, legacy)) = legacy else {
            continue;
        };
        if compacted == 0 && !content_matches_legacy(&legacy, &resolved) {
            continue;
        }
        conn.execute(
            "UPDATE logs SET content_state = 1, content_error = NULL WHERE id = ?1",
            params![log_id],
        )?;
        repaired += 1;
    }
    Ok(repaired)
}

/// 选出上次迁移失败、且还没有内容组合引用的旧行，稍后重试。
fn select_failed_rows(
    conn: &Connection,
    limit: i64,
) -> Result<Vec<(i64, LogContent)>, DbError> {
    let mut statement = conn.prepare(
        "SELECT id, request_url, request_method, request_headers, request_body,
                response_headers, response_body
           FROM logs
          WHERE content_state = 2
            AND content_set_id IS NULL
          ORDER BY id ASC
          LIMIT ?1",
    )?;
    let rows = statement
        .query_map(params![limit], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                LogContent {
                    request_url: row.get(1)?,
                    request_method: row.get(2)?,
                    request_headers: row.get(3)?,
                    request_body: row.get(4)?,
                    response_headers: row.get(5)?,
                    response_body: row.get(6)?,
                    options_json: None,
                },
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// 旧列内容与迁移后读回的内容是否逐字相等。
fn content_matches_legacy(legacy: &LogContent, resolved: &ResolvedLogContent) -> bool {
    // 只比较「旧列里确实有内容」的字段。
    //
    // V2 写入模式下旧列本来就是空的（正文只存在内容寻址结构里），此时旧列没有
    // 任何东西可保护；如果还要求 NULL == Some(...)，这一行会被判成「不一致」并标记
    // content_state=2，之后正文就再也读不出来了。旧列有值的字段仍然逐字比较。
    legacy_field_matches(&legacy.request_url, &resolved.request_url)
        && legacy_field_matches(&legacy.request_method, &resolved.request_method)
        && legacy_field_matches(&legacy.request_headers, &resolved.request_headers)
        && legacy_field_matches(&legacy.request_body, &resolved.request_body)
        && legacy_field_matches(&legacy.response_headers, &resolved.response_headers)
        && legacy_field_matches(&legacy.response_body, &resolved.response_body)
}

fn legacy_field_matches(legacy: &Option<String>, resolved: &Option<String>) -> bool {
    match legacy {
        // 旧列没有内容：没什么可保护的，算一致。
        None => true,
        Some(value) => resolved.as_deref() == Some(value.as_str()),
    }
}

/// 一条日志在内容寻址结构里的内容。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedLogContent {
    pub request_url: Option<String>,
    pub request_method: Option<String>,
    pub request_headers: Option<String>,
    pub request_body: Option<String>,
    pub response_headers: Option<String>,
    pub response_body: Option<String>,
}

/// 从内容寻址结构读一条日志的内容。
///
/// 引用缺失或内容损坏都返回 Err：由调用方决定回退旧列还是报警，
/// 绝不会返回「看起来正常但其实不对」的内容。
///
/// 一次 JOIN 取回引用，正文最多再两次查询（内联一份、分块一份），
/// 避免逐个正文来回往返把详情查询拖慢。
fn load_log_content(conn: &Connection, log_id: i64) -> Result<ResolvedLogContent, DbError> {
    load_log_content_with(conn, log_id, false)
}

/// 读取一条日志的内容；`deep = true` 时不信任校验标记，逐字节重算哈希。
fn load_log_content_with(
    conn: &Connection,
    log_id: i64,
    deep: bool,
) -> Result<ResolvedLogContent, DbError> {
    load_log_content_inner(conn, log_id, deep, true)
}

/// 宽松读取：信任标记读不到时，再做一次深度校验（逐字节重算哈希）。
///
/// 这是给历史上被误标成 `content_state = 2` 的行兜底的：压缩校验曾把
/// V2 模式（旧列为空）的行判成「不一致」，标记失败；它们的正文其实完好，
/// 深度校验能证明这一点。校验不过就返回 None，由调用方回退旧列。
fn load_log_content_resilient(conn: &Connection, log_id: i64) -> Option<ResolvedLogContent> {
    if let Ok(content) = load_log_content_with(conn, log_id, false) {
        return Some(content);
    }
    load_log_content_inner(conn, log_id, true, false).ok()
}

fn load_log_content_inner(
    conn: &Connection,
    log_id: i64,
    deep: bool,
    require_ready: bool,
) -> Result<ResolvedLogContent, DbError> {
    let refs = conn
        .query_row(
            "SELECT l.content_state,
                    rv.url, rv.method, rv.headers_json,
                    cs.id, cs.request_body_hash, cs.response_headers_hash, cs.response_body_hash,
                    rb.data, rb.verified_at, rh.data, rh.verified_at, rbd.data, rbd.verified_at
               FROM logs l
               LEFT JOIN request_versions rv ON rv.id = l.request_version_id
               LEFT JOIN content_sets cs ON cs.id = l.content_set_id
               LEFT JOIN body_blobs rb ON rb.hash = cs.request_body_hash
               LEFT JOIN body_blobs rh ON rh.hash = cs.response_headers_hash
               LEFT JOIN body_blobs rbd ON rbd.hash = cs.response_body_hash
              WHERE l.id = ?1",
            params![log_id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, Option<Vec<u8>>>(8)?,
                    row.get::<_, Option<i64>>(9)?,
                    row.get::<_, Option<Vec<u8>>>(10)?,
                    row.get::<_, Option<i64>>(11)?,
                    row.get::<_, Option<Vec<u8>>>(12)?,
                    row.get::<_, Option<i64>>(13)?,
                ))
            },
        )
        .optional()?;
    let Some((
        state,
        url,
        method,
        headers,
        set_id,
        request_body_hash,
        headers_hash,
        body_hash,
        request_data,
        request_verified,
        headers_data,
        headers_verified,
        body_data,
        body_verified,
    )) = refs
    else {
        return Err(DbError(format!("日志 {log_id} 不存在")));
    };
    if require_ready && state != 1 {
        return Err(DbError(format!("日志 {log_id} 内容尚未就绪")));
    }
    let Some(set_id) = set_id else {
        return Err(DbError(format!("日志 {log_id} 没有内容组合引用")));
    };
    let (Some(request_body_hash), Some(headers_hash), Some(body_hash)) =
        (request_body_hash, headers_hash, body_hash)
    else {
        return Err(DbError(format!("日志 {log_id} 的内容组合 {set_id} 不完整")));
    };
    let mut out = ResolvedLogContent {
        request_url: url,
        request_method: method,
        request_headers: headers,
        ..Default::default()
    };
    let mut bodies: std::collections::HashMap<String, Vec<u8>> = std::collections::HashMap::new();
    let mut missing: Vec<String> = Vec::new();
    let mut newly_verified: Vec<String> = Vec::new();
    for (hash, data, verified) in [
        (&request_body_hash, request_data, request_verified),
        (&headers_hash, headers_data, headers_verified),
        (&body_hash, body_data, body_verified),
    ] {
        if hash.is_empty() {
            continue;
        }
        // 旧库把缺失哨兵哈希当作「没有正文」。如果同时真的存了一份
        // 与哨兵相同字节的正文（data 存在），按真实正文读取。
        if hash == content::legacy_absent_hash() && data.is_none() {
            continue;
        }
        match data {
            Some(data) => {
                if !deep && verified.is_some() {
                    bodies.insert(hash.clone(), data);
                } else if content_blob_hash(&data) == hash.as_str() {
                    bodies.insert(hash.clone(), data);
                    if verified.is_none() {
                        newly_verified.push(hash.clone());
                    }
                }
            }
            // 内联没有这份正文：它被拆块存了，交给块重组查询。
            None => missing.push(hash.clone()),
        }
    }
    if !missing.is_empty() {
        for (hash, data, was_unverified) in load_chunked_bodies(conn, &missing, deep)? {
            if was_unverified {
                newly_verified.push(hash.clone());
            }
            bodies.insert(hash, data);
        }
    }
    if deep && !newly_verified.is_empty() {
        // 深校验通过：把校验时刻记下来，之后读取就不用再重算哈希。
        let now = chrono::Utc::now().timestamp_millis();
        for hash in newly_verified {
            let _ = conn.execute(
                "UPDATE body_blobs SET verified_at = ?1 WHERE hash = ?2 AND verified_at IS NULL",
                params![now, hash],
            );
            let _ = conn.execute(
                "UPDATE content_blobs SET verified_at = ?1 WHERE hash = ?2 AND verified_at IS NULL",
                params![now, hash],
            );
        }
    }
    out.request_body = body_text(&bodies, &request_body_hash)?;
    out.response_headers = body_text(&bodies, &headers_hash)?;
    out.response_body = body_text(&bodies, &body_hash)?;
    Ok(out)
}

/// 把正文表里的内容还原成文本；缺失标记表示这一部分没有正文。
fn body_text(
    bodies: &std::collections::HashMap<String, Vec<u8>>,
    hash: &str,
) -> Result<Option<String>, DbError> {
    if hash.is_empty() {
        return Ok(None);
    }
    let Some(bytes) = bodies.get(hash) else {
        // 旧库的缺失哨兵没有对应 blob，同样表示没有正文。
        if hash == content::legacy_absent_hash() {
            return Ok(None);
        }
        return Err(DbError(format!("正文 {hash} 不存在，无法读取")));
    };
    String::from_utf8(bytes.clone())
        .map(Some)
        .map_err(|_| DbError(format!("正文 {hash} 不是合法 UTF-8")))
}

/// 重组若干份分块正文：按序拼接后校验哈希。
///
/// 返回 `(哈希, 字节, 此前是否未校验)`；未校验且校验通过的会被标记。
fn load_chunked_bodies(
    conn: &Connection,
    hashes: &[String],
    deep: bool,
) -> Result<Vec<(String, Vec<u8>, bool)>, DbError> {
    let mut out: Vec<(String, Vec<u8>, bool)> = Vec::new();
    if hashes.is_empty() {
        return Ok(out);
    }
    let placeholders = vec!["?"; hashes.len()].join(",");
    let parameters: Vec<&dyn rusqlite::ToSql> = hashes
        .iter()
        .map(|hash| hash as &dyn rusqlite::ToSql)
        .collect();
    let sql = format!(
        "SELECT bc.blob_hash, c.data, cb.verified_at
           FROM blob_chunks bc
           JOIN content_chunks c ON c.hash = bc.chunk_hash
           LEFT JOIN content_blobs cb ON cb.hash = bc.blob_hash
          WHERE bc.blob_hash IN ({placeholders})
          ORDER BY bc.blob_hash ASC, bc.seq ASC"
    );
    let mut statement = conn.prepare_cached(&sql)?;
    let mut rows = statement.query(rusqlite::params_from_iter(parameters))?;
    let mut current: Option<(String, Vec<u8>, Option<i64>)> = None;
    while let Some(row) = rows.next()? {
        let blob_hash: String = row.get(0)?;
        let data: Vec<u8> = row.get(1)?;
        let verified: Option<i64> = row.get(2)?;
        match current.as_mut() {
            Some((hash, buffer, _)) if *hash == blob_hash => buffer.extend_from_slice(&data),
            _ => {
                if let Some((hash, buffer, verified)) = current.take() {
                    push_verified_body(&mut out, hash, buffer, verified, deep);
                }
                current = Some((blob_hash, data, verified));
            }
        }
    }
    if let Some((hash, buffer, verified)) = current.take() {
        push_verified_body(&mut out, hash, buffer, verified, deep);
    }
    Ok(out)
}

/// 把重组好的分块正文放进结果；哈希对不上就当作缺失。
fn push_verified_body(
    out: &mut Vec<(String, Vec<u8>, bool)>,
    hash: String,
    data: Vec<u8>,
    verified: Option<i64>,
    deep: bool,
) {
    if !deep && verified.is_some() {
        out.push((hash, data, false));
        return;
    }
    if content_blob_hash(&data) == hash {
        out.push((hash, data, verified.is_none()));
    }
}

/// 读一个整数型设置项。
fn setting_int(conn: &Connection, key: &str) -> Option<i64> {
    conn.query_row(
        "SELECT value FROM settings WHERE key = ?1",
        params![key],
        |row| row.get::<_, String>(0),
    )
    .ok()
    .and_then(|value| value.parse().ok())
}

/// 写一个设置项。
fn set_setting_in(conn: &Connection, key: &str, value: &str) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

/// 一批压缩的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
pub struct ContentCompactBatch {
    /// 成功清空旧正文列的行数。
    pub compacted: i64,
    /// 跳过（校验不过或出错）的行数：这些行保留旧列原文，绝不丢内容。
    pub skipped: i64,
    /// 还剩多少行没压缩。
    pub remaining: i64,
}

/// 分批压缩旧日志：把历史正文副本从 `logs` 行里清掉。
///
/// 每一行都要先证明「新结构能逐字读回旧内容」才允许清空：
/// 读不出来、读出来对不上，就跳过并保留旧列。压缩只做加法式清理，
/// 任何一步失败都只是这一批没推进，下次继续，**不会影响正在运行的任务**。
pub fn content_compact_batch(limit: Option<i64>) -> Result<ContentCompactBatch, DbError> {
    let limit = limit.unwrap_or(500).clamp(1, 50_000);
    with_db(|conn, _| {
        let cursor = setting_int(conn, CONTENT_COMPACT_CURSOR_SETTING).unwrap_or(0);
        let rows: Vec<(i64, LogContent)> = {
            let mut statement = conn.prepare(
                "SELECT id, request_url, request_method, request_headers, request_body,
                        response_headers, response_body
                   FROM logs
                  WHERE compacted = 0
                    AND content_set_id IS NOT NULL
                    AND content_state = 1
                    AND id > ?1
                  ORDER BY id ASC
                  LIMIT ?2",
            )?;
            let collected = statement
                .query_map(params![cursor, limit], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        LogContent {
                            request_url: row.get(1)?,
                            request_method: row.get(2)?,
                            request_headers: row.get(3)?,
                            request_body: row.get(4)?,
                            response_headers: row.get(5)?,
                            response_body: row.get(6)?,
                            options_json: None,
                        },
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            collected
        };
        let mut compacted = 0i64;
        let mut skipped = 0i64;
        let mut last_id = cursor;
        for (log_id, legacy) in &rows {
            let outcome = (|| -> Result<bool, DbError> {
                let tx = conn.transaction()?;
                let resolved = load_log_content(&tx, *log_id)?;
                if !content_matches_legacy(legacy, &resolved) {
                    // 内容对不上：保留旧列，绝不压缩。
                    return Ok(false);
                }
                tx.execute(
                    "UPDATE logs
                        SET request_url = NULL,
                            request_method = NULL,
                            request_headers = NULL,
                            request_body = NULL,
                            response_headers = NULL,
                            response_body = NULL,
                            request_body_hash = NULL,
                            request_body_present = 0,
                            response_headers_hash = NULL,
                            response_headers_present = 0,
                            response_body_hash = NULL,
                            response_body_present = 0,
                            compacted = 1
                      WHERE id = ?1",
                    params![log_id],
                )?;
                tx.commit()?;
                Ok(true)
            })();
            match outcome {
                Ok(true) => {
                    compacted += 1;
                    last_id = *log_id;
                }
                Ok(false) => {
                    skipped += 1;
                    // 内容不一致的行标记为失败并保留旧列，避免反复重试。
                    conn.execute(
                        "UPDATE logs SET content_state = 2, content_error = ?1 WHERE id = ?2",
                        params![
                            "压缩前校验：新结构内容与旧列不一致，保留旧列".to_string(),
                            log_id
                        ],
                    )?;
                    last_id = *log_id;
                }
                Err(error) => {
                    skipped += 1;
                    tracing::warn!("日志 {log_id} 压缩失败，保留旧列: {error}");
                    // 读不出新结构（引用缺失或损坏）时同样标记为失败并保留旧列：
                    // 既不丢内容，也不会让这一行被反复重试拖住整批。
                    let _ = conn.execute(
                        "UPDATE logs SET content_state = 2, content_error = ?1 WHERE id = ?2",
                        params![
                            format!("压缩前校验失败，保留旧列：{error}"),
                            log_id
                        ],
                    );
                }
            }
        }
        set_setting_in(
            conn,
            CONTENT_COMPACT_CURSOR_SETTING,
            &last_id.to_string(),
        )?;
        let remaining: i64 = conn.query_row(
            "SELECT COUNT(*) FROM logs
              WHERE compacted = 0 AND content_set_id IS NOT NULL AND content_state = 1",
            [],
            |row| row.get(0),
        )?;
        Ok(ContentCompactBatch {
            compacted,
            skipped,
            remaining,
        })
    })
}

/// 当前写入模式（legacy / dual / v2）。
pub fn content_write_mode() -> Result<ContentWriteMode, DbError> {
    with_db(|conn, _| resolve_content_write_mode(conn))
}

/// 切换写入模式。只有对账就绪后才允许切到 `v2`（新记录只写内容寻址）。
pub fn content_write_mode_set(mode: ContentWriteMode) -> Result<(), DbError> {
    with_db(|conn, _| {
        if mode == ContentWriteMode::V2 && !content_reads_ready(conn)? {
            return Err(DbError(
                "内容对账未通过，不能切到只写内容寻址的模式".to_string(),
            ));
        }
        let value = match mode {
            ContentWriteMode::Legacy => "legacy",
            ContentWriteMode::Dual => "dual",
            ContentWriteMode::V2 => "v2",
        };
        set_setting_in(conn, CONTENT_MODE_SETTING, value)?;
        // 双写开关与模式保持一致，避免两处口径打架。
        set_setting_in(
            conn,
            CONTENT_DUAL_WRITE_SETTING,
            if mode == ContentWriteMode::Legacy {
                "0"
            } else {
                "1"
            },
        )?;
        Ok(())
    })
}

/// 是否允许压缩旧列。
pub fn content_compact_enabled() -> Result<bool, DbError> {
    with_db(|conn, _| Ok(setting_int(conn, CONTENT_COMPACT_SETTING).unwrap_or(0) == 1))
}

/// 打开/关闭旧列压缩。只有对账就绪才允许打开。
pub fn content_compact_enable(enable: bool) -> Result<(), DbError> {
    with_db(|conn, _| {
        if enable && !content_reads_ready(conn)? {
            return Err(DbError(
                "内容对账未通过，不能压缩旧正文列".to_string(),
            ));
        }
        set_setting_in(
            conn,
            CONTENT_COMPACT_SETTING,
            if enable { "1" } else { "0" },
        )?;
        Ok(())
    })
}

/// 一直回填到没有 pending 行为止（每批一个事务，中断后重跑自动续）。
pub fn content_backfill_once() -> Result<ContentBackfillBatch, DbError> {
    let mut total = ContentBackfillBatch::default();
    loop {
        let batch = content_backfill_batch(Some(1000))?;
        total.processed += batch.processed;
        total.failed += batch.failed;
        total.remaining = batch.remaining;
        if batch.processed == 0 && batch.failed == 0 {
            return Ok(total);
        }
        if batch.failed > 0 {
            return Ok(total);
        }
    }
}

/// 计数 + 哈希对账：旧日志数 = 可解析数 + 明确失败数 + 未完成数。
/// 只有 pending=0 且 mismatches=0 才置「就绪」标记，允许读切换。
#[cfg(test)]
static RECONCILE_BATCH_READY: Mutex<Option<std::sync::mpsc::Sender<()>>> = Mutex::new(None);
#[cfg(test)]
static RECONCILE_BATCH_RELEASE: Mutex<Option<std::sync::mpsc::Receiver<()>>> = Mutex::new(None);

#[cfg(test)]
fn reconcile_batch_gate() {
    let release = RECONCILE_BATCH_RELEASE.lock().expect("release lock").take();
    if let Some(release) = release {
        if let Some(ready) = RECONCILE_BATCH_READY.lock().expect("ready lock").take() {
            let _ = ready.send(());
        }
        let _ = release.recv();
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ContentReconcileBatch {
    pub report: ContentReconcileReport,
    pub next_cursor: i64,
    pub done: bool,
}

/// 分批对账：逐行校验已迁移日志的内容引用是否完整、可读、与旧列逐字相等。
///
/// 没压缩过的行要和新结构逐字比对；已经压缩过的行只能校验结构自洽
/// （块齐全、哈希对得上）。
pub fn content_reconcile_batch(
    cursor: i64,
    batch_limit: Option<i64>,
) -> Result<ContentReconcileBatch, DbError> {
    let batch_limit = batch_limit.unwrap_or(2000).clamp(1, 50_000);
    let (total, mismatches, backfillable, failed, next_cursor) = with_db(|conn, _| {
        let mut statement = conn.prepare(
            "SELECT id FROM logs
              WHERE (content_set_id IS NOT NULL OR content_state = 2) AND id > ?1
              ORDER BY id ASC
              LIMIT ?2",
        )?;
        let ids = statement
            .query_map(params![cursor, batch_limit], |row| row.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if ids.is_empty() {
            return Ok((0, 0, 0, 0, cursor));
        }
        let mut mismatches = 0;
        let mut verified = 0;
        let mut failed = 0;
        for id in &ids {
            let state: i64 = conn.query_row(
                "SELECT content_state FROM logs WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )?;
            if state == 2 {
                // 迁移失败行保留旧列原文，不参与逐字校验。
                failed += 1;
                continue;
            }
            match verify_migrated_row(conn, *id) {
                Ok(true) => verified += 1,
                Ok(false) => mismatches += 1,
                Err(error) => {
                    mismatches += 1;
                    tracing::warn!("日志 {id} 内容校验失败: {error}");
                }
            }
        }
        Ok((
            ids.len() as i64,
            mismatches,
            verified,
            failed,
            *ids.last().expect("row"),
        ))
    })?;
    Ok(ContentReconcileBatch {
        report: ContentReconcileReport {
            total,
            backfillable,
            mismatches,
            pending: 0,
            failed,
            ..Default::default()
        },
        next_cursor,
        done: total == 0,
    })
}

/// 旧列里还留着的一份正文（压缩前用来逐字比对）。
struct LegacyColumns {
    compacted: i64,
    content: LogContent,
}

/// 单行深校验：内容组合存在、正文能读回且哈希对得上；
/// 未压缩的行还要与旧列逐字相等。
fn verify_migrated_row(conn: &Connection, log_id: i64) -> Result<bool, DbError> {
    let resolved = match load_log_content_with(conn, log_id, true) {
        Ok(value) => value,
        Err(_) => return Ok(false),
    };
    let legacy: Option<LegacyColumns> = conn
        .query_row(
            "SELECT compacted, request_url, request_method, request_headers, request_body,
                    response_headers, response_body
               FROM logs WHERE id = ?1",
            params![log_id],
            |row| {
                Ok(LegacyColumns {
                    compacted: row.get(0)?,
                    content: LogContent {
                        request_url: row.get(1)?,
                        request_method: row.get(2)?,
                        request_headers: row.get(3)?,
                        request_body: row.get(4)?,
                        response_headers: row.get(5)?,
                        response_body: row.get(6)?,
                        options_json: None,
                    },
                })
            },
        )
        .optional()?;
    let Some(legacy) = legacy else {
        return Ok(false);
    };
    if legacy.compacted != 0 {
        // 已压缩：旧列已经没有原文，只能校验新结构自洽。
        return Ok(true);
    }
    Ok(content_matches_legacy(&legacy.content, &resolved))
}

/// 对账收尾：统计还剩多少行没迁移，只有「没有待迁移 + 没有不匹配」才置就绪。
///
/// 迁移失败的行保留旧列原文、照样可读，因此不阻塞「新记录改用新模式」，
/// 但会在报告里单独计数。
pub fn content_reconcile_finish(
    mut report: ContentReconcileReport,
) -> Result<ContentReconcileReport, DbError> {
    with_db(|conn, _| {
        report.pending = conn.query_row(
            "SELECT COUNT(*) FROM logs WHERE content_set_id IS NULL AND content_state != 2",
            [],
            |row| row.get(0),
        )?;
        report.failed = conn.query_row(
            "SELECT COUNT(*) FROM logs WHERE content_state = 2",
            [],
            |row| row.get(0),
        )?;
        report.ready = report.pending == 0 && report.mismatches == 0;
        set_setting_in(
            conn,
            CONTENT_BACKFILL_DONE_SETTING,
            if report.ready { "1" } else { "0" },
        )?;
        Ok(report)
    })
}

pub fn content_reconcile(batch_limit: Option<i64>) -> Result<ContentReconcileReport, DbError> {
    let mut report = ContentReconcileReport::default();
    let mut cursor = 0;
    loop {
        let batch = content_reconcile_batch(cursor, batch_limit)?;
        if batch.done {
            break;
        }
        report.total += batch.report.total;
        report.mismatches += batch.report.mismatches;
        report.backfillable += batch.report.backfillable;
        cursor = batch.next_cursor;
        #[cfg(test)]
        reconcile_batch_gate();
    }
    content_reconcile_finish(report)
}

/// 按内容寻址结构解析一条日志的正文字段（供校验/工具使用）。
/// 引用缺失或内容损坏时回退旧列值，绝不返回半截内容。
pub fn resolve_log_content(row: &LogRow) -> Result<LogRow, DbError> {
    with_db(|conn, _| {
        let mut resolved = row.clone();
        if let Ok(content) = load_log_content(conn, row.id) {
            apply_resolved_content(&mut resolved, content);
        }
        Ok(resolved)
    })
}

/// 内容寻址状态快照（供 API 对账面板/接入方判断能否切读）。
pub fn content_storage_status() -> Result<ContentStorageStatus, DbError> {
    with_db(|conn, _| {
        let settings = content_storage_settings(conn)?;
        let cursor = setting_int(conn, CONTENT_BACKFILL_CURSOR_SETTING).unwrap_or(0);
        let mut status = conn.query_row(
            "SELECT COUNT(*),
                    SUM(CASE WHEN content_set_id IS NOT NULL THEN 1 ELSE 0 END),
                    SUM(CASE WHEN content_state = 2 THEN 1 ELSE 0 END),
                    SUM(CASE WHEN content_set_id IS NULL AND content_state != 2 THEN 1 ELSE 0 END),
                    SUM(CASE WHEN compacted = 1 THEN 1 ELSE 0 END),
                    SUM(CASE WHEN compacted = 0 AND content_set_id IS NOT NULL THEN 1 ELSE 0 END)
               FROM logs",
            [],
            |row| {
                Ok(ContentStorageStatus {
                    dual_write_enabled: settings.dual_write_enabled,
                    reads_enabled: settings.reads_enabled,
                    reads_ready: false,
                    reads_active: false,
                    total: row.get::<_, i64>(0)?,
                    backfilled: row.get::<_, Option<i64>>(1)?.unwrap_or(0),
                    failed: row.get::<_, Option<i64>>(2)?.unwrap_or(0),
                    pending: row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                    cursor,
                    write_mode: "",
                    compacted: row.get::<_, Option<i64>>(4)?.unwrap_or(0),
                    uncompacted: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                })
            },
        )?;
        status.reads_ready = reconciled_ready(conn)? && status.pending == 0;
        status.reads_active = settings.reads_enabled && status.reads_ready;
        status.write_mode = match resolve_content_write_mode(conn)? {
            ContentWriteMode::Legacy => "legacy",
            ContentWriteMode::Dual => "dual",
            ContentWriteMode::V2 => "v2",
        };
        Ok(status)
    })
}

/// 详情读取：新结构优先，旧列兜底。
///
/// 旧列被压缩清空后，正文只存在于内容寻址结构里；只要新结构读不出来，
/// 就回退旧列，保证任何迁移中间态都能正常看到历史记录。
const LOG_DETAIL_SQL: &str = "SELECT id, task_id, executed_at, request_url, request_method, request_headers, request_body, response_status, response_headers, response_body, duration_ms, error, aborted, kind, parent_log_id, matched, run_source FROM logs WHERE id = ?1";

pub fn get_log(id: i64) -> Result<Option<LogRow>, DbError> {
    with_db(|conn, _| {
        let mut statement = conn.prepare_cached(LOG_DETAIL_SQL)?;
        let mut rows = statement.query_map(params![id], map_log)?;
        let Some(result) = rows.next() else {
            return Ok(None);
        };
        let mut row = result?;
        drop(rows);
        drop(statement);
        if let Some(resolved) = load_log_content_resilient(conn, id) {
            apply_resolved_content(&mut row, resolved);
        }
        Ok(Some(row))
    })
}

/// 把内容寻址结构读到的内容覆盖到日志行上。
///
/// 新结构里的「缺失」不会抹掉旧列已有的值：只有两边都没有才算没有。
fn apply_resolved_content(row: &mut LogRow, resolved: ResolvedLogContent) {
    if resolved.request_url.is_some() || row.request_url.is_none() {
        row.request_url = resolved.request_url;
    }
    if resolved.request_method.is_some() || row.request_method.is_none() {
        row.request_method = resolved.request_method;
    }
    if resolved.request_headers.is_some() || row.request_headers.is_none() {
        row.request_headers = resolved.request_headers;
    }
    if resolved.request_body.is_some() || row.request_body.is_none() {
        row.request_body = resolved.request_body;
    }
    if resolved.response_headers.is_some() || row.response_headers.is_none() {
        row.response_headers = resolved.response_headers;
    }
    if resolved.response_body.is_some() || row.response_body.is_none() {
        row.response_body = resolved.response_body;
    }
}

// ---------------------------------------------------------------------------
// 数据展示：响应样本与模板
// ---------------------------------------------------------------------------

/// 一次成功执行的响应样本（正文可能不可用：内容迁移未回填 / 204 无正文）。
#[derive(Debug, Clone, Default)]
pub struct ViewSampleRow {
    pub log_id: i64,
    pub executed_at: i64,
    pub status: Option<i64>,
    pub duration_ms: Option<i64>,
    pub body: Option<String>,
    pub body_error: Option<String>,
}

impl ViewSampleRow {
    pub fn into_sample(self) -> crate::view::Sample {
        crate::view::Sample {
            log_id: self.log_id,
            executed_at: self.executed_at,
            status: self.status,
            duration_ms: self.duration_ms,
            body: self.body,
        }
    }
}

/// 旧列兜底：内容寻址结构读不出来时再看一眼 `logs.response_body`。
fn legacy_response_body(conn: &Connection, id: i64) -> Option<String> {
    conn.query_row(
        "SELECT response_body FROM logs WHERE id = ?1",
        params![id],
        |row| row.get::<_, Option<String>>(0),
    )
    .ok()
    .flatten()
}

/// 最近 N 次**判定成功**执行的响应样本（新的在前）。
///
/// 正文优先走内容寻址结构；读不出来就回退旧列；两边都没有的那条**跳过**，
/// 继续往更早找——否则升级后第一次打开看板会看到一片空白。
pub fn success_log_samples(task_id: &str, limit: i64) -> Result<Vec<ViewSampleRow>, DbError> {
    let limit = limit.clamp(1, 60);
    with_db(|conn, _| {
        let candidates: Vec<(i64, i64, Option<i64>, Option<i64>)> = {
            let mut statement = conn.prepare(
                "SELECT id, executed_at, response_status, duration_ms
                   FROM logs
                  WHERE task_id = ?1 AND kind = 'task' AND matched = 1 AND error IS NULL
                  ORDER BY executed_at DESC, id DESC
                  LIMIT ?2",
            )?;
            let rows = statement.query_map(params![task_id, limit * 3], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                ))
            })?;
            rows.filter_map(Result::ok).collect()
        };

        let mut out = Vec::new();
        for (log_id, executed_at, status, duration_ms) in candidates {
            let mut body_error = None;
            let mut body = match load_log_content_resilient(conn, log_id) {
                Some(content) => content.response_body,
                None => {
                    body_error = Some(format!("日志 {log_id} 的正文暂不可用"));
                    None
                }
            };
            if body.is_none() {
                body = legacy_response_body(conn, log_id);
            }
            if body.is_none() {
                continue;
            }
            out.push(ViewSampleRow {
                log_id,
                executed_at,
                status,
                duration_ms,
                body,
                body_error,
            });
            if out.len() as i64 >= limit {
                break;
            }
        }
        Ok(out)
    })
}

/// 指定日志的样本（模板编辑器预览用；不限成功与否）。
pub fn view_sample_for_log(log_id: i64) -> Result<Option<ViewSampleRow>, DbError> {
    with_db(|conn, _| {
        let meta = conn
            .query_row(
                "SELECT id, task_id, executed_at, response_status, duration_ms FROM logs WHERE id = ?1",
                params![log_id],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                        row.get::<_, Option<i64>>(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((id, _task_id, executed_at, status, duration_ms)) = meta else {
            return Ok(None);
        };
        let mut body_error = None;
        let mut body = match load_log_content_resilient(conn, id) {
            Some(content) => content.response_body,
            None => {
                body_error = Some(format!("日志 {id} 的正文暂不可用"));
                None
            }
        };
        if body.is_none() {
            body = legacy_response_body(conn, id);
        }
        Ok(Some(ViewSampleRow {
            log_id: id,
            executed_at,
            status,
            duration_ms,
            body,
            body_error,
        }))
    })
}

/// 模板库里的一行。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ViewTemplateRow {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    /// 1 = 内置（只读，改它要「另存为」）。
    pub builtin: i64,
    pub template: String,
    pub created_at: i64,
    pub updated_at: i64,
}

fn map_view_template(row: &Row<'_>) -> rusqlite::Result<ViewTemplateRow> {
    Ok(ViewTemplateRow {
        id: row.get("id")?,
        name: row.get("name")?,
        description: row.get("description")?,
        builtin: row.get("builtin")?,
        template: row.get("template")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

pub fn list_view_templates() -> Result<Vec<ViewTemplateRow>, DbError> {
    with_db(|conn, _| {
        let mut statement = conn.prepare(
            "SELECT * FROM view_templates ORDER BY builtin DESC, updated_at DESC, name ASC",
        )?;
        let rows = statement.query_map([], map_view_template)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })
}

pub fn get_view_template(id: &str) -> Result<Option<ViewTemplateRow>, DbError> {
    with_db(|conn, _| {
        let mut statement = conn.prepare("SELECT * FROM view_templates WHERE id = ?1")?;
        let mut rows = statement.query_map(params![id], map_view_template)?;
        Ok(rows.next().transpose()?)
    })
}

pub fn upsert_view_template(row: &ViewTemplateRow) -> Result<(), DbError> {
    with_db(|conn, _| {
        conn.execute(
            "INSERT INTO view_templates (id, name, description, builtin, template, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
               name = excluded.name,
               description = excluded.description,
               template = excluded.template,
               updated_at = excluded.updated_at",
            params![
                row.id,
                row.name,
                row.description,
                row.builtin,
                row.template,
                row.created_at,
                row.updated_at,
            ],
        )?;
        Ok(())
    })
}

/// 删模板：内置的不许删（返回 false）。
pub fn delete_view_template(id: &str) -> Result<bool, DbError> {
    with_db(|conn, _| {
        let changed = conn.execute(
            "DELETE FROM view_templates WHERE id = ?1 AND builtin = 0",
            params![id],
        )?;
        Ok(changed > 0)
    })
}

pub fn count_tasks_using_template(id: &str) -> Result<i64, DbError> {
    with_db(|conn, _| {
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM tasks WHERE view_template_id = ?1",
            params![id],
            |row| row.get(0),
        )?;
        Ok(count)
    })
}

/// 引用某模板的任务名（删模板前的二次确认要列出来）。
pub fn task_names_using_template(id: &str) -> Result<Vec<String>, DbError> {
    with_db(|conn, _| {
        let mut statement =
            conn.prepare("SELECT name FROM tasks WHERE view_template_id = ?1 ORDER BY sort_order ASC")?;
        let rows = statement.query_map(params![id], |row| row.get::<_, String>(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })
}

/// 内置模板的「内容版本」存在 settings 里。
///
/// 版本不一致时：先清掉旧的内置模板（`builtin = 1`），再写入当前这一组通用模板。
/// 自建模板（builtin = 0）永远保留。
const BUILTIN_TEMPLATE_REVISION_SETTING: &str = "viewBuiltinTemplateRevision";

fn seed_builtin_templates(conn: &Connection) -> Result<usize, DbError> {
    let stored = setting_int(conn, BUILTIN_TEMPLATE_REVISION_SETTING).unwrap_or(0);
    if stored == crate::view::BUILTIN_TEMPLATE_REVISION {
        return Ok(0);
    }
    let removed = conn.execute("DELETE FROM view_templates WHERE builtin = 1", [])?;
    let now = chrono::Utc::now().timestamp_millis();
    let mut inserted = 0usize;
    for (id, name, template) in crate::view::builtin_templates() {
        inserted += conn.execute(
            "INSERT INTO view_templates (id, name, description, builtin, template, created_at, updated_at)
             VALUES (?1, ?2, NULL, 1, ?3, ?4, ?4)",
            params![id, name, template, now],
        )?;
    }
    set_setting_in(
        conn,
        BUILTIN_TEMPLATE_REVISION_SETTING,
        &crate::view::BUILTIN_TEMPLATE_REVISION.to_string(),
    )?;
    if removed > 0 {
        tracing::info!("内置展示模板已刷新：清理 {removed} 个旧项，写入 {inserted} 个");
    }
    Ok(inserted)
}

/// 对外暴露的 seed（测试与「恢复内置模板」用）。
pub fn seed_builtin_view_templates() -> Result<usize, DbError> {
    with_db(|conn, _| seed_builtin_templates(conn))
}

/// 「恢复内置模板」：把某条内置模板重置回代码里的版本。
pub fn reset_builtin_view_template(id: &str) -> Result<bool, DbError> {
    with_db(|conn, _| {
        let Some((_, name, template)) = crate::view::builtin_templates()
            .into_iter()
            .find(|(builtin_id, _, _)| *builtin_id == id)
        else {
            return Ok(false);
        };
        let now = chrono::Utc::now().timestamp_millis();
        let changed = conn.execute(
            "UPDATE view_templates SET name = ?2, template = ?3, updated_at = ?4
              WHERE id = ?1 AND builtin = 1",
            params![id, name, template, now],
        )?;
        Ok(changed > 0)
    })
}

/// 「加载更早」的键集分页游标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogCursor {
    pub executed_at: i64,
    pub id: i64,
}

pub fn list_logs(
    task_id: &str,
    limit: i64,
    before: Option<LogCursor>,
) -> Result<Vec<LogRow>, DbError> {
    with_db(|conn, _| {
        let mut statement;
        let mut rows;
        match before {
            None => {
                statement = conn.prepare(
                    "SELECT * FROM logs WHERE task_id = ?1 ORDER BY executed_at DESC, id DESC LIMIT ?2",
                )?;
                rows = statement.query_map(params![task_id, limit], map_log)?;
            }
            Some(cursor) => {
                statement = conn.prepare(
                    "SELECT * FROM logs
                      WHERE task_id = ?1
                        AND (executed_at < ?2 OR (executed_at = ?3 AND id < ?4))
                      ORDER BY executed_at DESC, id DESC
                      LIMIT ?5",
                )?;
                rows = statement.query_map(
                    params![
                        task_id,
                        cursor.executed_at,
                        cursor.executed_at,
                        cursor.id,
                        limit
                    ],
                    map_log,
                )?;
            }
        }
        let items: Vec<LogRow> = rows.by_ref().filter_map(|result| result.ok()).collect();
        Ok(items)
    })
}

/// 执行记录的筛选口径：只看某一类结果。
///
/// 「成功」指主请求发出去了并且命中了成功条件（`kind = 'task'` 且 `matched = 1`）；
/// 「失败」是主请求发出去了但没命中成功条件；
/// 「跳过」是没发主请求（条件不满足、时段外、前置判断没过）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogOutcome {
    All,
    Success,
    Failed,
    Skipped,
}

impl LogOutcome {
    /// 解析接口传入的筛选值。空值等价于「全部」；认不出来返回 `None`（由接口回 400）。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "all" => Some(LogOutcome::All),
            "success" | "ok" => Some(LogOutcome::Success),
            "failed" | "error" => Some(LogOutcome::Failed),
            "skipped" | "missed" => Some(LogOutcome::Skipped),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            LogOutcome::All => "all",
            LogOutcome::Success => "success",
            LogOutcome::Failed => "failed",
            LogOutcome::Skipped => "skipped",
        }
    }

    /// 追加到 WHERE 后面的条件片段。
    ///
    /// 这里全是**代码里写死的常量**，不含任何用户输入，所以直接拼进 SQL 是安全的；
    /// 用户输入（任务 id、时间戳）一律走占位符。
    fn sql_filter(&self) -> &'static str {
        match self {
            LogOutcome::All => "",
            LogOutcome::Success => " AND kind = 'task' AND matched = 1",
            LogOutcome::Failed => " AND kind = 'task' AND matched = 0",
            LogOutcome::Skipped => " AND kind IN ('skipped', 'missed')",
        }
    }
}

/// 带保留窗口上界的轻量日志列表。
///
/// `outcome` 是结果口径的筛选：过滤发生在 **SQL 层**，
/// 所以「只看成功」返回的就是成功记录本身，不会被大量跳过记录挤到后面去。
pub fn list_log_summaries(
    task_id: &str,
    limit: i64,
    before: Option<LogCursor>,
    since: Option<i64>,
    outcome: LogOutcome,
) -> Result<Vec<LogSummary>, DbError> {
    list_log_summaries_between(task_id, limit, before, since, None, outcome)
}

pub fn list_log_summaries_between(
    task_id: &str,
    limit: i64,
    before: Option<LogCursor>,
    since: Option<i64>,
    until: Option<i64>,
    outcome: LogOutcome,
) -> Result<Vec<LogSummary>, DbError> {
    with_db(|conn, _| {
        // 通知行不单独出现在列表里：作为父任务行的附属数据由 API 聚合返回。
        let mut sql = format!(
            "SELECT {LOG_SUMMARY_COLUMNS_JOINED} {LOG_SUMMARY_FROM}
              WHERE l.task_id = ?1 AND l.kind != 'notify'"
        );
        let mut parameters: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(task_id.to_string())];

        if let Some(cursor) = before {
            // 参数编号按绑定顺序连续排（?1 已被任务 id 占用）。
            sql.push_str(" AND (l.executed_at < ?2 OR (l.executed_at = ?3 AND l.id < ?4))");
            parameters.push(Box::new(cursor.executed_at));
            parameters.push(Box::new(cursor.executed_at));
            parameters.push(Box::new(cursor.id));
        }
        if let Some(since) = since {
            let index = parameters.len() + 1;
            sql.push_str(&format!(" AND l.executed_at >= ?{index}"));
            parameters.push(Box::new(since));
        }
        if let Some(until) = until {
            let index = parameters.len() + 1;
            sql.push_str(&format!(" AND l.executed_at < ?{index}"));
            parameters.push(Box::new(until));
        }
        sql.push_str(outcome.sql_filter());

        let limit_index = parameters.len() + 1;
        sql.push_str(&format!(
            " ORDER BY l.executed_at DESC, l.id DESC LIMIT ?{limit_index}"
        ));
        parameters.push(Box::new(limit));

        let mut statement = conn.prepare(&sql)?;
        let rows = statement.query_map(rusqlite::params_from_iter(parameters), map_log_summary)?;
        Ok(rows.filter_map(|result| result.ok()).collect())
    })
}

/// 统计窗口内符合筛选口径的记录条数（**不含**翻页游标，统计的是全部匹配）。
///
/// 用来告诉用户「共 N 条匹配」，避免他以为看到的就是全部。
pub fn count_log_summaries(
    task_id: &str,
    since: Option<i64>,
    outcome: LogOutcome,
) -> Result<i64, DbError> {
    count_log_summaries_between(task_id, since, None, outcome)
}

pub fn count_log_summaries_between(
    task_id: &str,
    since: Option<i64>,
    until: Option<i64>,
    outcome: LogOutcome,
) -> Result<i64, DbError> {
    with_db(|conn, _| {
        let mut sql =
            "SELECT COUNT(*) FROM logs WHERE task_id = ?1 AND kind != 'notify'".to_string();
        let mut parameters: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(task_id.to_string())];
        if let Some(since) = since {
            sql.push_str(" AND executed_at >= ?2");
            parameters.push(Box::new(since));
        }
        if let Some(until) = until {
            let index = parameters.len() + 1;
            sql.push_str(&format!(" AND executed_at < ?{index}"));
            parameters.push(Box::new(until));
        }
        sql.push_str(outcome.sql_filter());

        let mut statement = conn.prepare(&sql)?;
        let count =
            statement.query_row(rusqlite::params_from_iter(parameters), |row| row.get(0))?;
        Ok(count)
    })
}

/// 列表页附属通知：按 parent_log_id 批量取 notify 行摘要。
pub fn list_notify_summaries(parent_ids: &[i64]) -> Result<Vec<LogSummary>, DbError> {
    let ids: Vec<i64> = parent_ids.iter().filter(|id| **id > 0).copied().collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut all: Vec<LogSummary> = Vec::new();
    for chunk in ids.chunks(500) {
        let rows = with_db(|conn, _| {
            let placeholders = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT {LOG_SUMMARY_COLUMNS_JOINED} {LOG_SUMMARY_FROM}
                  WHERE l.kind = 'notify' AND l.parent_log_id IN ({placeholders})"
            );
            let parameters: Vec<Box<dyn rusqlite::ToSql>> = chunk
                .iter()
                .map(|id| Box::new(*id) as Box<dyn rusqlite::ToSql>)
                .collect();
            let mut statement = conn.prepare(&sql)?;
            let rows = statement.query_map(rusqlite::params_from_iter(parameters), map_log_summary)?;
            Ok(rows.filter_map(|result| result.ok()).collect::<Vec<_>>())
        })?;
        all.extend(rows);
    }
    Ok(all)
}

/// 详情页附属通知：某次执行对应的通知完整行（1:1，取最新）。
pub fn get_notify_by_parent(parent_id: i64) -> Result<Option<LogRow>, DbError> {
    with_db(|conn, _| {
        let sql = format!(
            "SELECT {LOG_FULL_COLUMNS} FROM logs WHERE kind = 'notify' AND parent_log_id = ?1 ORDER BY executed_at DESC, id DESC LIMIT 1"
        );
        let mut statement = conn.prepare(&sql)?;
        let mut rows = statement.query_map(params![parent_id], map_log)?;
        match rows.next() {
            Some(result) => {
                let mut row = result?;
                if let Ok(resolved) = load_log_content(conn, row.id) {
                    apply_resolved_content(&mut row, resolved);
                }
                Ok(Some(row))
            }
            None => Ok(None),
        }
    })
}

pub fn get_journal_mode() -> Result<String, DbError> {
    with_db(|conn, _| {
        let value: String = conn.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
        Ok(value)
    })
}

// ---------------------------------------------------------------------------
// 节假日数据（holiday-cn）：按年缓存
// ---------------------------------------------------------------------------

/// 写入 / 覆盖某一年的节假日数据。
pub fn upsert_holiday_year(
    year: i32,
    days_json: &str,
    fetched_at: i64,
    day_count: i64,
) -> Result<(), DbError> {
    with_db(|conn, _| {
        conn.execute(
            "INSERT INTO holiday_years (year, days, fetched_at, day_count)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(year) DO UPDATE SET days = ?2, fetched_at = ?3, day_count = ?4",
            params![year, days_json, fetched_at, day_count],
        )?;
        Ok(())
    })
}

/// 全部已缓存的年份（设置页展示与启动回填缓存）。
pub fn list_holiday_years() -> Result<Vec<(i32, String, i64)>, DbError> {
    with_db(|conn, _| {
        let mut statement =
            conn.prepare("SELECT year, days, fetched_at FROM holiday_years ORDER BY year")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, i64>(0)? as i32, row.get(1)?, row.get(2)?))
        })?;
        Ok(rows.filter_map(|result| result.ok()).collect())
    })
}

/// 某一年已缓存的节假日 JSON（判断时按年懒加载进内存缓存）。
pub fn get_holiday_year_days(year: i32) -> Result<Option<String>, DbError> {
    with_db(|conn, _| {
        let mut statement = conn.prepare("SELECT days FROM holiday_years WHERE year = ?1")?;
        let mut rows = statement.query_map(params![year], |row| row.get::<_, String>(0))?;
        match rows.next() {
            Some(result) => Ok(Some(result?)),
            None => Ok(None),
        }
    })
}

/// 0 = NONE, 1 = FULL, 2 = INCREMENTAL。
pub fn get_auto_vacuum_mode() -> Result<i64, DbError> {
    with_db(|conn, _| {
        let value: i64 = conn.query_row("PRAGMA auto_vacuum", [], |row| row.get(0))?;
        Ok(value)
    })
}

/// 最多回收 `pages` 个空闲页（每页 4 KiB）。
pub fn incremental_vacuum(pages: i64) -> Result<i64, DbError> {
    if get_auto_vacuum_mode()? != 2 {
        return Ok(0);
    }
    with_db(|conn, _| {
        conn.execute_batch(&format!("PRAGMA incremental_vacuum({});", pages.max(1)))?;
        Ok(pages)
    })
}

/// 把 WAL 合并回主库并截断。
///
/// 增量回收只是把空闲页挪进 freelist，主文件真正变小要等 WAL 落盘；
/// 迁移收尾时必须做这一步，否则磁盘上看起来一点没省。
pub fn wal_checkpoint_truncate() -> Result<(), DbError> {
    with_db(|conn, _| {
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        Ok(())
    })
}

/// 物理回收的结果。
#[derive(Debug, Clone, Copy, Serialize, Default)]
pub struct ReclaimOutcome {
    pub page_count: i64,
    pub freelist: i64,
    /// 是否做了全量 VACUUM。
    pub full_vacuum: bool,
    /// 回收前空闲页占用的字节数。
    pub freed_bytes: i64,
}

/// 把空闲页还给磁盘。
///
/// WAL 模式下 `incremental_vacuum` 一次只能挪走一页，成效极慢；
/// 空闲页占比可观时直接做一次全量 VACUUM，把文件真正压回原大小。
/// 空闲页很少时只做增量回收 + 截断 WAL，不惊动整库。
pub fn reclaim_space() -> Result<ReclaimOutcome, DbError> {
    with_db(|conn, _| {
        let page_size: i64 = conn.query_row("PRAGMA page_size", [], |row| row.get(0))?;
        let page_count: i64 = conn.query_row("PRAGMA page_count", [], |row| row.get(0))?;
        let freelist: i64 = conn.query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
        let freed_bytes = freelist * page_size;
        let total_bytes = page_count * page_size;
        // 空闲页占全库四分之一以上、且至少有 256 KiB，才值得做全量重整。
        let worth_full = freed_bytes >= 256 * 1024 && freed_bytes * 4 > total_bytes;
        if worth_full {
            conn.execute_batch("VACUUM;")?;
        } else {
            conn.execute_batch("PRAGMA incremental_vacuum(256);")?;
        }
        let page_count_after: i64 =
            conn.query_row("PRAGMA page_count", [], |row| row.get(0))?;
        let freelist_after: i64 =
            conn.query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
        Ok(ReclaimOutcome {
            page_count: page_count_after,
            freelist: freelist_after,
            full_vacuum: worth_full,
            freed_bytes,
        })
    })
}

/// 把 WAL 合并回主库并截断。
#[derive(Debug, Clone, Copy, Serialize, Default)]
pub struct LogStorageUsage {
    pub db_bytes: i64,
    pub wal_bytes: i64,
    pub shm_bytes: i64,
    pub total_bytes: i64,
}

pub fn db_path() -> Option<PathBuf> {
    let guard = db_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.as_ref().map(|db| db.path.clone())
}

fn file_size(path: &Path) -> i64 {
    std::fs::metadata(path)
        .map(|meta| meta.len() as i64)
        .unwrap_or(0)
}

/// 数据库与 WAL/SHM 侧车文件的实际大小。
pub fn get_log_storage_usage() -> LogStorageUsage {
    let Some(path) = db_path() else {
        return LogStorageUsage::default();
    };
    if path == Path::new(":memory:") {
        return LogStorageUsage::default();
    }
    let db_bytes = file_size(&path);
    let wal_bytes = file_size(&PathBuf::from(format!("{}-wal", path.display())));
    let shm_bytes = file_size(&PathBuf::from(format!("{}-shm", path.display())));
    LogStorageUsage {
        db_bytes,
        wal_bytes,
        shm_bytes,
        total_bytes: db_bytes + wal_bytes + shm_bytes,
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct LogCountRow {
    count: i64,
    bytes: i64,
    oldest: Option<i64>,
    newest: Option<i64>,
}

const LOG_BYTES_EXPR: &str = "(
  length(coalesce(request_url, '')) +
  length(coalesce(request_method, '')) +
  length(coalesce(request_headers, '')) +
  length(coalesce(request_body, '')) +
  length(coalesce(response_headers, '')) +
  length(coalesce(response_body, '')) +
  length(coalesce(error, '')) + 64
)";

/// 统计日志条数 / 体积 / 时间范围。
///
/// `task_id` 限定某个任务，`cutoff` 限定「早于某个时刻」；
/// 两者都是**参数化**的（任务 id 来自接口，不能拼进 SQL）。
fn count_logs(
    conn: &Connection,
    task_id: Option<&str>,
    cutoff: Option<i64>,
) -> Result<LogCountRow, DbError> {
    let mut clauses: Vec<String> = Vec::new();
    let mut values: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    if let Some(id) = task_id {
        clauses.push(format!("task_id = ?{}", values.len() + 1));
        values.push(Box::new(id.to_string()));
    }
    if let Some(value) = cutoff {
        clauses.push(format!("executed_at < ?{}", values.len() + 1));
        values.push(Box::new(value));
    }
    let where_clause = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let sql = format!(
        "SELECT count(*) AS count,
                coalesce(sum({LOG_BYTES_EXPR}), 0) AS bytes,
                min(executed_at) AS oldest,
                max(executed_at) AS newest
         FROM logs {where_clause}"
    );
    let row = conn.query_row(
        &sql,
        rusqlite::params_from_iter(values.iter().map(|value| value.as_ref())),
        |row| {
            Ok(LogCountRow {
                count: row.get(0)?,
                bytes: row.get(1)?,
                oldest: row.get(2)?,
                newest: row.get(3)?,
            })
        },
    )?;
    Ok(row)
}

#[derive(Debug, Clone, Serialize)]
pub struct LogCleanupOption {
    pub days: i64,
    pub label: String,
    pub cutoff: i64,
    pub count: i64,
    pub bytes: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct LogCleanupPreview {
    pub generated_at: i64,
    pub total_count: i64,
    pub total_bytes: i64,
    pub oldest_executed_at: Option<i64>,
    pub newest_executed_at: Option<i64>,
    pub storage: LogStorageUsage,
    pub options: Vec<LogCleanupOption>,
    pub all: LogCountRow,
}

/// 只读预览：cutoff 基于 logs.executed_at（epoch ms）。
///
/// `task_id` 限定只统计某一个任务的日志；None = 全部任务。
pub fn get_log_cleanup_preview(
    now: i64,
    task_id: Option<&str>,
) -> Result<LogCleanupPreview, DbError> {
    // 先在锁外取文件大小：db_path() 也要拿同一把锁，持锁调用会自死锁。
    let storage = get_log_storage_usage();
    with_db(|conn, _| {
        let totals = count_logs(conn, task_id, None)?;
        let mut options = Vec::new();
        for days in LOG_CLEANUP_DAYS {
            let cutoff = now - days * DAY_MS;
            let row = count_logs(conn, task_id, Some(cutoff))?;
            options.push(LogCleanupOption {
                days,
                label: cleanup_label(days),
                cutoff,
                count: row.count,
                bytes: row.bytes,
            });
        }
        Ok(LogCleanupPreview {
            generated_at: now,
            total_count: totals.count,
            total_bytes: totals.bytes,
            oldest_executed_at: totals.oldest,
            newest_executed_at: totals.newest,
            storage,
            options,
            all: LogCountRow {
                count: totals.count,
                bytes: totals.bytes,
                oldest: totals.oldest,
                newest: totals.newest,
            },
        })
    })
}

#[derive(Debug, Clone, Copy, Serialize, Default)]
pub struct LogPruneOutcome {
    pub deleted: i64,
    pub by_age: i64,
    pub by_count: i64,
}

/// 保留清理：删超过保留期的日志，和每任务只留最新的 `max_rows_per_task` 条。
///
/// 保留期**按任务算**：任务单独设置过天数就用它自己的，否则用全局的 `retention_days`；
/// 0 表示永久保留。必须逐任务处理——全局规则不能把「保留更久」的任务的旧日志删掉。
pub fn prune_logs(
    now: i64,
    retention_days: i64,
    max_rows_per_task: i64,
) -> Result<LogPruneOutcome, DbError> {
    with_db(|conn, _| {
        let mut by_age = 0i64;
        let mut by_count = 0i64;
        let task_days: Vec<(String, Option<i64>)> = {
            let mut statement = conn.prepare("SELECT id, log_retention_days FROM tasks")?;
            let mapped = statement
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?))
                })?
                .filter_map(|result| result.ok())
                .collect();
            mapped
        };
        for (id, days_override) in task_days {
            let days = days_override.unwrap_or(retention_days);
            if days <= 0 {
                // 0 = 永久保留这个任务的日志。
                continue;
            }
            let cutoff = now - days * DAY_MS;
            by_age += conn.execute(
                "DELETE FROM logs
                  WHERE id IN (SELECT id FROM logs
                                WHERE task_id = ?1 AND executed_at < ?2
                                ORDER BY executed_at
                                LIMIT ?3)",
                params![id, cutoff, PRUNE_BATCH_ROWS],
            )? as i64;
        }
        if max_rows_per_task > 0 {
            let ids: Vec<String> = {
                let mut statement = conn.prepare("SELECT id FROM tasks")?;
                let mapped: Vec<String> = statement
                    .query_map([], |row| row.get::<_, String>(0))?
                    .filter_map(|result| result.ok())
                    .collect();
                mapped
            };
            for id in ids {
                let keep = max_rows_per_task;
                by_count += conn.execute(
                    "DELETE FROM logs
                      WHERE id IN (
                        SELECT id FROM logs
                         WHERE task_id = ?1
                           AND kind != 'notify'
                           AND id NOT IN (SELECT id FROM logs
                                           WHERE task_id = ?2
                                             AND kind != 'notify'
                                           ORDER BY executed_at DESC, id DESC
                                           LIMIT ?3)
                         ORDER BY executed_at
                         LIMIT ?4)",
                    params![id, id, keep, PRUNE_BATCH_ROWS],
                )? as i64;
            }
        }
        // 父日志被清理后，附属通知行不能继续作为孤儿留在库里。
        let orphaned_notify = conn.execute(
            "DELETE FROM logs
              WHERE kind = 'notify'
                AND parent_log_id IS NOT NULL
                AND NOT EXISTS (
                  SELECT 1 FROM logs parent WHERE parent.id = logs.parent_log_id
                )",
            [],
        )? as i64;
        if by_age + by_count + orphaned_notify > 0 {
            collect_unreferenced_content(conn)?;
        }
        Ok(LogPruneOutcome {
            deleted: by_age + by_count + orphaned_notify,
            by_age,
            by_count,
        })
    })
}

/// 一个任务最近的正式执行记录（轻量字段）。
pub fn list_recent_task_logs(task_id: &str, limit: i64) -> Result<Vec<LogSummary>, DbError> {
    with_db(|conn, _| {
        let sql = format!(
            "SELECT {LOG_SUMMARY_COLUMNS_JOINED} {LOG_SUMMARY_FROM}
              WHERE l.task_id = ?1 AND l.kind = 'task'
              ORDER BY l.executed_at DESC, l.id DESC LIMIT ?2"
        );
        let mut statement = conn.prepare(&sql)?;
        let rows = statement.query_map(params![task_id, limit.max(1)], map_log_summary)?;
        Ok(rows.filter_map(|result| result.ok()).collect())
    })
}

#[derive(Debug, Clone, Copy, Serialize, Default)]
pub struct RunTotals {
    pub runs: i64,
    pub ok: i64,
    pub avg_duration_ms: Option<f64>,
}

/// 一个任务最近一次正式执行记录（轻量字段）；没有执行过则为 `None`。
pub fn get_last_task_log(task_id: &str) -> Result<Option<LogSummary>, DbError> {
    Ok(list_recent_task_logs(task_id, 1)?.into_iter().next())
}

/// 自某个时刻以来的任务执行统计。
pub fn count_runs_since(cutoff: i64) -> Result<RunTotals, DbError> {
    with_db(|conn, _| {
        let row = conn.query_row(
            "SELECT COUNT(*) AS runs,
                    SUM(CASE WHEN matched = 1
                               OR (matched IS NULL AND error IS NULL
                                   AND response_status BETWEEN 200 AND 299) THEN 1 ELSE 0 END) AS ok,
                    AVG(duration_ms) AS avg_ms
               FROM logs
              WHERE kind = 'task' AND executed_at >= ?1",
            params![cutoff],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, Option<f64>>(2)?,
                ))
            },
        )?;
        Ok(RunTotals {
            runs: row.0,
            ok: row.1.unwrap_or(0),
            avg_duration_ms: row.2,
        })
    })
}

pub fn get_setting(key: &str) -> Result<Option<String>, DbError> {
    with_db(|conn, _| {
        let mut statement = conn.prepare("SELECT value FROM settings WHERE key = ?1")?;
        let mut rows = statement.query_map(params![key], |row| row.get::<_, String>(0))?;
        Ok(rows.next().transpose()?)
    })
}

pub fn set_setting(key: &str, value: Option<&str>) -> Result<(), DbError> {
    with_db(|conn, _| {
        match value {
            None => {
                conn.execute("DELETE FROM settings WHERE key = ?1", params![key])?;
            }
            Some(value) => {
                conn.execute(
                    "INSERT INTO settings (key, value) VALUES (?1, ?2)
                      ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![key, value],
                )?;
            }
        }
        Ok(())
    })
}

/// 是否默认跳过 TLS 证书校验（新安装默认验证）。
pub fn get_skip_tls_verify() -> bool {
    match get_setting(SKIP_TLS_VERIFY_SETTING) {
        Ok(Some(value)) => value.trim() != "0",
        _ => false,
    }
}

pub fn get_prevent_sleep_on_ac() -> bool {
    match get_setting(PREVENT_SLEEP_ON_AC_SETTING) {
        Ok(Some(value)) => value.trim() == "1",
        _ => false,
    }
}

pub fn get_effective_retention_days(default_days: i64) -> Result<i64, DbError> {
    if let Some(raw) = get_setting(LOG_RETENTION_SETTING)? {
        if let Ok(parsed) = raw.parse::<i64>() {
            if (0..=3650).contains(&parsed) {
                return Ok(parsed);
            }
        }
    }
    Ok(default_days)
}

// ---------------------------------------------------------------------------
// 访问密码与会话（服务端状态）
//
// 这一组只碰库，不碰 HTTP 与 Cookie（那是 jitter-app/src/auth.rs 的职责）。
// ---------------------------------------------------------------------------

/// 设置键：访问密码模式（`enabled` / `disabled`）。
///
/// 缺省（读不到）按 `disabled` 处理：老库升级上来行为与升级前完全一致，
/// 不会因为新增了这张表就改变任何人的访问方式。
pub const AUTH_MODE_SETTING: &str = "authMode";

/// 一条登录会话。已脱敏：只有 token 的 SHA-256，没有 token 本身。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthSession {
    pub token_hash: String,
    pub created_at: i64,
    pub last_seen_at: i64,
    pub expires_at: i64,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
}

fn auth_session_from_row(row: &Row) -> rusqlite::Result<AuthSession> {
    Ok(AuthSession {
        token_hash: row.get(0)?,
        created_at: row.get(1)?,
        last_seen_at: row.get(2)?,
        expires_at: row.get(3)?,
        ip: row.get(4)?,
        user_agent: row.get(5)?,
    })
}

/// 当前密码的 Argon2id PHC 串；未设置返回 None。
pub fn auth_credential_hash() -> Result<Option<String>, DbError> {
    with_db(|conn, _| {
        let hash = conn
            .query_row("SELECT hash FROM auth_credential WHERE id = 1", [], |row| {
                row.get::<_, String>(0)
            })
            .optional()?;
        Ok(hash)
    })
}

/// 密码最后一次设置/修改的时间（毫秒）；未设置返回 None。
pub fn auth_credential_updated_at() -> Result<Option<i64>, DbError> {
    with_db(|conn, _| {
        let at = conn
            .query_row("SELECT updated_at FROM auth_credential WHERE id = 1", [], |row| {
                row.get::<_, i64>(0)
            })
            .optional()?;
        Ok(at)
    })
}

/// 写入密码并同时把模式置为 `enabled`。
///
/// 两件事必须同一个事务：只写了模式却没写哈希，会把所有人（包括设置者）
/// 挡在登录页外面，而登录页又没有密码可校验——那是彻底锁死。
pub fn save_auth_credential(hash: &str, now: i64) -> Result<(), DbError> {
    with_db(|conn, _| {
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO auth_credential (id, hash, created_at, updated_at)
             VALUES (1, ?1, ?2, ?2)
             ON CONFLICT(id) DO UPDATE SET hash = excluded.hash, updated_at = excluded.updated_at",
            params![hash, now],
        )?;
        tx.execute(
            "INSERT INTO settings (key, value) VALUES (?1, 'enabled')
              ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![AUTH_MODE_SETTING],
        )?;
        tx.commit()?;
        Ok(())
    })
}

/// 关闭密码保护：删掉密码行与全部会话，模式置 `disabled`。
pub fn clear_auth() -> Result<(), DbError> {
    with_db(|conn, _| {
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM auth_credential", [])?;
        tx.execute("DELETE FROM auth_sessions", [])?;
        tx.execute(
            "INSERT INTO settings (key, value) VALUES (?1, 'disabled')
              ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![AUTH_MODE_SETTING],
        )?;
        tx.commit()?;
        Ok(())
    })
}

pub fn auth_session(token_hash: &str) -> Result<Option<AuthSession>, DbError> {
    with_db(|conn, _| {
        let session = conn
            .query_row(
                "SELECT token_hash, created_at, last_seen_at, expires_at, ip, user_agent
                   FROM auth_sessions WHERE token_hash = ?1",
                params![token_hash],
                auth_session_from_row,
            )
            .optional()?;
        Ok(session)
    })
}

/// 写入一条会话，并把同一 IP 下超出 `keep_per_ip` 的旧会话清掉。
///
/// 为什么按 IP 限条数：内网同事换浏览器/隐私模式会不断产生新会话，
/// 不限的话这张表只增不减；限了也不会影响正常「一个浏览器一个会话」。
pub fn save_auth_session(session: &AuthSession, keep_per_ip: i64) -> Result<(), DbError> {
    with_db(|conn, _| {
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO auth_sessions
                 (token_hash, created_at, last_seen_at, expires_at, ip, user_agent)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(token_hash) DO UPDATE SET
                 last_seen_at = excluded.last_seen_at,
                 expires_at   = excluded.expires_at,
                 ip           = excluded.ip,
                 user_agent   = excluded.user_agent",
            params![
                session.token_hash,
                session.created_at,
                session.last_seen_at,
                session.expires_at,
                session.ip,
                session.user_agent
            ],
        )?;
        if let Some(ip) = session.ip.as_deref() {
            if keep_per_ip > 0 {
                tx.execute(
                    "DELETE FROM auth_sessions
                      WHERE ip = ?1
                        AND token_hash NOT IN (
                            SELECT token_hash FROM auth_sessions
                             WHERE ip = ?1
                             ORDER BY last_seen_at DESC
                             LIMIT ?2
                        )",
                    params![ip, keep_per_ip],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    })
}

/// 滑动续期：只更新活跃时间与到期时间。
pub fn touch_auth_session(
    token_hash: &str,
    last_seen_at: i64,
    expires_at: i64,
) -> Result<(), DbError> {
    with_db(|conn, _| {
        conn.execute(
            "UPDATE auth_sessions SET last_seen_at = ?2, expires_at = ?3 WHERE token_hash = ?1",
            params![token_hash, last_seen_at, expires_at],
        )?;
        Ok(())
    })
}

pub fn delete_auth_session(token_hash: &str) -> Result<(), DbError> {
    with_db(|conn, _| {
        conn.execute(
            "DELETE FROM auth_sessions WHERE token_hash = ?1",
            params![token_hash],
        )?;
        Ok(())
    })
}

/// 改密码后踢掉除当前会话以外的所有会话。
pub fn delete_other_auth_sessions(keep: &str) -> Result<(), DbError> {
    with_db(|conn, _| {
        conn.execute(
            "DELETE FROM auth_sessions WHERE token_hash <> ?1",
            params![keep],
        )?;
        Ok(())
    })
}

pub fn delete_all_auth_sessions() -> Result<(), DbError> {
    with_db(|conn, _| {
        conn.execute("DELETE FROM auth_sessions", [])?;
        Ok(())
    })
}

/// 清掉已过期的会话，返回删除条数（启动时与每天各调一次）。
pub fn purge_expired_auth_sessions(now: i64) -> Result<usize, DbError> {
    with_db(|conn, _| {
        let deleted = conn.execute(
            "DELETE FROM auth_sessions WHERE expires_at <= ?1",
            params![now],
        )?;
        Ok(deleted)
    })
}

pub fn list_auth_sessions() -> Result<Vec<AuthSession>, DbError> {
    with_db(|conn, _| {
        let mut statement = conn.prepare(
            "SELECT token_hash, created_at, last_seen_at, expires_at, ip, user_agent
               FROM auth_sessions
              ORDER BY last_seen_at DESC",
        )?;
        let rows = statement
            .query_map([], auth_session_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

pub fn get_log_age_range() -> Result<(Option<i64>, Option<i64>), DbError> {
    with_db(|conn, _| {
        let row = conn.query_row(
            "SELECT MIN(executed_at), MAX(executed_at) FROM logs",
            [],
            |row| Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, Option<i64>>(1)?)),
        )?;
        Ok(row)
    })
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct LogCleanupOutcome {
    pub deleted: i64,
    pub remaining: i64,
    pub cutoff: Option<i64>,
    pub storage_before: LogStorageUsage,
    pub storage_after: LogStorageUsage,
    pub reclaimed_bytes: i64,
    pub vacuum_error: Option<String>,
}

/// 删除旧日志（或全部），截断 WAL，并有界回收增量 auto-vacuum 空闲页。
///
/// `task_id` 限定只清某个任务的日志；None = 全部任务。
pub fn cleanup_logs(
    cutoff: Option<i64>,
    task_id: Option<&str>,
) -> Result<LogCleanupOutcome, DbError> {
    let before = get_log_storage_usage();
    let (deleted, vacuum_error) = with_db(|conn, _| {
        let deleted = match (cutoff, task_id) {
            (None, None) => conn.execute("DELETE FROM logs", [])?,
            (None, Some(id)) => conn.execute("DELETE FROM logs WHERE task_id = ?1", params![id])?,
            (Some(value), None) => {
                conn.execute("DELETE FROM logs WHERE executed_at < ?1", params![value])?
            }
            (Some(value), Some(id)) => conn.execute(
                "DELETE FROM logs WHERE task_id = ?1 AND executed_at < ?2",
                params![id, value],
            )?,
        } as i64;
        if deleted > 0 {
            collect_unreferenced_content(conn)?;
        }
        let mut vacuum_error = None;
        let auto_vacuum: i64 = conn.query_row("PRAGMA auto_vacuum", [], |row| row.get(0))?;
        if auto_vacuum == 2 {
            let result = (|| -> rusqlite::Result<()> {
                conn.execute_batch(
                    "PRAGMA wal_checkpoint(TRUNCATE);
                     PRAGMA incremental_vacuum(64);
                     PRAGMA wal_checkpoint(TRUNCATE);",
                )?;
                Ok(())
            })();
            if let Err(error) = result {
                vacuum_error = Some(error.to_string());
            }
        } else {
            vacuum_error = Some("数据库未启用增量 auto-vacuum，本次仅截断 WAL".to_string());
            let _ = conn.execute_batch(
                "PRAGMA wal_checkpoint(TRUNCATE);
                 PRAGMA wal_checkpoint(TRUNCATE);",
            );
        }
        Ok((deleted, vacuum_error))
    })?;
    let after = get_log_storage_usage();
    Ok(LogCleanupOutcome {
        deleted,
        // 只清某个任务时，“剩余”按这个任务的条数算，其它任务不受影响。
        remaining: match task_id {
            Some(id) => with_db(|conn, _| Ok(count_logs(conn, Some(id), None)?.count))?,
            None => count_remaining()?,
        },
        cutoff,
        storage_before: before,
        storage_after: after,
        reclaimed_bytes: (before.total_bytes - after.total_bytes).max(0),
        vacuum_error,
    })
}

fn count_remaining() -> Result<i64, DbError> {
    with_db(|conn, _| {
        let value: i64 = conn.query_row("SELECT count(*) FROM logs", [], |row| row.get(0))?;
        Ok(value)
    })
}

/// 持久化一条测试台留档并清理超过 TEST_RUN_KEEP 的旧记录。
pub fn insert_test_run(
    task_id: &str,
    ok: bool,
    summary: &str,
    steps: &str,
    created_at: i64,
) -> Result<i64, DbError> {
    with_db(|conn, _| {
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO test_runs (task_id, created_at, ok, summary, steps) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![task_id, created_at, if ok { 1 } else { 0 }, summary, steps],
        )?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "DELETE FROM test_runs
              WHERE task_id = ?1
                AND id NOT IN (
                  SELECT id FROM test_runs WHERE task_id = ?2 ORDER BY id DESC LIMIT ?3
                )",
            params![task_id, task_id, TEST_RUN_KEEP],
        )?;
        tx.commit()?;
        Ok(id)
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct TestRunSummaryRow {
    pub id: i64,
    pub task_id: String,
    pub created_at: i64,
    pub ok: i64,
    pub summary: String,
}

pub fn list_test_runs(task_id: &str, limit: i64) -> Result<Vec<TestRunSummaryRow>, DbError> {
    with_db(|conn, _| {
        let mut statement = conn.prepare(
            "SELECT id, task_id, created_at, ok, summary
               FROM test_runs WHERE task_id = ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = statement.query_map(params![task_id, limit], |row| {
            Ok(TestRunSummaryRow {
                id: row.get(0)?,
                task_id: row.get(1)?,
                created_at: row.get(2)?,
                ok: row.get(3)?,
                summary: row.get(4)?,
            })
        })?;
        Ok(rows.filter_map(|result| result.ok()).collect())
    })
}

pub fn get_test_run(id: i64) -> Result<Option<TestRunRow>, DbError> {
    with_db(|conn, _| {
        let mut statement = conn.prepare(
            "SELECT id, task_id, created_at, ok, summary, steps FROM test_runs WHERE id = ?1",
        )?;
        let mut rows = statement.query_map(params![id], |row| {
            Ok(TestRunRow {
                id: row.get(0)?,
                task_id: row.get(1)?,
                created_at: row.get(2)?,
                ok: row.get(3)?,
                summary: row.get(4)?,
                steps: row.get(5)?,
            })
        })?;
        Ok(rows.next().transpose()?)
    })
}

// ---------------------------------------------------------------------------
// 数据库浏览（只读）：界面「数据库」面板用
// ---------------------------------------------------------------------------

/// 表结构里的一列。
#[derive(Debug, Clone, Serialize)]
pub struct DatabaseColumn {
    pub name: String,
    /// 声明类型（`TEXT` / `INTEGER` / …）。
    pub decl_type: String,
}

/// 一张表及其规模。
#[derive(Debug, Clone, Serialize)]
pub struct DatabaseTable {
    pub name: String,
    pub columns: Vec<DatabaseColumn>,
    pub row_count: i64,
}

/// 某张表的一页数据。
#[derive(Debug, Clone, Serialize)]
pub struct DatabaseRows {
    pub table: String,
    pub columns: Vec<DatabaseColumn>,
    /// 每行是一个 `{列名: 值}` 的对象。
    pub rows: Vec<JsonMap<String, Json>>,
    /// 该表的总行数。
    pub total: i64,
    pub limit: i64,
    pub offset: i64,
}

/// 把表名转义成 SQL 标识符。
///
/// SQLite 的标识符用双引号包裹，内部的 `"` 要写成 `""`。
/// 表名来自 `sqlite_master`，正常情况下不含引号，但转义后拼接才是安全的。
pub fn quote_identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// 用户可见的表（排除 SQLite 内部表）。
fn visible_table_names(conn: &Connection) -> Result<Vec<String>, DbError> {
    let mut statement = conn.prepare(
        "SELECT name FROM sqlite_master
          WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
          ORDER BY name",
    )?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    Ok(rows.filter_map(|result| result.ok()).collect())
}

/// 表的列结构（用 `pragma_table_info` 取值函数，参数化避免拼接表名）。
fn table_columns(conn: &Connection, table: &str) -> Result<Vec<DatabaseColumn>, DbError> {
    let mut statement = conn.prepare("SELECT name, type FROM pragma_table_info(?1)")?;
    let rows = statement.query_map(params![table], |row| {
        Ok(DatabaseColumn {
            name: row.get(0)?,
            decl_type: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
        })
    })?;
    Ok(rows.filter_map(|result| result.ok()).collect())
}

/// SQLite 值 → JSON。
fn json_value(value: rusqlite::types::ValueRef<'_>) -> Json {
    use rusqlite::types::ValueRef;
    match value {
        ValueRef::Null => Json::Null,
        ValueRef::Integer(number) => Json::from(number),
        ValueRef::Real(number) => Json::from(number),
        ValueRef::Text(text) => Json::String(String::from_utf8_lossy(text).into_owned()),
        ValueRef::Blob(bytes) => {
            use base64::Engine as _;
            Json::String(base64::engine::general_purpose::STANDARD.encode(bytes))
        }
    }
}

/// 全部可见表 + 列结构 + 行数。
pub fn list_database_tables() -> Result<Vec<DatabaseTable>, DbError> {
    with_db(|conn, _| {
        let mut tables = Vec::new();
        for name in visible_table_names(conn)? {
            let columns = table_columns(conn, &name)?;
            let row_count: i64 = conn.query_row(
                &format!("SELECT COUNT(*) FROM {}", quote_identifier(&name)),
                [],
                |row| row.get(0),
            )?;
            tables.push(DatabaseTable {
                name,
                columns,
                row_count,
            });
        }
        Ok(tables)
    })
}

/// 某张表的一页数据（只读）。
///
/// 表名必须在 [`visible_table_names`] 里出现，否则拒绝执行——避免把表名拼进 SQL。
pub fn list_database_rows(table: &str, limit: i64, offset: i64) -> Result<DatabaseRows, DbError> {
    let limit = limit.clamp(1, 500);
    let offset = offset.max(0);
    with_db(|conn, _| {
        if !visible_table_names(conn)?.iter().any(|name| name == table) {
            return Err(DbError(format!("表不存在：{table}")));
        }
        let columns = table_columns(conn, table)?;
        // 表名按 SQL 标识符规则转义（内部双引号要写两遍），否则带引号的表名会破坏语句。
        let quoted = quote_identifier(table);
        let total: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM {quoted}"), [], |row| {
            row.get(0)
        })?;
        let mut statement = conn.prepare(&format!("SELECT * FROM {quoted} LIMIT ?1 OFFSET ?2"))?;
        let mut rows = Vec::new();
        let mut query = statement.query(params![limit, offset])?;
        while let Some(row) = query.next()? {
            let mut item = JsonMap::new();
            for index in 0..columns.len() {
                let value = row.get_ref(index)?;
                item.insert(columns[index].name.clone(), json_value(value));
            }
            rows.push(item);
        }
        Ok(DatabaseRows {
            table: table.to_string(),
            columns,
            rows,
            total,
            limit,
            offset,
        })
    })
}

// ===========================================================================
// 接口调试工作区数据层（2026-12-21）：历史、接口库、环境与变量
// ===========================================================================

/// 变量批量保存时环境不存在（API 映射为 404/400）。
pub const ENVIRONMENT_NOT_FOUND_ERROR: &str = "ENVIRONMENT_NOT_FOUND";

/// `LIKE` 包含匹配模式：用户输入里的 `%`、`_`、`\` 按字面处理（SQL 用 `ESCAPE '\'`）。
fn like_contains(term: &str) -> String {
    let mut pattern = String::with_capacity(term.len() + 2);
    pattern.push('%');
    for ch in term.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    pattern.push('%');
    pattern
}

/// 启动恢复：上次进程异常退出时尚未收尾的调试历史一律标为 `interrupted`。
/// 只改新历史表；不重发、不写 `logs`/`test_runs`。`init_db` 打开数据库时调用一次。
fn recover_interrupted_request_history(conn: &Connection, now: i64) -> Result<usize, DbError> {
    let changed = conn.execute(
        "UPDATE request_history
            SET outcome = 'interrupted',
                error = COALESCE(error, '程序异常退出，结果未知；不会自动补发'),
                finished_at = ?1
          WHERE finished_at IS NULL",
        params![now],
    )?;
    Ok(changed)
}

// ---------------------------------------------------------------------------
// 接口分组：request_collections
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct RequestCollectionRow {
    pub id: String,
    pub name: String,
    pub sort_order: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub request_count: i64,
}

const COLLECTION_COLUMNS: &str = "c.id, c.name, c.sort_order, c.created_at, c.updated_at, (SELECT COUNT(*) FROM saved_requests s WHERE s.collection_id = c.id) AS request_count";

fn map_collection(row: &Row<'_>) -> rusqlite::Result<RequestCollectionRow> {
    Ok(RequestCollectionRow {
        id: row.get(0)?,
        name: row.get(1)?,
        sort_order: row.get(2)?,
        created_at: row.get(3)?,
        updated_at: row.get(4)?,
        request_count: row.get(5)?,
    })
}

fn fetch_collection(conn: &Connection, id: &str) -> Result<Option<RequestCollectionRow>, DbError> {
    let sql = format!("SELECT {COLLECTION_COLUMNS} FROM request_collections c WHERE c.id = ?1");
    Ok(conn
        .query_row(&sql, params![id], map_collection)
        .optional()?)
}

pub fn list_request_collections() -> Result<Vec<RequestCollectionRow>, DbError> {
    with_db(|conn, _| {
        let sql = format!(
            "SELECT {COLLECTION_COLUMNS} FROM request_collections c ORDER BY c.sort_order ASC, c.created_at ASC, c.id ASC"
        );
        let mut statement = conn.prepare(&sql)?;
        let rows = statement.query_map([], map_collection)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })
}

pub fn create_request_collection(
    id: &str,
    name: &str,
    now: i64,
) -> Result<RequestCollectionRow, DbError> {
    with_db(|conn, _| {
        let tx = conn.transaction()?;
        let sort_order: i64 = tx.query_row(
            "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM request_collections",
            [],
            |row| row.get(0),
        )?;
        tx.execute(
            "INSERT INTO request_collections (id, name, sort_order, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4)",
            params![id, name, sort_order, now],
        )?;
        let row = fetch_collection(&tx, id)?
            .ok_or_else(|| DbError("接口分组创建后读取失败".into()))?;
        tx.commit()?;
        Ok(row)
    })
}

pub fn update_request_collection(
    id: &str,
    name: Option<&str>,
    sort_order: Option<i64>,
    now: i64,
) -> Result<Option<RequestCollectionRow>, DbError> {
    with_db(|conn, _| {
        let tx = conn.transaction()?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM request_collections WHERE id = ?1)",
            params![id],
            |row| row.get(0),
        )?;
        if !exists {
            return Ok(None);
        }
        tx.execute(
            "UPDATE request_collections
                SET name = COALESCE(?2, name),
                    sort_order = COALESCE(?3, sort_order),
                    updated_at = ?4
              WHERE id = ?1",
            params![id, name, sort_order, now],
        )?;
        let row = fetch_collection(&tx, id)?;
        tx.commit()?;
        Ok(row)
    })
}

/// 删除分组：组内接口移到未分组（保留接口与历史），返回移动的接口数。
/// 移动会改写接口的 `collection_id`，因此与 force 删环境一致地 `version=version+1`。
pub fn delete_request_collection(id: &str, now: i64) -> Result<Option<i64>, DbError> {
    with_db(|conn, _| {
        let tx = conn.transaction()?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM request_collections WHERE id = ?1)",
            params![id],
            |row| row.get(0),
        )?;
        if !exists {
            return Ok(None);
        }
        let moved = tx.execute(
            "UPDATE saved_requests
                SET collection_id = NULL, version = version + 1, updated_at = ?2
              WHERE collection_id = ?1",
            params![id, now],
        )?;
        tx.execute(
            "DELETE FROM request_collections WHERE id = ?1",
            params![id],
        )?;
        tx.commit()?;
        Ok(Some(moved as i64))
    })
}

// ---------------------------------------------------------------------------
// 已保存接口：saved_requests
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct SavedRequestSummaryRow {
    pub id: String,
    pub collection_id: Option<String>,
    pub name: String,
    pub notes: String,
    pub method: String,
    pub url: String,
    pub version: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone)]
pub struct SavedRequestRow {
    pub summary: SavedRequestSummaryRow,
    pub draft_json: String,
}

#[derive(Debug)]
pub enum SavedRequestWriteOutcome {
    Written(SavedRequestRow),
    NotFound,
    VersionConflict(SavedRequestRow),
    CollectionNotFound,
    /// 草稿 `http.environmentId` 指向不存在的环境（同一事务内校验，防止悬挂引用）。
    EnvironmentNotFound,
}

/// `PUT /api/saved-requests/:id` 的可选字段；`collection_id` 外层 None = 未传，
/// 内层 None = 显式传 `null` 移到未分组。
#[derive(Debug, Clone, Default)]
pub struct SavedRequestUpdate<'a> {
    pub name: Option<&'a str>,
    pub notes: Option<&'a str>,
    pub collection_id: Option<Option<&'a str>>,
    pub draft_json: Option<&'a str>,
    pub method: Option<&'a str>,
    pub url: Option<&'a str>,
}

const SAVED_REQUEST_SUMMARY_COLUMNS: &str =
    "id, collection_id, name, notes, method, url, version, created_at, updated_at";

fn map_saved_request_summary(row: &Row<'_>) -> rusqlite::Result<SavedRequestSummaryRow> {
    Ok(SavedRequestSummaryRow {
        id: row.get(0)?,
        collection_id: row.get(1)?,
        name: row.get(2)?,
        notes: row.get(3)?,
        method: row.get(4)?,
        url: row.get(5)?,
        version: row.get(6)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

fn map_saved_request_full(row: &Row<'_>) -> rusqlite::Result<SavedRequestRow> {
    Ok(SavedRequestRow {
        summary: map_saved_request_summary(row)?,
        draft_json: row.get(9)?,
    })
}

fn fetch_saved_request(
    conn: &Connection,
    id: &str,
) -> Result<Option<SavedRequestRow>, DbError> {
    let sql = format!(
        "SELECT {SAVED_REQUEST_SUMMARY_COLUMNS}, draft_json FROM saved_requests WHERE id = ?1"
    );
    Ok(conn
        .query_row(&sql, params![id], map_saved_request_full)
        .optional()?)
}

fn request_collection_exists(conn: &Connection, id: &str) -> Result<bool, DbError> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM request_collections WHERE id = ?1)",
        params![id],
        |row| row.get(0),
    )?)
}

fn request_environment_exists(conn: &Connection, id: &str) -> Result<bool, DbError> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM request_environments WHERE id = ?1)",
        params![id],
        |row| row.get(0),
    )?)
}

pub fn list_saved_requests(
    q: Option<&str>,
    collection_id: Option<&str>,
) -> Result<Vec<SavedRequestSummaryRow>, DbError> {
    with_db(|conn, _| {
        let mut clauses: Vec<String> = Vec::new();
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(cid) = collection_id {
            if cid == "none" {
                clauses.push("collection_id IS NULL".to_string());
            } else {
                clauses.push("collection_id = ?".to_string());
                values.push(cid.to_string().into());
            }
        }
        if let Some(term) = q.map(str::trim).filter(|term| !term.is_empty()) {
            let pattern = like_contains(term);
            clauses.push(
                "(name LIKE ? ESCAPE '\\' OR url LIKE ? ESCAPE '\\' OR notes LIKE ? ESCAPE '\\' OR method LIKE ? ESCAPE '\\')"
                    .to_string(),
            );
            for _ in 0..4 {
                values.push(pattern.clone().into());
            }
        }
        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", clauses.join(" AND "))
        };
        let sql = format!(
            "SELECT {SAVED_REQUEST_SUMMARY_COLUMNS} FROM saved_requests{where_sql} ORDER BY updated_at DESC, id DESC"
        );
        let mut statement = conn.prepare(&sql)?;
        let rows = statement.query_map(
            rusqlite::params_from_iter(values.iter()),
            map_saved_request_summary,
        )?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })
}

pub fn get_saved_request(id: &str) -> Result<Option<SavedRequestRow>, DbError> {
    with_db(|conn, _| fetch_saved_request(conn, id))
}

#[allow(clippy::too_many_arguments)]
pub fn create_saved_request(
    id: &str,
    collection_id: Option<&str>,
    name: &str,
    notes: &str,
    method: &str,
    url: &str,
    draft_json: &str,
    now: i64,
) -> Result<SavedRequestWriteOutcome, DbError> {
    with_db(|conn, _| {
        let tx = conn.transaction()?;
        if let Some(cid) = collection_id {
            if !request_collection_exists(&tx, cid)? {
                return Ok(SavedRequestWriteOutcome::CollectionNotFound);
            }
        }
        // 同一事务内确认草稿引用的环境存在：环境被并发 force 删除时，保存要么先成功
        // （随后 force 删除会清空引用并 version+1），要么在这里明确 ENVIRONMENT_NOT_FOUND。
        if let Some(env_id) = saved_draft_environment_id(draft_json) {
            if !request_environment_exists(&tx, &env_id)? {
                return Ok(SavedRequestWriteOutcome::EnvironmentNotFound);
            }
        }
        tx.execute(
            "INSERT INTO saved_requests (id, collection_id, name, notes, method, url, draft_json, version, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, ?8)",
            params![id, collection_id, name, notes, method, url, draft_json, now],
        )?;
        let row = fetch_saved_request(&tx, id)?
            .ok_or_else(|| DbError("接口创建后读取失败".into()))?;
        tx.commit()?;
        Ok(SavedRequestWriteOutcome::Written(row))
    })
}

pub fn update_saved_request(
    id: &str,
    version: i64,
    update: &SavedRequestUpdate<'_>,
    now: i64,
) -> Result<SavedRequestWriteOutcome, DbError> {
    with_db(|conn, _| {
        let tx = conn.transaction()?;
        let current_version: Option<i64> = tx
            .query_row(
                "SELECT version FROM saved_requests WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(current_version) = current_version else {
            return Ok(SavedRequestWriteOutcome::NotFound);
        };
        if current_version != version {
            let current = fetch_saved_request(&tx, id)?
                .ok_or_else(|| DbError("接口在读取期间消失".into()))?;
            return Ok(SavedRequestWriteOutcome::VersionConflict(current));
        }
        if let Some(Some(cid)) = update.collection_id {
            if !request_collection_exists(&tx, cid)? {
                return Ok(SavedRequestWriteOutcome::CollectionNotFound);
            }
        }
        // 更新同样在事务内确认草稿环境引用（未传 draft 时校验当前已存草稿）。
        let effective_draft_owned: String;
        let effective_draft: &str = if let Some(draft) = update.draft_json {
            draft
        } else {
            effective_draft_owned = tx
                .query_row(
                    "SELECT draft_json FROM saved_requests WHERE id = ?1",
                    params![id],
                    |row| row.get(0),
                )
                .optional()?
                .unwrap_or_default();
            &effective_draft_owned
        };
        if let Some(env_id) = saved_draft_environment_id(effective_draft) {
            if !request_environment_exists(&tx, &env_id)? {
                return Ok(SavedRequestWriteOutcome::EnvironmentNotFound);
            }
        }
        let collection_changed = update.collection_id.is_some();
        let collection_value: Option<&str> = update.collection_id.and_then(|value| value);
        tx.execute(
            "UPDATE saved_requests SET
               name = COALESCE(?2, name),
               notes = COALESCE(?3, notes),
               collection_id = CASE WHEN ?4 = 1 THEN ?5 ELSE collection_id END,
               method = COALESCE(?6, method),
               url = COALESCE(?7, url),
               draft_json = COALESCE(?8, draft_json),
               version = version + 1,
               updated_at = ?9
             WHERE id = ?1",
            params![
                id,
                update.name,
                update.notes,
                if collection_changed { 1 } else { 0 },
                collection_value,
                update.method,
                update.url,
                update.draft_json,
                now,
            ],
        )?;
        let row = fetch_saved_request(&tx, id)?
            .ok_or_else(|| DbError("接口在更新期间消失".into()))?;
        tx.commit()?;
        Ok(SavedRequestWriteOutcome::Written(row))
    })
}

/// 删除已保存接口；历史与任务不受影响（`request_history.saved_request_id` 只是字符串引用）。
pub fn delete_saved_request(id: &str) -> Result<bool, DbError> {
    with_db(|conn, _| {
        let changed = conn.execute("DELETE FROM saved_requests WHERE id = ?1", params![id])?;
        Ok(changed > 0)
    })
}

// ---------------------------------------------------------------------------
// 环境：request_environments
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct RequestEnvironmentRow {
    pub id: String,
    pub name: String,
    pub version: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub variable_count: i64,
    pub saved_request_count: i64,
}

#[derive(Debug)]
pub enum EnvironmentWriteOutcome {
    Written(RequestEnvironmentRow),
    NameTaken,
    NotFound,
    VersionConflict(RequestEnvironmentRow),
}

#[derive(Debug)]
pub enum EnvironmentDeleteOutcome {
    Deleted { affected_requests: i64 },
    NotFound,
    InUse { saved_requests: i64 },
}

fn saved_draft_environment_id(raw: &str) -> Option<String> {
    let value: Json = serde_json::from_str(raw).ok()?;
    value
        .get("http")?
        .get("environmentId")?
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

fn saved_draft_without_environment(raw: &str, environment_id: &str) -> Option<String> {
    let mut value: Json = serde_json::from_str(raw).ok()?;
    let http = value.get_mut("http")?.as_object_mut()?;
    if http.get("environmentId").and_then(|value| value.as_str()) != Some(environment_id) {
        return None;
    }
    http.insert("environmentId".to_string(), Json::Null);
    serde_json::to_string(&value).ok()
}

fn env_saved_request_counts(conn: &Connection) -> Result<std::collections::HashMap<String, i64>, DbError> {
    let mut statement = conn.prepare("SELECT draft_json FROM saved_requests")?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    let mut counts: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
    for raw in rows {
        if let Some(env_id) = saved_draft_environment_id(&raw?) {
            *counts.entry(env_id).or_insert(0) += 1;
        }
    }
    Ok(counts)
}

fn environment_saved_request_count(conn: &Connection, environment_id: &str) -> Result<i64, DbError> {
    Ok(env_saved_request_counts(conn)?
        .get(environment_id)
        .copied()
        .unwrap_or(0))
}

fn map_environment(row: &Row<'_>) -> rusqlite::Result<RequestEnvironmentRow> {
    Ok(RequestEnvironmentRow {
        id: row.get(0)?,
        name: row.get(1)?,
        version: row.get(2)?,
        created_at: row.get(3)?,
        updated_at: row.get(4)?,
        variable_count: row.get(5)?,
        saved_request_count: 0,
    })
}

fn fetch_environment(
    conn: &Connection,
    id: &str,
) -> Result<Option<RequestEnvironmentRow>, DbError> {
    let row: Option<RequestEnvironmentRow> = conn
        .query_row(
            "SELECT e.id, e.name, e.version, e.created_at, e.updated_at,
                    (SELECT COUNT(*) FROM request_variables v
                      WHERE v.scope = 'environment' AND v.environment_id = e.id)
               FROM request_environments e WHERE e.id = ?1",
            params![id],
            map_environment,
        )
        .optional()?;
    match row {
        Some(mut row) => {
            row.saved_request_count = environment_saved_request_count(conn, &row.id)?;
            Ok(Some(row))
        }
        None => Ok(None),
    }
}

pub fn list_request_environments() -> Result<Vec<RequestEnvironmentRow>, DbError> {
    with_db(|conn, _| {
        let mut statement = conn.prepare(
            "SELECT e.id, e.name, e.version, e.created_at, e.updated_at,
                    (SELECT COUNT(*) FROM request_variables v
                      WHERE v.scope = 'environment' AND v.environment_id = e.id)
               FROM request_environments e ORDER BY e.created_at ASC, e.id ASC",
        )?;
        let rows = statement.query_map([], map_environment)?;
        let mut environments = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        let counts = env_saved_request_counts(conn)?;
        for environment in &mut environments {
            environment.saved_request_count = counts.get(&environment.id).copied().unwrap_or(0);
        }
        Ok(environments)
    })
}

pub fn get_request_environment(id: &str) -> Result<Option<RequestEnvironmentRow>, DbError> {
    with_db(|conn, _| fetch_environment(conn, id))
}

pub fn create_request_environment(
    id: &str,
    name: &str,
    now: i64,
) -> Result<EnvironmentWriteOutcome, DbError> {
    with_db(|conn, _| {
        let tx = conn.transaction()?;
        let taken: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM request_environments WHERE name = ?1)",
            params![name],
            |row| row.get(0),
        )?;
        if taken {
            return Ok(EnvironmentWriteOutcome::NameTaken);
        }
        tx.execute(
            "INSERT INTO request_environments (id, name, version, created_at, updated_at) VALUES (?1, ?2, 1, ?3, ?3)",
            params![id, name, now],
        )?;
        let row = fetch_environment(&tx, id)?
            .ok_or_else(|| DbError("环境创建后读取失败".into()))?;
        tx.commit()?;
        Ok(EnvironmentWriteOutcome::Written(row))
    })
}

pub fn update_request_environment(
    id: &str,
    name: Option<&str>,
    version: Option<i64>,
    now: i64,
) -> Result<EnvironmentWriteOutcome, DbError> {
    with_db(|conn, _| {
        let tx = conn.transaction()?;
        let current_version: Option<i64> = tx
            .query_row(
                "SELECT version FROM request_environments WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(current_version) = current_version else {
            return Ok(EnvironmentWriteOutcome::NotFound);
        };
        if let Some(version) = version {
            if version != current_version {
                let current = fetch_environment(&tx, id)?
                    .ok_or_else(|| DbError("环境在读取期间消失".into()))?;
                return Ok(EnvironmentWriteOutcome::VersionConflict(current));
            }
        }
        if let Some(name) = name {
            let taken: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM request_environments WHERE name = ?1 AND id <> ?2)",
                params![name, id],
                |row| row.get(0),
            )?;
            if taken {
                return Ok(EnvironmentWriteOutcome::NameTaken);
            }
        }
        tx.execute(
            "UPDATE request_environments
                SET name = COALESCE(?2, name), version = version + 1, updated_at = ?3
              WHERE id = ?1",
            params![id, name, now],
        )?;
        let row = fetch_environment(&tx, id)?
            .ok_or_else(|| DbError("环境在更新期间消失".into()))?;
        tx.commit()?;
        Ok(EnvironmentWriteOutcome::Written(row))
    })
}

/// 删除环境：默认拒绝仍被已保存接口引用的环境；`force` 时把引用草稿的
/// `http.environmentId` 置 null 并 `version+1`，同时删除该环境变量。历史快照不动。
pub fn delete_request_environment(
    id: &str,
    force: bool,
    now: i64,
) -> Result<EnvironmentDeleteOutcome, DbError> {
    with_db(|conn, _| {
        let tx = conn.transaction()?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM request_environments WHERE id = ?1)",
            params![id],
            |row| row.get(0),
        )?;
        if !exists {
            return Ok(EnvironmentDeleteOutcome::NotFound);
        }
        let mut references: Vec<(String, String)> = Vec::new();
        {
            let mut statement = tx.prepare("SELECT id, draft_json FROM saved_requests")?;
            let mapped = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for item in mapped {
                let (saved_id, raw) = item?;
                if saved_draft_environment_id(&raw).as_deref() == Some(id) {
                    references.push((saved_id, raw));
                }
            }
        }
        if !references.is_empty() && !force {
            return Ok(EnvironmentDeleteOutcome::InUse {
                saved_requests: references.len() as i64,
            });
        }
        let mut affected: i64 = 0;
        for (saved_id, raw) in &references {
            if let Some(updated) = saved_draft_without_environment(raw, id) {
                let changed = tx.execute(
                    "UPDATE saved_requests
                        SET draft_json = ?2, version = version + 1, updated_at = ?3
                      WHERE id = ?1",
                    params![saved_id, updated, now],
                )?;
                affected += changed as i64;
            }
        }
        tx.execute(
            "DELETE FROM request_variables WHERE scope = 'environment' AND environment_id = ?1",
            params![id],
        )?;
        tx.execute(
            "DELETE FROM request_environments WHERE id = ?1",
            params![id],
        )?;
        tx.commit()?;
        Ok(EnvironmentDeleteOutcome::Deleted {
            affected_requests: affected,
        })
    })
}

// ---------------------------------------------------------------------------
// 变量：request_variables
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct RequestVariableRow {
    pub id: String,
    pub scope: String,
    pub environment_id: Option<String>,
    pub name: String,
    pub value: String,
    pub value_type: String,
    pub sort_order: i64,
}

#[derive(Debug, Clone)]
pub struct RequestVariableInput {
    pub id: Option<String>,
    pub name: String,
    pub value: String,
    pub value_type: String,
}

fn map_variable(row: &Row<'_>) -> rusqlite::Result<RequestVariableRow> {
    Ok(RequestVariableRow {
        id: row.get(0)?,
        scope: row.get(1)?,
        environment_id: row.get(2)?,
        name: row.get(3)?,
        value: row.get(4)?,
        value_type: row.get(5)?,
        sort_order: row.get(6)?,
    })
}

fn list_variables_in(
    conn: &Connection,
    scope: &str,
    environment_id: Option<&str>,
) -> Result<Vec<RequestVariableRow>, DbError> {
    let mut statement = conn.prepare(
        "SELECT id, scope, environment_id, name, value, value_type, sort_order
           FROM request_variables
          WHERE scope = ?1 AND COALESCE(environment_id, '') = COALESCE(?2, '')
          ORDER BY sort_order ASC, created_at ASC, id ASC",
    )?;
    let rows = statement.query_map(params![scope, environment_id], map_variable)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn list_request_variables(
    scope: &str,
    environment_id: Option<&str>,
) -> Result<Vec<RequestVariableRow>, DbError> {
    with_db(|conn, _| list_variables_in(conn, scope, environment_id))
}

/// 事务替换某作用域的全部变量（先删后插；保留已有 id，缺失/冲突时由 `new_id` 生成）。
/// 唯一性由表达式唯一索引兜底；调用方（API）先做明确的名称/类型校验。
pub fn replace_request_variables(
    scope: &str,
    environment_id: Option<&str>,
    variables: &[RequestVariableInput],
    now: i64,
    new_id: &dyn Fn() -> String,
) -> Result<Vec<RequestVariableRow>, DbError> {
    if scope != "global" && scope != "environment" {
        return Err(DbError("变量作用域只能是 global 或 environment".into()));
    }
    let env_id: Option<&str> = if scope == "environment" {
        environment_id.filter(|id| !id.is_empty())
    } else {
        None
    };
    with_db(|conn, _| {
        let tx = conn.transaction()?;
        if scope == "environment" {
            let Some(env_id) = env_id else {
                return Err(DbError(ENVIRONMENT_NOT_FOUND_ERROR.into()));
            };
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM request_environments WHERE id = ?1)",
                params![env_id],
                |row| row.get(0),
            )?;
            if !exists {
                return Err(DbError(ENVIRONMENT_NOT_FOUND_ERROR.into()));
            }
        }
        // 其它作用域已占用的 id 不能复用（id 是全局主键）；本作用域即将删除，
        // 所以只有外部占用与批内重复会触发重新生成。
        let mut used: std::collections::HashSet<String> = {
            let mut statement = tx.prepare(
                "SELECT id FROM request_variables
                  WHERE NOT (scope = ?1 AND COALESCE(environment_id, '') = COALESCE(?2, ''))",
            )?;
            let mapped = statement.query_map(params![scope, env_id], |row| row.get::<_, String>(0))?;
            mapped.collect::<rusqlite::Result<std::collections::HashSet<_>>>()?
        };
        tx.execute(
            "DELETE FROM request_variables WHERE scope = ?1 AND COALESCE(environment_id, '') = COALESCE(?2, '')",
            params![scope, env_id],
        )?;
        for (index, variable) in variables.iter().enumerate() {
            let mut id = variable.id.clone().unwrap_or_default();
            if id.trim().is_empty() || used.contains(&id) {
                id = new_id();
                while used.contains(&id) {
                    id = new_id();
                }
            }
            used.insert(id.clone());
            tx.execute(
                "INSERT INTO request_variables
                   (id, scope, environment_id, name, value, value_type, sort_order, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
                params![
                    id,
                    scope,
                    env_id,
                    variable.name,
                    variable.value,
                    variable.value_type,
                    index as i64,
                    now,
                ],
            )?;
        }
        let rows = list_variables_in(&tx, scope, env_id)?;
        tx.commit()?;
        Ok(rows)
    })
}

// ---------------------------------------------------------------------------
// 调试历史：request_history（列表只读摘要，正文只在详情/按 attempt 查时读取）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct RequestHistorySummaryRow {
    pub id: String,
    pub attempt_id: String,
    pub created_at: i64,
    pub finished_at: Option<i64>,
    pub source: String,
    pub task_id: Option<String>,
    pub saved_request_id: Option<String>,
    pub name: String,
    pub method: String,
    pub url: String,
    pub status: Option<i64>,
    pub duration_ms: Option<i64>,
    pub sent: i64,
    pub matched: Option<i64>,
    pub skipped: i64,
    pub outcome: String,
    pub error: Option<String>,
    pub pinned_at: Option<i64>,
    pub truncated: i64,
    pub body_bytes: i64,
}

#[derive(Debug, Clone)]
pub struct RequestHistoryDetailRow {
    pub summary: RequestHistorySummaryRow,
    pub draft_json: String,
    pub variable_snapshot_json: String,
    pub resolved_json: String,
    pub summary_json: String,
    pub steps_json: String,
    pub response_body: Option<String>,
    pub response_headers_json: Option<String>,
    pub request_headers_json: Option<String>,
    pub request_body: Option<String>,
}

const HISTORY_SUMMARY_COLUMNS: &str = "id, attempt_id, created_at, finished_at, source, task_id, saved_request_id, name, method, url, status, duration_ms, sent, matched, skipped, outcome, error, pinned_at, truncated, body_bytes";
const HISTORY_DETAIL_COLUMNS: &str = "draft_json, variable_snapshot_json, resolved_json, summary_json, steps_json, response_body, response_headers_json, request_headers_json, request_body";

fn map_history_summary(row: &Row<'_>) -> rusqlite::Result<RequestHistorySummaryRow> {
    Ok(RequestHistorySummaryRow {
        id: row.get(0)?,
        attempt_id: row.get(1)?,
        created_at: row.get(2)?,
        finished_at: row.get(3)?,
        source: row.get(4)?,
        task_id: row.get(5)?,
        saved_request_id: row.get(6)?,
        name: row.get(7)?,
        method: row.get(8)?,
        url: row.get(9)?,
        status: row.get(10)?,
        duration_ms: row.get(11)?,
        sent: row.get(12)?,
        matched: row.get(13)?,
        skipped: row.get(14)?,
        outcome: row.get(15)?,
        error: row.get(16)?,
        pinned_at: row.get(17)?,
        truncated: row.get(18)?,
        body_bytes: row.get(19)?,
    })
}

fn map_history_detail(row: &Row<'_>) -> rusqlite::Result<RequestHistoryDetailRow> {
    Ok(RequestHistoryDetailRow {
        summary: map_history_summary(row)?,
        draft_json: row.get(20)?,
        variable_snapshot_json: row.get(21)?,
        resolved_json: row.get(22)?,
        summary_json: row.get(23)?,
        steps_json: row.get(24)?,
        response_body: row.get(25)?,
        response_headers_json: row.get(26)?,
        request_headers_json: row.get(27)?,
        request_body: row.get(28)?,
    })
}

fn fetch_history_detail(
    conn: &Connection,
    column: &str,
    value: &str,
) -> Result<Option<RequestHistoryDetailRow>, DbError> {
    let sql = format!(
        "SELECT {HISTORY_SUMMARY_COLUMNS}, {HISTORY_DETAIL_COLUMNS} FROM request_history WHERE {column} = ?1"
    );
    Ok(conn
        .query_row(&sql, params![value], map_history_detail)
        .optional()?)
}

fn fetch_history_summary(
    conn: &Connection,
    id: &str,
) -> Result<Option<RequestHistorySummaryRow>, DbError> {
    let sql = format!("SELECT {HISTORY_SUMMARY_COLUMNS} FROM request_history WHERE id = ?1");
    Ok(conn
        .query_row(&sql, params![id], map_history_summary)
        .optional()?)
}

#[derive(Debug, Clone, Default)]
pub struct RequestHistoryQuery {
    pub page: i64,
    pub page_size: i64,
    pub q: Option<String>,
    pub method: Option<String>,
    pub task_id: Option<String>,
    pub saved_request_id: Option<String>,
    pub source: Option<String>,
    pub outcome: Option<String>,
    pub pinned_only: bool,
    /// `pinned`（默认，置顶优先）或 `time`（纯时间倒序）。
    pub sort: Option<String>,
    pub from: Option<i64>,
    pub to: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct RequestHistoryPage {
    pub items: Vec<RequestHistorySummaryRow>,
    pub total: i64,
    pub page: i64,
    pub page_size: i64,
    pub has_more: bool,
}

pub fn list_request_history(
    query: &RequestHistoryQuery,
) -> Result<RequestHistoryPage, DbError> {
    let page = query.page.max(1);
    let page_size = query.page_size.clamp(1, 100);
    // 极端页码（API 已限 1..=1_000_000，但 DB 层仍防溢出）：offset 用饱和运算。
    let offset = page.saturating_sub(1).saturating_mul(page_size);
    with_db(|conn, _| {
        let mut clauses: Vec<String> = Vec::new();
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(term) = query.q.as_deref().map(str::trim).filter(|term| !term.is_empty()) {
            let pattern = like_contains(term);
            clauses.push(
                "(name LIKE ? ESCAPE '\\' OR method LIKE ? ESCAPE '\\' OR url LIKE ? ESCAPE '\\')"
                    .to_string(),
            );
            for _ in 0..3 {
                values.push(pattern.clone().into());
            }
        }
        if let Some(method) = query.method.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            clauses.push("UPPER(method) = UPPER(?)".to_string());
            values.push(method.to_string().into());
        }
        if let Some(task_id) = query.task_id.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            clauses.push("task_id = ?".to_string());
            values.push(task_id.to_string().into());
        }
        if let Some(saved_id) = query.saved_request_id.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            clauses.push("saved_request_id = ?".to_string());
            values.push(saved_id.to_string().into());
        }
        if let Some(source) = query.source.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            clauses.push("source = ?".to_string());
            values.push(source.to_string().into());
        }
        if let Some(outcome) = query.outcome.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            clauses.push("outcome = ?".to_string());
            values.push(outcome.to_string().into());
        }
        if query.pinned_only {
            clauses.push("pinned_at IS NOT NULL".to_string());
        }
        if let Some(from) = query.from {
            clauses.push("created_at >= ?".to_string());
            values.push(from.into());
        }
        if let Some(to) = query.to {
            clauses.push("created_at <= ?".to_string());
            values.push(to.into());
        }
        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", clauses.join(" AND "))
        };
        let total: i64 = conn.query_row(
            &format!("SELECT COUNT(*) FROM request_history{where_sql}"),
            rusqlite::params_from_iter(values.iter()),
            |row| row.get(0),
        )?;
        let order = if query.sort.as_deref() == Some("time") {
            "created_at DESC, id DESC"
        } else {
            "(pinned_at IS NULL) ASC, pinned_at DESC, created_at DESC, id DESC"
        };
        let mut data_values = values.clone();
        data_values.push(rusqlite::types::Value::Integer(page_size));
        data_values.push(rusqlite::types::Value::Integer(offset));
        let sql = format!(
            "SELECT {HISTORY_SUMMARY_COLUMNS} FROM request_history{where_sql} ORDER BY {order} LIMIT ? OFFSET ?"
        );
        let mut statement = conn.prepare(&sql)?;
        let rows = statement.query_map(
            rusqlite::params_from_iter(data_values.iter()),
            map_history_summary,
        )?;
        let items = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        let has_more = offset.saturating_add(items.len() as i64) < total;
        Ok(RequestHistoryPage {
            items,
            total,
            page,
            page_size,
            has_more,
        })
    })
}

pub fn get_request_history(id: &str) -> Result<Option<RequestHistoryDetailRow>, DbError> {
    with_db(|conn, _| fetch_history_detail(conn, "id", id))
}

pub fn get_request_history_by_attempt(
    attempt_id: &str,
) -> Result<Option<RequestHistoryDetailRow>, DbError> {
    with_db(|conn, _| fetch_history_detail(conn, "attempt_id", attempt_id))
}

pub fn get_request_history_summary(
    id: &str,
) -> Result<Option<RequestHistorySummaryRow>, DbError> {
    with_db(|conn, _| fetch_history_summary(conn, id))
}

#[derive(Debug, Clone)]
pub struct RequestHistoryPending {
    pub id: String,
    pub attempt_id: String,
    pub created_at: i64,
    pub source: String,
    pub task_id: Option<String>,
    pub saved_request_id: Option<String>,
    pub name: String,
    pub method: String,
    pub url: String,
    pub draft_json: String,
    pub variable_snapshot_json: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestHistoryInsertOutcome {
    Inserted,
    Existing,
}

/// 按 `attempt_id` 幂等占位：首次插入 pending；已存在则返回 Existing（由调用方判断在途/已完成）。
pub fn insert_request_history_pending(
    pending: &RequestHistoryPending,
) -> Result<RequestHistoryInsertOutcome, DbError> {
    with_db(|conn, _| {
        let changed = conn.execute(
            "INSERT OR IGNORE INTO request_history
               (id, attempt_id, created_at, source, task_id, saved_request_id, name, method, url,
                outcome, draft_json, variable_snapshot_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'pending', ?10, ?11)",
            params![
                pending.id,
                pending.attempt_id,
                pending.created_at,
                pending.source,
                pending.task_id,
                pending.saved_request_id,
                pending.name,
                pending.method,
                pending.url,
                pending.draft_json,
                pending.variable_snapshot_json,
            ],
        )?;
        if changed == 1 {
            return Ok(RequestHistoryInsertOutcome::Inserted);
        }
        let existing: Option<String> = conn
            .query_row(
                "SELECT id FROM request_history WHERE attempt_id = ?1",
                params![pending.attempt_id],
                |row| row.get(0),
            )
            .optional()?;
        match existing {
            Some(_) => Ok(RequestHistoryInsertOutcome::Existing),
            None => Err(DbError(
                "调试历史占位失败：attemptId 冲突但未找到已有记录".into(),
            )),
        }
    })
}

#[derive(Debug, Clone, Default)]
pub struct RequestHistoryFinish {
    pub finished_at: i64,
    pub method: String,
    pub url: String,
    pub status: Option<i64>,
    pub duration_ms: Option<i64>,
    pub sent: bool,
    pub matched: Option<bool>,
    pub skipped: bool,
    pub outcome: String,
    pub error: Option<String>,
    pub draft_json: String,
    pub variable_snapshot_json: String,
    pub resolved_json: String,
    pub summary_json: String,
    pub steps_json: String,
    pub response_body: Option<String>,
    pub response_headers_json: Option<String>,
    pub request_headers_json: Option<String>,
    pub request_body: Option<String>,
    pub truncated: bool,
    pub body_bytes: i64,
    pub steps_bytes: i64,
}

/// 完成留档：一次 UPDATE 写入结果与快照。失败时调用方不得回滚已发请求或自动重发。
pub fn finish_request_history(
    id: &str,
    finish: &RequestHistoryFinish,
) -> Result<bool, DbError> {
    with_db(|conn, _| {
        let changed = conn.execute(
            "UPDATE request_history SET
               finished_at = ?2, method = ?3, url = ?4, status = ?5, duration_ms = ?6,
               sent = ?7, matched = ?8, skipped = ?9, outcome = ?10, error = ?11,
               draft_json = ?12, variable_snapshot_json = ?13, resolved_json = ?14,
               summary_json = ?15, steps_json = ?16, response_body = ?17,
               response_headers_json = ?18, request_headers_json = ?19, request_body = ?20,
               truncated = ?21, body_bytes = ?22, steps_bytes = ?23
             WHERE id = ?1",
            params![
                id,
                finish.finished_at,
                finish.method,
                finish.url,
                finish.status,
                finish.duration_ms,
                if finish.sent { 1 } else { 0 },
                finish.matched.map(|value| if value { 1 } else { 0 }),
                if finish.skipped { 1 } else { 0 },
                finish.outcome,
                finish.error,
                finish.draft_json,
                finish.variable_snapshot_json,
                finish.resolved_json,
                finish.summary_json,
                finish.steps_json,
                finish.response_body,
                finish.response_headers_json,
                finish.request_headers_json,
                finish.request_body,
                if finish.truncated { 1 } else { 0 },
                finish.body_bytes,
                finish.steps_bytes,
            ],
        )?;
        Ok(changed > 0)
    })
}

/// 只改置顶元数据；不触碰快照与结果字段。重复置顶保留原置顶时间（排序稳定）。
pub fn set_request_history_pinned(
    id: &str,
    pinned: bool,
    now: i64,
) -> Result<Option<RequestHistorySummaryRow>, DbError> {
    with_db(|conn, _| {
        let changed = conn.execute(
            "UPDATE request_history
                SET pinned_at = CASE WHEN ?2 = 1 THEN COALESCE(pinned_at, ?3) ELSE NULL END
              WHERE id = ?1",
            params![id, if pinned { 1 } else { 0 }, now],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        fetch_history_summary(conn, id)
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryDeleteOutcome {
    Deleted,
    NotFound,
    PinnedConfirmRequired,
    /// 该历史仍在发送中（`finished_at IS NULL`）：不允许删除，避免 attempt 占位丢失后重复发送。
    Pending,
}

/// 删除单条：置顶记录需要显式 `confirm_pinned=true`；未完成（pending）记录不可删除。
/// 只动 `request_history`。
pub fn delete_request_history(
    id: &str,
    confirm_pinned: bool,
) -> Result<HistoryDeleteOutcome, DbError> {
    with_db(|conn, _| {
        let row: Option<(Option<i64>, Option<i64>)> = conn
            .query_row(
                "SELECT pinned_at, finished_at FROM request_history WHERE id = ?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((pinned_at, finished_at)) = row else {
            return Ok(HistoryDeleteOutcome::NotFound);
        };
        if finished_at.is_none() {
            return Ok(HistoryDeleteOutcome::Pending);
        }
        if pinned_at.is_some() && !confirm_pinned {
            return Ok(HistoryDeleteOutcome::PinnedConfirmRequired);
        }
        conn.execute("DELETE FROM request_history WHERE id = ?1", params![id])?;
        Ok(HistoryDeleteOutcome::Deleted)
    })
}

/// 清理范围（已经由 API 解析成统一口径）：`before=None` 表示不限时间（all）。
#[derive(Debug, Clone, Default)]
pub struct RequestHistoryCleanupScope {
    pub before: Option<i64>,
    pub source: Option<String>,
    pub task_id: Option<String>,
    pub saved_request_id: Option<String>,
    pub include_pinned: bool,
}

#[derive(Debug, Clone, Default)]
pub struct RequestHistoryCleanupPreview {
    pub count: i64,
    pub bytes: i64,
    pub pinned_excluded: i64,
    pub oldest_created_at: Option<i64>,
    pub newest_created_at: Option<i64>,
}

#[derive(Debug, Clone, Default)]
pub struct RequestHistoryCleanupResult {
    pub deleted: i64,
    pub bytes: i64,
    pub pinned_excluded: i64,
}

/// 一条历史各文本大字段的字节数估算（与清理预览/实际清理共用同一口径）。
const HISTORY_ROW_BYTES_SQL: &str = "(COALESCE(LENGTH(CAST(draft_json AS BLOB)), 0)
  + COALESCE(LENGTH(CAST(variable_snapshot_json AS BLOB)), 0)
  + COALESCE(LENGTH(CAST(resolved_json AS BLOB)), 0)
  + COALESCE(LENGTH(CAST(summary_json AS BLOB)), 0)
  + COALESCE(LENGTH(CAST(steps_json AS BLOB)), 0)
  + COALESCE(LENGTH(CAST(response_body AS BLOB)), 0)
  + COALESCE(LENGTH(CAST(response_headers_json AS BLOB)), 0)
  + COALESCE(LENGTH(CAST(request_headers_json AS BLOB)), 0)
  + COALESCE(LENGTH(CAST(request_body AS BLOB)), 0))";

/// 生成清理的 WHERE 子句与参数；`delete_filter=true` 时按 `include_pinned` 追加置顶过滤。
/// 未完成（`finished_at IS NULL`）的 pending 记录一律不进入清理范围（预览/置顶排除/删除同口径）：
/// 删除占位会让同一 attemptId 在收尾时无处可写，甚至被重试再次发送。
fn history_cleanup_where(
    scope: &RequestHistoryCleanupScope,
    delete_filter: bool,
) -> (String, Vec<rusqlite::types::Value>) {
    let mut clauses: Vec<String> = vec!["finished_at IS NOT NULL".to_string()];
    let mut values: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(before) = scope.before {
        clauses.push("created_at < ?".to_string());
        values.push(before.into());
    }
    if let Some(source) = scope.source.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
        clauses.push("source = ?".to_string());
        values.push(source.to_string().into());
    }
    if let Some(task_id) = scope.task_id.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
        clauses.push("task_id = ?".to_string());
        values.push(task_id.to_string().into());
    }
    if let Some(saved_id) = scope
        .saved_request_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        clauses.push("saved_request_id = ?".to_string());
        values.push(saved_id.to_string().into());
    }
    if delete_filter && !scope.include_pinned {
        clauses.push("pinned_at IS NULL".to_string());
    }
    (clauses.join(" AND "), values)
}

pub fn preview_request_history_cleanup(
    scope: &RequestHistoryCleanupScope,
) -> Result<RequestHistoryCleanupPreview, DbError> {
    with_db(|conn, _| {
        let (scope_sql, values) = history_cleanup_where(scope, false);
        let pinned_excluded: i64 = if scope.include_pinned {
            0
        } else {
            conn.query_row(
                &format!(
                    "SELECT COUNT(*) FROM request_history WHERE {scope_sql} AND pinned_at IS NOT NULL"
                ),
                rusqlite::params_from_iter(values.iter()),
                |row| row.get(0),
            )?
        };
        let (delete_sql, delete_values) = history_cleanup_where(scope, true);
        let (count, bytes, oldest, newest): (i64, i64, Option<i64>, Option<i64>) = conn.query_row(
            &format!(
                "SELECT COUNT(*), COALESCE(SUM({HISTORY_ROW_BYTES_SQL}), 0), MIN(created_at), MAX(created_at)
                   FROM request_history WHERE {delete_sql}"
            ),
            rusqlite::params_from_iter(delete_values.iter()),
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        Ok(RequestHistoryCleanupPreview {
            count,
            bytes,
            pinned_excluded,
            oldest_created_at: if count > 0 { oldest } else { None },
            newest_created_at: if count > 0 { newest } else { None },
        })
    })
}

/// 事务清理 `request_history`；绝不触碰 `logs` / `test_runs` / 接口库 / 环境。
pub fn cleanup_request_history(
    scope: &RequestHistoryCleanupScope,
) -> Result<RequestHistoryCleanupResult, DbError> {
    with_db(|conn, _| {
        let tx = conn.transaction()?;
        let (scope_sql, values) = history_cleanup_where(scope, false);
        let pinned_excluded: i64 = if scope.include_pinned {
            0
        } else {
            tx.query_row(
                &format!(
                    "SELECT COUNT(*) FROM request_history WHERE {scope_sql} AND pinned_at IS NOT NULL"
                ),
                rusqlite::params_from_iter(values.iter()),
                |row| row.get(0),
            )?
        };
        let (delete_sql, delete_values) = history_cleanup_where(scope, true);
        let (deleted, bytes): (i64, i64) = tx.query_row(
            &format!(
                "SELECT COUNT(*), COALESCE(SUM({HISTORY_ROW_BYTES_SQL}), 0)
                   FROM request_history WHERE {delete_sql}"
            ),
            rusqlite::params_from_iter(delete_values.iter()),
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        tx.execute(
            &format!("DELETE FROM request_history WHERE {delete_sql}"),
            rusqlite::params_from_iter(delete_values.iter()),
        )?;
        tx.commit()?;
        Ok(RequestHistoryCleanupResult {
            deleted,
            bytes,
            pinned_excluded,
        })
    })
}

// ---------------------------------------------------------------------------
// 任务更新：带 `expected_updated_at` 版本校验（旧 `update_task_config` 不变）
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum TaskUpdateOutcome {
    Updated(TaskRow),
    NotFound,
    VersionConflict(TaskRow),
}

fn get_task_in(conn: &Connection, id: &str) -> Result<Option<TaskRow>, DbError> {
    let mut statement = conn.prepare("SELECT * FROM tasks WHERE id = ?1")?;
    let mut rows = statement.query_map(params![id], map_task)?;
    Ok(rows.next().transpose()?)
}

/// 在同一数据库锁内校验 `updated_at` 再更新，避免「比较后被并发修改」。
/// `expected_updated_at=None` 时与旧 `update_task_config` 等价。
pub fn update_task_config_checked(
    id: &str,
    input: &NewTaskInput,
    now: i64,
    expected_updated_at: Option<i64>,
) -> Result<TaskUpdateOutcome, DbError> {
    with_db(|conn, _| {
        let current_updated_at: Option<i64> = conn
            .query_row(
                "SELECT updated_at FROM tasks WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(current_updated_at) = current_updated_at else {
            return Ok(TaskUpdateOutcome::NotFound);
        };
        if let Some(expected) = expected_updated_at {
            if expected != current_updated_at {
                let current = get_task_in(conn, id)?
                    .ok_or_else(|| DbError("任务在读取期间消失".into()))?;
                return Ok(TaskUpdateOutcome::VersionConflict(current));
            }
        }
        update_task_row(conn, id, input, now)?;
        let task = get_task_in(conn, id)?
            .ok_or_else(|| DbError("任务在更新期间消失".into()))?;
        Ok(TaskUpdateOutcome::Updated(task))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::hooks::{AuthAction, Authorization};

    #[test]
    fn reconcile_releases_the_database_lock_between_batches() {
        use std::sync::mpsc;
        use std::time::Duration;

        let path =
            std::env::temp_dir().join(format!("jitter-reconcile-lock-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        init_db(Some(&path.to_string_lossy())).expect("init");
        with_connection(|conn| {
            conn.execute(
                "INSERT INTO tasks (id, name, request_url, window_start, window_end, created_at, updated_at)
                 VALUES ('lock-task', 'lock task', 'https://example.com', '10:10', '10:20', 1, 1)",
                [],
            )?;
            for id in 1..=3 {
                conn.execute(
                    "INSERT INTO logs (task_id, executed_at, request_url, request_method, response_status, kind)
                     VALUES ('lock-task', ?1, 'https://example.com', 'GET', 200, 'task')",
                    params![id],
                )?;
            }
            Ok(())
        })
        .expect("seed logs");
        content_backfill_once().expect("backfill");

        let (ready_tx, ready_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        *RECONCILE_BATCH_READY.lock().expect("ready lock") = Some(ready_tx);
        *RECONCILE_BATCH_RELEASE.lock().expect("release lock") = Some(release_rx);
        let reconcile = std::thread::spawn(|| content_reconcile(Some(1)).expect("reconcile"));

        if ready_rx.recv_timeout(Duration::from_secs(2)).is_err() {
            let _ = release_tx.send(());
            let _ = reconcile.join();
            panic!("对账未到达批次边界");
        }

        let (read_tx, read_rx) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            let _ = get_schema_version();
            let _ = read_tx.send(());
        });
        let read_during_batch_gap = read_rx.recv_timeout(Duration::from_millis(500)).is_ok();
        release_tx.send(()).expect("release reconcile");
        reader.join().expect("reader");
        let report = reconcile.join().expect("reconcile thread");

        assert!(
            read_during_batch_gap,
            "对账批次之间必须释放全局数据库锁，不能阻塞普通读写"
        );
        assert_eq!(report.total, 3);
        assert!(report.ready);
        close_db();
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn failed_auto_vacuum_migration_leaves_the_legacy_database_readable() {
        let path =
            std::env::temp_dir().join(format!("jitter-auto-vacuum-failure-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut conn = Connection::open(&path).expect("create legacy database");
        conn.execute_batch(
            "CREATE TABLE legacy_marker (value TEXT NOT NULL);
             INSERT INTO legacy_marker VALUES ('still readable');
             PRAGMA auto_vacuum = NONE;",
        )
        .expect("seed legacy database");
        conn.authorizer(Some(|context: rusqlite::hooks::AuthContext<'_>| {
            if matches!(context.action, AuthAction::Attach { .. }) {
                Authorization::Deny
            } else {
                Authorization::Allow
            }
        }));

        let result = enable_incremental_auto_vacuum(&mut conn);

        assert!(result.is_err(), "VACUUM 被拒绝时必须返回迁移失败");
        let mode: i64 = conn
            .query_row("PRAGMA auto_vacuum", [], |row| row.get(0))
            .expect("read mode");
        assert_ne!(mode, 2, "失败的 VACUUM 不能伪报迁移成功");
        let marker: String = conn
            .query_row("SELECT value FROM legacy_marker", [], |row| row.get(0))
            .expect("read legacy marker");
        assert_eq!(marker, "still readable");
        drop(conn);
        let _ = std::fs::remove_file(&path);
    }
}
