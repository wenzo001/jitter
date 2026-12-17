//! 数据库备份 / 导出 / 导入 / 恢复。
//!
//! 与 TypeScript 版 `src/backup.ts` 行为对齐：备份用 `VACUUM INTO`（活库上
//! 做完整快照，正确合并 WAL，不停服务）；恢复前自动另存当前状态的安全备份。
//!
//! 恢复安全约束（本模块的责任边界）：
//! - 换入前必须完整校验备份文件（可打开、quick_check 通过、关键表/列齐备、
//!   user_version 不高于当前支持版本）；校验失败绝不触碰现场库。
//! - 替换走「staging 复制 → 按操作唯一命名的恢复证据 → 原子 rename」；
//!   rename 失败自动回滚。存在未处置证据时拒绝新恢复并保留现场。
//! - 换入成功后保留证据目录（`<db>.restore-evidence/<op-id>/`），供调用方
//!   在「重新初始化失败」时执行 [`rollback_swap`]（复制还原、重试幂等）；
//!   确认成功用 [`finalize_swap`]。旧版 `<db>.restore-safe*` 残留同样被消化。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags};
use serde::Serialize;

use crate::db;

#[derive(Debug, Clone, Serialize)]
pub struct BackupEntry {
    pub name: String,
    pub size: u64,
    pub modified_at: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupError(pub String);

impl std::fmt::Display for BackupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BackupError {}

impl From<db::DbError> for BackupError {
    fn from(error: db::DbError) -> Self {
        BackupError(error.0)
    }
}

impl From<std::io::Error> for BackupError {
    fn from(error: std::io::Error) -> Self {
        BackupError(error.to_string())
    }
}

fn fail(message: &str) -> BackupError {
    BackupError(message.to_string())
}

/// 备份文件名白名单：字母数字开头，只含字母数字 / 点 / 下划线 / 连字符。
fn name_is_valid(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    let rest_ok = chars
        .clone()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-');
    let tail_ok = name.ends_with(".db") && name.len() > ".db".len();
    // 双保险之一：名字里不允许出现 ".."（防路径穿越）。
    rest_ok && tail_ok && !name.contains("..") && !name.contains('/') && !name.contains('\\')
}

fn backup_dir_for(db_path: &Path) -> PathBuf {
    db_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("backups")
}

pub fn get_backup_dir(db_path: &Path) -> PathBuf {
    backup_dir_for(db_path)
}

fn timestamp(now_ms: i64) -> String {
    let local = chrono::DateTime::from_timestamp_millis(now_ms)
        .map(|utc| utc.with_timezone(&chrono::Local))
        .unwrap_or_else(chrono::Local::now);
    local.format("%Y%m%d-%H%M%S").to_string()
}

/// 新备份的文件名；冲突时加数字后缀（`VACUUM INTO` 拒绝覆盖已有文件）。
pub fn backup_file_name(now_ms: i64, attempt: u32) -> String {
    let suffix = if attempt == 0 {
        String::new()
    } else {
        format!("-{attempt}")
    };
    format!("jitter-{}{suffix}.db", timestamp(now_ms))
}

/// 校验文件名并返回备份文件的绝对路径（防路径穿越）。
pub fn resolve_backup_path(db_path: &Path, name: &str) -> Result<PathBuf, BackupError> {
    if !name_is_valid(name) {
        return Err(fail(&format!("备份文件名不合法: {name}")));
    }
    let dir = backup_dir_for(db_path);
    let target = dir.join(name);
    // 双保险：解析后必须仍然在备份目录里。
    if target.parent() != Some(dir.as_path()) {
        return Err(fail(&format!("备份文件名不合法: {name}")));
    }
    Ok(target)
}

fn mtime_ms(metadata: &fs::Metadata) -> f64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

static BACKUP_CREATE_LOCK: Mutex<()> = Mutex::new(());

/// 做一份完整快照（活库上安全，正确合并 WAL）。
pub fn create_backup(db_path: &Path, now_ms: i64) -> Result<BackupEntry, BackupError> {
    create_backup_impl(db_path, now_ms, |_| {})
}

#[doc(hidden)]
pub fn create_backup_with_reservation_gate(
    db_path: &Path,
    now_ms: i64,
    after_reservation: impl FnOnce(&Path),
) -> Result<BackupEntry, BackupError> {
    create_backup_impl(db_path, now_ms, after_reservation)
}

fn create_backup_impl(
    db_path: &Path,
    now_ms: i64,
    after_reservation: impl FnOnce(&Path),
) -> Result<BackupEntry, BackupError> {
    // 选名与 VACUUM INTO 之间必须互斥，且数据库连接不能被其他备份操作插入。
    let _create_guard = BACKUP_CREATE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = backup_dir_for(db_path);
    fs::create_dir_all(&dir)?;
    // 快照时强制把 WAL 合并进主文件，确保 VACUUM INTO 拿到的是最新状态。
    db::with_connection(|conn| {
        let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE);", [], |_| Ok(()));
        Ok(())
    })?;

    let mut target: Option<PathBuf> = None;
    for attempt in 0..100u32 {
        let candidate = dir.join(backup_file_name(now_ms, attempt));
        if !candidate.exists() {
            target = Some(candidate);
            break;
        }
    }
    let target = target.ok_or_else(|| fail("备份文件名冲突，无法创建备份"))?;
    after_reservation(&target);

    db::with_connection(|conn| {
        let escaped = target.to_string_lossy().replace('\'', "''");
        conn.execute(&format!("VACUUM INTO '{escaped}'"), [])?;
        Ok(())
    })
    .map_err(|error: db::DbError| {
        // SQLite 的既有目标错误不是本次创建的半成品，不能删掉别人的文件。
        if !error.0.contains("output file already exists") {
            let _ = fs::remove_file(&target);
        }
        BackupError(error.0)
    })?;

    let metadata = fs::metadata(&target)?;
    Ok(BackupEntry {
        name: target
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default(),
        size: metadata.len(),
        modified_at: mtime_ms(&metadata),
    })
}

/// 列出全部备份（按时间倒序）。
pub fn list_backups(db_path: &Path) -> Vec<BackupEntry> {
    let dir = backup_dir_for(db_path);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut result: Vec<BackupEntry> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name_is_valid(&name) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        result.push(BackupEntry {
            name,
            size: metadata.len(),
            modified_at: mtime_ms(&metadata),
        });
    }
    result.sort_by(|a, b| {
        b.modified_at
            .partial_cmp(&a.modified_at)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    result
}

/// 备份文件是否存在。
pub fn backup_exists(db_path: &Path, name: &str) -> Result<bool, BackupError> {
    Ok(resolve_backup_path(db_path, name)?.exists())
}

/// 删除一份备份。
pub fn delete_backup(db_path: &Path, name: &str) -> Result<(), BackupError> {
    let target = resolve_backup_path(db_path, name)?;
    if !target.exists() {
        return Err(fail(&format!("备份不存在: {name}")));
    }
    fs::remove_file(&target)?;
    Ok(())
}

/// 当前代码支持的数据库 schema 版本（`PRAGMA user_version`）。
pub const DEFAULT_SUPPORTED_SCHEMA_VERSION: i64 = db::SCHEMA_VERSION;

/// 恢复时必须存在的关键表与列（与 db::SCHEMA 的迁移底线一致）。
/// 不在列表里的表/列（如 test_runs、holiday_years）由 init_db 幂等重建，
/// 不作为恢复的硬性前提。
const REQUIRED_SCHEMA: &[(&str, &[&str])] = &[
    (
        "tasks",
        &[
            "id",
            "name",
            "request_url",
            "request_method",
            "window_start",
            "window_end",
            "created_at",
            "updated_at",
        ],
    ),
    ("logs", &["id", "task_id", "executed_at"]),
    ("settings", &["key", "value"]),
];

/// 完整校验一个数据库文件：可打开（只读）、quick_check 通过、
/// 关键表/列与当前 schema 兼容、user_version 不高于 supported_schema_version。
///
/// 只做校验，绝不写文件（含创建 WAL/SHM）。
pub fn validate_database_file(
    path: &Path,
    supported_schema_version: i64,
) -> Result<(), BackupError> {
    if !path.exists() {
        return Err(fail(&format!("文件不存在: {}", path.display())));
    }
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|error| fail(&format!("备份不是可打开的 SQLite 数据库: {error}")))?;

    let quick_check: String = conn
        .query_row("PRAGMA quick_check;", [], |row| row.get(0))
        .map_err(|error| fail(&format!("备份完整性检查失败: {error}")))?;
    if quick_check != "ok" {
        return Err(fail("备份文件已损坏（quick_check 未通过）"));
    }

    let user_version: i64 = conn
        .query_row("PRAGMA user_version;", [], |row| row.get(0))
        .map_err(|error| fail(&format!("读取 user_version 失败: {error}")))?;
    if user_version > supported_schema_version {
        return Err(fail(&format!(
            "备份的 schema 版本 {user_version} 高于当前支持的版本 {supported_schema_version}，拒绝恢复"
        )));
    }

    for (table, columns) in REQUIRED_SCHEMA {
        let exists: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1;",
                [table],
                |row| row.get(0),
            )
            .map_err(|error| fail(&format!("检查备份表 {table} 失败: {error}")))?;
        if exists != 1 {
            return Err(fail(&format!("备份缺少关键表: {table}")));
        }
        let mut statement = conn
            .prepare(&format!("PRAGMA table_info({table})"))
            .map_err(|error| fail(&format!("检查备份表 {table} 的列失败: {error}")))?;
        let existing: Vec<String> = statement
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|error| fail(&format!("检查备份表 {table} 的列失败: {error}")))?
            .filter_map(|result| result.ok())
            .collect();
        drop(statement);
        for column in *columns {
            if !existing.iter().any(|name| name == column) {
                return Err(fail(&format!("备份表 {table} 缺少关键列: {column}")));
            }
        }
    }
    Ok(())
}

static BACKUP_UPLOAD_LOCK: Mutex<()> = Mutex::new(());
static BACKUP_UPLOAD_SEQUENCE: AtomicU32 = AtomicU32::new(0);

fn create_upload_staging(dir: &Path) -> Result<(PathBuf, fs::File), BackupError> {
    loop {
        let sequence = BACKUP_UPLOAD_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let staging = dir.join(format!(
            ".jitter-upload-{}-{sequence}.tmp",
            std::process::id()
        ));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staging)
        {
            Ok(file) => return Ok((staging, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

/// 把上传的字节保存为一份备份（文件名固定加 uploaded- 前缀）。
///
/// 只认 SQLite magic 是不够的：先落到临时文件做完整校验，通过后才启用。
pub fn save_uploaded_backup(
    db_path: &Path,
    name: &str,
    bytes: &[u8],
) -> Result<BackupEntry, BackupError> {
    if !name_is_valid(name) {
        return Err(fail(&format!("备份文件名不合法: {name}")));
    }
    let safe_name = if name.starts_with("uploaded-") {
        name.to_string()
    } else {
        format!("uploaded-{name}")
    };
    if !name_is_valid(&safe_name) {
        return Err(fail(&format!("备份文件名不合法: {safe_name}")));
    }
    let dir = backup_dir_for(db_path);
    fs::create_dir_all(&dir)?;

    // 串行化发布决策，避免同名请求在检查目标后互相覆盖。
    let _upload_guard = BACKUP_UPLOAD_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let target = dir.join(&safe_name);
    if target.exists() {
        return Err(fail(&format!("同名备份已存在: {safe_name}")));
    }

    let (staging, mut file) = create_upload_staging(&dir)?;
    if let Err(error) = file.write_all(bytes) {
        drop(file);
        let _ = fs::remove_file(&staging);
        return Err(error.into());
    }
    drop(file);
    if let Err(error) = validate_database_file(&staging, DEFAULT_SUPPORTED_SCHEMA_VERSION) {
        let _ = fs::remove_file(&staging);
        return Err(error);
    }

    // hard_link 在同一目录内原子创建目标，且目标已存在时必定失败；
    // 不同于 rename，Windows 上不会覆盖并发发布或既有备份。
    if let Err(error) = fs::hard_link(&staging, &target) {
        let _ = fs::remove_file(&staging);
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            return Err(fail(&format!("同名备份已存在: {safe_name}")));
        }
        return Err(error.into());
    }
    // 只清理本次 create_new 成功获得的 staging；发布失败时也绝不碰目标。
    let _ = fs::remove_file(&staging);

    let metadata = fs::metadata(&target)?;
    Ok(BackupEntry {
        name: safe_name,
        size: metadata.len(),
        modified_at: mtime_ms(&metadata),
    })
}

#[derive(Debug, Clone)]
pub struct RestorePlan {
    pub backup_path: PathBuf,
    pub safety_name: String,
}

pub fn validate_restore_backup(db_path: &Path, name: &str) -> Result<PathBuf, BackupError> {
    let backup_path = resolve_backup_path(db_path, name)?;
    if !backup_path.exists() {
        return Err(fail(&format!("备份不存在: {name}")));
    }
    validate_database_file(&backup_path, DEFAULT_SUPPORTED_SCHEMA_VERSION)?;
    Ok(backup_path)
}

/// 校验备份（存在 + 内容合法），再为当前库另存安全备份。
/// 校验失败时不会创建任何新文件、不会触碰现场库。
pub fn prepare_restore(
    db_path: &Path,
    name: &str,
    now_ms: i64,
) -> Result<RestorePlan, BackupError> {
    let backup_path = validate_restore_backup(db_path, name)?;
    let safety = create_backup(db_path, now_ms)?;
    Ok(RestorePlan {
        backup_path,
        safety_name: safety.name,
    })
}

/// 默认的文件替换实现：std rename。
/// Windows 上 MoveFileEx 带 REPLACE_EXISTING，可原子覆盖已存在的目标文件。
fn default_replace(source: &Path, target: &Path) -> Result<(), std::io::Error> {
    fs::rename(source, target)
}

fn sidecar_path(db_path: &Path, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}{suffix}", db_path.to_string_lossy()))
}

/// 旧版本使用固定名的安全副本（`<db>.restore-safe[-wal|-shm]`）。
/// 新实现不再创建它们，但 rollback/finalize 仍需能消化升级前遗留的现场。
const LEGACY_SAFE_SUFFIXES: [&str; 3] = [".restore-safe", ".restore-safe-wal", ".restore-safe-shm"];

/// 恢复证据根目录：`<db>.restore-evidence/`，每个恢复操作一个唯一子目录。
fn evidence_root(db_path: &Path) -> PathBuf {
    sidecar_path(db_path, ".restore-evidence")
}

static RESTORE_OP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn next_op_id() -> String {
    let sequence = RESTORE_OP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("{}-{}-{}", std::process::id(), nanos, sequence)
}

fn list_op_dirs(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();
    dirs
}

/// 是否存在「未完成恢复」的证据（新式操作目录或旧式固定名副本）。
/// 存在即说明上一次恢复的 rollback/finalize 没有走完，必须保留现场。
fn unresolved_evidence(db_path: &Path) -> Option<PathBuf> {
    if let Some(dir) = list_op_dirs(&evidence_root(db_path)).into_iter().next() {
        return Some(dir);
    }
    LEGACY_SAFE_SUFFIXES
        .iter()
        .map(|suffix| sidecar_path(db_path, suffix))
        .find(|path| path.exists())
}

fn sync_file(path: &Path) {
    if let Ok(file) = fs::File::open(path) {
        let _ = file.sync_all();
    }
}

fn copy_evidence(src: &Path, dst: &Path) -> Result<(), std::io::Error> {
    if !src.exists() {
        return Ok(());
    }
    fs::copy(src, dst)?;
    sync_file(dst);
    Ok(())
}

/// 证据完整性标记（meta）最后原子写入：有 meta 即证据完整落盘。
fn write_stage_meta(dir: &Path, had_live: bool) -> Result<(), BackupError> {
    let tmp = dir.join("meta.tmp");
    let body = format!("had_live={}\nstage=staged\n", if had_live { 1 } else { 0 });
    fs::write(&tmp, body)?;
    sync_file(&tmp);
    fs::rename(&tmp, dir.join("meta"))?;
    Ok(())
}

fn read_stage_meta(dir: &Path) -> Option<bool> {
    let text = fs::read_to_string(dir.join("meta")).ok()?;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("had_live=") {
            return Some(value.trim() == "1");
        }
    }
    None
}

/// 换入主库成功后写入提交标记；启动恢复只认带此标记的证据为已提交。
/// 标记必须在主库 rename 之后落盘：若在删除旧 WAL/SHM 后、rename 前崩溃，
/// 没有标记才能让启动恢复回滚证据，而不是误删旧 WAL。
fn write_commit_marker(dir: &Path) -> Result<(), BackupError> {
    let tmp = dir.join("committed.tmp");
    fs::write(&tmp, b"committed\n")?;
    sync_file(&tmp);
    fs::rename(&tmp, dir.join("committed"))?;
    sync_file(dir);
    Ok(())
}

fn has_commit_marker(dir: &Path) -> bool {
    dir.join("committed").is_file()
}

fn remove_staging_for_evidence(db_path: &Path, dir: &Path) {
    let Some(op) = dir.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    let staging = sidecar_path(db_path, &format!(".restore-staging-{op}"));
    let _ = fs::remove_file(staging);
}

/// 把一个证据集（main/wal/shm）**复制**回现场；绝不消耗证据。
/// 返回按边车命名的错误列表，供调用方决定是否消化证据。
/// 重试语义：每步都以证据为权威，重跑同一证据集是幂等的，
/// 不会删除上一次已成功复制回来的 live sidecar（先删后复制同源数据）。
fn restore_from_evidence_set(
    db_path: &Path,
    main_ev: &Path,
    wal_ev: &Path,
    shm_ev: &Path,
    had_live: bool,
) -> Vec<String> {
    let live_wal = sidecar_path(db_path, "-wal");
    let live_shm = sidecar_path(db_path, "-shm");
    let mut errors = Vec::new();
    for (live, ev) in [(live_wal.as_path(), wal_ev), (live_shm.as_path(), shm_ev)] {
        if let Err(error) = fs::remove_file(live) {
            if error.kind() != std::io::ErrorKind::NotFound {
                errors.push(format!("清理 {} 失败: {error}", live.display()));
                continue;
            }
        }
        if ev.exists() {
            if let Err(error) = fs::copy(ev, live) {
                errors.push(format!("恢复 {} 失败: {error}", live.display()));
            }
        }
    }
    if had_live {
        if main_ev.exists() {
            if let Err(error) = fs::copy(main_ev, db_path) {
                errors.push(format!("恢复现场数据库失败: {error}"));
            }
        } else {
            errors.push(format!("缺少主库安全证据: {}", main_ev.display()));
        }
    } else if let Err(error) = fs::remove_file(db_path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            errors.push(format!("清理新数据库失败: {error}"));
        }
    }
    errors
}

/// 用备份文件替换主库文件（调用前必须已经关闭数据库连接）。
///
/// 流程（全程可回滚，坏备份绝不触碰现场）：
/// 1. 完整校验备份；失败立即返回，现场不动。
/// 2. 若存在未处置的恢复证据（上次 swap 后未 rollback/finalize，或旧版
///    固定名 `.restore-safe*` 残留），拒绝新恢复并保留现场：绝不删除旧证据。
/// 3. 备份 → 按操作唯一命名的 staging 副本，再校验 staging（防拷贝损坏）。
/// 4. 现场 db 及 WAL/SHM **复制**到本次操作的证据目录
///    `<db>.restore-evidence/<op-id>/{db,wal,shm}`，meta 最后原子落盘。
/// 5. staging 原子 rename 到主库位置；失败则用证据复制回现场，
///    完全成功后才消化本次证据。
/// 6. 成功后保留证据目录，由调用方在「重新初始化」成功后
///    [`finalize_swap`] 清理、失败时 [`rollback_swap`] 还原。
pub fn swap_database(db_path: &Path, backup_path: &Path) -> Result<(), BackupError> {
    swap_database_with_version(db_path, backup_path, DEFAULT_SUPPORTED_SCHEMA_VERSION)
}

/// 同 [`swap_database`]，但显式指定当前支持的 schema 版本。
pub fn swap_database_with_version(
    db_path: &Path,
    backup_path: &Path,
    supported_schema_version: i64,
) -> Result<(), BackupError> {
    swap_database_impl(
        db_path,
        backup_path,
        supported_schema_version,
        &default_replace,
        &|| {},
    )
}

/// 同 [`swap_database_with_version`]，但注入替换实现（测试回滚路径用）。
pub fn swap_database_with_replace(
    db_path: &Path,
    backup_path: &Path,
    supported_schema_version: i64,
    replace: &(dyn Fn(&Path, &Path) -> Result<(), std::io::Error> + Sync),
) -> Result<(), BackupError> {
    swap_database_impl(
        db_path,
        backup_path,
        supported_schema_version,
        replace,
        &|| {},
    )
}

#[doc(hidden)]
pub fn swap_database_with_hooks_for_test(
    db_path: &Path,
    backup_path: &Path,
    before_commit: &dyn Fn(),
    replace: &(dyn Fn(&Path, &Path) -> Result<(), std::io::Error> + Sync),
) -> Result<(), BackupError> {
    swap_database_impl(
        db_path,
        backup_path,
        DEFAULT_SUPPORTED_SCHEMA_VERSION,
        replace,
        before_commit,
    )
}

fn swap_database_impl(
    db_path: &Path,
    backup_path: &Path,
    supported_schema_version: i64,
    replace: &(dyn Fn(&Path, &Path) -> Result<(), std::io::Error> + Sync),
    before_commit: &dyn Fn(),
) -> Result<(), BackupError> {
    if !backup_path.exists() {
        return Err(fail(&format!("备份不存在: {}", backup_path.display())));
    }
    // 第一步：完整验证。验证失败绝不改动现场。
    validate_database_file(backup_path, supported_schema_version)?;

    // 存在未处置的恢复证据 = 上一次恢复尚未 rollback/finalize。
    // 此时旧证据可能是唯一旧库副本，必须拒绝新恢复并原样保留现场。
    if let Some(leftover) = unresolved_evidence(db_path) {
        return Err(fail(&format!(
            "存在未完成恢复的证据（{}），拒绝新的恢复以保留现场；\
             请先 rollback_swap 回滚或 finalize_swap 确认后再试",
            leftover.display()
        )));
    }

    let op = next_op_id();
    let root = evidence_root(db_path);
    let ev_dir = root.join(&op);
    let staging = sidecar_path(db_path, &format!(".restore-staging-{op}"));
    let live_wal = sidecar_path(db_path, "-wal");
    let live_shm = sidecar_path(db_path, "-shm");
    let ev_main = ev_dir.join("db");
    let ev_wal = ev_dir.join("wal");
    let ev_shm = ev_dir.join("shm");
    // 只清理本次操作自己的中间产物；绝不碰任何既有证据。
    let cleanup_own = |ev_dir: &Path, root: &Path| {
        let _ = fs::remove_file(&staging);
        let _ = fs::remove_dir_all(ev_dir);
        let _ = fs::remove_dir(root);
    };

    fs::create_dir_all(&root)?;
    fs::create_dir(&ev_dir).map_err(|error| fail(&format!("创建恢复证据目录失败: {error}")))?;

    // 第二步：备份 → staging，并验证拷贝完整性。
    if let Err(error) = fs::copy(backup_path, &staging) {
        cleanup_own(&ev_dir, &root);
        return Err(error.into());
    }
    if let Err(error) = validate_database_file(&staging, supported_schema_version) {
        cleanup_own(&ev_dir, &root);
        return Err(error);
    }

    // 第三步：现场安全证据（含 WAL/SHM），复制而非移动，meta 标记完整落盘。
    let had_live = db_path.exists();
    let stage_result = (|| -> Result<(), BackupError> {
        if had_live {
            fs::copy(db_path, &ev_main)?;
            sync_file(&ev_main);
        }
        copy_evidence(&live_wal, &ev_wal)?;
        copy_evidence(&live_shm, &ev_shm)?;
        write_stage_meta(&ev_dir, had_live)
    })();
    if let Err(error) = stage_result {
        cleanup_own(&ev_dir, &root);
        return Err(error);
    }

    // 第四步：删除陈旧边车 + 原子替换；任何一步失败都用证据回滚。
    before_commit();
    let commit_result = (|| -> Result<(), BackupError> {
        for live in [live_wal.as_path(), live_shm.as_path()] {
            if let Err(error) = fs::remove_file(live) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    return Err(fail(&format!("清理 {} 失败: {error}", live.display())));
                }
            }
        }
        replace(&staging, db_path)
            .map_err(|error| fail(&format!("替换数据库文件失败: {error}")))?;
        Ok(())
    })();

    if let Err(error) = commit_result {
        // 回滚：把证据复制回现场（用真实 rename 之外的幂等复制，不消耗证据）。
        let _ = fs::remove_file(&staging);
        let rollback_errors =
            restore_from_evidence_set(db_path, &ev_main, &ev_wal, &ev_shm, had_live);
        if rollback_errors.is_empty() {
            // 现场已完全还原，本次证据才有资格被消化。
            let _ = fs::remove_dir_all(&ev_dir);
            let _ = fs::remove_dir(&root);
            return Err(error);
        }
        return Err(fail(&format!(
            "{error}；且回滚失败: {}",
            rollback_errors.join("；")
        )));
    }
    // 标记写入失败也不能留下「已换入但未提交」的歧义状态：立刻回滚。
    if let Err(error) = write_commit_marker(&ev_dir) {
        let rollback_errors =
            restore_from_evidence_set(db_path, &ev_main, &ev_wal, &ev_shm, had_live);
        if rollback_errors.is_empty() {
            remove_staging_for_evidence(db_path, &ev_dir);
            let _ = fs::remove_dir_all(&ev_dir);
            let _ = fs::remove_dir(&root);
            return Err(error);
        }
        return Err(fail(&format!(
            "{error}；且回滚失败: {}",
            rollback_errors.join("；")
        )));
    }
    Ok(())
}

/// 换入后「重新初始化失败」的回滚：把 swap 时保留的安全证据**复制**回现场。
///
/// 证据只有在全部还原成功后才被删除；任何一步失败都原样保留证据，
/// 因此重试不会丢失 WAL/SHM，也不会覆盖不了已还原的 live sidecar。
/// 返回 true 表示确实存在安全证据并已还原。
pub fn rollback_swap(db_path: &Path) -> Result<bool, BackupError> {
    let root = evidence_root(db_path);
    let ops = list_op_dirs(&root);
    let legacy_paths: Vec<PathBuf> = LEGACY_SAFE_SUFFIXES
        .iter()
        .map(|suffix| sidecar_path(db_path, suffix))
        .collect();
    let legacy_main = &legacy_paths[0];
    let legacy_present = legacy_paths.iter().any(|path| path.exists());
    if ops.is_empty() && !legacy_present {
        return Ok(false);
    }

    let mut restored = false;
    let mut errors: Vec<String> = Vec::new();

    for dir in &ops {
        let Some(had_live) = read_stage_meta(dir) else {
            // meta 未落盘说明还没进入换入步骤，现场库没有被改动；
            // 只清理这个不完整的证据目录与 staging 中间文件。
            remove_staging_for_evidence(db_path, dir);
            if let Err(error) = fs::remove_dir_all(dir) {
                errors.push(format!("清理不完整恢复证据 {} 失败: {error}", dir.display()));
            }
            continue;
        };
        if !had_live {
            // 换入前本无现场库：没有需要还原的旧数据，直接消化证据。
            remove_staging_for_evidence(db_path, dir);
            let _ = fs::remove_dir_all(dir);
            continue;
        }
        let set_errors = restore_from_evidence_set(
            db_path,
            &dir.join("db"),
            &dir.join("wal"),
            &dir.join("shm"),
            true,
        );
        if set_errors.is_empty() {
            remove_staging_for_evidence(db_path, dir);
            if let Err(error) = fs::remove_dir_all(dir) {
                errors.push(format!("清理恢复证据 {} 失败: {error}", dir.display()));
            }
            restored = true;
        } else {
            errors.extend(set_errors);
        }
    }

    // 旧版固定名证据（升级前遗留现场）：同样只复制、成功后才删除。
    if legacy_main.exists() {
        let set_errors = restore_from_evidence_set(
            db_path,
            legacy_main.as_path(),
            legacy_paths[1].as_path(),
            legacy_paths[2].as_path(),
            true,
        );
        if set_errors.is_empty() {
            for path in &legacy_paths {
                if let Err(error) = fs::remove_file(path) {
                    if error.kind() != std::io::ErrorKind::NotFound {
                        errors.push(format!("清理旧证据 {} 失败: {error}", path.display()));
                    }
                }
            }
            restored = true;
        } else {
            errors.extend(set_errors);
        }
    } else if legacy_present {
        errors.push("存在缺少主库安全副本的旧证据，已保留现场，请先人工确认".to_string());
    }

    if !errors.is_empty() {
        return Err(fail(&format!(
            "回滚未完成，恢复证据已保留: {}",
            errors.join("；")
        )));
    }
    let _ = fs::remove_dir(&root);
    Ok(restored)
}

/// 进程启动时处理上一次恢复遗留的未完成证据。
///
/// 正常流程在换库后会立刻 finalize/rollback；如果进程在两步之间崩溃，
/// 下次启动若不处理，之后所有恢复都会因 `unresolved_evidence` 永久失败。
/// 只有证据目录带提交标记、且现场库通过校验时才 finalize（说明换入已完成）；
/// 其余情况一律回滚，避免在「旧 WAL 已删、新库尚未换入」的崩溃窗口丢数据。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterruptedRestoreAction {
    Finalized,
    RolledBack,
}

pub fn recover_interrupted_restore(
    db_path: &Path,
    supported_schema_version: i64,
) -> Result<Option<InterruptedRestoreAction>, BackupError> {
    let root = evidence_root(db_path);
    let ops = list_op_dirs(&root);
    let legacy_present = LEGACY_SAFE_SUFFIXES
        .iter()
        .any(|suffix| sidecar_path(db_path, suffix).exists());
    if ops.is_empty() && !legacy_present {
        return Ok(None);
    }
    let all_committed = !ops.is_empty() && ops.iter().all(|dir| has_commit_marker(dir));
    if all_committed
        && !legacy_present
        && validate_database_file(db_path, supported_schema_version).is_ok()
    {
        finalize_swap(db_path)?;
        return Ok(Some(InterruptedRestoreAction::Finalized));
    }
    if rollback_swap(db_path)? {
        return Ok(Some(InterruptedRestoreAction::RolledBack));
    }
    Ok(None)
}

/// 恢复后的库确认初始化成功后，清理换入时保留的恢复证据
/// （含新式操作目录与旧版固定名副本）。
pub fn finalize_swap(db_path: &Path) -> Result<(), BackupError> {
    let root = evidence_root(db_path);
    for dir in list_op_dirs(&root) {
        remove_staging_for_evidence(db_path, &dir);
        if let Err(error) = fs::remove_dir_all(&dir) {
            return Err(fail(&format!("清理 {} 失败: {error}", dir.display())));
        }
    }
    if let Err(error) = fs::remove_dir(&root) {
        if error.kind() != std::io::ErrorKind::NotFound {
            return Err(fail(&format!("清理 {} 失败: {error}", root.display())));
        }
    }
    for suffix in LEGACY_SAFE_SUFFIXES {
        let path = sidecar_path(db_path, suffix);
        if let Err(error) = fs::remove_file(&path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                return Err(fail(&format!("清理 {} 失败: {error}", path.display())));
            }
        }
    }
    Ok(())
}

/// 当前毫秒（给没有时钟上下文的调用方）。
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}
