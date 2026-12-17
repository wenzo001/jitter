use std::fs;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use jitter_core::db::*;
use jitter_core::types::LogKind;
use serde_json::json;

static SEQ: AtomicU32 = AtomicU32::new(0);

/// 数据库是进程级单例，涉及它的测试必须串行（TS 版同理）。
static DB_LOCK: Mutex<()> = Mutex::new(());

fn temp_dir() -> String {
    // 每个测试用独立目录：测试并行跑，共用目录会互相踩。
    let dir = std::env::temp_dir().join(format!(
        "jitter-db-{}-{}",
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
    let _ = fs::remove_file(std::path::Path::new(path).parent().unwrap().join("backups"));
    let _ = fs::remove_dir(std::path::Path::new(path).parent().unwrap());
}

fn task_input(name: &str) -> NewTaskInput {
    NewTaskInput {
        name: name.to_string(),
        curl_command: Some(format!("curl https://example.com/{name}")),
        request: RequestParts {
            url: format!("https://example.com/{name}"),
            method: "GET".to_string(),
            headers: Some(json!({ "X-Test": "1" }).to_string()),
            body: None,
            options: Some("{}".to_string()),
        },
        window_start: "10:10".to_string(),
        window_end: "10:20".to_string(),
        ..Default::default()
    }
}

fn task_with_notify(name: &str) -> NewTaskInput {
    NewTaskInput {
        notify_enabled: true,
        notify_curl_command: Some("curl -X POST https://notify.example/ping".to_string()),
        notify_request: Some(RequestParts {
            url: "https://notify.example/ping".to_string(),
            method: "POST".to_string(),
            headers: Some(json!({ "Content-Type": "application/json" }).to_string()),
            body: Some("{\"text\":\"done\"}".to_string()),
            options: Some("{}".to_string()),
        }),
        expect_status: Some(200),
        ..task_input(name)
    }
}

fn task_with_guard(name: &str) -> NewTaskInput {
    NewTaskInput {
        precheck_enabled: true,
        precheck_curl_command: Some("curl https://guard.example/check".to_string()),
        precheck_request: Some(RequestParts {
            url: "https://guard.example/check".to_string(),
            method: "GET".to_string(),
            headers: Some("{}".to_string()),
            body: None,
            options: Some("{}".to_string()),
        }),
        precheck_weekdays: Some(vec![1, 3, 5]),
        precheck_time_start: Some("09:00".to_string()),
        precheck_time_end: Some("18:00".to_string()),
        ..task_input(name)
    }
}

#[test]
fn run_on_startup_round_trips_and_defaults_off() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    let _ = fs::remove_file(&path);
    init_db(Some(&path)).expect("init");

    let mut input = task_input("startup");
    let off = create_task(&input, "t0", 1000).expect("create");
    assert_eq!(off.run_on_startup, 0, "默认关闭");

    input.run_on_startup = true;
    let on = create_task(&input, "t1", 1000).expect("create");
    assert_eq!(on.run_on_startup, 1);

    input.run_on_startup = false;
    let updated = update_task_config("t1", &input, 2000)
        .expect("update")
        .expect("exists");
    assert_eq!(updated.run_on_startup, 0);

    cleanup(&path);
    close_db();
}

#[test]
fn startup_runs_are_claimed_once_per_os_boot() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    init_db(Some(&path)).expect("init");
    create_task(&task_input("startup-a"), "t1", 1).expect("task 1");
    create_task(&task_input("startup-b"), "t2", 1).expect("task 2");
    assert!(claim_startup_task("boot-a", "t1").expect("claim"));
    assert!(!claim_startup_task("boot-a", "t1").expect("duplicate"));
    assert!(claim_startup_task("boot-a", "t2").expect("other task"));
    assert!(claim_startup_task("boot-b", "t1").expect("next boot"));
    let count: i64 = with_connection(|conn| {
        Ok(
            conn.query_row("SELECT COUNT(*) FROM startup_task_runs", [], |row| {
                row.get::<_, i64>(0)
            })?,
        )
    })
    .expect("count");
    assert_eq!(count, 3);
    cleanup(&path);
    close_db();
}

#[test]
fn creates_and_reads_a_task_with_notification_config() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    let _ = fs::remove_file(&path);
    init_db(Some(&path)).expect("init");
    assert_eq!(get_journal_mode().expect("journal"), "wal");

    let task = create_task(&task_with_notify("notify me"), "t1", 1000).expect("create");
    assert_eq!(task.id, "t1");
    assert_eq!(task.status, "active");
    assert_eq!(task.notify_enabled, 1);
    assert_eq!(
        task.notify_url.as_deref(),
        Some("https://notify.example/ping")
    );
    assert_eq!(task.notify_method.as_deref(), Some("POST"));
    assert_eq!(task.expect_status, Some(200));
    assert!(task
        .request_headers
        .as_deref()
        .unwrap_or("")
        .contains("X-Test"));

    let loaded = get_task("t1").expect("read").expect("exists");
    assert_eq!(loaded.name, "notify me");
    cleanup(&path);
    close_db();
}

#[test]
fn guard_is_only_enabled_with_a_real_condition() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    let _ = fs::remove_file(&path);
    init_db(Some(&path)).expect("init");

    // 无条件的 guard 视为未启用。
    let empty = NewTaskInput {
        precheck_enabled: true,
        ..task_input("empty guard")
    };
    let stored = create_task(&empty, "g0", 1000).expect("create");
    assert_eq!(stored.precheck_enabled, 0);

    let guarded = create_task(&task_with_guard("real guard"), "g1", 1000).expect("create");
    assert_eq!(guarded.precheck_enabled, 1);
    assert_eq!(guarded.precheck_weekdays.as_deref(), Some("1,3,5"));
    assert_eq!(guarded.precheck_time_start.as_deref(), Some("09:00"));
    cleanup(&path);
    close_db();
}

/// 「已连接网络」是独立的执行条件：只勾它也能启用执行条件，并能存进数据库。
#[test]
fn network_condition_round_trips() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    let _ = fs::remove_file(&path);
    init_db(Some(&path)).expect("init");

    let mut input = task_input("net");
    input.precheck_enabled = true;
    input.precheck_require_network = true;

    let created = create_task(&input, "n1", 1000).expect("create");
    assert_eq!(created.precheck_enabled, 1, "只勾网络条件也应启用执行条件");
    assert_eq!(created.precheck_require_network, 1);

    let loaded = get_task("n1").expect("read").expect("exists");
    assert_eq!(loaded.precheck_require_network, 1);

    input.precheck_require_network = false;
    let updated = update_task_config("n1", &input, 2000)
        .expect("update")
        .expect("exists");
    assert_eq!(updated.precheck_require_network, 0);
    assert_eq!(
        updated.precheck_enabled, 0,
        "没有其它条件时执行条件随之关闭"
    );

    cleanup(&path);
    close_db();
}

#[test]
fn update_task_config_preserves_scheduling_state() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    let _ = fs::remove_file(&path);
    init_db(Some(&path)).expect("init");
    create_task(&task_input("before"), "t1", 1000).expect("create");
    update_task_next_run("t1", Some(5000), 2000).expect("next run");

    let mut input = task_input("after");
    input.request.url = "https://example.com/after".to_string();
    let updated = update_task_config("t1", &input, 3000)
        .expect("update")
        .expect("exists");
    assert_eq!(updated.name, "after");
    assert_eq!(updated.request_url, "https://example.com/after");
    assert_eq!(updated.next_run_at, Some(5000), "调度状态不被配置更新覆盖");
    assert_eq!(updated.created_at, 1000);
    assert_eq!(updated.updated_at, 3000);
    cleanup(&path);
    close_db();
}

#[test]
fn next_run_update_rejects_a_stale_plan() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    let _ = fs::remove_file(&path);
    init_db(Some(&path)).expect("init");
    create_task(&task_input("conditional-plan"), "t1", 1000).expect("create");
    update_task_next_run("t1", Some(5000), 2000).expect("seed plan");

    assert!(update_task_next_run_if("t1", Some(5000), Some(6000), 3000).expect("new plan"));
    assert!(!update_task_next_run_if("t1", Some(5000), Some(7000), 4000).expect("stale plan"));
    assert_eq!(
        get_task("t1").expect("read").expect("task").next_run_at,
        Some(6000)
    );

    update_task_next_run("t1", None, 5000).expect("clear plan");
    assert!(update_task_next_run_if("t1", None, Some(8000), 6000).expect("initial plan"));
    assert!(!update_task_next_run_if("t1", None, None, 7000).expect("stale clear"));
    assert_eq!(
        get_task("t1").expect("read").expect("task").next_run_at,
        Some(8000)
    );
    cleanup(&path);
    close_db();
}

#[test]
fn missed_log_and_plan_update_commit_atomically() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    init_db(Some(&path)).expect("init");
    create_task(&task_input("missed-atomic"), "t1", 1000).expect("create");
    update_task_next_run("t1", Some(5000), 2000).expect("seed plan");
    let missed = NewLogInput {
        task_id: "t1".into(),
        executed_at: 4000,
        error: Some("错过计划时刻 5000（启动恢复）".into()),
        kind: Some(LogKind::Missed),
        run_source: Some("scheduled".into()),
        ..Default::default()
    };

    assert!(record_missed_and_update_next_run_if("t1", Some(5000), Some(6000), 4000, &missed)
        .expect("record missed"));
    assert_eq!(get_task("t1").expect("read").expect("task").next_run_at, Some(6000));
    let logs = list_logs("t1", 10, None).expect("logs");
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].kind, "missed");
    cleanup(&path);
    close_db();
}

#[test]
fn missed_log_failure_rolls_back_the_plan_update() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    init_db(Some(&path)).expect("init");
    create_task(&task_input("missed-rollback"), "t1", 1000).expect("create");
    update_task_next_run("t1", Some(5000), 2000).expect("seed plan");
    rusqlite::Connection::open(&path)
        .expect("open")
        .execute_batch(
            "CREATE TRIGGER fail_missed_log BEFORE INSERT ON logs
             WHEN NEW.kind = 'missed'
             BEGIN SELECT RAISE(ABORT, 'fixture missed failure'); END;",
        )
        .expect("trigger");
    let missed = NewLogInput {
        task_id: "t1".into(),
        executed_at: 4000,
        error: Some("错过计划时刻 5000（启动恢复）".into()),
        kind: Some(LogKind::Missed),
        run_source: Some("scheduled".into()),
        ..Default::default()
    };

    assert!(record_missed_and_update_next_run_if("t1", Some(5000), Some(6000), 4000, &missed)
        .is_err());
    assert_eq!(get_task("t1").expect("read").expect("task").next_run_at, Some(5000));
    assert!(list_logs("t1", 10, None).expect("logs").is_empty());
    cleanup(&path);
    close_db();
}

#[test]
fn delete_task_removes_all_related_rows() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    let _ = fs::remove_file(&path);
    init_db(Some(&path)).expect("init");
    create_task(&task_input("victim"), "t1", 1000).expect("create");
    insert_log(&NewLogInput {
        task_id: "t1".into(),
        executed_at: 1100,
        ..Default::default()
    })
    .expect("log");
    insert_test_run("t1", true, "{}", "[]", 1200).expect("test run");

    let outcome = delete_task("t1").expect("delete");
    assert!(outcome.deleted);
    assert_eq!(outcome.deleted_logs, 1);
    assert_eq!(outcome.deleted_test_runs, 1);
    assert!(get_task("t1").expect("read").is_none());
    cleanup(&path);
    close_db();
}

#[test]
fn log_summaries_paging_and_since_window() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    let _ = fs::remove_file(&path);
    init_db(Some(&path)).expect("init");
    create_task(&task_input("logger"), "t1", 1000).expect("create");
    for index in 0..10i64 {
        insert_log(&NewLogInput {
            task_id: "t1".into(),
            executed_at: 2000 + index * 1000,
            response_status: Some(200),
            duration_ms: Some(100),
            ..Default::default()
        })
        .expect("log");
    }

    let first_page = list_log_summaries("t1", 3, None, None, LogOutcome::All).expect("page");
    assert_eq!(first_page.len(), 3);
    assert_eq!(first_page[0].executed_at, 11000);
    assert!(
        first_page[0].request_url.is_none(),
        "测试没写 url，轻量行如实返回 None"
    );

    let cursor = LogCursor {
        executed_at: first_page[2].executed_at,
        id: first_page[2].id,
    };
    let second_page =
        list_log_summaries("t1", 3, Some(cursor), None, LogOutcome::All).expect("page");
    assert_eq!(second_page[0].executed_at, 8000);

    let recent = list_log_summaries("t1", 100, None, Some(7000), LogOutcome::All).expect("page");
    assert_eq!(recent.len(), 5);
    assert_eq!(recent[0].executed_at, 11000);

    let full = list_logs("t1", 100, None).expect("full");
    assert_eq!(full.len(), 10);
    let detail = get_log(full[0].id).expect("detail").expect("exists");
    assert_eq!(detail.executed_at, full[0].executed_at);
    cleanup(&path);
    close_db();
}

#[test]
fn log_outcome_filter_selects_by_result() {
    // 「只看成功」这类筛选必须发生在 SQL 层：
    // 用户每分钟跑一次、只有半夜那一小时真执行，
    // 大量跳过记录会把成功记录挤到列表后面，翻页才能看到——那就不好用了。
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = std::path::Path::new(&dir)
        .join("app.db")
        .to_string_lossy()
        .to_string();
    let _ = fs::remove_file(&path);
    init_db(Some(&path)).expect("init");
    create_task(&task_input("outcome"), "t1", 1000).expect("create");

    // 成功：主请求发出去了，并且命中成功条件。
    insert_log(&NewLogInput {
        task_id: "t1".into(),
        executed_at: 1000,
        response_status: Some(200),
        kind: Some(LogKind::Task),
        matched: Some(1),
        ..Default::default()
    })
    .expect("log");
    // 失败：发出去了，但没命中成功条件。
    insert_log(&NewLogInput {
        task_id: "t1".into(),
        executed_at: 2000,
        response_status: Some(500),
        kind: Some(LogKind::Task),
        matched: Some(0),
        ..Default::default()
    })
    .expect("log");
    // 跳过：主请求根本没发（条件不满足）。
    insert_log(&NewLogInput {
        task_id: "t1".into(),
        executed_at: 3000,
        kind: Some(LogKind::Skipped),
        matched: Some(0),
        ..Default::default()
    })
    .expect("log");
    // 错过：这一回压根没执行。
    insert_log(&NewLogInput {
        task_id: "t1".into(),
        executed_at: 4000,
        kind: Some(LogKind::Missed),
        matched: Some(0),
        ..Default::default()
    })
    .expect("log");
    // 通知行：作为父行的附属数据，不单独出现，也不该被任何口径选中。
    insert_log(&NewLogInput {
        task_id: "t1".into(),
        executed_at: 5000,
        kind: Some(LogKind::Notify),
        parent_log_id: Some(1),
        ..Default::default()
    })
    .expect("log");

    let all = list_log_summaries("t1", 100, None, None, LogOutcome::All).expect("all");
    assert_eq!(all.len(), 4, "通知行不单独出现在列表里");

    let success = list_log_summaries("t1", 100, None, None, LogOutcome::Success).expect("success");
    assert_eq!(success.len(), 1);
    assert_eq!(success[0].executed_at, 1000);

    let failed = list_log_summaries("t1", 100, None, None, LogOutcome::Failed).expect("failed");
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].executed_at, 2000);

    let skipped = list_log_summaries("t1", 100, None, None, LogOutcome::Skipped).expect("skipped");
    assert_eq!(skipped.len(), 2, "跳过与错过都算「没执行」");
    assert_eq!(skipped[0].executed_at, 4000);

    // 计数是「全部匹配」，不含翻页游标。
    assert_eq!(
        count_log_summaries("t1", None, LogOutcome::All).expect("count"),
        4
    );
    assert_eq!(
        count_log_summaries("t1", None, LogOutcome::Success).expect("count"),
        1
    );
    assert_eq!(
        count_log_summaries("t1", None, LogOutcome::Failed).expect("count"),
        1
    );
    assert_eq!(
        count_log_summaries("t1", None, LogOutcome::Skipped).expect("count"),
        2
    );
    // 保留窗口同样作用在筛选上。
    assert_eq!(
        count_log_summaries("t1", Some(3500), LogOutcome::Skipped).expect("count"),
        1
    );

    // 筛选和翻页可以叠加：往前翻时仍然只拿同一口径的记录。
    let cursor = LogCursor {
        executed_at: skipped[0].executed_at,
        id: skipped[0].id,
    };
    let older =
        list_log_summaries("t1", 10, Some(cursor), None, LogOutcome::Skipped).expect("older");
    assert_eq!(older.len(), 1);
    assert_eq!(older[0].executed_at, 3000);

    cleanup(&path);
    close_db();
}

#[test]
fn log_time_range_intersects_with_outcome_and_counts_all_matches() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    init_db(Some(&path)).expect("init");
    create_task(&task_input("range-filter"), "t1", 1000).expect("create");
    for (at, kind, matched) in [
        (1000, LogKind::Task, 1),
        (2000, LogKind::Task, 0),
        (3000, LogKind::Task, 1),
        (4000, LogKind::Skipped, 0),
    ] {
        insert_log(&NewLogInput {
            task_id: "t1".into(),
            executed_at: at,
            kind: Some(kind),
            matched: Some(matched),
            ..Default::default()
        })
        .expect("log");
    }

    let rows = list_log_summaries_between(
        "t1",
        100,
        None,
        Some(1500),
        Some(3500),
        LogOutcome::Success,
    )
    .expect("range success");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].executed_at, 3000);
    assert_eq!(
        count_log_summaries_between("t1", Some(1500), Some(3500), LogOutcome::Success)
            .expect("count"),
        1
    );
    let all = list_log_summaries_between(
        "t1",
        100,
        None,
        Some(1500),
        Some(3500),
        LogOutcome::All,
    )
    .expect("range all");
    assert_eq!(all.iter().map(|row| row.executed_at).collect::<Vec<_>>(), vec![3000, 2000]);

    cleanup(&path);
    close_db();
}

#[test]
fn notify_parent_lookup_has_an_index() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    init_db(Some(&path)).expect("init");
    let conn = rusqlite::Connection::open(&path).expect("open");
    let mut statement = conn.prepare("PRAGMA index_list('logs')").expect("index list");
    let names: Vec<String> = statement
        .query_map([], |row| row.get::<_, String>(1))
        .expect("indexes")
        .map(|result| result.expect("index"))
        .collect();
    assert!(names.iter().any(|name| name == "idx_logs_notify_parent"));
    cleanup(&path);
    close_db();
}

#[test]
fn log_outcome_parse_rejects_unknown_values() {
    assert_eq!(LogOutcome::parse(""), Some(LogOutcome::All));
    assert_eq!(LogOutcome::parse("all"), Some(LogOutcome::All));
    assert_eq!(LogOutcome::parse("success"), Some(LogOutcome::Success));
    assert_eq!(LogOutcome::parse("Failed"), Some(LogOutcome::Failed));
    assert_eq!(LogOutcome::parse("skipped"), Some(LogOutcome::Skipped));
    assert_eq!(LogOutcome::parse("whatever"), None);
}

#[test]
fn logs_are_ordered_newest_first() {
    // 界面上的执行记录必须「最新在最上面」，这条测试锁住这个顺序。
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // 用 Path 拼路径（不要手写反斜杠），Linux 上才是一般的子目录。
    let path = std::path::Path::new(&dir)
        .join("app.db")
        .to_string_lossy()
        .to_string();
    let _ = fs::remove_file(&path);
    init_db(Some(&path)).expect("init");
    create_task(&task_input("ordered"), "t1", 1000).expect("create");

    // 故意乱序插入，并且让两条记录同一毫秒（考验 id 作为第二排序键）。
    for (executed_at, count) in [(5000i64, 1), (9000, 2), (3000, 1), (9000, 1)] {
        for _ in 0..count {
            insert_log(&NewLogInput {
                task_id: "t1".into(),
                executed_at,
                response_status: Some(200),
                ..Default::default()
            })
            .expect("log");
        }
    }

    let full = list_logs("t1", 100, None).expect("full");
    assert_eq!(full.len(), 5);
    for pair in full.windows(2) {
        assert!(
            pair[0].executed_at > pair[1].executed_at
                || (pair[0].executed_at == pair[1].executed_at && pair[0].id > pair[1].id),
            "执行记录必须按执行时间降序、同毫秒按 id 降序，实际是 {:?} -> {:?}",
            (pair[0].executed_at, pair[0].id),
            (pair[1].executed_at, pair[1].id)
        );
    }
    assert_eq!(full[0].executed_at, 9000, "最新的一条在最上面");

    // 分页之后仍然保持降序，且两页合起来不重不漏。
    let first_page = list_log_summaries("t1", 2, None, None, LogOutcome::All).expect("page");
    let cursor = LogCursor {
        executed_at: first_page[1].executed_at,
        id: first_page[1].id,
    };
    let second_page =
        list_log_summaries("t1", 10, Some(cursor), None, LogOutcome::All).expect("page");
    let mut seen = first_page
        .iter()
        .chain(second_page.iter())
        .map(|row| row.id)
        .collect::<Vec<_>>();
    assert_eq!(seen.len(), 5, "两页合起来是全部记录");
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen.len(), 5, "两页之间没有重复");

    // 任务卡上的「上一次执行」也是同一条规则。
    let recent = list_recent_task_logs("t1", 3).expect("recent");
    assert_eq!(recent.len(), 3);
    assert!(recent[0].executed_at >= recent[1].executed_at);
    assert!(recent[1].executed_at >= recent[2].executed_at);

    cleanup(&path);
    close_db();
}

#[test]
fn quote_identifier_escapes_embedded_quotes() {
    // 表名会被拼进 SQL，标识符里的双引号必须翻倍，否则语句会被破坏。
    assert_eq!(quote_identifier("tasks"), "\"tasks\"");
    assert_eq!(quote_identifier("a\"b"), "\"a\"\"b\"");
    assert_eq!(
        quote_identifier("\"; DROP TABLE tasks; --"),
        "\"\"\"; DROP TABLE tasks; --\""
    );
}

#[test]
fn retention_prunes_by_age_and_per_task_count() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    let _ = fs::remove_file(&path);
    init_db(Some(&path)).expect("init");
    create_task(&task_input("prune"), "t1", 1000).expect("create");
    // 日志分布在第 1..40 天。
    const DAY: i64 = 86_400_000;
    for index in 0..40i64 {
        insert_log(&NewLogInput {
            task_id: "t1".into(),
            executed_at: (index + 1) * DAY,
            ..Default::default()
        })
        .expect("log");
    }
    // 保留 30 天：第 1..9 天的 9 条被删。
    let outcome = prune_logs(40 * DAY, 30, 0);
    assert_eq!(outcome.expect("prune").by_age, 9);

    // 每任务只保留最新 5 条（此前剩 31 条，删 26 条）。
    let outcome = prune_logs(40 * DAY, 0, 5).expect("prune");
    assert_eq!(outcome.by_count, 26);
    let remaining = list_logs("t1", 100, None).expect("list");
    assert_eq!(remaining.len(), 5);
    assert_eq!(remaining[0].executed_at, 40 * DAY, "最新在前");
    cleanup(&path);
    close_db();
}

#[tokio::test]
async fn cancelling_blocking_future_keeps_the_database_gate_until_the_closure_exits() {
    use std::time::Duration;
    use tokio::sync::oneshot;

    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (started_tx, started_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let (finished_tx, mut finished_rx) = oneshot::channel();
    let first = tokio::spawn(jitter_core::db::blocking(move || {
        started_tx.send(()).expect("signal first closure");
        release_rx.blocking_recv().expect("release first closure");
        finished_tx.send(()).expect("signal first closure exit");
        Ok(())
    }));
    tokio::time::timeout(Duration::from_secs(2), started_rx)
        .await
        .expect("first closure start timeout")
        .expect("first closure started");
    first.abort();
    let _ = tokio::time::timeout(Duration::from_secs(1), first)
        .await
        .expect("cancelled future exit timeout");

    let (second_started_tx, mut second_started_rx) = oneshot::channel();
    let mut second = tokio::spawn(jitter_core::db::blocking(move || {
        second_started_tx.send(()).expect("signal second closure");
        Ok(())
    }));
    let started_early = tokio::time::timeout(Duration::from_millis(100), &mut second)
        .await
        .is_ok();
    release_tx.send(()).expect("release first closure");
    if !started_early {
        let _ = tokio::time::timeout(Duration::from_secs(1), &mut second)
            .await
            .expect("second closure after release")
            .expect("second closure");
    }
    assert!(
        !started_early && second_started_rx.try_recv().is_ok(),
        "外层 future 取消后，第二个数据库闭包仍抢在第一个闭包前开始了"
    );
    assert!(finished_rx.try_recv().is_ok(), "第一个闭包应继续执行到结束");
}

#[test]
fn opening_a_legacy_database_enables_incremental_vacuum_without_losing_rows() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    let _ = fs::remove_file(&path);
    {
        let conn = rusqlite::Connection::open(&path).expect("create legacy database");
        conn.execute_batch(
            "CREATE TABLE legacy_marker (value TEXT NOT NULL);
             INSERT INTO legacy_marker VALUES ('keep me');
             PRAGMA auto_vacuum = NONE;",
        )
        .expect("seed legacy database");
        assert_eq!(
            conn.query_row("PRAGMA auto_vacuum", [], |row| row.get::<_, i64>(0))
                .expect("read legacy mode"),
            0
        );
    }

    init_db(Some(&path)).expect("open legacy database");

    assert_eq!(get_auto_vacuum_mode().expect("read migrated mode"), 2);
    let marker: String = rusqlite::Connection::open(&path)
        .expect("read migrated database")
        .query_row("SELECT value FROM legacy_marker", [], |row| row.get(0))
        .expect("legacy row survived migration");
    assert_eq!(marker, "keep me");
    cleanup(&path);
    close_db();
}

#[test]
fn legacy_auto_vacuum_migration_reclaims_existing_free_pages() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = std::path::PathBuf::from(&dir).join("app.db");
    {
        let conn = rusqlite::Connection::open(&path).expect("create legacy database");
        conn.execute_batch("PRAGMA auto_vacuum = NONE; PRAGMA journal_mode = DELETE;")
            .expect("legacy mode");
        conn.execute_batch("CREATE TABLE bulky (payload BLOB NOT NULL);")
            .expect("create bulky table");
        for _ in 0..1500 {
            conn.execute(
                "INSERT INTO bulky (payload) VALUES (?1)",
                rusqlite::params![vec![7u8; 8192]],
            )
            .expect("seed free pages");
        }
        conn.execute_batch("DELETE FROM bulky;")
            .expect("free pages");
    }
    let before = fs::metadata(&path).expect("legacy size").len();

    init_db(path.to_str()).expect("migrate legacy database");

    let after = fs::metadata(&path).expect("migrated size").len();
    assert!(
        after < before / 2,
        "旧库空闲页应随迁移回收：before={before}, after={after}"
    );
    cleanup(path.to_str().expect("database path"));
    close_db();
}

#[test]
fn cleanup_logs_checkpoints_without_full_vacuum() {
    use rusqlite::hooks::{AuthAction, Authorization};

    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    let _ = fs::remove_file(&path);
    init_db(Some(&path)).expect("init");
    create_task(&task_input("cleanup"), "t1", 1000).expect("create");
    for index in 0..5i64 {
        insert_log(&NewLogInput {
            task_id: "t1".into(),
            executed_at: 1000 + index,
            ..Default::default()
        })
        .expect("log");
    }
    let vacuum_attaches = Arc::new(AtomicUsize::new(0));
    let checkpoints = Arc::new(AtomicUsize::new(0));
    let incremental_vacuums = Arc::new(AtomicUsize::new(0));
    let observed_attaches = vacuum_attaches.clone();
    let observed_checkpoints = checkpoints.clone();
    let observed_incremental = incremental_vacuums.clone();
    with_connection(|conn| {
        conn.authorizer(Some(
            move |context: rusqlite::hooks::AuthContext<'_>| match context.action {
                AuthAction::Attach { .. } => {
                    observed_attaches.fetch_add(1, Ordering::SeqCst);
                    Authorization::Deny
                }
                AuthAction::Pragma { pragma_name, .. } => {
                    if pragma_name.eq_ignore_ascii_case("wal_checkpoint") {
                        observed_checkpoints.fetch_add(1, Ordering::SeqCst);
                    }
                    if pragma_name.eq_ignore_ascii_case("incremental_vacuum") {
                        observed_incremental.fetch_add(1, Ordering::SeqCst);
                    }
                    Authorization::Allow
                }
                _ => Authorization::Allow,
            },
        ));
        Ok(())
    })
    .expect("install authorizer");

    let outcome = cleanup_logs(Some(1003), None).expect("cleanup");
    assert_eq!(outcome.deleted, 3);
    assert_eq!(outcome.remaining, 2);
    assert_eq!(outcome.cutoff, Some(1003));
    assert_eq!(
        vacuum_attaches.load(Ordering::SeqCst),
        0,
        "清理仍尝试完整 VACUUM"
    );
    assert_eq!(outcome.vacuum_error, None);
    assert!(
        checkpoints.load(Ordering::SeqCst) >= 2,
        "删除后应截断 WAL，并再次确认 checkpoint"
    );
    assert!(
        incremental_vacuums.load(Ordering::SeqCst) > 0,
        "增量 auto-vacuum 模式必须实际执行分页回收"
    );

    let all = cleanup_logs(None, None).expect("cleanup all");
    assert_eq!(all.deleted, 2);
    assert_eq!(all.remaining, 0);
    cleanup(&path);
    close_db();
}

/// 清理可以只针对一个任务：别的任务的日志不动。
#[test]
fn cleanup_logs_can_target_a_single_task() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    let _ = fs::remove_file(&path);
    init_db(Some(&path)).expect("init");
    create_task(&task_input("one"), "t1", 1000).expect("create");
    create_task(&task_input("two"), "t2", 1000).expect("create");
    for index in 0..3i64 {
        insert_log(&NewLogInput {
            task_id: "t1".into(),
            executed_at: 1000 + index,
            ..Default::default()
        })
        .expect("log");
        insert_log(&NewLogInput {
            task_id: "t2".into(),
            executed_at: 2000 + index,
            ..Default::default()
        })
        .expect("log");
    }

    let outcome = cleanup_logs(None, Some("t1")).expect("cleanup");
    assert_eq!(outcome.deleted, 3);
    assert_eq!(outcome.remaining, 0, "剩余按这个任务算");
    assert_eq!(list_logs("t1", 100, None).expect("list").len(), 0);
    assert_eq!(
        list_logs("t2", 100, None).expect("list").len(),
        3,
        "别的任务不受影响"
    );
    cleanup(&path);
    close_db();
}

/// 任务级保留天数：单独设置的任务按自己的天数留，其它任务跟随全局。
#[test]
fn prune_logs_respects_per_task_retention() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    let _ = fs::remove_file(&path);
    init_db(Some(&path)).expect("init");

    let mut long_lived = task_input("long");
    long_lived.log_retention_days = Some(30);
    create_task(&long_lived, "t1", 1000).expect("create");
    create_task(&task_input("short"), "t2", 1000).expect("create");

    let now = 40 * 86_400_000;
    // 日志落在第 20 天：比全局 10 天老，但比这个任务自己的 30 天新。
    for index in 0..2i64 {
        insert_log(&NewLogInput {
            task_id: "t1".into(),
            executed_at: 20 * 86_400_000 + index,
            ..Default::default()
        })
        .expect("log");
        insert_log(&NewLogInput {
            task_id: "t2".into(),
            executed_at: 20 * 86_400_000 + index,
            ..Default::default()
        })
        .expect("log");
    }

    // 全局保留 10 天：t2 跟着删，t1 自己设了 30 天所以留着。
    prune_logs(now, 10, 0).expect("prune");
    assert_eq!(
        list_logs("t1", 100, None).expect("list").len(),
        2,
        "任务级保留更久"
    );
    assert_eq!(
        list_logs("t2", 100, None).expect("list").len(),
        0,
        "跟随全局被清理"
    );
    cleanup(&path);
    close_db();
}

#[test]
fn prune_logs_keeps_real_task_rows_when_notify_rows_are_newer() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    let _ = fs::remove_file(&path);
    init_db(Some(&path)).expect("init");
    create_task(&task_input("notify-prune"), "t1", 1000).expect("create");

    let task_log = insert_log(&NewLogInput {
        task_id: "t1".into(),
        executed_at: 1000,
        kind: Some(LogKind::Task),
        ..Default::default()
    })
    .expect("task log");
    let notify_log = insert_log(&NewLogInput {
        task_id: "t1".into(),
        executed_at: 2000,
        kind: Some(LogKind::Notify),
        parent_log_id: Some(task_log),
        ..Default::default()
    })
    .expect("notify log");

    // 每任务只留 1 条：保留的必须是可见任务日志，而不是隐藏通知。
    let outcome = prune_logs(10_000, 0, 1).expect("prune");
    assert_eq!(outcome.by_count, 0, "只有一条可见任务日志，不该删它");
    let task_logs = list_logs("t1", 100, None).expect("list task logs");
    assert!(
        task_logs
            .iter()
            .any(|row| row.id == task_log && row.kind == "task"),
        "可见任务日志必须保留，不能被隐藏通知挤掉：{task_logs:?}"
    );
    assert!(
        get_log(notify_log).expect("notify detail").is_some(),
        "父日志还在时，附属通知不应被误删"
    );

    // 父日志被删除后，附属通知也要一起清掉，不能留下孤儿行。
    let parent_deleted = insert_log(&NewLogInput {
        task_id: "t1".into(),
        executed_at: 3000,
        kind: Some(LogKind::Task),
        ..Default::default()
    })
    .expect("second task log");
    let orphan = insert_log(&NewLogInput {
        task_id: "t1".into(),
        executed_at: 4000,
        kind: Some(LogKind::Notify),
        parent_log_id: Some(parent_deleted),
        ..Default::default()
    })
    .expect("second notify");
    with_connection(|conn| {
        conn.execute(
            "DELETE FROM logs WHERE id = ?1",
            rusqlite::params![parent_deleted],
        )?;
        Ok(())
    })
    .expect("delete parent");
    let outcome = prune_logs(10_000, 1, 1).expect("prune orphan");
    assert!(outcome.deleted >= 1);
    assert!(
        get_log(orphan).expect("orphan lookup").is_none(),
        "父日志不存在的通知行必须被清理"
    );

    cleanup(&path);
    close_db();
}

#[test]
fn settings_override_the_config_default() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    let _ = fs::remove_file(&path);
    init_db(Some(&path)).expect("init");
    assert_eq!(get_effective_retention_days(30).expect("value"), 30);
    set_setting(LOG_RETENTION_SETTING, Some("90")).expect("save");
    assert_eq!(get_effective_retention_days(30).expect("value"), 90);
    set_setting(LOG_RETENTION_SETTING, Some("9999")).expect("save");
    assert_eq!(
        get_effective_retention_days(30).expect("value"),
        30,
        "超范围值回落到默认"
    );
    set_setting(LOG_RETENTION_SETTING, None).expect("clear");
    assert_eq!(get_effective_retention_days(30).expect("value"), 30);
    cleanup(&path);
    close_db();
}

#[test]
fn test_runs_keep_the_newest_per_task() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    let _ = fs::remove_file(&path);
    init_db(Some(&path)).expect("init");
    create_task(&task_input("bench"), "t1", 1000).expect("create");
    create_task(&task_input("other"), "t2", 1000).expect("create");
    for index in 0..15i64 {
        insert_test_run("t1", index % 2 == 0, "{\"ok\":true}", "[]", 1000 + index).expect("insert");
    }
    insert_test_run("t2", false, "{}", "[]", 1000).expect("insert");
    let runs = list_test_runs("t1", TEST_RUN_KEEP).expect("list");
    assert_eq!(runs.len(), TEST_RUN_KEEP as usize);
    assert_eq!(runs[0].created_at, 1014, "最新在前");
    assert_eq!(runs[0].ok, 1, "index 14 是偶数 → 成功");
    let detail = get_test_run(runs[0].id).expect("detail").expect("exists");
    assert_eq!(detail.steps, "[]");
    cleanup(&path);
    close_db();
}

#[test]
fn sort_order_and_reordering() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    let _ = fs::remove_file(&path);
    init_db(Some(&path)).expect("init");
    create_task(&task_input("first"), "t1", 1000).expect("create");
    create_task(&task_input("second"), "t2", 2000).expect("create");
    let tasks = list_tasks().expect("list");
    assert_eq!(tasks[0].id, "t2", "新任务在最前");
    assert!(tasks[0].sort_order < tasks[1].sort_order);

    reorder_tasks(&["t1".to_string(), "t2".to_string()]).expect("reorder");
    let tasks = list_tasks().expect("list");
    assert_eq!(tasks[0].id, "t1");
    cleanup(&path);
    close_db();
}

#[test]
fn migrations_repair_legacy_rows() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\legacy.db");
    let _ = fs::remove_file(&path);
    // 手工建一个"旧版"库：缺 schedule_kind / sort_order / paused_from 等新列。
    {
        let conn = rusqlite::Connection::open(&path).expect("open");
        conn.execute_batch(
            "CREATE TABLE tasks (
               id TEXT PRIMARY KEY, name TEXT NOT NULL, curl_command TEXT,
               request_url TEXT NOT NULL, request_method TEXT NOT NULL DEFAULT 'GET',
               request_headers TEXT, request_body TEXT, window_start TEXT NOT NULL,
               window_end TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'active',
               next_run_at INTEGER, paused_until INTEGER, created_at INTEGER NOT NULL,
               updated_at INTEGER NOT NULL, notify_enabled INTEGER NOT NULL DEFAULT 0,
               notify_curl_command TEXT,
               notify_url TEXT, notify_method TEXT, notify_headers TEXT, notify_body TEXT,
               expect_status INTEGER, expect_body TEXT
             );
             INSERT INTO tasks (id, name, request_url, window_start, window_end,
                                paused_until, created_at, updated_at)
             VALUES ('legacy1', '旧任务', 'https://example.com', '10:10', '10:20',
                     NULL, 1000, 1000);
             CREATE TABLE logs (
               id INTEGER PRIMARY KEY AUTOINCREMENT, task_id TEXT NOT NULL REFERENCES tasks(id),
               executed_at INTEGER NOT NULL, request_url TEXT, request_method TEXT,
               request_headers TEXT, request_body TEXT, response_status INTEGER,
               response_headers TEXT, response_body TEXT, duration_ms INTEGER,
               error TEXT, aborted INTEGER DEFAULT 0, kind TEXT NOT NULL DEFAULT 'task',
               parent_log_id INTEGER, matched INTEGER
             );",
        )
        .expect("seed");
    }
    init_db(Some(&path)).expect("init");
    let task = get_task("legacy1").expect("read").expect("exists");
    assert_eq!(task.schedule_kind, "daily");
    assert_eq!(task.window_start, "10:10", "合法窗口保留");
    assert!(task.sort_order >= 0, "迁移后有了显式顺序");

    // 再打开一次：幂等。
    close_db();
    init_db(Some(&path)).expect("reopen");
    assert!(get_task("legacy1").expect("read").is_some());
    cleanup(&path);
    close_db();
}

#[test]
fn legacy_pause_and_cron_rows_are_backfilled() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\legacy2.db");
    let _ = fs::remove_file(&path);
    {
        let conn = rusqlite::Connection::open(&path).expect("open");
        conn.execute_batch(
            "CREATE TABLE tasks (
               id TEXT PRIMARY KEY, name TEXT NOT NULL, curl_command TEXT,
               request_url TEXT NOT NULL, request_method TEXT NOT NULL DEFAULT 'GET',
               request_headers TEXT, request_body TEXT, window_start TEXT NOT NULL,
               window_end TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'active',
               schedule_kind TEXT, next_run_at INTEGER, paused_until INTEGER,
               created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
               notify_enabled INTEGER NOT NULL DEFAULT 0, notify_curl_command TEXT, notify_url TEXT,
               notify_method TEXT, notify_headers TEXT, notify_body TEXT,
               expect_status INTEGER, expect_body TEXT
             );
             INSERT INTO tasks (id, name, request_url, window_start, window_end,
                                schedule_kind, paused_until, created_at, updated_at)
             VALUES ('p1', '旧暂停', 'https://example.com', '10:10', '10:20',
                     'daily', 9999999999999, 1000, 1000);
             INSERT INTO tasks (id, name, request_url, window_start, window_end,
                                schedule_kind, created_at, updated_at)
             VALUES ('c1', '旧Cron', 'https://example.com', '', '', 'cron', 1000, 1000);",
        )
        .expect("seed");
    }
    init_db(Some(&path)).expect("init");
    let paused = get_task("p1").expect("read").expect("exists");
    assert!(paused.paused_from.is_some(), "旧暂停补了起点");
    assert!(paused.next_run_at.is_none(), "旧暂停清了计划");

    let cron = get_task("c1").expect("read").expect("exists");
    assert_eq!(cron.schedule_kind, "daily");
    assert_eq!(cron.window_start, "00:00", "坏窗口给了占位窗口");
    assert_eq!(cron.window_end, "00:05");
    cleanup(&path);
    close_db();
}

#[test]
fn run_totals_count_successes() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    let _ = fs::remove_file(&path);
    init_db(Some(&path)).expect("init");
    create_task(&task_input("metrics"), "t1", 1000).expect("create");
    for (index, (status, error)) in [
        (Some(200i64), None),
        (Some(200), None),
        (Some(500), None),
        (None, Some("timeout".to_string())),
    ]
    .into_iter()
    .enumerate()
    {
        insert_log(&NewLogInput {
            task_id: "t1".into(),
            executed_at: 1000 + index as i64,
            response_status: status,
            // (类型已在元组里标注)
            error,
            duration_ms: Some(100 + index as i64 * 10),
            ..Default::default()
        })
        .expect("log");
    }
    insert_log(&NewLogInput {
        task_id: "t1".into(),
        executed_at: 2000,
        response_status: Some(404),
        matched: Some(1),
        duration_ms: Some(150),
        ..Default::default()
    })
    .expect("matched log");
    let totals = count_runs_since(0).expect("totals");
    assert_eq!(totals.runs, 5);
    assert_eq!(totals.ok, 3, "自定义条件匹配（matched=1）的 404 也算成功");
    assert!(totals.avg_duration_ms.unwrap_or(0.0) > 100.0);
    cleanup(&path);
    close_db();
}

#[test]
fn database_browser_lists_tables_and_rows() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    let _ = fs::remove_file(&path);
    init_db(Some(&path)).expect("init");
    create_task(&task_input("browse"), "t1", 1000).expect("create");
    insert_log(&NewLogInput {
        task_id: "t1".into(),
        executed_at: 1100,
        response_status: Some(200),
        ..Default::default()
    })
    .expect("log");

    let tables = list_database_tables().expect("tables");
    let names: Vec<&str> = tables.iter().map(|table| table.name.as_str()).collect();
    assert!(names.contains(&"tasks"));
    assert!(names.contains(&"logs"));
    assert!(
        !names.iter().any(|name| name.starts_with("sqlite_")),
        "内部表不应出现：{names:?}"
    );
    let tasks_table = tables
        .iter()
        .find(|table| table.name == "tasks")
        .expect("tasks");
    assert_eq!(tasks_table.row_count, 1);
    assert!(tasks_table.columns.iter().any(|column| column.name == "id"));

    let rows = list_database_rows("tasks", 10, 0).expect("rows");
    assert_eq!(rows.total, 1);
    assert_eq!(rows.rows.len(), 1);
    assert_eq!(
        rows.rows[0].get("id").and_then(|value| value.as_str()),
        Some("t1")
    );

    // 分页：偏移后没有更多行。
    let page = list_database_rows("tasks", 1, 1).expect("page");
    assert_eq!(page.rows.len(), 0);
    assert_eq!(page.total, 1);

    // 未知表名直接拒绝（表名不会被拼进 SQL）。
    assert!(list_database_rows("no_such_table", 10, 0).is_err());

    cleanup(&path);
    close_db();
}

#[test]
fn new_databases_verify_tls_and_record_the_schema_version() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = std::path::Path::new(&dir)
        .join("app.db")
        .to_string_lossy()
        .to_string();
    init_db(Some(&path)).expect("init");

    assert_eq!(
        get_schema_version().expect("schema version"),
        SCHEMA_VERSION
    );
    assert!(!get_skip_tls_verify(), "新安装默认验证 TLS 证书");
    create_task(&task_input("new tls"), "t1", 1000).expect("create");

    close_db();
    init_db(Some(&path)).expect("reopen");
    assert!(!get_skip_tls_verify(), "新库重开后仍必须验证 TLS 证书");
    let task = get_task("t1").expect("read").expect("exists");
    let options: serde_json::Value =
        serde_json::from_str(task.request_options.as_deref().expect("options"))
            .expect("options json");
    assert!(
        options.get("insecure").is_none(),
        "新库任务不能被注入 insecure=true"
    );

    cleanup(&path);
    close_db();
}

#[test]
fn upgrading_a_legacy_database_preserves_its_tls_behavior() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = std::path::Path::new(&dir)
        .join("app.db")
        .to_string_lossy()
        .to_string();
    init_db(Some(&path)).expect("init");
    create_task(&task_input("legacy tls"), "t1", 1000).expect("create");
    close_db();

    {
        let conn = rusqlite::Connection::open(&path).expect("open legacy");
        conn.execute_batch(
            "PRAGMA user_version = 0;
             UPDATE tasks SET request_options = '{\"redirect\":\"follow\"}',
                             precheck_options = '{\"insecure\":false}', notify_options = '{}'
              WHERE id = 't1';
             DELETE FROM settings WHERE key = 'skipTlsVerify';",
        )
        .expect("seed legacy metadata");
    }

    init_db(Some(&path)).expect("upgrade");
    let task = get_task("t1").expect("read").expect("exists");
    let options: serde_json::Value =
        serde_json::from_str(task.request_options.as_deref().expect("options"))
            .expect("options json");
    assert_eq!(options.get("insecure"), Some(&serde_json::json!(true)));
    assert_eq!(options.get("redirect"), Some(&serde_json::json!("follow")));
    let precheck: serde_json::Value =
        serde_json::from_str(task.precheck_options.as_deref().expect("precheck options"))
            .expect("precheck options json");
    assert_eq!(precheck.get("insecure"), Some(&serde_json::json!(false)));
    let notify: serde_json::Value =
        serde_json::from_str(task.notify_options.as_deref().expect("notify options"))
            .expect("notify options json");
    assert_eq!(notify.get("insecure"), Some(&serde_json::json!(true)));
    assert_eq!(
        get_schema_version().expect("schema version"),
        SCHEMA_VERSION
    );

    cleanup(&path);
    close_db();
}

#[test]
fn upgrading_a_legacy_database_skips_non_object_option_json() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = std::path::Path::new(&dir)
        .join("app.db")
        .to_string_lossy()
        .to_string();
    init_db(Some(&path)).expect("init");
    create_task(&task_input("legacy scalar options"), "t1", 1000).expect("create");
    close_db();

    {
        let conn = rusqlite::Connection::open(&path).expect("open legacy");
        conn.execute_batch(
            "PRAGMA user_version = 0;
             UPDATE tasks SET request_options = '[]',
                             precheck_options = '\"legacy\"', notify_options = 'null'
              WHERE id = 't1';
             DELETE FROM settings WHERE key = 'skipTlsVerify';",
        )
        .expect("seed legacy metadata");
    }

    init_db(Some(&path)).expect("non-object JSON must not panic migration");
    let task = get_task("t1").expect("read").expect("exists");
    assert_eq!(task.request_options.as_deref(), Some("[]"));
    assert_eq!(task.precheck_options.as_deref(), Some("\"legacy\""));
    assert_eq!(task.notify_options.as_deref(), Some("null"));

    cleanup(&path);
    close_db();
}

#[test]
fn a_newer_database_is_rejected_without_being_migrated() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = std::path::Path::new(&dir)
        .join("app.db")
        .to_string_lossy()
        .to_string();
    init_db(Some(&path)).expect("init");
    close_db();
    {
        let conn = rusqlite::Connection::open(&path).expect("open future db");
        conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .expect("future version");
    }

    let error = init_db(Some(&path)).expect_err("newer schema must be rejected");
    assert!(
        error.0.contains("版本"),
        "错误应说明数据库版本不兼容：{error}"
    );
    let conn = rusqlite::Connection::open(&path).expect("inspect");
    let version: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("read version");
    assert_eq!(version, SCHEMA_VERSION + 1, "拒绝时不能改写未来数据库");

    cleanup(&path);
    close_db();
}

#[test]
fn a_failed_migration_rolls_back_added_columns() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = std::path::Path::new(&dir)
        .join("app.db")
        .to_string_lossy()
        .to_string();
    init_db(Some(&path)).expect("init");
    create_task(&task_input("rollback"), "t1", 1000).expect("create");
    close_db();

    {
        let conn = rusqlite::Connection::open(&path).expect("open broken migration");
        conn.execute_batch(
            "PRAGMA user_version = 0;
             ALTER TABLE tasks DROP COLUMN precheck_day_type;
             UPDATE tasks SET schedule_kind = 'broken' WHERE id = 't1';
             CREATE TRIGGER fail_schedule_migration
             BEFORE UPDATE OF schedule_kind ON tasks
             BEGIN SELECT RAISE(ABORT, 'migration fixture failure'); END;",
        )
        .expect("seed failing migration");
    }

    assert!(init_db(Some(&path)).is_err(), "迁移失败必须返回错误");
    let conn = rusqlite::Connection::open(&path).expect("inspect rollback");
    let has_column: bool = conn
        .prepare("SELECT 1 FROM pragma_table_info('tasks') WHERE name = 'precheck_day_type'")
        .expect("query columns")
        .exists([])
        .expect("exists");
    assert!(!has_column, "失败事务必须回滚本次新增列");
    let version: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("read version");
    assert_eq!(version, 0, "失败迁移不能标成新版本");

    cleanup(&path);
    close_db();
}

#[test]
fn copied_tasks_can_be_created_stopped() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = std::path::Path::new(&dir)
        .join("app.db")
        .to_string_lossy()
        .to_string();
    init_db(Some(&path)).expect("init");
    let mut input = task_input("copy");
    input.status = Some("stopped".to_string());

    let task = create_task(&input, "copy1", 1000).expect("create copy");
    assert_eq!(task.status, "stopped");
    assert_eq!(task.next_run_at, None);

    cleanup(&path);
    close_db();
}

// ---------------------------------------------------------------------------
// 数据展示（看板）：任务字段、响应样本、模板库
// ---------------------------------------------------------------------------

#[test]
fn view_fields_round_trip_and_old_tasks_default_to_off() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    let _ = fs::remove_file(&path);
    init_db(Some(&path)).expect("init");

    create_task(&task_input("plain"), "t1", 1000).expect("create plain");
    let plain = get_task("t1").expect("read").expect("task");
    assert_eq!(plain.view_enabled, 0);
    assert!(plain.view_template_id.is_none());
    assert!(plain.view_template.is_none());
    assert!(plain.view_card_fields.is_none());

    let mut input = task_input("board");
    input.view_enabled = true;
    input.view_template_id = Some("builtin_quota".into());
    input.view_template = Some("{\"version\":1}".into());
    input.view_card_fields = Some(vec!["flash".into(), "pro".into()]);
    create_task(&input, "t2", 2000).expect("create board");
    let board = get_task("t2").expect("read").expect("task");
    assert_eq!(board.view_enabled, 1);
    assert_eq!(board.view_template_id.as_deref(), Some("builtin_quota"));
    assert_eq!(board.view_template.as_deref(), Some("{\"version\":1}"));
    assert_eq!(board.view_card_fields.as_deref(), Some("[\"flash\",\"pro\"]"));

    // 更新成关闭：三个字段一起回到初始值。
    let mut reopen = task_input("board-off");
    reopen.view_enabled = false;
    update_task_config("t2", &reopen, 3000).expect("update");
    let board = get_task("t2").expect("read").expect("task");
    assert_eq!(board.view_enabled, 0);
    assert!(board.view_template_id.is_none());

    cleanup(&path);
    close_db();
}

#[test]
fn success_log_samples_only_include_success_and_sort_newest_first() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    let _ = fs::remove_file(&path);
    init_db(Some(&path)).expect("init");
    create_task(&task_input("sampler"), "t1", 1000).expect("create");

    for (index, body) in ["{\"a\":1}", "{\"a\":2}", "{\"a\":3}"].iter().enumerate() {
        insert_log(&NewLogInput {
            task_id: "t1".into(),
            executed_at: 1000 + index as i64 * 1000,
            response_status: Some(200),
            response_body: Some(body.to_string()),
            matched: Some(1),
            ..Default::default()
        })
        .expect("log");
    }
    // 判定失败的那条不能被当成样本。
    insert_log(&NewLogInput {
        task_id: "t1".into(),
        executed_at: 9000,
        response_status: Some(500),
        response_body: Some("{\"a\":9}".to_string()),
        matched: Some(0),
        ..Default::default()
    })
    .expect("failed log");

    let samples = success_log_samples("t1", 10).expect("samples");
    assert_eq!(samples.len(), 3);
    assert_eq!(samples[0].executed_at, 3000);
    assert_eq!(samples[0].body.as_deref(), Some("{\"a\":3}"));
    assert_eq!(samples[2].executed_at, 1000);

    let limited = success_log_samples("t1", 2).expect("samples");
    assert_eq!(limited.len(), 2);

    cleanup(&path);
    close_db();
}

#[test]
fn generic_builtin_templates_are_seeded_and_user_templates_work() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    let _ = fs::remove_file(&path);
    init_db(Some(&path)).expect("init");

    // 只内置通用模板；具体接口的「璇玑额度」不内置，由用户自己填。
    let templates = list_view_templates().expect("list");
    assert_eq!(templates.len(), 3, "内置通用模板应为 3 个：{templates:?}");
    assert!(templates.iter().all(|row| row.builtin == 1));
    assert!(templates.iter().all(|row| !row.template.contains("models")));
    assert!(get_view_template("builtin_quota").expect("get").is_none());

    let custom = ViewTemplateRow {
        id: "mine".into(),
        name: "我的模板".into(),
        description: None,
        builtin: 0,
        template: "{\"version\":1,\"auto\":true}".into(),
        created_at: 1,
        updated_at: 1,
    };
    upsert_view_template(&custom).expect("upsert");
    assert!(get_view_template("mine").expect("get").is_some());

    let mut input = task_input("board");
    input.view_enabled = true;
    input.view_template_id = Some("mine".into());
    create_task(&input, "t1", 1000).expect("create");
    assert_eq!(count_tasks_using_template("mine").expect("count"), 1);
    assert_eq!(
        task_names_using_template("mine").expect("names"),
        vec!["board".to_string()]
    );

    assert!(delete_view_template("mine").expect("delete"));
    assert!(get_view_template("mine").expect("get").is_none());
    // 内置模板删不掉。
    assert!(!delete_view_template("builtin_fields").expect("delete builtin"));

    cleanup(&path);
    close_db();
}

#[test]
fn builtin_template_revision_refreshes_builtins_but_keeps_custom_ones() {
    let dir = temp_dir();
    let _db_guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = format!("{dir}\\app.db");
    let _ = fs::remove_file(&path);
    init_db(Some(&path)).expect("init");

    // 模拟历史版本种下的内置模板（含已经不内置的「璇玑额度」）+ 一个自建模板。
    upsert_view_template(&ViewTemplateRow {
        id: "builtin_quota".into(),
        name: "璇玑额度".into(),
        description: None,
        builtin: 1,
        template: "{\"version\":1,\"auto\":true}".into(),
        created_at: 1,
        updated_at: 1,
    })
    .expect("seed old builtin");
    upsert_view_template(&ViewTemplateRow {
        id: "mine".into(),
        name: "我的".into(),
        description: None,
        builtin: 0,
        template: "{\"version\":1,\"auto\":true}".into(),
        created_at: 1,
        updated_at: 1,
    })
    .expect("upsert custom");
    with_connection(|conn| {
        conn.execute(
            "INSERT INTO settings (key, value) VALUES ('viewBuiltinTemplateRevision', '1')
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [],
        )?;
        Ok(())
    })
    .expect("roll revision");

    // init_db 对同一个已打开的路径会复用连接，必须关掉再开会重新跑 seed。
    close_db();
    init_db(Some(&path)).expect("re-init");

    assert!(
        get_view_template("builtin_quota").expect("get").is_none(),
        "历史内置模板应被清理"
    );
    let templates = list_view_templates().expect("list");
    let builtins: Vec<&str> = templates
        .iter()
        .filter(|row| row.builtin == 1)
        .map(|row| row.id.as_str())
        .collect();
    assert_eq!(builtins.len(), 3, "应刷新成当前这组通用内置模板：{builtins:?}");
    assert!(get_view_template("mine").expect("get").is_some(), "自建模板必须保留");

    cleanup(&path);
    close_db();
}
