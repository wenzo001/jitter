//! 阶段 9：日志正文分块去重 + 历史日志迁移。
//!
//! 覆盖四件事：
//! 1. 旧库升级后详情逐字不变（旧版仍可读）；
//! 2. 重复内容只存一份（内容组合去重 + 大正文分块共享）；
//! 3. 历史日志可重入地迁到新结构，并把旧正文副本从库里清掉；
//! 4. 新记录改用新模式写入，读取与性能不退化。
//!
//! 数据库是进程级单例，涉及它的测试必须串行。

use std::fs;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use jitter_core::db::*;
use rusqlite::params;

static SEQ: AtomicU32 = AtomicU32::new(0);
static DB_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn temp_dir() -> String {
    let dir = std::env::temp_dir().join(format!(
        "jitter-cs-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir.to_string_lossy().to_string()
}

fn cleanup(path: &str) {
    let _ = fs::remove_file(path);
    let _ = fs::remove_file(format!("{path}-wal"));
    let _ = fs::remove_file(format!("{path}-shm"));
    let _ = fs::remove_dir(std::path::Path::new(path).parent().unwrap());
}

fn task_input(name: &str) -> NewTaskInput {
    NewTaskInput {
        name: name.to_string(),
        request: RequestParts {
            url: format!("https://example.com/{name}"),
            method: "POST".to_string(),
            headers: Some("{\"X-Test\":\"1\"}".to_string()),
            body: Some("{\"a\":1}".to_string()),
            options: Some("{}".to_string()),
        },
        window_start: "10:10".to_string(),
        window_end: "10:20".to_string(),
        ..Default::default()
    }
}

fn log_input(task_id: &str, executed_at: i64, body: &str) -> NewLogInput {
    NewLogInput {
        task_id: task_id.into(),
        executed_at,
        request_url: Some("https://example.com/req".into()),
        request_method: Some("GET".into()),
        request_headers: Some("{\"X-Test\":\"1\"}".into()),
        request_body: Some(format!("req-{task_id}")),
        response_status: Some(200),
        response_headers: Some("{\"content-type\":\"text/plain\"}".into()),
        response_body: Some(body.into()),
        duration_ms: Some(42),
        matched: Some(1),
        ..Default::default()
    }
}

fn content_of(body: &str) -> LogContent {
    LogContent {
        request_url: Some("https://example.com/req".into()),
        request_method: Some("GET".into()),
        request_headers: Some("{\"X-Test\":\"1\"}".into()),
        // 与 log_input("t1", ..) 的 request_body 保持一致：内容寻址写入的
        // 必须就是实际存储的字节（对账要求新旧逐字相等）。
        request_body: Some("req-t1".into()),
        response_headers: Some("{\"content-type\":\"text/plain\"}".into()),
        response_body: Some(body.into()),
        ..Default::default()
    }
}

fn table_names(path: &str) -> Vec<String> {
    let conn = rusqlite::Connection::open(path).expect("open inspect");
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
        .expect("select tables");
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .expect("query tables");
    rows.filter_map(|r| r.ok()).collect()
}

fn row_count(table: &str) -> i64 {
    with_connection(|conn| {
        let count: i64 =
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?;
        Ok(count)
    })
    .expect("count table")
}

/// 某条日志引用的响应正文哈希（现在住在 content_sets 里）。
fn response_body_hash_of(log_id: i64) -> String {
    with_connection(|conn| {
        let hash: String = conn.query_row(
            "SELECT cs.response_body_hash
               FROM logs l JOIN content_sets cs ON cs.id = l.content_set_id
              WHERE l.id = ?1",
            params![log_id],
            |row| row.get(0),
        )?;
        Ok(hash)
    })
    .expect("response body hash")
}

/// 手写一个升级前的 v1 旧库（logs 表是升级前的列集）。
fn seed_legacy(path: &str, rows: &[LegacyLogSeed]) {
    let conn = rusqlite::Connection::open(path).expect("open legacy");
    conn.execute_batch(
        r#"
        CREATE TABLE tasks (
          id TEXT PRIMARY KEY, name TEXT NOT NULL, curl_command TEXT,
          request_url TEXT NOT NULL, request_method TEXT NOT NULL DEFAULT 'GET',
          request_headers TEXT, request_body TEXT, window_start TEXT NOT NULL,
          window_end TEXT NOT NULL, daily_jitter_minutes INTEGER NOT NULL DEFAULT 0,
          schedule_kind TEXT, interval_seconds INTEGER,
          interval_jitter_seconds INTEGER NOT NULL DEFAULT 0,
          interval_start_at INTEGER, status TEXT NOT NULL DEFAULT 'active',
          next_run_at INTEGER, paused_until INTEGER, created_at INTEGER NOT NULL,
          updated_at INTEGER NOT NULL, notify_enabled INTEGER NOT NULL DEFAULT 0,
          notify_curl_command TEXT,
          notify_url TEXT, notify_method TEXT, notify_headers TEXT, notify_body TEXT,
          expect_status INTEGER, expect_body TEXT, expect_expr TEXT
        );
        CREATE TABLE logs (
          id INTEGER PRIMARY KEY AUTOINCREMENT, task_id TEXT NOT NULL REFERENCES tasks(id),
          executed_at INTEGER NOT NULL, request_url TEXT, request_method TEXT,
          request_headers TEXT, request_body TEXT, response_status INTEGER,
          response_headers TEXT, response_body TEXT, duration_ms INTEGER,
          error TEXT, aborted INTEGER DEFAULT 0, kind TEXT NOT NULL DEFAULT 'task',
          parent_log_id INTEGER, matched INTEGER
        );
        CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
        "#,
    )
    .expect("create legacy schema");
    conn.execute(
        "INSERT INTO tasks (id, name, request_url, request_method, request_headers, request_body,
                           window_start, window_end, created_at, updated_at)
         VALUES ('t1', '旧任务', 'https://example.com/req', 'POST', '{\"X-Test\":\"1\"}', '{\"a\":1}',
                 '10:10', '10:20', 1000, 1000)",
        [],
    )
    .expect("seed task");
    for seed in rows {
        conn.execute(
            "INSERT INTO logs (task_id, executed_at, request_url, request_method, request_headers,
                               request_body, response_status, response_headers, response_body,
                               duration_ms, error, kind, matched)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
            params![
                "t1",
                seed.executed_at,
                seed.request_url
                    .as_deref()
                    .or(Some("https://example.com/req")),
                seed.request_method.as_deref().or(Some("GET")),
                seed.request_headers
                    .as_deref()
                    .or(Some("{\"X-Test\":\"1\"}")),
                seed.request_body,
                seed.response_status,
                seed.response_headers,
                seed.response_body,
                42i64,
                seed.error,
                seed.kind.as_deref().unwrap_or("task"),
                seed.matched,
            ],
        )
        .expect("seed log");
    }
    drop(conn);
}

#[derive(Default)]
struct LegacyLogSeed {
    executed_at: i64,
    request_body: Option<String>,
    response_status: Option<i64>,
    response_headers: Option<String>,
    response_body: Option<String>,
    error: Option<String>,
    kind: Option<String>,
    matched: Option<i64>,
    request_url: Option<String>,
    request_method: Option<String>,
    request_headers: Option<String>,
}

// ---------------------------------------------------------------------------
// 1. 旧库升级：版本不变、旧版可读、旧详情逐字不变
// ---------------------------------------------------------------------------

#[test]
fn legacy_database_upgrades_without_losing_detail_and_stays_readable() {
    let dir = temp_dir();
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}/legacy.db");
    seed_legacy(
        &path,
        &[
            LegacyLogSeed {
                executed_at: 1100,
                request_body: Some("{\"a\":1}".into()),
                response_status: Some(200),
                response_headers: Some("{\"content-type\":\"text/plain\"}".into()),
                response_body: Some("响应\n中文😀".into()),
                error: None,
                kind: None,
                matched: Some(1),
                ..Default::default()
            },
            LegacyLogSeed {
                executed_at: 1200,
                request_body: None,
                response_status: None,
                response_headers: None,
                response_body: None,
                error: Some("连接失败".into()),
                kind: Some("skipped".into()),
                matched: Some(0),
                request_url: None,
                request_method: None,
                request_headers: None,
            },
        ],
    );

    // 升级前先用「旧版」语义把详情读出来（旧版就是直接读 logs 列）。
    let before: Vec<(
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    )> = {
        let conn = rusqlite::Connection::open(&path).expect("open before");
        let mut stmt = conn
            .prepare("SELECT request_url, request_body, response_headers, response_body FROM logs ORDER BY executed_at DESC, id DESC")
            .expect("prepare before");
        stmt.query_map([], |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        })
        .expect("query before")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("rows before")
    };

    init_db(Some(&path)).expect("upgrade legacy database");
    assert_eq!(get_schema_version().expect("version"), SCHEMA_VERSION);
    assert_eq!(
        SCHEMA_VERSION, 1,
        "本轮必须保持 SCHEMA_VERSION=1，旧版才能打开"
    );

    // 加法迁移：新表、新列出现，旧列一个不少。
    let names = table_names(&path);
    for table in [
        "request_versions",
        "body_blobs",
        "content_chunks",
        "blob_chunks",
        "content_blobs",
        "content_sets",
        "startup_task_runs",
    ] {
        assert!(names.iter().any(|n| n == table), "缺少新表 {table}");
    }
    assert!(claim_startup_task("legacy-boot", "t1").expect("startup claim"));
    assert!(!claim_startup_task("legacy-boot", "t1").expect("duplicate claim"));
    with_connection(|conn| {
        for column in [
            "request_version_id",
            "request_body_hash",
            "request_body_present",
            "response_headers_hash",
            "response_headers_present",
            "response_body_hash",
            "response_body_present",
            "content_state",
            "content_error",
            "content_set_id",
            "compacted",
        ] {
            let found: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('logs') WHERE name = ?1)",
                params![column],
                |row| row.get(0),
            )?;
            assert!(found, "logs 缺加法列 {column}");
        }
        for column in [
            "request_url",
            "request_headers",
            "request_body",
            "response_headers",
            "response_body",
        ] {
            let found: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('logs') WHERE name = ?1)",
                params![column],
                |row| row.get(0),
            )?;
            assert!(found, "旧正文列 {column} 必须保留");
        }
        Ok(())
    })
    .expect("inspect columns");

    // 未显式开启前不得偷偷改变写入语义。
    let status = content_storage_status().expect("status");
    assert!(!status.dual_write_enabled);
    assert!(!status.reads_ready);
    assert_eq!(status.pending, 2);

    // 迁移未完成时 get_log 必须回退旧列，详情逐字不变。
    let logs = list_logs("t1", 100, None).expect("list logs");
    assert_eq!(logs.len(), 2);
    let mut after = Vec::new();
    for row in &logs {
        let detail = get_log(row.id).expect("detail").expect("exists");
        after.push((
            detail.request_url.clone(),
            detail.request_body.clone(),
            detail.response_headers.clone(),
            detail.response_body.clone(),
        ));
    }
    assert_eq!(before, after, "升级后旧日志详情必须逐字不变");

    // 旧版可读性：新库文件仍带旧列，直接用旧 SELECT 列表也能读。
    {
        let conn = rusqlite::Connection::open(&path).expect("reopen with old query");
        let value: Option<String> = conn
            .query_row(
                "SELECT response_body FROM logs ORDER BY id LIMIT 1",
                [],
                |row| row.get(0),
            )
            .expect("legacy select");
        assert_eq!(value, Some("响应\n中文😀".into()));
    }

    // 迁移幂等：重复打开不再产生任何新行。
    close_db();
    init_db(Some(&path)).expect("reopen upgraded database");
    assert_eq!(row_count("request_versions"), 0);
    assert_eq!(row_count("body_blobs"), 0);
    assert_eq!(row_count("content_sets"), 0);
    assert_eq!(get_schema_version().expect("version"), SCHEMA_VERSION);

    cleanup(&path);
    close_db();
}

// ---------------------------------------------------------------------------
// 2. 双写事务：版本 / 正文 / 内容组合都去重，失败整体回滚
// ---------------------------------------------------------------------------

#[test]
fn dual_write_dedupes_versions_blobs_and_content_sets() {
    let dir = temp_dir();
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}/app.db");
    init_db(Some(&path)).expect("init");
    content_dual_write_enable(true).expect("enable dual write");
    assert!(content_storage_status().expect("status").dual_write_enabled);

    create_task(&task_input("dedupe"), "t1", 1000).expect("create");
    let body_a = "same-body".to_string();
    let body_b = "same-body".to_string(); // 同内容不同 String，验证按内容去重
    let ids = [
        insert_log_with_content(&log_input("t1", 100, &body_a), &content_of(&body_a))
            .expect("log 1"),
        insert_log_with_content(&log_input("t1", 200, &body_b), &content_of(&body_b))
            .expect("log 2"),
        insert_log_with_content(&log_input("t1", 300, "other"), &content_of("other"))
            .expect("log 3"),
    ];
    // 相同请求 + 相同请求体：只有一个版本。正文按内容去重：
    // request_body("req-t1") + response_headers + "same-body" + "other" = 4 份内联正文。
    assert_eq!(row_count("request_versions"), 1);
    assert_eq!(row_count("body_blobs"), 4);
    // 内容组合（请求体 + 响应头 + 响应体）相同的日志共享一行引用。
    assert_eq!(row_count("content_sets"), 2, "两次相同执行只占一个内容组合");
    let version_ids: Vec<i64> = with_connection(|conn| {
        let ids = ids.clone();
        let mut stmt =
            conn.prepare("SELECT request_version_id FROM logs WHERE id IN (?1,?2,?3)")?;
        let rows = stmt.query_map(params![ids[0], ids[1], ids[2]], |row| row.get::<_, i64>(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })
    .expect("version ids");
    assert!(version_ids.iter().all(|v| *v == version_ids[0]));
    assert!(version_ids[0] > 0);

    // 详情按内容寻址读回（即使读切换未开启，也验证引用正确），逐字一致。
    let detail =
        resolve_log_content(&get_log(ids[0]).expect("detail").expect("exists")).expect("resolve");
    assert_eq!(
        detail.request_url.as_deref(),
        Some("https://example.com/req")
    );
    assert_eq!(detail.request_body.as_deref(), Some("req-t1"));
    assert_eq!(
        detail.response_headers.as_deref(),
        Some("{\"content-type\":\"text/plain\"}")
    );
    assert_eq!(detail.response_body.as_deref(), Some("same-body"));

    // 失败整体回滚：外键违反（任务不存在）时不得留下版本/正文/组合。
    let err = insert_log_with_content(&log_input("ghost", 400, "x"), &content_of("brand-new-body"));
    assert!(err.is_err(), "外键违反必须报错");
    assert_eq!(row_count("request_versions"), 1, "回滚后不应新增版本");
    assert_eq!(row_count("body_blobs"), 4, "回滚后不应新增正文");
    assert_eq!(row_count("content_sets"), 2, "回滚后不应新增内容组合");

    // 正文不可变：同哈希不同字节必须报错回滚。
    with_connection(|conn| {
        conn.execute(
            "INSERT INTO body_blobs (hash, byte_len, encoding, data) VALUES (?1, 1, 'utf8', ?2)",
            params![content_blob_hash(b"imm").as_str(), vec![b'Z' as u8]],
        )?;
        Ok(())
    })
    .expect("seed conflicting blob");
    let err = insert_log_with_content(&log_input("t1", 500, "imm"), &content_of("imm"));
    assert!(err.is_err(), "正文冲突不得静默覆盖");
    assert_eq!(row_count("body_blobs"), 5, "冲突时旧正文字节原样保留");

    cleanup(&path);
    close_db();
}

// ---------------------------------------------------------------------------
// 3. 可重入分批回填 + 计数/哈希对账 + 失败阻止读切换
// ---------------------------------------------------------------------------

#[test]
fn backfill_is_reentrant_and_reconciliation_gates_read_switch() {
    let dir = temp_dir();
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}/legacy.db");
    let bodies = [
        "alpha".to_string(),
        "中文\n正文😀".to_string(),
        "alpha".to_string(), // 同内容，应共享正文
        "".to_string(),      // 空串必须区别于 NULL
        "delta".to_string(),
    ];
    seed_legacy(
        &path,
        &bodies
            .iter()
            .enumerate()
            .map(|(i, body)| LegacyLogSeed {
                executed_at: 1000 + i as i64 * 100,
                request_body: Some("{\"a\":1}".into()),
                response_status: Some(200),
                response_headers: Some("{\"content-type\":\"text/plain\"}".into()),
                response_body: Some(body.clone()),
                error: None,
                kind: None,
                matched: Some(1),
                ..Default::default()
            })
            .collect::<Vec<_>>(),
    );
    init_db(Some(&path)).expect("upgrade");

    // 迁移前先记录旧列详情（对账后必须逐字相等）。
    let legacy_details: Vec<LogRow> = list_logs("t1", 100, None).expect("list");
    let mut legacy_full = Vec::new();
    for row in &legacy_details {
        legacy_full.push(get_log(row.id).expect("detail").expect("exists"));
    }

    let status = content_storage_status().expect("status");
    assert_eq!(status.pending, 5);
    assert!(!status.reads_ready);
    // 未就绪时读切换无效。
    content_reads_enable(true).expect("try enable");
    assert!(!content_storage_status().expect("status").reads_active);

    // 第一批 2 行 —— 模拟「中断」：直接关连接（不 reconcile）。
    let batch = content_backfill_batch(Some(2)).expect("batch 1");
    assert_eq!(batch.processed, 2);
    assert_eq!(batch.failed, 0);
    close_db();
    init_db(Some(&path)).expect("reopen after interrupt");
    let status = content_storage_status().expect("status");
    assert_eq!(status.backfilled, 2, "游标与状态必须持久化");

    // 中断后继续：反复跑同一批次上限，直至 pending 为 0（重复回填不新增身份）。
    for _ in 0..10 {
        let batch = content_backfill_batch(Some(2)).expect("batch");
        if batch.processed == 0 {
            break;
        }
    }
    let status = content_storage_status().expect("status");
    assert_eq!(status.pending, 0);
    assert_eq!(status.failed, 0);
    // 去重：5 行旧日志 = 1 个版本 + (4 distinct 响应体 + 1 请求体 + 1 响应头) 份正文
    // + 4 个内容组合（空串与 NULL 响应体各算一种）。
    assert_eq!(row_count("request_versions"), 1);
    assert_eq!(row_count("body_blobs"), 6);
    assert_eq!(row_count("content_sets"), 4);
    // 可重入：再跑一次不新增任何身份行。
    let again = content_backfill_batch(Some(10)).expect("idempotent batch");
    assert_eq!(again.processed, 0);
    assert_eq!(row_count("request_versions"), 1);
    assert_eq!(row_count("body_blobs"), 6);
    assert_eq!(row_count("content_sets"), 4);

    // 全量对账（含哈希深校验）通过后才允许读切换。
    let report = content_reconcile(Some(1000)).expect("reconcile");
    assert_eq!(report.total, 5);
    assert_eq!(report.mismatches, 0);
    assert!(report.ready);
    content_reads_enable(true).expect("switch reads");
    assert!(content_storage_status().expect("status").reads_active);

    // 详情逐字不变（读切换已开启，走的是新结构）。
    for expected in &legacy_full {
        let detail = get_log(expected.id).expect("detail").expect("exists");
        assert_eq!(&detail, expected, "内容寻址读回必须逐字一致");
    }

    // 引用损坏（正文丢失）→ 深校验计为 mismatch → 阻止读切换。
    let victim = legacy_full[0].id;
    let hash = response_body_hash_of(victim);
    with_connection(|conn| {
        conn.execute("DELETE FROM body_blobs WHERE hash = ?1", params![hash])?;
        Ok(())
    })
    .expect("corrupt blob");
    let report = content_reconcile(Some(1000)).expect("reconcile corrupt");
    assert!(report.mismatches >= 1, "缺正文必须计为校验失败");
    assert!(!report.ready);
    assert!(
        !content_storage_status().expect("status").reads_ready,
        "计数失败必须阻止读切换"
    );
    // 未就绪时详情读取回退旧列，值仍然逐字正确。
    let detail = get_log(legacy_full[0].id).expect("detail").expect("exists");
    assert_eq!(&detail, &legacy_full[0]);

    cleanup(&path);
    close_db();
}

// ---------------------------------------------------------------------------
// 4. 对账失败计数：已迁移数 = 可解析数 + 不匹配数
// ---------------------------------------------------------------------------

#[test]
fn reconcile_counts_failures_and_blocks_read_switch() {
    let dir = temp_dir();
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}/legacy.db");
    seed_legacy(
        &path,
        &[
            LegacyLogSeed {
                executed_at: 1100,
                request_body: Some("rq".into()),
                response_status: Some(200),
                response_headers: Some("{}".into()),
                response_body: Some("good".into()),
                error: None,
                kind: None,
                matched: Some(1),
                ..Default::default()
            },
            LegacyLogSeed {
                executed_at: 1200,
                request_body: Some("rq".into()),
                response_status: Some(200),
                response_headers: Some("{}".into()),
                response_body: Some("broken".into()),
                error: None,
                kind: None,
                matched: Some(1),
                ..Default::default()
            },
        ],
    );
    init_db(Some(&path)).expect("upgrade");
    content_backfill_once().expect("backfill");

    // 把第二行引用的正文改成「哈希与内容不符」（模拟损坏的内容库）。
    with_connection(|conn| {
        conn.execute(
            "UPDATE body_blobs SET data = ?2, byte_len = 2, verified_at = NULL WHERE hash = ?1",
            params![
                content_blob_hash(b"broken").as_str(),
                vec![b'X' as u8, b'Y' as u8]
            ],
        )?;
        Ok(())
    })
    .expect("seed mismatch");

    let report = content_reconcile(Some(1000)).expect("reconcile");
    assert_eq!(report.total, 2);
    assert_eq!(report.mismatches, 1);
    assert_eq!(report.backfillable, 1);
    assert!(!report.ready);
    content_reads_enable(true).expect("try enable");
    assert!(
        !content_storage_status().expect("status").reads_active,
        "对账失败时禁止读切换"
    );
    // 失败行详情回退旧列，逐字不变。
    let broken = list_logs("t1", 100, None)
        .expect("list")
        .into_iter()
        .find(|row| row.executed_at == 1200)
        .expect("broken row");
    assert_eq!(
        get_log(broken.id)
            .expect("detail")
            .expect("exists")
            .response_body
            .as_deref(),
        Some("broken")
    );

    cleanup(&path);
    close_db();
}

// ---------------------------------------------------------------------------
// 5. 失败行重试：临时故障消除后必须能补上
// ---------------------------------------------------------------------------

#[test]
fn failed_backfill_rows_are_retried_after_the_transient_error_is_removed() {
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = temp_dir();
    let path = format!("{dir}/retry.db");
    seed_legacy(
        &path,
        &[
            LegacyLogSeed {
                executed_at: 1000,
                response_status: Some(200),
                response_body: Some("retry me".into()),
                ..Default::default()
            },
            LegacyLogSeed {
                executed_at: 2000,
                response_status: Some(200),
                response_body: Some("later row".into()),
                ..Default::default()
            },
        ],
    );
    init_db(Some(&path)).expect("upgrade");
    with_connection(|conn| {
        conn.execute_batch(
            "CREATE TRIGGER transient_backfill_failure BEFORE UPDATE OF content_state ON logs
             WHEN OLD.executed_at = 1000 AND NEW.content_state = 1
             BEGIN SELECT RAISE(ABORT, 'transient failure'); END;",
        )?;
        Ok(())
    })
    .expect("inject failure");
    let first = content_backfill_batch(Some(1)).expect("first row fails");
    assert_eq!((first.processed, first.failed), (0, 1));
    assert_eq!(first.remaining, 2, "失败行仍未迁移");
    let blocked = content_backfill_batch(Some(1)).expect("second row succeeds");
    assert_eq!((blocked.processed, blocked.failed), (1, 0));
    assert_eq!(blocked.remaining, 1);
    let failed_report = content_reconcile(Some(10)).expect("reconcile failed row");
    assert_eq!(failed_report.total, 2);
    assert_eq!(failed_report.backfillable, 1);
    assert_eq!(failed_report.mismatches, 0);
    assert_eq!(failed_report.failed, 1, "失败行必须单独计数");
    assert_eq!(failed_report.pending, 0, "失败行不算「没试过」");
    assert!(
        failed_report.ready,
        "失败行保留旧列原文，不阻塞新记录改用新模式"
    );
    with_connection(|conn| {
        conn.execute_batch("DROP TRIGGER transient_backfill_failure;")?;
        Ok(())
    })
    .expect("remove failure");
    let retry = content_backfill_batch(Some(1)).expect("failed row retries");
    assert_eq!((retry.processed, retry.failed), (1, 0));
    assert_eq!(retry.remaining, 0);
    assert!(content_reconcile(Some(10)).expect("reconcile").ready);
    assert_eq!(content_storage_status().expect("status").failed, 0);
    cleanup(&path);
    close_db();
}

#[test]
fn backfill_rescans_pending_rows_left_behind_the_cursor() {
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = temp_dir();
    let path = format!("{dir}/stuck-cursor.db");
    seed_legacy(
        &path,
        &[
            LegacyLogSeed {
                executed_at: 1000,
                response_status: Some(200),
                response_body: Some("left behind 1".into()),
                ..Default::default()
            },
            LegacyLogSeed {
                executed_at: 2000,
                response_status: Some(200),
                response_body: Some("left behind 2".into()),
                ..Default::default()
            },
            LegacyLogSeed {
                executed_at: 3000,
                response_status: Some(200),
                response_body: Some("left behind 3".into()),
                ..Default::default()
            },
        ],
    );
    init_db(Some(&path)).expect("upgrade");
    // 模拟生产库里的卡死状态：游标已经越过所有待迁移行，且旧行被标成 content_state=1。
    with_connection(|conn| {
        conn.execute(
            "UPDATE logs SET content_state = 1",
            [],
        )?;
        conn.execute(
            "INSERT INTO settings (key, value) VALUES ('contentStorageBackfillCursor', '999999')
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [],
        )?;
        Ok(())
    })
    .expect("inject stuck cursor");

    assert_eq!(content_storage_status().expect("status").pending, 3);
    let first = content_backfill_batch(Some(2)).expect("rescan batch 1");
    assert_eq!((first.processed, first.failed), (2, 0));
    assert_eq!(first.pending, 1);
    let second = content_backfill_batch(Some(2)).expect("rescan batch 2");
    assert_eq!((second.processed, second.failed), (1, 0));
    assert_eq!(second.pending, 0);
    let status = content_storage_status().expect("status");
    assert_eq!(status.pending, 0);
    assert_eq!(status.backfilled, 3);
    let again = content_backfill_batch(Some(10)).expect("idempotent");
    assert_eq!((again.processed, again.failed, again.pending), (0, 0, 0));

    cleanup(&path);
    close_db();
}

#[test]
fn reconciliation_rehashes_previously_verified_blobs() {
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = temp_dir();
    let path = format!("{dir}/verified-corruption.db");
    seed_legacy(
        &path,
        &[LegacyLogSeed {
            executed_at: 1000,
            response_status: Some(200),
            response_body: Some("original".into()),
            ..Default::default()
        }],
    );
    init_db(Some(&path)).expect("upgrade");
    content_backfill_once().expect("backfill");
    assert!(
        content_reconcile(Some(10))
            .expect("initial reconcile")
            .ready
    );
    with_connection(|conn| {
        conn.execute(
            "UPDATE body_blobs SET data = X'636F7272757074', byte_len = 7 WHERE hash = ?1",
            params![content_blob_hash(b"original")],
        )?;
        Ok(())
    })
    .expect("corrupt verified blob");
    assert!(!content_reconcile(Some(10)).expect("reconcile").ready);
    cleanup(&path);
    close_db();
}

// ---------------------------------------------------------------------------
// 6. 执行期双写（insert_log 路径）：详情走新结构与旧列一致
// ---------------------------------------------------------------------------

#[test]
fn dual_write_via_insert_log_produces_identical_details() {
    let dir = temp_dir();
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}/app.db");
    init_db(Some(&path)).expect("init");
    create_task(&task_input("dual"), "t1", 1000).expect("create");

    // 未开双写：旧行为完全不变（引用列为空）。
    insert_log(&log_input("t1", 1000, "plain")).expect("log");
    assert_eq!(row_count("request_versions"), 0);
    assert_eq!(row_count("body_blobs"), 0);

    content_dual_write_enable(true).expect("enable");
    let id = insert_log_with_content(
        &log_input("t1", 2000, "内容\n双写"),
        &content_of("内容\n双写"),
    )
    .expect("dual log");
    assert!(row_count("request_versions") >= 1);
    content_backfill_once().expect("backfill");
    let report = content_reconcile(Some(1000)).expect("reconcile");
    assert_eq!(report.mismatches, 0);
    assert!(report.ready, "双写行 + 旧行都要能对账通过: {report:?}");
    content_reads_enable(true).expect("switch");

    let detail = get_log(id).expect("detail").expect("exists");
    assert_eq!(detail.response_body.as_deref(), Some("内容\n双写"));
    assert_eq!(detail.request_body.as_deref(), Some("req-t1"));
    assert_eq!(
        detail.response_headers.as_deref(),
        Some("{\"content-type\":\"text/plain\"}")
    );
    // 旧行（未参与双写）详情同样逐字可用。
    let plain = list_logs("t1", 100, None)
        .expect("list")
        .into_iter()
        .find(|row| row.executed_at == 1000)
        .expect("plain row");
    let plain_detail = get_log(plain.id).expect("detail").expect("exists");
    assert_eq!(plain_detail.response_body.as_deref(), Some("plain"));

    cleanup(&path);
    close_db();
}

#[test]
fn read_switch_rechecks_pending_and_failed_rows() {
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = temp_dir();
    let path = format!("{dir}/read-switch-race.db");
    init_db(Some(&path)).expect("init");
    create_task(&task_input("switch"), "t1", 1000).expect("create");
    insert_log(&log_input("t1", 100, "first")).expect("first log");
    content_backfill_once().expect("backfill first");
    assert!(content_reconcile(Some(10)).expect("reconcile first").ready);

    content_dual_write_enable(false).expect("disable dual write");
    insert_log(&log_input("t1", 200, "late-legacy")).expect("late legacy log");
    content_reads_enable(true).expect("try read switch");

    let status = content_storage_status().expect("status");
    assert_eq!(status.pending, 1);
    assert!(!status.reads_active, "新出现的未回填行必须阻止读切换");

    cleanup(&path);
    close_db();
}

#[test]
fn active_detail_read_falls_back_when_a_body_is_missing() {
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = temp_dir();
    let path = format!("{dir}/active-fallback.db");
    init_db(Some(&path)).expect("init");
    create_task(&task_input("fallback"), "t1", 1000).expect("create");
    let id = insert_log(&log_input("t1", 100, "legacy-response")).expect("log");
    let expected = get_log(id).expect("detail").expect("exists");
    content_backfill_once().expect("backfill");
    assert!(content_reconcile(Some(10)).expect("reconcile").ready);
    content_reads_enable(true).expect("switch reads");
    assert!(content_storage_status().expect("status").reads_active);

    let hash = response_body_hash_of(id);
    with_connection(|conn| {
        conn.execute("DELETE FROM body_blobs WHERE hash = ?1", params![hash])?;
        Ok(())
    })
    .expect("remove response body");

    let actual = get_log(id).expect("fallback detail").expect("exists");
    assert_eq!(&actual, &expected, "新结构损坏时必须完整回退旧列");
    assert_eq!(
        resolve_log_content(&actual).expect("resolve fallback"),
        expected
    );

    cleanup(&path);
    close_db();
}

#[test]
fn failed_backfill_row_does_not_leave_partial_content() {
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = temp_dir();
    let path = format!("{dir}/backfill-rollback.db");
    init_db(Some(&path)).expect("init");
    create_task(&task_input("rollback"), "t1", 1000).expect("create");
    insert_log(&log_input("t1", 100, "fail-response")).expect("legacy log");
    with_connection(|conn| {
        conn.execute_batch(
            "CREATE TRIGGER fail_response_blob
             BEFORE INSERT ON body_blobs
             WHEN NEW.data = CAST('fail-response' AS BLOB)
             BEGIN SELECT RAISE(ABORT, 'injected blob failure'); END;",
        )?;
        Ok(())
    })
    .expect("install failure trigger");

    let batch = content_backfill_batch(Some(1)).expect("backfill batch");
    assert_eq!(batch.processed, 0);
    assert_eq!(batch.failed, 1);
    assert_eq!(row_count("request_versions"), 0, "失败行不得留下请求版本");
    assert_eq!(row_count("body_blobs"), 0, "失败行不得留下部分正文");
    assert_eq!(row_count("content_sets"), 0, "失败行不得留下内容组合");

    cleanup(&path);
    close_db();
}

#[test]
fn deleting_logs_collects_only_unreferenced_content() {
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = temp_dir();
    let path = format!("{dir}/gc.db");
    init_db(Some(&path)).expect("init");
    content_dual_write_enable(true).expect("enable dual write");
    create_task(&task_input("gc-a"), "t1", 1000).expect("create t1");
    create_task(&task_input("gc-b"), "t2", 1000).expect("create t2");

    let shared = LogContent {
        request_body: Some("req-shared".into()),
        response_body: Some("shared-response".into()),
        ..content_of("shared-response")
    };
    for (task_id, executed_at, response) in [
        ("t1", 100, "shared-response"),
        ("t1", 200, "only-t1"),
        ("t2", 300, "shared-response"),
    ] {
        let mut input = log_input(task_id, executed_at, response);
        input.request_body = Some("req-shared".into());
        let mut content = shared.clone();
        content.response_body = Some(response.into());
        insert_log_with_content(&input, &content).expect("insert log");
    }
    assert_eq!(row_count("request_versions"), 1);
    assert_eq!(row_count("body_blobs"), 4);
    assert_eq!(row_count("content_sets"), 2);

    delete_task("t1").expect("delete t1");
    assert_eq!(row_count("request_versions"), 1, "t2 仍共享请求版本");
    assert_eq!(row_count("body_blobs"), 3, "只回收 t1 独有的响应正文");
    assert_eq!(row_count("content_sets"), 1, "只回收 t1 独有的内容组合");

    let cleanup_result = cleanup_logs(None, None).expect("cleanup all");
    assert_eq!(cleanup_result.deleted, 1);
    assert_eq!(row_count("request_versions"), 0);
    assert_eq!(row_count("body_blobs"), 0);
    assert_eq!(row_count("content_sets"), 0);

    cleanup(&path);
    close_db();
}

/// GC 里的 `NOT IN` 遇到子查询里的 NULL 会让条件永远不成立：
/// 一条 `request_body_hash` 为 NULL 的请求版本会把所有正文卡住不回收。
#[test]
fn gc_is_not_blocked_by_a_null_reference_hash() {
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = temp_dir();
    let path = format!("{dir}/gc-null.db");
    init_db(Some(&path)).expect("init");
    content_dual_write_enable(true).expect("enable dual write");
    create_task(&task_input("gc-null"), "t1", 1000).expect("create");
    insert_log(&log_input("t1", 100, "body-to-collect")).expect("log");

    // 插一条 request_body_hash 为 NULL 的请求版本（历史上可能有这种行）。
    with_connection(|conn| {
        conn.execute(
            "INSERT INTO request_versions (hash, url, method, headers_json, request_body_hash, options_json)
             VALUES ('null-hash-version', 'https://example.com/x', 'GET', NULL, NULL, NULL)",
            [],
        )?;
        Ok(())
    })
    .expect("seed null version");

    delete_task("t1").expect("delete task");
    assert_eq!(
        row_count("body_blobs"),
        0,
        "可空列里的 NULL 不该让 GC 停下"
    );
    assert_eq!(row_count("request_versions"), 0);
    assert_eq!(row_count("content_sets"), 0);

    cleanup(&path);
    close_db();
}

// ---------------------------------------------------------------------------
// 7. 分块去重：大正文只差一点点时，共享绝大部分块
// ---------------------------------------------------------------------------
#[test]
fn large_similar_responses_share_chunks() {
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = temp_dir();
    let path = format!("{dir}/chunk.db");
    init_db(Some(&path)).expect("init");
    content_dual_write_enable(true).expect("enable dual write");
    create_task(&task_input("chunk"), "t1", 1000).expect("create");

    // 两份大正文：前缀与后缀完全一样，只有中间一小段不同。
    let filler_a = "A".repeat(40_000);
    let filler_b = "B".repeat(40_000);
    let body_a = format!("{filler_a}\n时间戳-1\n{filler_b}");
    let body_b = format!("{filler_a}\n时间戳-2\n{filler_b}");

    for (executed_at, body) in [(100, body_a.as_str()), (200, body_b.as_str())] {
        let mut content = content_of(body);
        content.response_body = Some(body.to_string());
        insert_log_with_content(&log_input("t1", executed_at, body), &content).expect("insert");
    }

    // 两份正文都进了分块存储（超过内联阈值）。
    assert_eq!(row_count("content_blobs"), 2);
    assert_eq!(row_count("body_blobs"), 2, "小正文仍内联：请求体 + 响应头");
    let chunk_rows = row_count("content_chunks");
    let sequence_rows = row_count("blob_chunks");
    assert!(sequence_rows > 0);
    assert!(
        chunk_rows < sequence_rows,
        "两份相似正文必须共享块（唯一块 {chunk_rows} < 块序列 {sequence_rows}）"
    );

    // 逐字读回。
    for (executed_at, expected) in [(100, body_a.as_str()), (200, body_b.as_str())] {
        let row = list_logs("t1", 100, None)
            .expect("list")
            .into_iter()
            .find(|row| row.executed_at == executed_at)
            .expect("row");
        let detail = get_log(row.id).expect("detail").expect("exists");
        assert_eq!(detail.response_body.as_deref(), Some(expected));
    }

    cleanup(&path);
    close_db();
}

// ---------------------------------------------------------------------------
// 8. 历史压缩：旧正文副本从日志行里清掉，详情仍逐字不变
// ---------------------------------------------------------------------------

#[test]
fn compaction_clears_legacy_columns_and_keeps_details_identical() {
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = temp_dir();
    let path = format!("{dir}/compact.db");
    seed_legacy(
        &path,
        &(0..5)
            .map(|i| LegacyLogSeed {
                executed_at: 1000 + i * 100,
                request_body: Some("{\"a\":1}".into()),
                response_status: Some(200),
                response_headers: Some("{\"content-type\":\"text/plain\"}".into()),
                response_body: Some(format!("body-{i}")),
                matched: Some(1),
                ..Default::default()
            })
            .collect::<Vec<_>>(),
    );
    init_db(Some(&path)).expect("upgrade");
    let before: Vec<LogRow> = list_logs("t1", 100, None)
        .expect("list")
        .iter()
        .map(|row| get_log(row.id).expect("detail").expect("exists"))
        .collect();

    content_backfill_once().expect("backfill");
    assert!(content_reconcile(Some(100)).expect("reconcile").ready);
    content_reads_enable(true).expect("switch reads");

    // 压缩前旧列还在。
    let legacy_bytes: i64 = with_connection(|conn| {
        Ok(conn.query_row(
            "SELECT SUM(COALESCE(LENGTH(request_headers), 0) + COALESCE(LENGTH(request_body), 0)
                          + COALESCE(LENGTH(response_headers), 0) + COALESCE(LENGTH(response_body), 0))
               FROM logs",
            [],
            |row| row.get(0),
        )?)
    })
    .expect("legacy bytes");
    assert!(legacy_bytes > 0);

    let batch = content_compact_batch(Some(10)).expect("compact");
    assert_eq!(batch.compacted, 5);
    assert_eq!(batch.remaining, 0);

    // 旧正文列已清空，重复内容不再留在日志行里。
    let legacy_bytes: i64 = with_connection(|conn| {
        Ok(conn.query_row(
            "SELECT SUM(COALESCE(LENGTH(request_headers), 0) + COALESCE(LENGTH(request_body), 0)
                          + COALESCE(LENGTH(response_headers), 0) + COALESCE(LENGTH(response_body), 0))
               FROM logs",
            [],
            |row| row.get(0),
        )?)
    })
    .expect("legacy bytes after");
    assert_eq!(legacy_bytes, 0, "旧正文列必须被清空");

    // 详情逐字不变（正文只存在于内容寻址结构里）。
    for expected in &before {
        let detail = get_log(expected.id).expect("detail").expect("exists");
        assert_eq!(&detail, expected, "压缩后详情必须逐字一致");
    }
    // 列表仍然能显示请求地址（来自请求版本表）。
    let summary = list_log_summaries("t1", 10, None, None, LogOutcome::All).expect("list");
    assert_eq!(summary.len(), 5);
    assert!(summary.iter().all(|row| row.request_url.is_some()));

    cleanup(&path);
    close_db();
}

#[test]
fn compaction_keeps_legacy_columns_when_content_cannot_be_verified() {
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = temp_dir();
    let path = format!("{dir}/compact-guard.db");
    seed_legacy(
        &path,
        &[LegacyLogSeed {
            executed_at: 1000,
            response_status: Some(200),
            response_body: Some("keep-me".into()),
            matched: Some(1),
            ..Default::default()
        }],
    );
    init_db(Some(&path)).expect("upgrade");
    content_backfill_once().expect("backfill");
    assert!(content_reconcile(Some(10)).expect("reconcile").ready);

    // 破坏正文：压缩前校验必须失败，旧列必须保留。
    let hash = response_body_hash_of(1);
    with_connection(|conn| {
        conn.execute(
            "UPDATE body_blobs SET data = X'00', byte_len = 1, verified_at = NULL WHERE hash = ?1",
            params![hash],
        )?;
        Ok(())
    })
    .expect("corrupt body");

    let batch = content_compact_batch(Some(10)).expect("compact");
    assert_eq!(batch.compacted, 0);
    assert_eq!(batch.skipped, 1);
    let legacy_body: Option<String> = with_connection(|conn| {
        Ok(conn.query_row(
            "SELECT response_body FROM logs WHERE id = 1",
            [],
            |row| row.get(0),
        )?)
    })
    .expect("legacy body");
    assert_eq!(
        legacy_body.as_deref(),
        Some("keep-me"),
        "校验不过时旧列原文必须保留"
    );

    cleanup(&path);
    close_db();
}

/// 压缩时正文整个读不出来（引用缺失）：同样保留旧列，并且不能被反复重试拖住。
#[test]
fn compaction_marks_unreadable_rows_as_failed_and_keeps_their_legacy_body() {
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = temp_dir();
    let path = format!("{dir}/compact-missing.db");
    seed_legacy(
        &path,
        &[LegacyLogSeed {
            executed_at: 1000,
            response_status: Some(200),
            response_body: Some("still-here".into()),
            matched: Some(1),
            ..Default::default()
        }],
    );
    init_db(Some(&path)).expect("upgrade");
    content_backfill_once().expect("backfill");
    assert!(content_reconcile(Some(10)).expect("reconcile").ready);

    // 直接删掉正文实体：新结构读不回来了。
    let hash = response_body_hash_of(1);
    with_connection(|conn| {
        conn.execute("DELETE FROM body_blobs WHERE hash = ?1", params![hash])?;
        Ok(())
    })
    .expect("remove body");

    let batch = content_compact_batch(Some(10)).expect("compact");
    assert_eq!(batch.compacted, 0, "读不出来的行不许压缩");
    assert_eq!(batch.skipped, 1);
    assert_eq!(batch.remaining, 0, "失败的行不该一直挂在待压缩队列里");

    let (state, legacy_body): (i64, Option<String>) = with_connection(|conn| {
        Ok(conn.query_row(
            "SELECT content_state, response_body FROM logs WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    })
    .expect("read row");
    assert_eq!(state, 2, "读不出来的行要标记为失败，避免无限重试");
    assert_eq!(
        legacy_body.as_deref(),
        Some("still-here"),
        "旧列原文必须保留"
    );

    cleanup(&path);
    close_db();
}

// ---------------------------------------------------------------------------
// 9. 新模式：新记录只写内容寻址，旧列不再重复存正文
// ---------------------------------------------------------------------------

#[test]
fn v2_mode_stops_writing_legacy_columns_and_keeps_list_and_detail() {
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = temp_dir();
    let path = format!("{dir}/v2.db");
    init_db(Some(&path)).expect("init");
    content_dual_write_enable(true).expect("enable dual write");
    create_task(&task_input("v2"), "t1", 1000).expect("create");
    insert_log(&log_input("t1", 100, "old-row")).expect("legacy row");
    content_backfill_once().expect("backfill");
    assert!(content_reconcile(Some(10)).expect("reconcile").ready);
    content_reads_enable(true).expect("switch reads");
    content_write_mode_set(ContentWriteMode::V2).expect("switch mode");
    assert_eq!(content_write_mode().expect("mode"), ContentWriteMode::V2);

    let id = insert_log(&log_input("t1", 200, "new-row")).expect("new row");
    let legacy: (Option<String>, Option<String>, Option<String>) = with_connection(|conn| {
        Ok(conn.query_row(
            "SELECT request_url, request_body, response_body FROM logs WHERE id = ?1",
            params![id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?)
    })
    .expect("legacy columns");
    assert!(
        legacy.0.is_none() && legacy.1.is_none() && legacy.2.is_none(),
        "新模式的日志行不得再存正文副本：{legacy:?}"
    );

    // 详情仍然完整。
    let detail = get_log(id).expect("detail").expect("exists");
    assert_eq!(detail.response_body.as_deref(), Some("new-row"));
    assert_eq!(detail.request_url.as_deref(), Some("https://example.com/req"));

    // 列表仍然能显示地址与状态。
    let summary = list_log_summaries("t1", 10, None, None, LogOutcome::All).expect("list");
    assert_eq!(summary.len(), 2);
    assert!(summary
        .iter()
        .all(|row| row.request_url.as_deref() == Some("https://example.com/req")));

    cleanup(&path);
    close_db();
}

#[test]
fn absent_sentinel_bytes_can_still_be_stored_as_real_body() {
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = temp_dir();
    let path = format!("{dir}/sentinel.db");
    init_db(Some(&path)).expect("init");
    content_dual_write_enable(true).expect("enable dual write");
    create_task(&task_input("sentinel"), "t1", 1000).expect("create");

    let special = std::str::from_utf8(jitter_core::content::ABSENT_SENTINEL).expect("utf8");
    let id = insert_log(&log_input("t1", 100, special)).expect("insert");
    let detail = get_log(id).expect("detail").expect("exists");
    assert_eq!(
        detail.response_body.as_deref(),
        Some(special),
        "恰好等于旧哨兵字节的正文不能被当成缺失"
    );

    cleanup(&path);
    close_db();
}

#[test]
fn historical_mislabeled_v2_failed_row_is_repaired_without_erasing_content() {
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = temp_dir();
    let path = format!("{dir}/repair-v2.db");
    init_db(Some(&path)).expect("init");
    content_dual_write_enable(true).expect("enable dual write");
    create_task(&task_input("repair"), "t1", 1000).expect("create");
    insert_log(&log_input("t1", 100, "legacy")).expect("legacy row");
    content_backfill_once().expect("backfill");
    assert!(content_reconcile(Some(10)).expect("reconcile").ready);
    content_reads_enable(true).expect("switch reads");
    content_write_mode_set(ContentWriteMode::V2).expect("switch mode");

    let id = insert_log(&log_input("t1", 200, "new-row")).expect("v2 row");
    with_connection(|conn| {
        conn.execute(
            "UPDATE logs SET content_state = 2, content_error = 'historical mislabel' WHERE id = ?1",
            params![id],
        )?;
        Ok(())
    })
    .expect("mark failed");

    let batch = content_backfill_batch(Some(64)).expect("repair batch");
    assert_eq!(batch.processed, 1, "已有内容引用的失败行应当校验修复");
    assert_eq!(batch.failed, 0);
    let detail = get_log(id).expect("detail").expect("exists");
    assert_eq!(
        detail.response_body.as_deref(),
        Some("new-row"),
        "重试失败行不得用空的旧列覆盖 V2 正文"
    );
    let state: i64 = with_connection(|conn| {
        Ok(conn.query_row(
            "SELECT content_state FROM logs WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )?)
    })
    .expect("read state");
    assert_eq!(state, 1, "校验通过后状态必须回到就绪");

    cleanup(&path);
    close_db();
}

// ---------------------------------------------------------------------------
// 10. 性能对照：列表与详情在 1000 / 10000 条下不显著退化
// ---------------------------------------------------------------------------

#[test]
fn content_reads_do_not_degrade_list_and_detail_queries() {
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for count in [1_000usize, 10_000usize] {
        let dir = temp_dir();
        let path = format!("{dir}/perf.db");
        let mut rng = count as i64;
        let mut response_body = |i: i64| {
            rng = (rng.wrapping_mul(1_103_515_245).wrapping_add(12345)) & 0x7fffffff;
            format!("resp-{i}-{}", "x".repeat(((rng % 700) as usize).max(30)))
        };
        let request_body = |i: i64| format!("req-{i}-{}", "y".repeat(((i * 37) % 300) as usize));

        // 迁移前基线：手建旧库 + 直插旧列。
        seed_legacy(&path, &[]);
        {
            let mut conn = rusqlite::Connection::open(&path).expect("open seed");
            let tx = conn.transaction().expect("seed transaction");
            for i in 0..count as i64 {
                tx.execute(
                    "INSERT INTO logs (task_id, executed_at, request_url, request_method,
                        request_headers, request_body, response_status, response_headers,
                        response_body, duration_ms, error, kind, matched)
                     VALUES ('t1', ?1, 'https://example.com/req', 'GET', '{\"X-Test\":\"1\"}',
                             ?2, 200, '{\"content-type\":\"text/plain\"}', ?3, 40, NULL, 'task', 1)",
                    params![1000 + i, request_body(i), response_body(i)],
                )
                .expect("seed perf log");
            }
            tx.commit().expect("commit seed transaction");
        }
        init_db(Some(&path)).expect("upgrade perf db");
        content_dual_write_enable(true).expect("enable");

        let list_legacy = median((0..5).map(|_| time_list_logs(count)).collect());
        let detail_legacy = median((0..5).map(|_| time_get_logs(count)).collect());

        content_backfill_once().expect("backfill perf");
        let report = content_reconcile(Some(count as i64 + 100)).expect("reconcile perf");
        assert_eq!(report.mismatches, 0);
        assert_eq!(report.total as usize, count);
        assert!(report.ready);
        content_reads_enable(true).expect("switch perf reads");

        let list_new = median((0..5).map(|_| time_list_logs(count)).collect());
        let detail_new = median((0..5).map(|_| time_get_logs(count)).collect());
        println!(
            "[phase9-perf] n={count} list: legacy={list_legacy:.2}ms new={list_new:.2}ms; \
             detail: legacy={detail_legacy:.2}ms new={detail_new:.2}ms"
        );
        assert!(
            list_new <= list_legacy * 3.0 + 20.0,
            "列表查询显著退化: legacy={list_legacy:.2}ms new={list_new:.2}ms"
        );
        assert!(
            detail_new <= detail_legacy * 3.0 + 20.0,
            "详情查询显著退化: legacy={detail_legacy:.2}ms new={detail_new:.2}ms"
        );

        cleanup(&path);
        close_db();
    }
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    values[values.len() / 2]
}

fn time_list_logs(count: usize) -> f64 {
    let start = Instant::now();
    let mut cursor = None;
    let mut seen = 0usize;
    while seen < count {
        let page = list_log_summaries("t1", 200, cursor, None, LogOutcome::All).expect("page");
        if page.is_empty() {
            break;
        }
        let last = page.last().expect("last");
        cursor = Some(LogCursor {
            executed_at: last.executed_at,
            id: last.id,
        });
        seen += page.len();
    }
    assert_eq!(seen, count);
    start.elapsed().as_secs_f64() * 1000.0
}

fn time_get_logs(count: usize) -> f64 {
    let ids: Vec<i64> = with_connection(|conn| {
        let mut stmt = conn.prepare("SELECT id FROM logs ORDER BY id LIMIT 200")?;
        let rows = stmt.query_map([], |row| row.get::<_, i64>(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })
    .expect("ids");
    assert!(!ids.is_empty());
    let start = Instant::now();
    for id in &ids {
        let detail = get_log(*id).expect("detail").expect("exists");
        assert!(detail.response_body.is_some());
    }
    let per_call = start.elapsed().as_secs_f64() * 1000.0 / ids.len() as f64;
    per_call * count as f64
}

// ---------------------------------------------------------------------------
// 11. 回归：V2 模式（旧列为空）的行不能被压缩校验误判成失败
// ---------------------------------------------------------------------------

/// V2 写入模式下旧列本来就是 NULL。压缩前的「新旧一致」校验如果要求
/// `NULL == Some(...)`，会把每一行都判成不一致并标记 content_state=2，
/// 之后正文就再也读不出来了（详情空白、看板无数据）。
#[test]
fn v2_rows_are_not_marked_failed_by_compaction() {
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = temp_dir();
    let path = format!("{dir}/v2-compact.db");
    init_db(Some(&path)).expect("init");
    content_dual_write_enable(true).expect("enable dual write");
    create_task(&task_input("v2c"), "t1", 1000).expect("create");
    insert_log(&log_input("t1", 100, "old-row")).expect("legacy row");
    content_backfill_once().expect("backfill");
    assert!(content_reconcile(Some(10)).expect("reconcile").ready);
    content_reads_enable(true).expect("switch reads");
    content_write_mode_set(ContentWriteMode::V2).expect("switch mode");

    let id = insert_log(&log_input("t1", 200, "v2-row")).expect("v2 row");
    let batch = content_compact_batch(Some(50)).expect("compact");
    assert_eq!(batch.compacted, 2, "两行都应该被正常压缩：{batch:?}");
    assert_eq!(batch.skipped, 0, "V2 行不该被判成不一致：{batch:?}");

    let (state, compacted): (i64, i64) = with_connection(|conn| {
        Ok(conn.query_row(
            "SELECT content_state, compacted FROM logs WHERE id = ?1",
            params![id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    })
    .expect("read row");
    assert_eq!(state, 1, "V2 行必须保持「可解析」");
    assert_eq!(compacted, 1, "旧列本来就是空的，压缩应直接推进");

    let detail = get_log(id).expect("detail").expect("exists");
    assert_eq!(
        detail.response_body.as_deref(),
        Some("v2-row"),
        "压缩后详情正文必须还能读出来"
    );

    cleanup(&path);
    close_db();
}

/// 已经被误标成 content_state=2 的历史行：正文其实完好，读取要能兜底恢复。
#[test]
fn rows_falsely_marked_failed_are_still_readable() {
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = temp_dir();
    let path = format!("{dir}/v2-recover.db");
    init_db(Some(&path)).expect("init");
    content_dual_write_enable(true).expect("enable dual write");
    create_task(&task_input("v2r"), "t1", 1000).expect("create");
    content_backfill_once().expect("backfill");
    assert!(content_reconcile(Some(10)).expect("reconcile").ready);
    content_reads_enable(true).expect("switch reads");
    content_write_mode_set(ContentWriteMode::V2).expect("switch mode");

    let mut input = log_input("t1", 200, "recover-me");
    input.matched = Some(1);
    input.response_status = Some(200);
    let id = insert_log(&input).expect("v2 row");

    // 复现历史误标：正文引用完好，只是状态被写成失败。
    with_connection(|conn| {
        conn.execute(
            "UPDATE logs SET content_state = 2, content_error = '历史误标' WHERE id = ?1",
            params![id],
        )?;
        Ok(())
    })
    .expect("mark failed");

    let detail = get_log(id).expect("detail").expect("exists");
    assert_eq!(
        detail.response_body.as_deref(),
        Some("recover-me"),
        "被误标的行也要能读回正文"
    );

    let samples = success_log_samples("t1", 5).expect("samples");
    assert_eq!(samples.len(), 1, "看板取样本时不能漏掉这类行");
    assert_eq!(samples[0].body.as_deref(), Some("recover-me"));

    cleanup(&path);
    close_db();
}
