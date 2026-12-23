//! 接口调试工作区数据层测试：schema/迁移/幂等、五张新表 CRUD、唯一约束、版本冲突、
//! 历史分页/搜索/置顶/清理/恢复、删除任务不影响历史、配置新字段。
//!
//! 数据库是进程级单例：所有用例用 `DB_LOCK` 串行，只使用临时目录。
//! 不发任何网络请求、不访问真实业务数据。

use std::fs;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use jitter_core::config::{merge_config, AppConfig, DEFAULT_DEBUG_BODY_LIMIT_BYTES};
use jitter_core::db::*;
use serde_json::json;

static SEQ: AtomicU32 = AtomicU32::new(0);
static DB_LOCK: Mutex<()> = Mutex::new(());

fn temp_dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "jitter-request-workspace-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn init(dir: &std::path::Path) -> String {
    let db_path = dir.join("app.db");
    let text = db_path.to_string_lossy().to_string();
    init_db(Some(&text)).expect("init db");
    text
}

fn cleanup(dir: &std::path::Path) {
    close_db();
    let _ = fs::remove_dir_all(dir);
}

fn task_input(name: &str) -> NewTaskInput {
    NewTaskInput {
        name: name.to_string(),
        curl_command: Some(format!("curl http://127.0.0.1:1/{name}")),
        request: RequestParts {
            url: format!("http://127.0.0.1:1/{name}"),
            method: "GET".to_string(),
            headers: Some("{}".to_string()),
            body: None,
            options: Some("{}".to_string()),
        },
        window_start: "10:10".to_string(),
        window_end: "10:20".to_string(),
        ..Default::default()
    }
}

fn table_names() -> Vec<String> {
    list_database_tables()
        .expect("list tables")
        .into_iter()
        .map(|table| table.name)
        .collect()
}

fn column_names(table: &str) -> Vec<String> {
    with_connection(|conn| {
        let mut statement = conn.prepare(&format!("PRAGMA table_info({table})"))?;
        let names = statement
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(names)
    })
    .expect("columns")
}

// ---------------------------------------------------------------------------
// schema / 迁移 / 幂等
// ---------------------------------------------------------------------------

#[test]
fn fresh_database_has_all_request_tables_and_repeated_init_is_idempotent() {
    let _guard = DB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = temp_dir();
    let path = init(&dir);

    let tables = table_names();
    for expected in [
        "request_collections",
        "saved_requests",
        "request_environments",
        "request_variables",
        "request_history",
        "tasks",
        "logs",
        "test_runs",
    ] {
        assert!(tables.iter().any(|name| name == expected), "缺少表 {expected}");
    }
    assert_eq!(SCHEMA_VERSION, 1, "schema 版本仍为 1（只做加法）");
    assert_eq!(get_schema_version().expect("version"), 1);

    // 新表字段与契约一致。
    assert_eq!(
        column_names("request_collections"),
        vec!["id", "name", "sort_order", "created_at", "updated_at"]
    );
    assert_eq!(
        column_names("saved_requests"),
        vec![
            "id",
            "collection_id",
            "name",
            "notes",
            "method",
            "url",
            "draft_json",
            "version",
            "created_at",
            "updated_at"
        ]
    );
    assert_eq!(
        column_names("request_environments"),
        vec!["id", "name", "version", "created_at", "updated_at"]
    );
    assert_eq!(
        column_names("request_variables"),
        vec![
            "id",
            "scope",
            "environment_id",
            "name",
            "value",
            "value_type",
            "sort_order",
            "created_at",
            "updated_at"
        ]
    );
    let history_columns = column_names("request_history");
    for expected in [
        "id",
        "attempt_id",
        "created_at",
        "finished_at",
        "source",
        "task_id",
        "saved_request_id",
        "name",
        "method",
        "url",
        "status",
        "duration_ms",
        "sent",
        "matched",
        "skipped",
        "outcome",
        "error",
        "pinned_at",
        "draft_json",
        "variable_snapshot_json",
        "resolved_json",
        "summary_json",
        "steps_json",
        "response_body",
        "response_headers_json",
        "request_headers_json",
        "request_body",
        "truncated",
        "body_bytes",
        "steps_bytes",
    ] {
        assert!(
            history_columns.iter().any(|name| name == expected),
            "request_history 缺少列 {expected}"
        );
    }

    // 写一条数据，重复 init / 重开实例都不丢、不重复迁移。
    create_request_collection("col-1", "用户中心", 1000).expect("create collection");
    init_db(Some(&path)).expect("same path repeated init is a no-op");
    assert_eq!(list_request_collections().expect("list").len(), 1);
    close_db();
    init_db(Some(&path)).expect("reopen");
    assert_eq!(list_request_collections().expect("list").len(), 1);
    assert_eq!(get_schema_version().expect("version"), 1);
    cleanup(&dir);
}

#[test]
fn legacy_database_upgrades_without_rewriting_old_tasks_logs_or_test_runs() {
    let _guard = DB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = temp_dir();
    let db_path = dir.join("app.db");
    let path = init(&dir);
    // 先按旧版 schema 建库并写入旧任务/日志/留档，再移除 5 张新表，
    // 模拟「新功能之前」的旧库（即 v2.1.55 基线数据库）。
    create_task(&task_input("旧任务"), "legacy-task", 111).expect("seed task");
    insert_log(&NewLogInput {
        task_id: "legacy-task".to_string(),
        executed_at: 333,
        request_url: Some("http://127.0.0.1:1/legacy".to_string()),
        request_method: Some("GET".to_string()),
        response_status: Some(200),
        kind: Some(jitter_core::types::LogKind::Task),
        ..Default::default()
    })
    .expect("seed log");
    insert_test_run("legacy-task", true, "{\"matched\":true}", "[]", 444).expect("seed test run");
    close_db();
    {
        let conn = rusqlite::Connection::open(&db_path).expect("open legacy");
        conn.execute_batch(
            "DROP TABLE IF EXISTS request_history;
             DROP TABLE IF EXISTS request_variables;
             DROP TABLE IF EXISTS request_environments;
             DROP TABLE IF EXISTS saved_requests;
             DROP TABLE IF EXISTS request_collections;",
        )
        .expect("remove new tables to simulate pre-workspace database");
    }

    init_db(Some(&path)).expect("upgrade legacy database");
    let task = get_task("legacy-task").expect("read task").expect("legacy task kept");
    assert_eq!(task.name, "旧任务");
    assert_eq!(task.request_url, "http://127.0.0.1:1/旧任务");
    assert_eq!(task.updated_at, 111, "旧任务不得被升级重写");
    assert_eq!(task.created_at, 111);
    let runs = list_test_runs("legacy-task", 10).expect("old test runs");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].ok, 1);
    let logs = list_log_summaries("legacy-task", 10, None, None, LogOutcome::All).expect("old logs");
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].response_status, Some(200));

    // 新表已补建，旧数据仍在。
    let tables = table_names();
    for expected in [
        "request_collections",
        "saved_requests",
        "request_environments",
        "request_variables",
        "request_history",
    ] {
        assert!(tables.iter().any(|name| name == expected), "升级后缺少 {expected}");
    }
    assert!(list_request_collections().expect("collections").is_empty());

    create_request_environment("env-1", "测试环境", 1000).expect("create env");
    create_request_collection("col-1", "旧库新增分组", 1000).expect("create collection");
    close_db();
    init_db(Some(&path)).expect("upgrade twice is idempotent");
    assert_eq!(get_task("legacy-task").expect("task").expect("kept").updated_at, 111);
    assert_eq!(list_request_environments().expect("envs").len(), 1);
    assert_eq!(list_request_collections().expect("collections").len(), 1);
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 分组 / 已保存接口
// ---------------------------------------------------------------------------

fn draft_json(env_id: Option<&str>, url: &str) -> String {
    json!({
        "schemaVersion": 1,
        "http": {
            "schemaVersion": 1,
            "source": "manual",
            "method": "POST",
            "url": url,
            "environmentId": env_id,
            "headers": [{ "id": "h1", "name": "X-Test", "value": "1", "enabled": true }]
        }
    })
    .to_string()
}

#[test]
fn collections_crud_saved_requests_version_conflict_and_group_delete_keep_history() {
    let _guard = DB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = temp_dir();
    init(&dir);

    let first = create_request_collection("col-a", "用户中心", 1000).expect("create a");
    assert_eq!(first.sort_order, 0);
    assert_eq!(first.request_count, 0);
    let second = create_request_collection("col-b", "订单中心", 1001).expect("create b");
    assert_eq!(second.sort_order, 1, "新分组追加在末尾");
    let listed = list_request_collections().expect("list");
    assert_eq!(
        listed.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        vec!["col-a", "col-b"]
    );

    // 更新名称与排序；不存在返回 None。
    let renamed = update_request_collection("col-a", Some("用户"), Some(9), 1002)
        .expect("update")
        .expect("exists");
    assert_eq!(renamed.name, "用户");
    assert_eq!(renamed.sort_order, 9);
    assert!(update_request_collection("missing", Some("x"), None, 1003).expect("update").is_none());

    // 新建接口：版本从 1 开始；不存在的分组拒绝。
    let created = create_saved_request(
        "req-1",
        Some("col-a"),
        "查询用户",
        "备注",
        "POST",
        "http://127.0.0.1:1/users",
        &draft_json(None, "http://127.0.0.1:1/users"),
        2000,
    )
    .expect("create saved");
    let SavedRequestWriteOutcome::Written(created) = created else {
        panic!("expected written");
    };
    assert_eq!(created.summary.version, 1);
    assert_eq!(created.summary.collection_id.as_deref(), Some("col-a"));
    assert_eq!(created.summary.notes, "备注");

    let missing_collection = create_saved_request(
        "req-bad",
        Some("no-such-col"),
        "x",
        "",
        "GET",
        "http://127.0.0.1:1/",
        &draft_json(None, "http://127.0.0.1:1/"),
        2000,
    )
    .expect("create saved");
    assert!(matches!(
        missing_collection,
        SavedRequestWriteOutcome::CollectionNotFound
    ));

    // 未分组接口 + 列表筛选/搜索（Like 特殊字符按字面匹配）。
    create_saved_request(
        "req-2",
        None,
        "100% 命中",
        "包含 percent",
        "GET",
        "http://127.0.0.1:1/orders",
        &draft_json(None, "http://127.0.0.1:1/orders"),
        2001,
    )
    .expect("create ungrouped");
    assert_eq!(list_saved_requests(None, None).expect("all").len(), 2);
    assert_eq!(list_saved_requests(None, Some("col-a")).expect("col").len(), 1);
    assert_eq!(list_saved_requests(None, Some("none")).expect("none").len(), 1);
    assert_eq!(list_saved_requests(Some("orders"), None).expect("q url").len(), 1);
    assert_eq!(list_saved_requests(Some("percent"), None).expect("q notes").len(), 1);
    assert_eq!(list_saved_requests(Some("100%"), None).expect("literal %").len(), 1);
    assert_eq!(
        list_saved_requests(Some("%"), None).expect("literal percent only").len(),
        1,
        "% 不能当通配符"
    );
    assert!(list_saved_requests(Some("不存在"), None).expect("q miss").is_empty());

    // 版本冲突：旧版本 1 更新失败，返回当前行；成功更新 version+1。
    let conflict = update_saved_request(
        "req-1",
        99,
        &SavedRequestUpdate {
            name: Some("不应写入"),
            ..Default::default()
        },
        3000,
    )
    .expect("update");
    let SavedRequestWriteOutcome::VersionConflict(current) = conflict else {
        panic!("expected version conflict");
    };
    assert_eq!(current.summary.version, 1);
    assert_eq!(current.summary.name, "查询用户");

    let updated = update_saved_request(
        "req-1",
        1,
        &SavedRequestUpdate {
            name: Some("查询用户 v2"),
            notes: Some("新备注"),
            collection_id: Some(Some("col-b")),
            draft_json: Some(&draft_json(None, "http://127.0.0.1:1/users/42")),
            method: Some("POST"),
            url: Some("http://127.0.0.1:1/users/42"),
        },
        3001,
    )
    .expect("update");
    let SavedRequestWriteOutcome::Written(updated) = updated else {
        panic!("expected written");
    };
    assert_eq!(updated.summary.version, 2);
    assert_eq!(updated.summary.name, "查询用户 v2");
    assert_eq!(updated.summary.collection_id.as_deref(), Some("col-b"));
    assert!(updated.draft_json.contains("users/42"));

    // collectionId 显式 null 移到未分组（与「未传」区分）。
    let ungrouped = update_saved_request(
        "req-1",
        2,
        &SavedRequestUpdate {
            collection_id: Some(None),
            ..Default::default()
        },
        3002,
    )
    .expect("update");
    let SavedRequestWriteOutcome::Written(ungrouped) = ungrouped else {
        panic!("expected written");
    };
    assert_eq!(ungrouped.summary.collection_id, None);
    assert_eq!(ungrouped.summary.version, 3);

    // 删除分组：组内接口移到未分组，不删除接口与历史。
    update_saved_request(
        "req-2",
        1,
        &SavedRequestUpdate {
            collection_id: Some(Some("col-a")),
            ..Default::default()
        },
        3003,
    )
    .expect("move to col-a");
    insert_pending_history("hist-1", "attempt-1", 4000);
    let moved = delete_request_collection("col-a", 4001).expect("delete col").expect("exists");
    assert_eq!(moved, 1);
    let req2 = get_saved_request("req-2").expect("read").expect("kept");
    assert_eq!(req2.summary.collection_id, None, "删除分组后接口移到未分组");
    assert_eq!(
        req2.summary.version, 3,
        "删除分组移动接口时 version=version+1（移动前 2 → 3，与 force 删环境一致）"
    );
    assert!(get_request_history("hist-1").expect("history").is_some(), "删除分组不影响历史");
    assert!(delete_request_collection("col-a", 4002).expect("delete").is_none());

    // 删除接口：历史保留（仅字符串引用）。
    let saved_for_history = get_saved_request("req-1").expect("read").expect("exists");
    assert_eq!(saved_for_history.summary.version, 3);
    assert!(delete_saved_request("req-1").expect("delete"));
    assert!(get_saved_request("req-1").expect("read").is_none());
    assert!(get_request_history("hist-1").expect("history").is_some());
    assert!(!delete_saved_request("req-1").expect("delete again"));
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 环境 / 变量
// ---------------------------------------------------------------------------

fn variable(id: Option<&str>, name: &str, value: &str, kind: &str) -> RequestVariableInput {
    RequestVariableInput {
        id: id.map(str::to_string),
        name: name.to_string(),
        value: value.to_string(),
        value_type: kind.to_string(),
    }
}

#[test]
fn environments_and_variables_generate_ids_keep_uniqueness_and_protect_references() {
    let _guard = DB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = temp_dir();
    init(&dir);

    let EnvironmentWriteOutcome::Written(env_a) =
        create_request_environment("env-a", "测试环境", 1000).expect("create")
    else {
        panic!("expected written");
    };
    assert_eq!(env_a.version, 1);
    assert_eq!(env_a.variable_count, 0);
    assert_eq!(env_a.saved_request_count, 0);
    assert!(matches!(
        create_request_environment("env-dup", "测试环境", 1001).expect("dup"),
        EnvironmentWriteOutcome::NameTaken
    ));
    let EnvironmentWriteOutcome::Written(env_b) =
        create_request_environment("env-b", "生产环境", 1002).expect("create")
    else {
        panic!("expected written");
    };
    assert_eq!(env_b.name, "生产环境");

    // 变量批量替换：保留 id、生成缺失 id、按顺序返回。
    let next = AtomicU32::new(0);
    let new_id = || format!("gen-{}", next.fetch_add(1, Ordering::SeqCst));
    let global = replace_request_variables(
        "global",
        None,
        &[
            variable(None, "baseUrl", "http://127.0.0.1:1", "string"),
            variable(Some("g-token"), "token", "abc", "string"),
        ],
        2000,
        &new_id,
    )
    .expect("global vars");
    assert_eq!(global.len(), 2);
    assert_eq!(global[0].sort_order, 0);
    assert_eq!(global[0].name, "baseUrl");
    assert_eq!(global[1].id, "g-token", "已有 id 保留");
    let generated_id = global[0].id.clone();
    assert!(generated_id.starts_with("gen-"));

    // 再次替换：保留 g-token 与新 id；删除 baseUrl 时只保留提交的项。
    let global2 = replace_request_variables(
        "global",
        None,
        &[
            variable(Some("g-token"), "token", "abc2", "string"),
            variable(Some(&generated_id), "baseUrl", "http://127.0.0.1:2", "string"),
            variable(None, "retries", "3", "number"),
        ],
        2001,
        &new_id,
    )
    .expect("global vars 2");
    assert_eq!(global2.len(), 3);
    assert_eq!(global2[0].id, "g-token");
    assert_eq!(global2[0].value, "abc2");
    assert_eq!(global2[1].id, generated_id);
    assert_eq!(global2[2].name, "retries");

    // 环境变量与全局同名允许；同一作用域重名被表达式唯一索引拒绝。
    let environment_vars = replace_request_variables(
        "environment",
        Some("env-a"),
        &[
            variable(None, "token", "env-token", "string"),
            variable(None, "enabled", "true", "boolean"),
        ],
        2002,
        &new_id,
    )
    .expect("env vars");
    assert_eq!(environment_vars.len(), 2);
    assert_eq!(environment_vars[0].environment_id.as_deref(), Some("env-a"));
    assert_eq!(environment_vars[0].name, "token");
    let dup = replace_request_variables(
        "environment",
        Some("env-a"),
        &[
            variable(None, "token", "a", "string"),
            variable(None, "token", "b", "string"),
        ],
        2003,
        &new_id,
    );
    assert!(dup.is_err(), "同作用域重名必须被唯一索引拒绝");
    // 失败事务不得清空原来那组变量。
    let still_there = list_request_variables("environment", Some("env-a")).expect("list");
    assert_eq!(still_there.len(), 2);
    assert_eq!(still_there[0].value, "env-token");

    // 直接 SQL 插入重复名称同样被索引拦住（表达式索引 + COALESCE）。
    let direct_dup = with_connection(|conn| {
        let changed = conn.execute(
            "INSERT INTO request_variables (id, scope, environment_id, name, value, value_type, sort_order, created_at, updated_at)
             VALUES ('dup-id', 'environment', 'env-a', 'token', 'x', 'string', 9, 1, 1)",
            [],
        )?;
        Ok(changed)
    });
    assert!(direct_dup.is_err(), "表达式唯一索引必须生效");
    // 不同环境允许同名。
    replace_request_variables(
        "environment",
        Some("env-b"),
        &[variable(None, "token", "b-token", "string")],
        2004,
        &new_id,
    )
    .expect("env-b vars");

    // 环境改名 + 版本冲突。
    let EnvironmentWriteOutcome::Written(renamed) =
        update_request_environment("env-a", Some("测试环境 2"), Some(1), 3000).expect("rename")
    else {
        panic!("expected written");
    };
    assert_eq!(renamed.name, "测试环境 2");
    assert_eq!(renamed.version, 2);
    assert!(matches!(
        update_request_environment("env-a", Some("不应写入"), Some(1), 3001).expect("conflict"),
        EnvironmentWriteOutcome::VersionConflict(_)
    ));
    assert!(matches!(
        update_request_environment("env-a", Some("生产环境"), None, 3002).expect("taken"),
        EnvironmentWriteOutcome::NameTaken
    ));
    assert!(matches!(
        update_request_environment("missing", Some("x"), None, 3003).expect("missing"),
        EnvironmentWriteOutcome::NotFound
    ));

    // 引用保护：已保存接口的草稿引用 env-a。
    create_saved_request(
        "req-env",
        None,
        "引用环境的接口",
        "",
        "GET",
        "{{baseUrl}}/users",
        &draft_json(Some("env-a"), "{{baseUrl}}/users"),
        4000,
    )
    .expect("create saved");
    let environments = list_request_environments().expect("list envs");
    let listed_a = environments.iter().find(|row| row.id == "env-a").expect("env-a");
    assert_eq!(listed_a.saved_request_count, 1);
    assert_eq!(listed_a.variable_count, 2);

    // 历史引用环境快照，不受 force 删除影响。
    insert_pending_history("hist-env", "attempt-env", 4100);
    let finish = history_finish("success", true, Some(200), None);
    finish_request_history("hist-env", &finish).expect("finish history");

    assert!(matches!(
        delete_request_environment("env-a", false, 5000).expect("delete without force"),
        EnvironmentDeleteOutcome::InUse { saved_requests: 1 }
    ));
    let EnvironmentDeleteOutcome::Deleted { affected_requests } =
        delete_request_environment("env-a", true, 5001).expect("force delete")
    else {
        panic!("expected deleted");
    };
    assert_eq!(affected_requests, 1);
    assert!(get_request_environment("env-a").expect("env").is_none());
    assert!(
        list_request_variables("environment", Some("env-a")).expect("vars").is_empty(),
        "force 删除环境时一并删除其变量"
    );
    let saved = get_saved_request("req-env").expect("saved").expect("kept");
    assert_eq!(saved.summary.version, 2, "force 删除引用环境时接口 version+1");
    let draft: serde_json::Value = serde_json::from_str(&saved.draft_json).expect("draft json");
    assert!(draft["http"]["environmentId"].is_null(), "引用环境的草稿置 null");
    let hist = get_request_history("hist-env").expect("history").expect("kept");
    assert_eq!(hist.summary.outcome, "success");
    // 全局变量与另一个环境的变量不受影响。
    assert_eq!(list_request_variables("global", None).expect("global").len(), 3);
    assert_eq!(
        list_request_variables("environment", Some("env-b")).expect("env-b").len(),
        1
    );
    // 不存在的环境写变量 → 稳定错误标记。
    let missing = replace_request_variables(
        "environment",
        Some("no-such-env"),
        &[variable(None, "x", "1", "string")],
        6000,
        &new_id,
    );
    assert_eq!(missing.expect_err("missing env").0, ENVIRONMENT_NOT_FOUND_ERROR);
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 历史：分页 / 搜索 / 置顶 / 详情 / 删除 / 清理 / 恢复
// ---------------------------------------------------------------------------

fn insert_pending_history(id: &str, attempt_id: &str, created_at: i64) {
    insert_request_history_pending(&RequestHistoryPending {
        id: id.to_string(),
        attempt_id: attempt_id.to_string(),
        created_at,
        source: "debug".to_string(),
        task_id: None,
        saved_request_id: None,
        name: format!("name-{id}"),
        method: "GET".to_string(),
        url: format!("http://127.0.0.1:1/{id}"),
        draft_json: "{}".to_string(),
        variable_snapshot_json: "{}".to_string(),
    })
    .expect("pending history");
}

fn history_finish(
    outcome: &str,
    sent: bool,
    status: Option<i64>,
    matched: Option<bool>,
) -> RequestHistoryFinish {
    let skipped = outcome == "skipped";
    let error = if outcome == "failed" {
        Some("connection refused".to_string())
    } else {
        None
    };
    RequestHistoryFinish {
        finished_at: 9000,
        method: "GET".to_string(),
        url: "http://127.0.0.1:1/final".to_string(),
        status,
        duration_ms: Some(12),
        sent,
        matched,
        skipped,
        outcome: outcome.to_string(),
        error,
        draft_json: r#"{"schemaVersion":1,"http":{"url":"http://127.0.0.1:1/final"}}"#.to_string(),
        variable_snapshot_json: r#"{"environmentId":null,"entries":[],"takenAt":1}"#.to_string(),
        resolved_json: r#"{"main":{"method":"GET","url":"http://127.0.0.1:1/final"}}"#.to_string(),
        summary_json: r#"{"matched":true,"status":200,"totalMs":12}"#.to_string(),
        steps_json: r#"[{"key":"main","status":"ok"}]"#.to_string(),
        response_body: Some("hello world".to_string()),
        response_headers_json: Some(r#"{"content-type":"text/plain"}"#.to_string()),
        request_headers_json: Some(r#"{"X-Test":"1"}"#.to_string()),
        request_body: Some("request-body".to_string()),
        truncated: false,
        body_bytes: 11,
        steps_bytes: 27,
    }
}

fn insert_finished_history(
    id: &str,
    created_at: i64,
    source: &str,
    task_id: Option<&str>,
    saved_request_id: Option<&str>,
    name: &str,
    method: &str,
    outcome: &str,
) {
    insert_request_history_pending(&RequestHistoryPending {
        id: id.to_string(),
        attempt_id: format!("attempt-{id}"),
        created_at,
        source: source.to_string(),
        task_id: task_id.map(str::to_string),
        saved_request_id: saved_request_id.map(str::to_string),
        name: name.to_string(),
        method: method.to_string(),
        url: format!("http://127.0.0.1:1/{name}"),
        draft_json: "{}".to_string(),
        variable_snapshot_json: "{}".to_string(),
    })
    .expect("pending");
    let mut finish = history_finish(
        outcome,
        outcome != "skipped",
        if outcome == "condition_miss" { Some(404) } else { Some(200) },
        Some(outcome == "success"),
    );
    finish.finished_at = created_at + 5;
    finish.method = method.to_string();
    finish.url = format!("http://127.0.0.1:1/{name}");
    finish_request_history(id, &finish).expect("finish");
}

#[test]
fn history_listing_is_summary_only_search_filters_paginates_and_orders_pins() {
    let _guard = DB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = temp_dir();
    init(&dir);

    // 25 条成功历史（created_at 递增），外加不同来源/方法/关联/结果各一条。
    for index in 0..25 {
        insert_finished_history(
            &format!("h-{index:02}"),
            10_000 + index as i64,
            "debug",
            None,
            None,
            &format!("查询用户 {index:02}"),
            if index % 2 == 0 { "GET" } else { "POST" },
            "success",
        );
    }
    insert_finished_history("h-miss", 20_000, "history", Some("task-a"), Some("saved-a"), "订单详情", "POST", "condition_miss");
    insert_finished_history("h-fail", 20_001, "task", Some("task-a"), Some("saved-a"), "失败请求", "DELETE", "failed");
    insert_finished_history("h-skip", 20_002, "saved", None, Some("saved-a"), "100% 命中", "GET", "skipped");

    // 默认分页：page=1, pageSize=10，按时间倒序稳定，摘要不含正文。
    let page1 = list_request_history(&RequestHistoryQuery {
        page: 1,
        page_size: 10,
        ..Default::default()
    })
    .expect("page 1");
    assert_eq!(page1.total, 28);
    assert_eq!(page1.items.len(), 10);
    assert!(page1.has_more);
    assert_eq!(page1.page, 1);
    assert_eq!(page1.page_size, 10);
    assert_eq!(page1.items[0].id, "h-skip");
    assert_eq!(page1.items[1].id, "h-fail");
    assert_eq!(page1.items[2].id, "h-miss");
    assert_eq!(page1.items[3].id, "h-24");

    let page3 = list_request_history(&RequestHistoryQuery {
        page: 3,
        page_size: 10,
        ..Default::default()
    })
    .expect("page 3");
    assert_eq!(page3.items.len(), 8);
    assert!(!page3.has_more);
    let page4 = list_request_history(&RequestHistoryQuery {
        page: 4,
        page_size: 10,
        ..Default::default()
    })
    .expect("page 4");
    assert!(page4.items.is_empty());
    assert!(!page4.has_more);

    // 分页大小被夹到 1..=100，页码最小 1。
    let clamped = list_request_history(&RequestHistoryQuery {
        page: 0,
        page_size: 1000,
        ..Default::default()
    })
    .expect("clamped");
    assert_eq!(clamped.page, 1);
    assert_eq!(clamped.page_size, 100);
    assert_eq!(clamped.items.len(), 28);
    // 极端页码：DB 层 offset 用饱和运算，不 panic、不溢出（API 层另行限制 1..=1_000_000）。
    let extreme = list_request_history(&RequestHistoryQuery {
        page: i64::MAX,
        page_size: 100,
        ..Default::default()
    })
    .expect("extreme page");
    assert!(extreme.items.is_empty(), "i64::MAX 页码不应溢出或返回记录");
    assert!(!extreme.has_more);
    assert_eq!(extreme.page, i64::MAX);
    let upper = list_request_history(&RequestHistoryQuery {
        page: 1_000_000,
        page_size: 100,
        ..Default::default()
    })
    .expect("upper page");
    assert!(upper.items.is_empty());
    assert!(!upper.has_more);

    // 搜索：名称/方法/URL；Like 的 % 按字面。
    let by_name = list_request_history(&RequestHistoryQuery {
        page: 1,
        page_size: 20,
        q: Some("订单".to_string()),
        ..Default::default()
    })
    .expect("q name");
    assert_eq!(by_name.items.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), vec!["h-miss"]);
    let by_url = list_request_history(&RequestHistoryQuery {
        page: 1,
        page_size: 20,
        q: Some("失败请求".to_string()),
        ..Default::default()
    })
    .expect("q url");
    assert_eq!(by_url.items.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), vec!["h-fail"]);
    let literal_percent = list_request_history(&RequestHistoryQuery {
        page: 1,
        page_size: 20,
        q: Some("100%".to_string()),
        ..Default::default()
    })
    .expect("q percent");
    assert_eq!(
        literal_percent.items.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        vec!["h-skip"],
        "% 不能匹配所有记录"
    );
    let only_percent = list_request_history(&RequestHistoryQuery {
        page: 1,
        page_size: 20,
        q: Some("%".to_string()),
        ..Default::default()
    })
    .expect("q lone percent");
    assert_eq!(only_percent.total, 1);
    let by_method = list_request_history(&RequestHistoryQuery {
        page: 1,
        page_size: 50,
        method: Some("delete".to_string()),
        ..Default::default()
    })
    .expect("q method");
    assert_eq!(by_method.items.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), vec!["h-fail"]);

    // 过滤：taskId / savedRequestId / source / outcome / 时间范围。
    let by_task = list_request_history(&RequestHistoryQuery {
        page: 1,
        page_size: 20,
        task_id: Some("task-a".to_string()),
        ..Default::default()
    })
    .expect("task filter");
    assert_eq!(by_task.total, 2);
    let by_saved = list_request_history(&RequestHistoryQuery {
        page: 1,
        page_size: 20,
        saved_request_id: Some("saved-a".to_string()),
        ..Default::default()
    })
    .expect("saved filter");
    assert_eq!(by_saved.total, 3);
    let by_source = list_request_history(&RequestHistoryQuery {
        page: 1,
        page_size: 20,
        source: Some("task".to_string()),
        ..Default::default()
    })
    .expect("source filter");
    assert_eq!(by_source.items.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), vec!["h-fail"]);
    let by_outcome = list_request_history(&RequestHistoryQuery {
        page: 1,
        page_size: 20,
        outcome: Some("condition_miss".to_string()),
        ..Default::default()
    })
    .expect("outcome filter");
    assert_eq!(by_outcome.items.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), vec!["h-miss"]);
    let by_time = list_request_history(&RequestHistoryQuery {
        page: 1,
        page_size: 20,
        from: Some(20_000),
        to: Some(20_001),
        ..Default::default()
    })
    .expect("time filter");
    assert_eq!(by_time.total, 2);

    // 置顶：只改 pinned_at；默认排序置顶优先（pinned_at DESC），置顶区外仍按时间倒序。
    let pinned_old = set_request_history_pinned("h-01", true, 30_000)
        .expect("pin")
        .expect("exists");
    assert_eq!(pinned_old.pinned_at, Some(30_000));
    set_request_history_pinned("h-03", true, 30_500).expect("pin 2");
    // 重复置顶保留原置顶时间，排序稳定。
    let again = set_request_history_pinned("h-01", true, 99_999)
        .expect("pin again")
        .expect("exists");
    assert_eq!(again.pinned_at, Some(30_000));

    let pinned_first = list_request_history(&RequestHistoryQuery {
        page: 1,
        page_size: 5,
        ..Default::default()
    })
    .expect("pinned order");
    assert_eq!(
        pinned_first.items.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        vec!["h-03", "h-01", "h-skip", "h-fail", "h-miss"],
        "置顶优先：后置顶的 h-03 在前；其余按时间倒序"
    );
    let time_order = list_request_history(&RequestHistoryQuery {
        page: 1,
        page_size: 3,
        sort: Some("time".to_string()),
        ..Default::default()
    })
    .expect("time order");
    assert_eq!(
        time_order.items.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        vec!["h-skip", "h-fail", "h-miss"],
        "sort=time 忽略置顶"
    );
    let only_pinned = list_request_history(&RequestHistoryQuery {
        page: 1,
        page_size: 10,
        pinned_only: true,
        ..Default::default()
    })
    .expect("pinned only");
    assert_eq!(only_pinned.total, 2);
    // pinned 筛选 + 搜索 + 分页组合。
    let pinned_search = list_request_history(&RequestHistoryQuery {
        page: 1,
        page_size: 10,
        pinned_only: true,
        q: Some("查询用户 03".to_string()),
        ..Default::default()
    })
    .expect("pinned search");
    assert_eq!(pinned_search.total, 1);
    assert_eq!(pinned_search.items[0].id, "h-03");

    // 摘要字段只来自列表查询，正文只在详情读取。
    let detail = get_request_history("h-fail").expect("detail").expect("exists");
    assert_eq!(detail.summary.outcome, "failed");
    assert_eq!(detail.summary.sent, 1);
    assert_eq!(detail.summary.matched, Some(0));
    assert_eq!(detail.summary.status, Some(200));
    assert_eq!(detail.response_body.as_deref(), Some("hello world"));
    assert_eq!(detail.request_body.as_deref(), Some("request-body"));
    assert_eq!(detail.request_headers_json.as_deref(), Some(r#"{"X-Test":"1"}"#));
    assert_eq!(detail.response_headers_json.as_deref(), Some(r#"{"content-type":"text/plain"}"#));
    assert!(detail.draft_json.contains("http://127.0.0.1:1/final"));
    assert!(detail.steps_json.contains("\"main\""));
    assert!(detail.summary_json.contains("\"matched\":true"));
    assert!(detail.variable_snapshot_json.contains("takenAt"));
    assert!(detail.resolved_json.contains("http://127.0.0.1:1/final"));
    let by_attempt = get_request_history_by_attempt("attempt-h-fail").expect("by attempt").expect("exists");
    assert_eq!(by_attempt.summary.id, "h-fail");
    assert!(get_request_history("missing").expect("detail").is_none());

    // 取消置顶后排序恢复时间序。
    let unpinned = set_request_history_pinned("h-01", false, 31_000)
        .expect("unpin")
        .expect("exists");
    assert_eq!(unpinned.pinned_at, None);
    assert!(set_request_history_pinned("missing", true, 31_000).expect("pin").is_none());
    cleanup(&dir);
}

#[test]
fn history_delete_respects_pinned_confirmation_and_cleanup_is_scoped_transactional() {
    let _guard = DB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = temp_dir();
    init(&dir);

    // 旧正式数据：任务、正式日志、旧 test_runs，用来验证清理绝不触碰。
    create_task(&task_input("正式任务"), "task-official", 1000).expect("create task");
    insert_log(&NewLogInput {
        task_id: "task-official".to_string(),
        executed_at: 1500,
        request_url: Some("http://127.0.0.1:1/official".to_string()),
        request_method: Some("GET".to_string()),
        response_status: Some(200),
        kind: Some(jitter_core::types::LogKind::Task),
        ..Default::default()
    })
    .expect("insert log");
    insert_test_run("task-official", true, "{}", "[]", 1600).expect("insert test run");

    // 历史：3 条旧（其中 1 条置顶），3 条新；按来源/任务/接口区分。
    insert_finished_history("old-1", 1_000, "debug", None, None, "旧一", "GET", "success");
    insert_finished_history("old-2", 2_000, "task", Some("task-official"), None, "旧二", "GET", "success");
    insert_finished_history("old-3-pinned", 3_000, "debug", None, None, "旧三", "GET", "success");
    insert_finished_history("new-1", 9_000_000, "debug", None, None, "新一", "GET", "success");
    insert_finished_history("new-2", 9_000_001, "history", None, Some("saved-x"), "新二", "GET", "success");
    insert_finished_history("new-3", 9_000_002, "debug", None, None, "新三", "GET", "success");
    set_request_history_pinned("old-3-pinned", true, 3_100).expect("pin");

    // 删除：置顶需要 confirm_pinned；不存在 404；普通直接删除。
    assert_eq!(
        delete_request_history("old-3-pinned", false).expect("delete pinned"),
        HistoryDeleteOutcome::PinnedConfirmRequired
    );
    assert!(get_request_history("old-3-pinned").expect("still there").is_some());
    assert_eq!(
        delete_request_history("missing", false).expect("delete missing"),
        HistoryDeleteOutcome::NotFound
    );
    assert_eq!(
        delete_request_history("old-1", false).expect("delete normal"),
        HistoryDeleteOutcome::Deleted
    );
    assert!(get_request_history("old-1").expect("deleted").is_none());

    // 清理预览：默认口径 before=now-180d 由 API 解析，这里直接给 before=5_000。
    let scope = RequestHistoryCleanupScope {
        before: Some(5_000),
        ..Default::default()
    };
    let preview = preview_request_history_cleanup(&scope).expect("preview");
    assert_eq!(preview.count, 1, "old-2 待删；旧置顶 excluded；old-1 已删除");
    assert_eq!(preview.pinned_excluded, 1);
    assert!(preview.bytes > 0, "bytes 应统计待删行的大字段");
    assert_eq!(preview.oldest_created_at, Some(2_000));
    assert_eq!(preview.newest_created_at, Some(2_000));

    // 按来源/任务/接口过滤 + all（before=None）时也不含置顶。
    let scope_source = RequestHistoryCleanupScope {
        before: Some(5_000),
        source: Some("debug".to_string()),
        ..Default::default()
    };
    let preview_source = preview_request_history_cleanup(&scope_source).expect("preview source");
    assert_eq!(preview_source.count, 0);
    assert_eq!(preview_source.pinned_excluded, 1);
    let scope_all = RequestHistoryCleanupScope {
        before: None,
        ..Default::default()
    };
    let preview_all = preview_request_history_cleanup(&scope_all).expect("preview all");
    assert_eq!(preview_all.count, 4, "new-1/2/3 与 old-2（old-1 已删，置顶排除）");
    assert_eq!(preview_all.pinned_excluded, 1);

    // includePinned 时置顶也进入待删集合。
    let scope_with_pinned = RequestHistoryCleanupScope {
        before: Some(5_000),
        include_pinned: true,
        ..Default::default()
    };
    let preview_with_pinned = preview_request_history_cleanup(&scope_with_pinned).expect("preview pin");
    assert_eq!(preview_with_pinned.count, 2);
    assert_eq!(preview_with_pinned.pinned_excluded, 0);

    // 实际清理：按 before=5000 且排除置顶。
    let result = cleanup_request_history(&scope).expect("cleanup");
    assert_eq!(result.deleted, preview.count);
    assert_eq!(result.bytes, preview.bytes);
    assert_eq!(result.pinned_excluded, 1);
    assert!(get_request_history("old-2").expect("deleted").is_none());
    assert!(get_request_history("old-3-pinned").expect("pinned kept").is_some());
    assert_eq!(
        list_request_history(&RequestHistoryQuery {
            page: 1,
            page_size: 50,
            ..Default::default()
        })
        .expect("remaining")
        .total,
        4
    );

    // 按任务清理不影响正式表。
    let scope_task = RequestHistoryCleanupScope {
        before: None,
        task_id: Some("task-official".to_string()),
        include_pinned: true,
        ..Default::default()
    };
    let cleanup_task = cleanup_request_history(&scope_task).expect("cleanup by task");
    assert_eq!(cleanup_task.deleted, 0, "old-2 已被上一步清理");
    // 新建一条同任务历史再清理，确认只删历史。
    insert_finished_history("task-hist", 9_000_010, "task", Some("task-official"), None, "任务历史", "GET", "success");
    let cleanup_task = cleanup_request_history(&scope_task).expect("cleanup by task 2");
    assert_eq!(cleanup_task.deleted, 1);

    // 正式日志 / test_runs / 任务完全不受清理影响。
    assert_eq!(list_log_summaries("task-official", 10, None, None, LogOutcome::All).expect("logs").len(), 1);
    assert_eq!(list_test_runs("task-official", 10).expect("runs").len(), 1);
    assert!(get_task("task-official").expect("task").is_some());

    // 删除任务：旧约定删 logs/test_runs，但独立调试历史不删。
    insert_finished_history("task-history-keeper", 9_000_020, "task", Some("task-official"), None, "保留历史", "GET", "success");
    let outcome = delete_task("task-official").expect("delete task");
    assert!(outcome.deleted);
    assert_eq!(outcome.deleted_logs, 1);
    assert_eq!(outcome.deleted_test_runs, 1);
    assert!(
        get_request_history("task-history-keeper").expect("history").is_some(),
        "删除任务绝不删除 task_id 关联的调试历史"
    );
    cleanup(&dir);
}

#[test]
fn unfinished_history_is_marked_interrupted_on_restart_and_never_resent() {
    let _guard = DB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = temp_dir();
    let path = init(&dir);

    insert_pending_history("pending-1", "attempt-pending", 5000);
    insert_pending_history("pending-2", "attempt-pending-2", 5001);
    insert_finished_history("done-1", 5002, "debug", None, None, "已完成", "GET", "success");
    // 已有 error 的未完成记录：恢复时保留原错误，只补 outcome/finished_at。
    insert_pending_history("pending-3", "attempt-pending-3", 5003);
    with_connection(|conn| {
        Ok(conn.execute(
            "UPDATE request_history SET error = '已写入的部分错误' WHERE id = 'pending-3'",
            [],
        )?)
    })
    .expect("seed error");

    // 模拟进程重启：关库再 init_db。
    close_db();
    init_db(Some(&path)).expect("restart");

    for id in ["pending-1", "pending-2"] {
        let detail = get_request_history(id).expect("detail").expect("exists");
        assert_eq!(detail.summary.outcome, "interrupted");
        assert_eq!(detail.summary.sent, 0);
        assert!(detail.summary.finished_at.is_some(), "恢复时必须补 finished_at");
        assert_eq!(
            detail.summary.error.as_deref(),
            Some("程序异常退出，结果未知；不会自动补发")
        );
    }
    let pending_3 = get_request_history("pending-3").expect("detail").expect("exists");
    assert_eq!(pending_3.summary.outcome, "interrupted");
    assert_eq!(pending_3.summary.error.as_deref(), Some("已写入的部分错误"));
    let done = get_request_history("done-1").expect("detail").expect("exists");
    assert_eq!(done.summary.outcome, "success", "已完成记录不得被恢复覆盖");

    // 重复 init 不再改写 finished_at（幂等）。
    let finished_before = get_request_history("pending-1").expect("detail").expect("exists").summary.finished_at;
    close_db();
    init_db(Some(&path)).expect("restart 2");
    let finished_after = get_request_history("pending-1").expect("detail").expect("exists").summary.finished_at;
    assert_eq!(finished_before, finished_after);

    // 已完成的 attempt 再次占位 → Existing（API 据此返回 duplicate，不重复执行）。
    let outcome = insert_request_history_pending(&RequestHistoryPending {
        id: "another-id".to_string(),
        attempt_id: "attempt-pending".to_string(),
        created_at: 9999,
        source: "debug".to_string(),
        task_id: None,
        saved_request_id: None,
        name: "dup".to_string(),
        method: "GET".to_string(),
        url: "http://127.0.0.1:1/dup".to_string(),
        draft_json: "{}".to_string(),
        variable_snapshot_json: "{}".to_string(),
    })
    .expect("duplicate attempt");
    assert_eq!(outcome, RequestHistoryInsertOutcome::Existing);
    assert_eq!(
        list_request_history(&RequestHistoryQuery {
            page: 1,
            page_size: 50,
            ..Default::default()
        })
        .expect("list")
        .total,
        4,
        "attempt 幂等占位不得插入第二条"
    );
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 任务版本校验
// ---------------------------------------------------------------------------

#[test]
fn task_update_checked_enforces_expected_updated_at_and_keeps_old_behavior() {
    let _guard = DB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = temp_dir();
    init(&dir);

    let task = create_task(&task_input("版本任务"), "task-v", 1000).expect("create task");
    assert_eq!(task.updated_at, 1000);

    // 期望版本不匹配 → VersionConflict，返回当前行且不写入。
    let mut input = task_input("不应写入");
    input.name = "不应写入".to_string();
    let conflict = update_task_config_checked("task-v", &input, 2000, Some(999))
        .expect("checked update");
    match conflict {
        TaskUpdateOutcome::VersionConflict(current) => {
            assert_eq!(current.updated_at, 1000);
            assert_eq!(current.name, "版本任务");
        }
        _ => panic!("expected version conflict"),
    }
    assert_eq!(get_task("task-v").expect("get").expect("exists").name, "版本任务");

    // 版本匹配 → Updated，updated_at 前进。
    let updated = update_task_config_checked("task-v", &input, 2000, Some(1000))
        .expect("checked update");
    match updated {
        TaskUpdateOutcome::Updated(row) => {
            assert_eq!(row.name, "不应写入");
            assert_eq!(row.updated_at, 2000);
        }
        _ => panic!("expected updated"),
    }

    // 不传 expected（None）保持旧行为：直接更新。
    let mut old_style = task_input("旧客户端");
    old_style.name = "旧客户端".to_string();
    let updated = update_task_config_checked("task-v", &old_style, 3000, None)
        .expect("checked update");
    assert!(matches!(updated, TaskUpdateOutcome::Updated(row) if row.updated_at == 3000));
    assert_eq!(get_task("task-v").expect("get").expect("exists").name, "旧客户端");

    // 不存在 → NotFound。
    assert!(matches!(
        update_task_config_checked("missing", &old_style, 4000, Some(3000)).expect("missing"),
        TaskUpdateOutcome::NotFound
    ));
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// 配置新字段
// ---------------------------------------------------------------------------

#[test]
fn debug_body_limit_config_defaults_and_merges_independently() {
    let default = AppConfig::default();
    assert_eq!(default.log_body_limit_bytes, 100 * 1024);
    assert_eq!(DEFAULT_DEBUG_BODY_LIMIT_BYTES, 4 * 1024 * 1024);
    assert_eq!(default.debug_body_limit_bytes, 4_194_304);

    let merged = merge_config(
        &AppConfig::default(),
        &json!({ "logBodyLimitBytes": 1234, "debugBodyLimitBytes": 5678 }),
    )
    .expect("merge");
    assert_eq!(merged.log_body_limit_bytes, 1234);
    assert_eq!(merged.debug_body_limit_bytes, 5678);

    // 只配旧字段时新字段仍为默认 4 MiB（旧配置兼容）。
    let legacy = merge_config(&AppConfig::default(), &json!({ "logBodyLimitBytes": 2048 })).expect("merge");
    assert_eq!(legacy.log_body_limit_bytes, 2048);
    assert_eq!(legacy.debug_body_limit_bytes, 4_194_304);

    // 非法值忽略并保留默认。
    for bad in [json!("big"), json!(-1), json!(null), json!([1])] {
        let merged = merge_config(&AppConfig::default(), &json!({ "debugBodyLimitBytes": bad }))
            .expect("merge invalid");
        assert_eq!(merged.debug_body_limit_bytes, 4_194_304);
    }
}

// ---------------------------------------------------------------------------
// review 回归：B2 / B5 / B6 / B7 / B8
// ---------------------------------------------------------------------------

#[test]
fn pending_history_is_excluded_from_cleanup_and_delete_until_finished() {
    let _guard = DB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = temp_dir();
    init(&dir);
    let old = 1_000i64;
    // 在途 pending（含一条置顶）+ 一条已完成旧记录：时间条件/全量清理都不应碰 pending。
    insert_pending_history("pending-old", "attempt-pending-old", old);
    insert_pending_history("pending-pinned", "attempt-pending-pinned", old + 1);
    set_request_history_pinned("pending-pinned", true, old + 2).expect("pin pending");
    insert_finished_history("done-old", old + 3, "debug", None, None, "完成旧记录", "GET", "success");

    let preview = preview_request_history_cleanup(&RequestHistoryCleanupScope {
        before: Some(old + 100),
        ..Default::default()
    })
    .expect("preview before");
    assert_eq!(preview.count, 1, "只应命中已完成的 done-old，pending 不进清理范围");
    assert_eq!(preview.pinned_excluded, 0, "pending 置顶不算「置顶排除」");
    assert_eq!(preview.oldest_created_at, Some(old + 3));
    assert_eq!(preview.newest_created_at, Some(old + 3));

    let preview_all = preview_request_history_cleanup(&RequestHistoryCleanupScope {
        before: None,
        include_pinned: true,
        ..Default::default()
    })
    .expect("preview all");
    assert_eq!(preview_all.count, 1, "all + includePinned 也不得把 pending 纳入清理：{preview_all:?}");
    assert_eq!(preview_all.pinned_excluded, 0);

    // 单条删除 pending：即使确认置顶也拒绝，记录保留。
    assert_eq!(
        delete_request_history("pending-old", false).expect("delete pending"),
        HistoryDeleteOutcome::Pending
    );
    assert_eq!(
        delete_request_history("pending-pinned", true).expect("delete pinned pending"),
        HistoryDeleteOutcome::Pending
    );
    assert!(get_request_history("pending-old").expect("read").is_some());
    assert!(get_request_history("pending-pinned").expect("read").is_some());

    // 清理只删已完成记录；两条 pending 保持原样。
    let result = cleanup_request_history(&RequestHistoryCleanupScope {
        before: None,
        include_pinned: true,
        ..Default::default()
    })
    .expect("cleanup all");
    assert_eq!(result.deleted, 1);
    assert_eq!(result.pinned_excluded, 0);
    assert!(get_request_history("done-old").expect("read").is_none());
    assert_eq!(
        get_request_history("pending-old").expect("read").expect("kept").summary.outcome,
        "pending"
    );
    assert_eq!(
        get_request_history("pending-pinned").expect("read").expect("kept").summary.outcome,
        "pending"
    );

    // 占位仍在 → 在途记录收尾仍可正常留档（完成仍可留档），之后可删除。
    let finish = history_finish("success", true, Some(200), Some(true));
    assert!(
        finish_request_history("pending-old", &finish).expect("finish pending"),
        "pending 未被清理，收尾必须能写入"
    );
    let finished = get_request_history("pending-old").expect("read").expect("exists");
    assert_eq!(finished.summary.outcome, "success");
    assert_eq!(finished.summary.finished_at, Some(9000));
    assert_eq!(
        delete_request_history("pending-old", false).expect("delete finished"),
        HistoryDeleteOutcome::Deleted
    );
    assert!(get_request_history("pending-old").expect("read").is_none());

    // 已完成的置顶记录：恢复常规置顶规则（未确认拒绝、默认清理排除、includePinned 时删除）。
    let finish = history_finish("success", true, Some(200), Some(true));
    finish_request_history("pending-pinned", &finish).expect("finish pinned");
    assert_eq!(
        delete_request_history("pending-pinned", false).expect("pinned confirm"),
        HistoryDeleteOutcome::PinnedConfirmRequired
    );
    let preview = preview_request_history_cleanup(&RequestHistoryCleanupScope {
        before: None,
        ..Default::default()
    })
    .expect("preview after finish");
    assert_eq!(preview.count, 0);
    assert_eq!(preview.pinned_excluded, 1);
    let result = cleanup_request_history(&RequestHistoryCleanupScope {
        before: None,
        ..Default::default()
    })
    .expect("cleanup default");
    assert_eq!(result.deleted, 0);
    assert_eq!(result.pinned_excluded, 1);
    assert!(get_request_history("pending-pinned").expect("read").is_some());
    cleanup(&dir);
}

#[test]
fn saved_requests_validate_environment_references_inside_the_write() {
    let _guard = DB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = temp_dir();
    init(&dir);
    let EnvironmentWriteOutcome::Written(_) =
        create_request_environment("env-live", "现存环境", 1000).expect("create env")
    else {
        panic!("expected written");
    };
    let draft_with_env = |env: &str| draft_json(Some(env), "{{baseUrl}}/users");

    // 创建：引用不存在的环境 → EnvironmentNotFound，不落库。
    let outcome = create_saved_request(
        "req-bad",
        None,
        "坏引用",
        "",
        "GET",
        "{{baseUrl}}/users",
        &draft_with_env("env-missing"),
        1100,
    )
    .expect("create");
    assert!(
        matches!(outcome, SavedRequestWriteOutcome::EnvironmentNotFound),
        "创建时引用缺失环境必须拒绝：{outcome:?}"
    );
    assert!(
        get_saved_request("req-bad").expect("read").is_none(),
        "拒绝时不得写入半条记录"
    );

    // 空/空白 environmentId 视为无引用；合法环境允许。
    let empty_env_draft = draft_json(Some("  "), "http://127.0.0.1:1/no-env");
    let outcome = create_saved_request(
        "req-empty",
        None,
        "空引用",
        "",
        "GET",
        "http://127.0.0.1:1/no-env",
        &empty_env_draft,
        1101,
    )
    .expect("create");
    assert!(
        matches!(outcome, SavedRequestWriteOutcome::Written(_)),
        "空白 environmentId 不应被视为悬挂引用：{outcome:?}"
    );
    let outcome = create_saved_request(
        "req-ok",
        None,
        "现有环境",
        "",
        "GET",
        "{{baseUrl}}/users",
        &draft_with_env("env-live"),
        1102,
    )
    .expect("create");
    assert!(matches!(outcome, SavedRequestWriteOutcome::Written(_)));
    assert_eq!(get_saved_request("req-ok").expect("read").expect("exists").summary.version, 1);

    // 更新：新草稿引用不存在环境 → EnvironmentNotFound，版本/草稿不变。
    let bad_update = update_saved_request(
        "req-ok",
        1,
        &SavedRequestUpdate {
            draft_json: Some(&draft_with_env("env-missing")),
            method: Some("GET"),
            url: Some("{{baseUrl}}/users"),
            ..Default::default()
        },
        1200,
    )
    .expect("update");
    assert!(
        matches!(bad_update, SavedRequestWriteOutcome::EnvironmentNotFound),
        "更新时引用缺失环境必须拒绝：{bad_update:?}"
    );
    let unchanged = get_saved_request("req-ok").expect("read").expect("exists");
    assert_eq!(unchanged.summary.version, 1);
    assert_eq!(unchanged.draft_json, draft_with_env("env-live"));

    // 只改名称（不传 draft）沿用当前草稿引用校验，环境仍存在 → 正常写入。
    let renamed = update_saved_request(
        "req-ok",
        1,
        &SavedRequestUpdate {
            name: Some("现有环境 v2"),
            ..Default::default()
        },
        1201,
    )
    .expect("rename");
    assert!(matches!(renamed, SavedRequestWriteOutcome::Written(_)));
    assert_eq!(get_saved_request("req-ok").expect("read").expect("exists").summary.version, 2);

    // 环境被 force 删除：引用草稿置空、version+1；再用已删环境 id 保存 → 拒绝且不写入。
    let EnvironmentDeleteOutcome::Deleted { affected_requests } =
        delete_request_environment("env-live", true, 1300).expect("force delete")
    else {
        panic!("expected deleted");
    };
    assert_eq!(affected_requests, 1, "只有 req-ok 引用 env-live");
    let after_delete = get_saved_request("req-ok").expect("read").expect("exists");
    assert_eq!(after_delete.summary.version, 3, "force 删环境 version+1（2→3）");
    let deleted_draft: serde_json::Value =
        serde_json::from_str(&after_delete.draft_json).expect("draft json");
    assert!(deleted_draft["http"]["environmentId"].is_null());

    let stale_update = update_saved_request(
        "req-ok",
        3,
        &SavedRequestUpdate {
            draft_json: Some(&draft_with_env("env-live")),
            method: Some("POST"),
            url: Some("{{baseUrl}}/users"),
            ..Default::default()
        },
        1400,
    )
    .expect("stale env update");
    assert!(
        matches!(stale_update, SavedRequestWriteOutcome::EnvironmentNotFound),
        "环境删除后仍用旧 environmentId 保存必须拒绝：{stale_update:?}"
    );
    let still = get_saved_request("req-ok").expect("read").expect("exists");
    assert_eq!(still.summary.version, 3, "被拒绝的更新不得 bump version");
    assert_eq!(still.summary.method, "GET", "被拒绝的更新不得写入 method");

    // 清掉环境引用后可以正常保存（version+1）。
    let fixed = update_saved_request(
        "req-ok",
        3,
        &SavedRequestUpdate {
            draft_json: Some(&draft_json(None, "http://127.0.0.1:1/fixed")),
            method: Some("GET"),
            url: Some("http://127.0.0.1:1/fixed"),
            ..Default::default()
        },
        1500,
    )
    .expect("fixed update");
    assert!(matches!(fixed, SavedRequestWriteOutcome::Written(_)));
    assert_eq!(get_saved_request("req-ok").expect("read").expect("exists").summary.version, 4);
    cleanup(&dir);
}

#[test]
fn task_updated_at_is_strictly_monotonic_within_same_millisecond_and_across_scheduler_writes() {
    let _guard = DB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = temp_dir();
    init(&dir);
    let task = create_task(&task_input("单调任务"), "task-mono", 1000).expect("create");
    assert_eq!(task.updated_at, 1000);
    let mut input = task_input("单调任务");
    input.name = "单调任务".to_string();

    // 同一毫秒（now=1000）连续更新：updated_at 必须严格递增，而不是停在 1000。
    let first = update_task_config_checked("task-mono", &input, 1000, Some(1000)).expect("first");
    let TaskUpdateOutcome::Updated(first) = first else {
        panic!("expected updated: {first:?}");
    };
    assert_eq!(first.updated_at, 1001, "同毫秒更新必须 current+1");

    let stale = update_task_config_checked("task-mono", &input, 1000, Some(1000)).expect("stale");
    match stale {
        TaskUpdateOutcome::VersionConflict(current) => {
            assert_eq!(current.updated_at, 1001, "旧版本必须冲突，current 是递增后的 1001");
        }
        other => panic!("expected conflict, got {other:?}"),
    }
    let second = update_task_config_checked("task-mono", &input, 1000, Some(1001)).expect("second");
    let TaskUpdateOutcome::Updated(second) = second else {
        panic!("expected updated");
    };
    assert_eq!(second.updated_at, 1002);

    // 调度器写回（next_run_at / 条件写回 / 暂停 / 启停）同样严格递增，不能把版本写回旧值。
    update_task_next_run("task-mono", Some(5000), 1002).expect("next run same-ms");
    let after_next = get_task("task-mono").expect("read").expect("exists");
    assert_eq!(after_next.updated_at, 1003, "update_task_next_run 同毫秒也要 +1");
    assert_eq!(after_next.next_run_at, Some(5000));
    let stale = update_task_config_checked("task-mono", &input, 1002, Some(1002))
        .expect("stale after scheduler");
    match stale {
        TaskUpdateOutcome::VersionConflict(current) => {
            assert_eq!(current.updated_at, 1003, "调度器写回后的旧版本必须冲突");
        }
        other => panic!("expected conflict, got {other:?}"),
    }
    let conditional = update_task_next_run_if("task-mono", Some(5000), Some(6000), 1003)
        .expect("conditional next");
    assert!(conditional, "next_run_at 匹配时应写回");
    let after_cond = get_task("task-mono").expect("read").expect("exists");
    assert_eq!(after_cond.updated_at, 1004);
    assert_eq!(after_cond.next_run_at, Some(6000));
    set_task_pause("task-mono", Some((7000, 8000)), Some(9000), 1004).expect("pause");
    let after_pause = get_task("task-mono").expect("read").expect("exists");
    assert_eq!(after_pause.updated_at, 1005);
    assert_eq!(after_pause.paused_until, Some(8000));
    update_task_status_and_clear_pause(
        "task-mono",
        jitter_core::types::TaskStatus::Stopped,
        Some(10000),
        1005,
    )
    .expect("stop");
    let after_stop = get_task("task-mono").expect("read").expect("exists");
    assert_eq!(after_stop.updated_at, 1006);
    assert_eq!(after_stop.status, "stopped");
    assert_eq!(after_stop.paused_until, None);

    // 旧接口 update_task_config 走同一单调规则。
    let old_update = update_task_config("task-mono", &input, 1006)
        .expect("old update")
        .expect("exists");
    assert_eq!(old_update.updated_at, 1007);

    // 正常 now > current 时取 now，不被 current+1 无谓抬高。
    let future = update_task_config_checked("task-mono", &input, 5000, Some(1007)).expect("future");
    let TaskUpdateOutcome::Updated(future) = future else {
        panic!("expected updated");
    };
    assert_eq!(future.updated_at, 5000);
    cleanup(&dir);
}
