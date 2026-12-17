use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Barrier, Mutex};

use jitter_core::backup;
use jitter_core::db;

static SEQ: AtomicU32 = AtomicU32::new(0);

/// 备份依赖进程级单例数据库，相关测试必须整段持锁。
static DB_LOCK: Mutex<()> = Mutex::new(());

fn temp_db_path() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "jitter-backup-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir.join("app.db")
}

/// 用当前 schema 的关键表/列构造一个真实、可打开的 SQLite 文件。
fn make_valid_db(path: &Path, user_version: i64) {
    let conn = rusqlite::Connection::open(path).expect("open sqlite");
    conn.execute_batch(
        r#"
        CREATE TABLE tasks (
          id TEXT PRIMARY KEY,
          name TEXT NOT NULL,
          request_url TEXT NOT NULL,
          request_method TEXT NOT NULL,
          window_start TEXT NOT NULL,
          window_end TEXT NOT NULL,
          created_at INTEGER NOT NULL,
          updated_at INTEGER NOT NULL
        );
        CREATE TABLE logs (
          id INTEGER PRIMARY KEY,
          task_id TEXT NOT NULL,
          executed_at INTEGER NOT NULL
        );
        CREATE TABLE settings (
          key TEXT PRIMARY KEY,
          value TEXT NOT NULL
        );
        "#,
    )
    .expect("create schema");
    conn.pragma_update(None, "user_version", user_version)
        .expect("set user_version");
    drop(conn);
}

fn insert_task(path: &Path, id: &str) {
    let conn = rusqlite::Connection::open(path).expect("open sqlite");
    conn.execute(
        "INSERT INTO tasks (id, name, request_url, request_method, window_start, window_end, created_at, updated_at)
         VALUES (?1, ?1, 'https://example.com', 'GET', '10:00', '10:30', 0, 0)",
        [id],
    )
    .expect("insert task");
    drop(conn);
}

fn has_task(path: &Path, id: &str) -> bool {
    let conn =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("open sqlite");
    let found: i64 = conn
        .query_row("SELECT count(*) FROM tasks WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .expect("query tasks");
    found == 1
}

fn make_upload_bytes(id: &str) -> Vec<u8> {
    let path = temp_db_path();
    make_valid_db(&path, 0);
    insert_task(&path, id);
    let conn = rusqlite::Connection::open(&path).expect("open sqlite for payload");
    conn.execute("CREATE TABLE upload_payload (data BLOB NOT NULL)", [])
        .expect("create payload table");
    conn.execute(
        "INSERT INTO upload_payload (data) VALUES (?1)",
        [vec![id.as_bytes()[0]; 512 * 1024]],
    )
    .expect("insert payload");
    drop(conn);
    let bytes = fs::read(&path).expect("read upload bytes");
    fs::remove_dir_all(path.parent().unwrap()).expect("remove upload fixture");
    bytes
}

#[test]
fn rejects_path_traversal_names() {
    let db_path = temp_db_path();
    for name in [
        "../app.db",
        "..app.db",
        "a..b.db",
        "a/b.db",
        "a\\b.db",
        ".db",
        "x.db/",
        "x.txt",
    ] {
        assert!(
            backup::resolve_backup_path(&db_path, name).is_err(),
            "应当拒绝 {name}"
        );
    }
    assert!(backup::resolve_backup_path(&db_path, "jitter-20260101-000000.db").is_ok());
    assert!(backup::resolve_backup_path(&db_path, "uploaded-keep.db").is_ok());
}

#[test]
fn concurrent_backups_reserve_distinct_surviving_files() {
    let db_path = temp_db_path();
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    db::init_db(Some(db_path.to_string_lossy().as_ref())).expect("init");
    db::create_task(&simple_task("t1"), "t1", 1000).expect("create task");

    let reserve = std::sync::Arc::new((std::sync::Mutex::new(0usize), std::sync::Condvar::new()));
    let make_gate = move || {
        let reserve = reserve.clone();
        move |_: &Path| {
            // 未串行化时两边必在此相遇；串行化实现超时后继续，避免测试自锁。
            let (count, changed) = &*reserve;
            let mut count = count.lock().expect("reservation count");
            *count += 1;
            changed.notify_all();
            let _ = changed
                .wait_timeout_while(count, std::time::Duration::from_secs(2), |count| *count < 2);
        }
    };
    let first_gate = make_gate();
    let second_gate = make_gate();
    let first = std::thread::spawn({
        let db_path = db_path.clone();
        move || backup::create_backup_with_reservation_gate(&db_path, 1_000_000, first_gate)
    });
    let second = std::thread::spawn({
        let db_path = db_path.clone();
        move || backup::create_backup_with_reservation_gate(&db_path, 1_000_000, second_gate)
    });
    let first = first
        .join()
        .expect("first backup thread")
        .expect("first backup");
    let second = second
        .join()
        .expect("second backup thread")
        .expect("second backup");

    assert_ne!(first.name, second.name, "并发备份必须选择不同身份");
    for entry in [&first, &second] {
        let path = backup::resolve_backup_path(&db_path, &entry.name).expect("resolve backup");
        assert!(
            backup::validate_database_file(&path, backup::DEFAULT_SUPPORTED_SCHEMA_VERSION).is_ok(),
            "两个备份都必须可用"
        );
    }

    db::close_db();
    let _ = fs::remove_dir_all(db_path.parent().unwrap());
}

#[test]
fn backup_file_name_has_collision_suffix() {
    let base = backup::backup_file_name(0, 0);
    assert!(base.starts_with("jitter-") && base.ends_with(".db"));
    let suffixed = backup::backup_file_name(0, 3);
    assert!(suffixed.starts_with("jitter-") && suffixed.ends_with("-3.db"));
}

#[test]
fn create_list_delete_round_trip() {
    let db_path = temp_db_path();
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _ = fs::remove_file(&db_path);
    db::init_db(Some(db_path.to_string_lossy().as_ref())).expect("init");

    // 库里有内容时做快照。
    db::create_task(&simple_task("t1"), "t1", 1000).expect("create task");

    let entry = backup::create_backup(&db_path, 1_000_000).expect("create backup");
    assert!(entry.name.starts_with("jitter-"));
    assert!(entry.size > 0);
    assert!(entry.modified_at > 0.0);

    let listed = backup::list_backups(&db_path);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, entry.name);

    assert!(backup::backup_exists(&db_path, &entry.name).expect("exists"));
    backup::delete_backup(&db_path, &entry.name).expect("delete");
    assert!(!backup::backup_exists(&db_path, &entry.name).expect("exists"));
    assert_eq!(backup::list_backups(&db_path).len(), 0);

    let _ = fs::remove_dir_all(db_path.parent().unwrap());
    db::close_db();
}

#[test]
fn save_uploaded_backup_requires_real_database_content() {
    let db_path = temp_db_path();
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _ = fs::remove_file(&db_path);
    db::init_db(Some(db_path.to_string_lossy().as_ref())).expect("init");
    db::create_task(&simple_task("t1"), "t1", 1000).expect("create task");
    let entry = backup::create_backup(&db_path, 1_000_000).expect("backup");
    let real_bytes =
        fs::read(backup::get_backup_dir(&db_path).join(&entry.name)).expect("read backup bytes");
    db::close_db();

    let upload_path = temp_db_path();
    let good =
        backup::save_uploaded_backup(&upload_path, "my.db", &real_bytes).expect("save real db");
    assert_eq!(good.name, "uploaded-my.db");

    let again = backup::save_uploaded_backup(&upload_path, "uploaded-my.db", &real_bytes);
    assert!(again.is_err(), "同名备份应当被拒绝");

    // 只有 SQLite magic、内容不是数据库：必须拒绝（旧实现只查头部前缀）。
    let fake = b"SQLite format 3\0 rest of file is garbage";
    assert!(
        backup::save_uploaded_backup(&upload_path, "bad.db", fake).is_err(),
        "伪造 magic 的文件必须被拒绝"
    );
    assert!(
        !backup::get_backup_dir(&upload_path)
            .join("uploaded-bad.db")
            .exists(),
        "被拒绝的上传不能留下任何文件"
    );

    assert!(backup::save_uploaded_backup(&upload_path, "notdb.db", b"not a sqlite file").is_err());
    assert!(backup::save_uploaded_backup(&upload_path, "../evil.db", &real_bytes).is_err());

    let _ = fs::remove_dir_all(upload_path.parent().unwrap());
}

#[test]
fn save_uploaded_backup_uses_fresh_staging_and_preserves_existing_files() {
    let db_path = temp_db_path();
    let dir = backup::get_backup_dir(&db_path);
    fs::create_dir_all(&dir).unwrap();
    let unrelated_staging = dir.join(".uploaded-fresh.db.uploading");
    fs::write(&unrelated_staging, b"unrelated staging").unwrap();
    let bytes = make_upload_bytes("fresh");

    let entry = backup::save_uploaded_backup(&db_path, "fresh.db", &bytes).expect("save upload");
    let target = dir.join(&entry.name);
    assert_eq!(entry.name, "uploaded-fresh.db");
    assert_eq!(
        fs::read(&target).unwrap(),
        bytes,
        "发布字节必须来自本次请求"
    );
    assert!(
        unrelated_staging.exists(),
        "不得复用或删除不属于本次上传的 staging"
    );
    assert_eq!(fs::read(&unrelated_staging).unwrap(), b"unrelated staging");

    let replacement = make_upload_bytes("replacement");
    let error = backup::save_uploaded_backup(&db_path, "fresh.db", &replacement)
        .expect_err("已存在的同名备份必须冲突");
    assert!(
        error.0.contains("同名备份已存在") || error.0.contains("冲突"),
        "冲突必须明确: {error:?}"
    );
    assert_eq!(fs::read(&target).unwrap(), bytes, "不得覆盖已有目标");
    assert_eq!(fs::read(&unrelated_staging).unwrap(), b"unrelated staging");

    let _ = fs::remove_dir_all(db_path.parent().unwrap());
}

#[test]
fn concurrent_same_name_uploads_publish_exactly_one_request() {
    let db_path = temp_db_path();
    let request_count = 8usize;
    let requests: Vec<Vec<u8>> = (0..request_count)
        .map(|index| make_upload_bytes(&format!("request-{index}")))
        .collect();
    let barrier = Arc::new(Barrier::new(request_count));
    let mut handles = Vec::new();

    for (index, bytes) in requests.iter().cloned().enumerate() {
        let db_path = db_path.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            let result = backup::save_uploaded_backup(&db_path, "race.db", &bytes);
            (index, result)
        }));
    }

    let results: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().expect("upload thread"))
        .collect();
    let successes: Vec<_> = results
        .iter()
        .filter_map(|(index, result)| result.as_ref().ok().map(|_| *index))
        .collect();
    assert_eq!(
        successes.len(),
        1,
        "并发同名上传只能有一个成功: {results:?}"
    );
    for (_, result) in &results {
        if let Err(error) = result {
            assert!(
                error.0.contains("同名备份已存在") || error.0.contains("冲突"),
                "失败必须是明确的同名冲突: {error:?}"
            );
        }
    }

    let winner = successes[0];
    let target = backup::get_backup_dir(&db_path).join("uploaded-race.db");
    assert_eq!(
        fs::read(&target).unwrap(),
        requests[winner].as_slice(),
        "发布字节必须恰好等于获胜请求"
    );
    assert_eq!(backup::list_backups(&db_path).len(), 1);
    assert_eq!(
        fs::read_dir(backup::get_backup_dir(&db_path))
            .unwrap()
            .count(),
        1,
        "本次上传不得遗留 staging"
    );

    let _ = fs::remove_dir_all(db_path.parent().unwrap());
}

#[test]
fn validate_database_file_accepts_real_and_rejects_fake() {
    let dir = std::env::temp_dir().join(format!(
        "jitter-validate-{}",
        SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    fs::create_dir_all(&dir).unwrap();
    let supported = backup::DEFAULT_SUPPORTED_SCHEMA_VERSION;

    let good = dir.join("good.db");
    make_valid_db(&good, 0);
    backup::validate_database_file(&good, supported).expect("真实数据库应通过校验");

    let fake = dir.join("fake.db");
    fs::write(&fake, b"SQLite format 3\0 garbage beyond the header").unwrap();
    assert!(
        backup::validate_database_file(&fake, supported).is_err(),
        "只有 magic 的伪文件必须被拒绝"
    );

    let not_a_db = dir.join("text.db");
    fs::write(&not_a_db, b"hello world").unwrap();
    assert!(backup::validate_database_file(&not_a_db, supported).is_err());

    let missing = dir.join("missing.db");
    assert!(backup::validate_database_file(&missing, supported).is_err());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn validate_database_file_enforces_user_version_ceiling() {
    let dir = std::env::temp_dir().join(format!(
        "jitter-validate-uv-{}",
        SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    fs::create_dir_all(&dir).unwrap();

    let path = dir.join("future.db");
    make_valid_db(&path, 99);
    assert!(
        backup::validate_database_file(&path, 5).is_err(),
        "user_version 高于当前支持版本的备份必须拒绝恢复"
    );
    backup::validate_database_file(&path, 99).expect("等于支持版本应通过");
    backup::validate_database_file(&path, 100).expect("低于支持版本（回滚场景）应通过");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn validate_database_file_requires_current_schema_tables_and_columns() {
    let dir = std::env::temp_dir().join(format!(
        "jitter-validate-schema-{}",
        SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    fs::create_dir_all(&dir).unwrap();
    let supported = backup::DEFAULT_SUPPORTED_SCHEMA_VERSION;

    // 缺关键表。
    let missing_table = dir.join("partial.db");
    {
        let conn = rusqlite::Connection::open(&missing_table).unwrap();
        conn.execute_batch(
            "CREATE TABLE tasks (id TEXT PRIMARY KEY, name TEXT, request_url TEXT, request_method TEXT,
                                  window_start TEXT, window_end TEXT, created_at INTEGER, updated_at INTEGER);
             CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT);",
        )
        .unwrap();
    }
    assert!(
        backup::validate_database_file(&missing_table, supported).is_err(),
        "缺少 logs 关键表的备份必须拒绝"
    );

    // 关键表缺列。
    let missing_column = dir.join("missing-col.db");
    {
        let conn = rusqlite::Connection::open(&missing_column).unwrap();
        conn.execute_batch(
            "CREATE TABLE tasks (id TEXT PRIMARY KEY, name TEXT, request_url TEXT, request_method TEXT,
                                  window_start TEXT, created_at INTEGER, updated_at INTEGER);
             CREATE TABLE logs (id INTEGER PRIMARY KEY, task_id TEXT, executed_at INTEGER);
             CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT);",
        )
        .unwrap();
    }
    assert!(
        backup::validate_database_file(&missing_column, supported).is_err(),
        "tasks 缺少 window_end 列的备份必须拒绝"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn swap_rejects_invalid_backup_without_touching_live_db() {
    let dir = fresh_dir("swap-reject");
    let db_path = dir.join("app.db");
    make_valid_db(&db_path, 0);
    insert_task(&db_path, "keep-me");
    fs::write(format!("{}-wal", db_path.display()), b"live wal").unwrap();
    let original = fs::read(&db_path).unwrap();

    let bad = dir.join("bad.db");
    fs::write(&bad, b"SQLite format 3\0 not really a database").unwrap();
    assert!(
        backup::swap_database(&db_path, &bad).is_err(),
        "损坏备份必须拒绝换入"
    );

    let future = dir.join("future.db");
    make_valid_db(&future, 9999);
    assert!(
        backup::swap_database(&db_path, &future).is_err(),
        "未来 schema 版本必须拒绝换入"
    );

    assert_eq!(
        fs::read(&db_path).unwrap(),
        original,
        "校验失败不得改动现场数据库"
    );
    assert_eq!(
        fs::read(format!("{}-wal", db_path.display())).unwrap(),
        b"live wal"
    );
    assert!(
        !dir.join("app.db.restore-staging").exists(),
        "失败后不能留下 staging 残留"
    );
    assert!(
        !dir.join("app.db.restore-safe").exists(),
        "失败后不能留下安全副本残留"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// 每次运行必须干净的测试目录：进程号隔离 + 预清理上轮残留。
fn fresh_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "jitter-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create fresh test dir");
    dir
}

/// 新契约：恢复证据按操作唯一命名，放在 `<db>.restore-evidence/<op-id>/` 下。
fn evidence_root(db_path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.restore-evidence", db_path.display()))
}

fn op_dirs(db_path: &Path) -> Vec<PathBuf> {
    let root = evidence_root(db_path);
    let mut dirs: Vec<PathBuf> = fs::read_dir(&root)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect()
        })
        .unwrap_or_default();
    dirs.sort();
    dirs
}

fn staging_leftovers(parent: &Path) -> Vec<String> {
    fs::read_dir(parent)
        .expect("read dir")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| name.contains(".restore-staging"))
        .collect()
}

#[test]
fn swap_refuses_new_recovery_while_previous_evidence_unresolved() {
    let dir = fresh_dir("swap-refuse-pending");
    let db_path = dir.join("app.db");
    make_valid_db(&db_path, 0);
    insert_task(&db_path, "live");

    let src1 = dir.join("src1.db");
    make_valid_db(&src1, 0);
    insert_task(&src1, "new1");
    backup::swap_database(&db_path, &src1).expect("first swap");
    let ops = op_dirs(&db_path);
    assert_eq!(ops.len(), 1, "第一次恢复应留下一份操作证据");
    let first_evidence_db = fs::read(ops[0].join("db")).expect("evidence db");

    let src2 = dir.join("src2.db");
    make_valid_db(&src2, 0);
    insert_task(&src2, "new2");
    let error =
        backup::swap_database(&db_path, &src2).expect_err("存在未完成恢复证据时必须拒绝新恢复");
    assert!(
        error.0.contains("拒绝") || error.0.contains("未完成"),
        "错误必须说明存在未完成恢复: {error:?}"
    );
    // 旧证据必须原样保留，现场不得被第二次恢复触碰。
    assert_eq!(fs::read(ops[0].join("db")).unwrap(), first_evidence_db);
    assert!(has_task(&db_path, "new1"), "被拒绝的恢复不得改动现场库");
    assert_eq!(op_dirs(&db_path).len(), 1, "被拒绝的恢复不得创建新证据");
    assert!(
        staging_leftovers(&dir).is_empty(),
        "被拒绝的恢复不得留下 staging"
    );

    // 处置完现场（finalize）之后，新恢复才被允许，且证据按操作唯一命名。
    backup::finalize_swap(&db_path).expect("finalize previous evidence");
    assert!(op_dirs(&db_path).is_empty());
    backup::swap_database(&db_path, &src2).expect("swap after cleanup");
    assert!(has_task(&db_path, "new2"));
    let ops2 = op_dirs(&db_path);
    assert_eq!(ops2.len(), 1);
    assert_ne!(ops2[0], ops[0], "每次恢复的证据必须按操作唯一命名");

    backup::finalize_swap(&db_path).expect("finalize");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn swap_refuses_and_preserves_legacy_safety_copy() {
    let dir = fresh_dir("swap-refuse-legacy");
    let db_path = dir.join("app.db");
    make_valid_db(&db_path, 0);
    insert_task(&db_path, "live");
    let live_bytes = fs::read(&db_path).unwrap();

    // 模拟旧版本 rollback 失败遗留的固定名安全副本：它可能是唯一旧库副本。
    let legacy_safety = dir.join("app.db.restore-safe");
    let legacy_wal = dir.join("app.db.restore-safe-wal");
    fs::write(&legacy_safety, b"only copy of old db").unwrap();
    fs::write(&legacy_wal, b"only copy of old wal").unwrap();

    let source = dir.join("source.db");
    make_valid_db(&source, 0);
    insert_task(&source, "new");
    let error =
        backup::swap_database(&db_path, &source).expect_err("陈旧安全副本未处置时必须拒绝新恢复");
    assert!(
        error.0.contains("拒绝") || error.0.contains("未完成"),
        "错误必须说明存在未完成恢复: {error:?}"
    );
    assert_eq!(
        fs::read(&legacy_safety).unwrap(),
        b"only copy of old db",
        "旧证据在新证据完整落盘前不得被删除"
    );
    assert_eq!(fs::read(&legacy_wal).unwrap(), b"only copy of old wal");
    assert_eq!(fs::read(&db_path).unwrap(), live_bytes, "现场不得被触碰");
    assert_eq!(op_dirs(&db_path).len(), 0);

    backup::finalize_swap(&db_path).expect("finalize clears legacy");
    assert!(!legacy_safety.exists());
    assert!(!legacy_wal.exists());
    backup::swap_database(&db_path, &source).expect("swap allowed now");
    assert!(has_task(&db_path, "new"));

    backup::finalize_swap(&db_path).expect("finalize");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rollback_retry_does_not_lose_restored_wal() {
    let dir = fresh_dir("swap-rollback-retry");
    let db_path = dir.join("app.db");
    make_valid_db(&db_path, 0);
    insert_task(&db_path, "live");
    let original = fs::read(&db_path).unwrap();
    fs::write(format!("{}-wal", db_path.display()), b"live wal committed").unwrap();
    fs::write(format!("{}-shm", db_path.display()), b"live shm").unwrap();

    let source = dir.join("source.db");
    make_valid_db(&source, 0);
    insert_task(&source, "new");
    backup::swap_database(&db_path, &source).expect("swap");

    // 首次回滚：SHM 位置被目录占用，回滚必须失败，但证据只能被复制、不能被消耗。
    let blocking_shm = dir.join("app.db-shm");
    fs::create_dir(&blocking_shm).unwrap();
    let first = backup::rollback_swap(&db_path).expect_err("blocked sidecar must fail rollback");
    assert!(first.0.contains("shm"), "应指出失败的边车: {first:?}");

    let ops = op_dirs(&db_path);
    assert_eq!(ops.len(), 1, "回滚失败必须保留全部证据");
    assert!(ops[0].join("wal").exists(), "WAL 证据不得被首次回滚消耗");
    assert!(ops[0].join("shm").exists());
    assert!(ops[0].join("db").exists());

    // 解除阻塞后重试：重试不得删除/丢失已恢复的 WAL。
    fs::remove_dir(&blocking_shm).expect("remove blocking SHM dir");
    assert!(
        backup::rollback_swap(&db_path).expect("retry rollback"),
        "存在证据时重试回滚应成功"
    );
    assert_eq!(
        fs::read(&db_path).unwrap(),
        original,
        "重试后主库应恢复原状"
    );
    assert_eq!(
        fs::read(format!("{}-wal", db_path.display())).unwrap(),
        b"live wal committed",
        "重试回滚不得丢失已恢复的 WAL"
    );
    assert_eq!(
        fs::read(format!("{}-shm", db_path.display())).unwrap(),
        b"live shm"
    );
    assert!(has_task(&db_path, "live"));
    assert!(op_dirs(&db_path).is_empty(), "完全成功的回滚应消化证据");

    // 证据消化后现场干净，新恢复重新被允许。
    backup::swap_database(&db_path, &source).expect("swap allowed after resolved rollback");
    backup::finalize_swap(&db_path).expect("finalize");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn swap_preserves_preexisting_evidence_before_new_one_is_durable() {
    let dir = fresh_dir("swap-preserve-evidence");
    let db_path = dir.join("app.db");
    make_valid_db(&db_path, 0);
    fs::write(dir.join("app.db-wal"), b"live wal").unwrap();
    let live_bytes = fs::read(&db_path).unwrap();

    // 陈旧证据（上次恢复未处置）在场时，新 swap 必须整体拒绝：
    // 既不能先删旧证据，也不能创建自己的证据。
    let legacy_safety = dir.join("app.db.restore-safe");
    fs::write(&legacy_safety, b"old sole copy").unwrap();
    let source = dir.join("source.db");
    make_valid_db(&source, 0);
    assert!(backup::swap_database(&db_path, &source).is_err());
    assert_eq!(fs::read(&legacy_safety).unwrap(), b"old sole copy");
    assert_eq!(fs::read(&db_path).unwrap(), live_bytes);
    assert!(op_dirs(&db_path).is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn swap_does_not_replace_live_db_when_a_sidecar_cannot_be_removed() {
    let dir = fresh_dir("swap-sidecar-delete");
    let db_path = dir.join("app.db");
    make_valid_db(&db_path, 0);
    insert_task(&db_path, "live");
    let original = fs::read(&db_path).unwrap();
    let wal_path = dir.join("app.db-wal");
    fs::write(&wal_path, b"live wal").unwrap();

    let source = dir.join("source.db");
    make_valid_db(&source, 0);
    insert_task(&source, "new");

    let replace_called = AtomicU32::new(0);
    let blocked_wal = wal_path.clone();
    let before_commit = || {
        fs::remove_file(&blocked_wal).expect("remove original WAL");
        fs::create_dir(&blocked_wal).expect("block WAL path with a directory");
    };
    let failing = |_src: &Path, _dst: &Path| -> Result<(), std::io::Error> {
        replace_called.fetch_add(1, Ordering::SeqCst);
        Err(std::io::Error::other("replace must not be reached"))
    };
    let error =
        backup::swap_database_with_hooks_for_test(&db_path, &source, &before_commit, &failing)
            .expect_err("blocked sidecar must fail the swap");

    assert_eq!(
        replace_called.load(Ordering::SeqCst),
        0,
        "边车未清理时不得替换主库"
    );
    assert!(error.0.contains("wal"), "应指出阻塞的边车: {error:?}");
    assert_eq!(
        fs::read(&db_path).unwrap(),
        original,
        "失败时现场数据库不得被覆盖"
    );
    let ops = op_dirs(&db_path);
    assert_eq!(ops.len(), 1, "swap 必须为本次操作保留证据目录");
    assert!(ops[0].join("wal").exists(), "被阻塞边车的安全证据必须保留");

    fs::remove_dir(&wal_path).expect("remove blocking WAL directory");
    assert!(has_task(&db_path, "live"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn swap_replaces_atomically_and_keeps_rollback_copy() {
    let dir = fresh_dir("swap-ok");
    let db_path = dir.join("app.db");
    make_valid_db(&db_path, 0);
    insert_task(&db_path, "old");
    let original = fs::read(&db_path).unwrap();
    fs::write(format!("{}-wal", db_path.display()), b"stale wal").unwrap();
    fs::write(format!("{}-shm", db_path.display()), b"stale shm").unwrap();

    let source = dir.join("source.db");
    make_valid_db(&source, 0);
    insert_task(&source, "new");

    backup::swap_database(&db_path, &source).expect("swap");
    assert!(has_task(&db_path, "new"), "恢复后应当读到备份里的数据");
    assert!(!has_task(&db_path, "old"));
    assert!(
        !Path::new(&format!("{}-wal", db_path.display())).exists(),
        "陈旧 WAL 必须被清理"
    );
    assert!(
        !Path::new(&format!("{}-shm", db_path.display())).exists(),
        "陈旧 SHM 必须被清理"
    );
    assert!(
        staging_leftovers(&dir).is_empty(),
        "staging 应当被 rename 消耗掉"
    );
    // 替换前保留的可回滚安全证据，供「初始化失败」时由调用方回滚。
    let ops = op_dirs(&db_path);
    assert_eq!(ops.len(), 1, "应保留按操作唯一命名的安全证据");
    let safety = ops[0].join("db");
    assert!(safety.exists(), "应保留可回滚的安全副本");
    assert_eq!(fs::read(&safety).unwrap(), original);
    assert_eq!(fs::read(ops[0].join("wal")).unwrap(), b"stale wal");

    // 初始化失败的回滚：恢复安全副本，现场数据原样回来。
    assert!(
        backup::rollback_swap(&db_path).expect("rollback"),
        "存在安全副本时应回滚成功"
    );
    assert_eq!(
        fs::read(&db_path).unwrap(),
        original,
        "回滚后数据库应恢复原状"
    );
    assert_eq!(
        fs::read(format!("{}-wal", db_path.display())).unwrap(),
        b"stale wal"
    );
    assert!(op_dirs(&db_path).is_empty(), "回滚成功后证据应被消化");
    assert!(
        backup::rollback_swap(&db_path).expect("second rollback") == false,
        "没有安全副本时回滚返回 false"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn swap_finalizes_by_discarding_safety_copy() {
    let dir = fresh_dir("swap-finalize");
    let db_path = dir.join("app.db");
    make_valid_db(&db_path, 0);
    let source = dir.join("source.db");
    make_valid_db(&source, 0);

    backup::swap_database(&db_path, &source).expect("swap");
    assert_eq!(op_dirs(&db_path).len(), 1, "换入后应保留恢复证据");
    backup::finalize_swap(&db_path).expect("finalize");
    assert!(
        op_dirs(&db_path).is_empty() && !evidence_root(&db_path).exists(),
        "确认成功后安全证据应被清理"
    );
    assert!(!dir.join("app.db.restore-safe").exists());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn startup_recovery_finalizes_a_completed_swap_and_unblocks_future_restores() {
    let dir = fresh_dir("restore-recover-finalize");
    let db_path = dir.join("app.db");
    make_valid_db(&db_path, 0);
    insert_task(&db_path, "old");
    let source = dir.join("source.db");
    make_valid_db(&source, 0);
    insert_task(&source, "new");

    backup::swap_database(&db_path, &source).expect("swap");
    assert!(!op_dirs(&db_path).is_empty(), "swap 后应该保留证据");

    let action = backup::recover_interrupted_restore(&db_path, backup::DEFAULT_SUPPORTED_SCHEMA_VERSION)
        .expect("recover")
        .expect("evidence existed");
    assert_eq!(action, backup::InterruptedRestoreAction::Finalized);
    assert!(has_task(&db_path, "new"), "恢复成功的新库应保留");
    assert!(op_dirs(&db_path).is_empty(), "恢复完成后证据应被清理");

    // 后续恢复不再被 unresolved_evidence 永久拒绝。
    let source2 = dir.join("source2.db");
    make_valid_db(&source2, 0);
    insert_task(&source2, "again");
    backup::swap_database(&db_path, &source2).expect("second swap allowed");
    backup::finalize_swap(&db_path).expect("finalize");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn startup_recovery_rolls_back_uncommitted_evidence_and_restores_old_wal() {
    let dir = fresh_dir("restore-recover-uncommitted");
    let db_path = dir.join("app.db");
    make_valid_db(&db_path, 0);
    insert_task(&db_path, "old");

    // 模拟在「删掉旧 WAL/SHM、尚未 replace」时崩溃：证据完整，但没有提交标记，
    // 现场主库仍可打开，却缺少 WAL 里的未合并数据。
    let op = "crash-before-replace";
    let ev_dir = evidence_root(&db_path).join(op);
    fs::create_dir_all(&ev_dir).expect("evidence dir");
    fs::copy(&db_path, ev_dir.join("db")).expect("copy old db");
    fs::write(ev_dir.join("wal"), b"old wal data").expect("write wal evidence");
    fs::write(ev_dir.join("shm"), b"old shm data").expect("write shm evidence");
    fs::write(ev_dir.join("meta"), "had_live=1\nstage=staged\n").expect("write staged meta");
    let staging = dir.join(format!("app.db.restore-staging-{op}"));
    fs::write(&staging, b"leftover backup copy").expect("write staging leftover");

    let action =
        backup::recover_interrupted_restore(&db_path, backup::DEFAULT_SUPPORTED_SCHEMA_VERSION)
            .expect("recover")
            .expect("evidence existed");
    assert_eq!(action, backup::InterruptedRestoreAction::RolledBack);
    assert_eq!(
        fs::read(dir.join("app.db-wal")).expect("live wal restored"),
        b"old wal data",
        "未提交的换入必须回滚并恢复旧 WAL"
    );
    assert_eq!(
        fs::read(dir.join("app.db-shm")).expect("live shm restored"),
        b"old shm data"
    );
    assert!(!ev_dir.exists(), "回滚成功后证据目录应被清理");
    assert!(!staging.exists(), "旧 staging 中间文件必须清理");
    assert!(has_task(&db_path, "old"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn startup_recovery_rolls_back_when_the_restored_live_db_is_broken() {
    let dir = fresh_dir("restore-recover-rollback");
    let db_path = dir.join("app.db");
    make_valid_db(&db_path, 0);
    insert_task(&db_path, "old");
    let source = dir.join("source.db");
    make_valid_db(&source, 0);
    insert_task(&source, "new");

    backup::swap_database(&db_path, &source).expect("swap");
    // 模拟换入后的新库损坏（无法通过启动校验）。
    fs::write(&db_path, b"not a sqlite database").expect("corrupt live db");

    let action = backup::recover_interrupted_restore(&db_path, backup::DEFAULT_SUPPORTED_SCHEMA_VERSION)
        .expect("recover")
        .expect("evidence existed");
    assert_eq!(action, backup::InterruptedRestoreAction::RolledBack);
    assert!(has_task(&db_path, "old"), "现场库损坏时必须回滚到旧库");
    assert!(op_dirs(&db_path).is_empty(), "回滚成功后证据应被消化");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn finalize_swap_returns_first_delete_error_and_preserves_other_evidence() {
    let dir = fresh_dir("swap-finalize-error");
    let db_path = dir.join("app.db");
    make_valid_db(&db_path, 0);
    let live_bytes = fs::read(&db_path).unwrap();

    let blocked_safety = dir.join("app.db.restore-safe");
    fs::create_dir(&blocked_safety).unwrap();
    fs::write(blocked_safety.join("evidence"), b"safety evidence").unwrap();
    let blocked_wal = dir.join("app.db.restore-safe-wal");
    fs::create_dir(&blocked_wal).unwrap();
    fs::write(blocked_wal.join("evidence"), b"wal evidence").unwrap();
    let shm = dir.join("app.db.restore-safe-shm");
    fs::write(&shm, b"shm evidence").unwrap();

    let error = backup::finalize_swap(&db_path).expect_err("目录占位必须导致删除失败");
    assert!(
        error
            .0
            .starts_with(&format!("清理 {} 失败", blocked_safety.display())),
        "必须返回首个删除错误: {error:?}"
    );
    assert_eq!(
        fs::read(blocked_safety.join("evidence")).unwrap(),
        b"safety evidence"
    );
    assert_eq!(
        fs::read(blocked_wal.join("evidence")).unwrap(),
        b"wal evidence",
        "首个错误之后不得继续删除其它安全证据"
    );
    assert_eq!(fs::read(&shm).unwrap(), b"shm evidence");
    assert_eq!(fs::read(&db_path).unwrap(), live_bytes);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn swap_rolls_back_when_replace_fails() {
    let dir = fresh_dir("swap-rollback");
    let db_path = dir.join("app.db");
    make_valid_db(&db_path, 0);
    insert_task(&db_path, "live");
    let original = fs::read(&db_path).unwrap();
    fs::write(format!("{}-wal", db_path.display()), b"live wal").unwrap();

    let source = dir.join("source.db");
    make_valid_db(&source, 0);
    insert_task(&source, "new");

    // 注入替换失败（模拟权限/占用等跨平台 rename 错误）。
    let failing = &|_src: &Path, _dst: &Path| -> Result<(), std::io::Error> {
        Err(std::io::Error::other("injected rename failure"))
    };
    let result = backup::swap_database_with_replace(
        &db_path,
        &source,
        backup::DEFAULT_SUPPORTED_SCHEMA_VERSION,
        failing,
    );
    assert!(result.is_err(), "替换失败必须报错");

    assert_eq!(
        fs::read(&db_path).unwrap(),
        original,
        "替换失败必须回滚现场数据库"
    );
    assert!(has_task(&db_path, "live"), "回滚后现场数据仍可读");
    assert_eq!(
        fs::read(format!("{}-wal", db_path.display())).unwrap(),
        b"live wal",
        "回滚必须把 WAL 一并恢复"
    );
    assert!(
        staging_leftovers(&dir).is_empty(),
        "回滚后不能有 staging 残留"
    );
    assert!(
        op_dirs(&db_path).is_empty(),
        "完全成功的自我回滚应消化本次操作的证据"
    );
    assert!(!dir.join("app.db.restore-safe").exists());

    // 现场已干净：同一备份可以立刻重新恢复。
    backup::swap_database(&db_path, &source).expect("retry swap after clean rollback");
    backup::finalize_swap(&db_path).expect("finalize");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn swap_reports_incomplete_rollback_when_a_sidecar_cannot_be_restored() {
    let dir = fresh_dir("swap-sidecar-rollback");
    let db_path = dir.join("app.db");
    make_valid_db(&db_path, 0);
    insert_task(&db_path, "live");
    let original = fs::read(&db_path).unwrap();
    let wal_path = format!("{}-wal", db_path.display());
    fs::write(&wal_path, b"live wal").unwrap();

    let source = dir.join("source.db");
    make_valid_db(&source, 0);
    insert_task(&source, "new");
    let blocked_wal = std::path::PathBuf::from(&wal_path);
    let failing = move |_src: &Path, _dst: &Path| -> Result<(), std::io::Error> {
        let _ = fs::remove_file(&blocked_wal);
        fs::create_dir(&blocked_wal)?;
        Err(std::io::Error::other("injected replace failure"))
    };

    let error = backup::swap_database_with_replace(
        &db_path,
        &source,
        backup::DEFAULT_SUPPORTED_SCHEMA_VERSION,
        &failing,
    )
    .expect_err("replace must fail");
    assert!(
        error.0.contains("回滚失败"),
        "边车回滚失败必须显式报错: {error:?}"
    );
    assert!(error.0.contains("wal"), "应指出具体失败的边车: {error:?}");
    assert_eq!(fs::read(&db_path).unwrap(), original, "主库仍应尽力恢复");
    assert!(Path::new(&wal_path).is_dir(), "夹具必须让 WAL 边车无法恢复");
    let ops = op_dirs(&db_path);
    assert_eq!(ops.len(), 1, "回滚未完成的证据必须保留供人工恢复");
    assert!(
        ops[0].join("wal").exists(),
        "恢复失败的边车副本必须保留供人工恢复"
    );

    fs::remove_dir(&wal_path).expect("remove blocking WAL directory");
    assert!(has_task(&db_path, "live"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn restore_round_trip_preserves_data() {
    let db_path = temp_db_path();
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _ = fs::remove_file(&db_path);
    db::init_db(Some(db_path.to_string_lossy().as_ref())).expect("init");

    db::create_task(&simple_task("t1"), "t1", 1000).expect("create task");
    let plan = backup::prepare_restore(&db_path, &backup_name_of_first(&db_path), 2_000_000)
        .expect("prepare");

    // 篡改当前数据：删掉任务。恢复后应当回来。
    db::delete_task("t1").expect("delete task");

    db::close_db();
    backup::swap_database(&db_path, &plan.backup_path).expect("swap");
    db::init_db(Some(db_path.to_string_lossy().as_ref())).expect("re-init");

    let task = db::get_task("t1")
        .expect("read")
        .expect("restored task exists");
    assert_eq!(task.name, "t1");
    // 恢复前自动另存了一份当前状态。
    assert!(!plan.safety_name.is_empty());

    let _ = fs::remove_dir_all(db_path.parent().unwrap());
    db::close_db();
}

#[test]
fn prepare_restore_rejects_invalid_backup_before_touching_anything() {
    let db_path = temp_db_path();
    let _guard = DB_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _ = fs::remove_file(&db_path);
    db::init_db(Some(db_path.to_string_lossy().as_ref())).expect("init");

    let dir = backup::get_backup_dir(&db_path);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("corrupt.db"),
        b"SQLite format 3\0 not a real database",
    )
    .unwrap();

    let before = backup::list_backups(&db_path).len();
    let result = backup::prepare_restore(&db_path, "corrupt.db", 3_000_000);
    assert!(result.is_err(), "损坏备份应当在准备阶段就失败");
    assert_eq!(
        backup::list_backups(&db_path).len(),
        before,
        "校验失败不得创建安全备份"
    );

    let _ = fs::remove_dir_all(db_path.parent().unwrap());
    db::close_db();
}

fn simple_task(name: &str) -> db::NewTaskInput {
    db::NewTaskInput {
        name: name.to_string(),
        curl_command: Some(format!("curl https://example.com/{name}")),
        request: db::RequestParts {
            url: format!("https://example.com/{name}"),
            method: "GET".to_string(),
            headers: Some("{\"X-Test\":\"1\"}".to_string()),
            body: None,
            options: Some("{}".to_string()),
        },
        window_start: "10:10".to_string(),
        window_end: "10:20".to_string(),
        ..Default::default()
    }
}

fn backup_name_of_first(db_path: &std::path::Path) -> String {
    backup::create_backup(db_path, 1_000_000)
        .expect("create backup")
        .name
}
