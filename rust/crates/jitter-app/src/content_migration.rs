use jitter_core::db;
use std::time::Duration;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub(crate) const DEFAULT_BATCH_SIZE: i64 = 64;
const ERROR_RETRY: Duration = Duration::from_secs(5);
const BLOCKED_RETRY: Duration = Duration::from_secs(60);
/// 迁移结束后的空闲复查间隔：日志被清理后，空出来的页要还回磁盘。
const IDLE_RECHECK: Duration = Duration::from_secs(600);

#[derive(Default)]
struct ReconcileProgress {
    cursor: i64,
    report: db::ContentReconcileReport,
}

#[derive(Default)]
struct MigrationProgress {
    reconcile: Option<ReconcileProgress>,
    restore_generation: u64,
}

static RESTORE_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) static RESTORE_GATE: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());
static MIGRATION_NOTIFY: Notify = Notify::const_new();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContentMigrationStep {
    Worked,
    Ready,
    Idle,
    Blocked,
}

pub(crate) async fn enable_content_storage_writes() -> Result<(), db::DbError> {
    db::blocking(|| {
        // 已经切到新模式就别退回双写：否则新记录又会写回旧列。
        if db::content_write_mode()? == db::ContentWriteMode::V2 {
            return Ok(());
        }
        db::content_write_mode_set(db::ContentWriteMode::Dual)
    })
    .await
}

pub(crate) fn notify_content_storage_migration() {
    RESTORE_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    MIGRATION_NOTIFY.notify_one();
}

async fn run_content_migration_step(
    batch_size: i64,
    progress: &mut MigrationProgress,
) -> Result<ContentMigrationStep, db::DbError> {
    let _restore_permit = RESTORE_GATE.read().await;
    // 必须等换库完成后再读代次，否则可能沿用等待期间已失效的游标。
    let generation = RESTORE_GENERATION.load(std::sync::atomic::Ordering::SeqCst);
    if progress.restore_generation != generation {
        *progress = MigrationProgress {
            restore_generation: generation,
            ..Default::default()
        };
    }
    let status = db::blocking(|| db::content_storage_status()).await?;

    // 第一步：把旧日志迁到内容寻址结构（正文按需拆块）；失败行也要定期重试，
    // 否则 pending 归零后它们永远不会再被处理。
    if status.pending > 0 || status.failed > 0 {
        let batch = db::blocking(move || db::content_backfill_batch(Some(batch_size))).await?;
        if batch.processed > 0 {
            progress.reconcile = None;
            return Ok(ContentMigrationStep::Worked);
        }
        if batch.failed > 0 {
            tracing::warn!("日志内容回填失败 {} 条，稍后重试", batch.failed);
            return Ok(ContentMigrationStep::Blocked);
        }
        if batch.pending > 0 {
            // 没有任何进展却还有待迁移行：退避重试，不能空转。
            tracing::warn!("日志内容回填没有进展，{} 条待处理，稍后重试", batch.pending);
            return Ok(ContentMigrationStep::Blocked);
        }
    }

    // 第二步：逐行对账（块齐全、哈希对得上、与旧列逐字相等）。
    if !status.reads_ready {
        let reconcile = progress.reconcile.get_or_insert_with(Default::default);
        let cursor = reconcile.cursor;
        let scan = db::blocking(move || db::content_reconcile_batch(cursor, Some(batch_size))).await?;
        reconcile.report.total += scan.report.total;
        reconcile.report.mismatches += scan.report.mismatches;
        reconcile.report.backfillable += scan.report.backfillable;
        reconcile.cursor = scan.next_cursor;
        if !scan.done {
            #[cfg(test)]
            reconcile_step_test_gate().await;
            return Ok(ContentMigrationStep::Worked);
        }
        let completed = reconcile.report;
        let report = db::blocking(move || db::content_reconcile_finish(completed)).await?;
        progress.reconcile = None;
        if !report.ready {
            tracing::warn!(
                "日志内容对账未通过：{} 条不匹配，{} 条待处理；保留旧列读取",
                report.mismatches,
                report.pending
            );
            return Ok(ContentMigrationStep::Blocked);
        }
        // 对账通过：切读 + 切写入模式，之后的新记录只写内容寻址结构。
        db::blocking(|| db::content_reads_enable(true)).await?;
        db::blocking(|| db::content_write_mode_set(db::ContentWriteMode::V2)).await?;
        tracing::info!("日志内容对账通过，详情读取已切换，新记录改用分块去重模式写入");
        return Ok(ContentMigrationStep::Ready);
    }

    // 第三步：压缩旧列——把历史里重复的正文副本从日志行里清掉。
    let compact = db::blocking(move || db::content_compact_batch(Some(batch_size))).await?;
    if compact.compacted > 0 {
        progress.reconcile = None;
        return Ok(ContentMigrationStep::Worked);
    }
    if compact.remaining > 0 {
        // 一行都没压缩却还有剩余：退避重试，不能空转。
        tracing::warn!(
            "日志旧列压缩没有进展：剩余 {} 条，稍后重试",
            compact.remaining
        );
        return Ok(ContentMigrationStep::Blocked);
    }

    // 第四步：清理孤儿内容并把空闲页还给文件。
    db::blocking(|| db::collect_unreferenced_content_now()).await?;
    let reclaim = db::blocking(|| db::reclaim_space()).await?;
    db::blocking(|| db::wal_checkpoint_truncate()).await?;
    if reclaim.full_vacuum {
        tracing::info!(
            "日志内容压缩完成：回收空闲页 {} 字节，全库重整后共 {} 页",
            reclaim.freed_bytes,
            reclaim.page_count
        );
    }

    if status.failed > 0 {
        // 失败行保留旧列原文，仍然可读；稍后继续重试。
        tracing::warn!(
            "日志内容迁移仍有 {} 条失败（旧列保留），稍后重试",
            status.failed
        );
        return Ok(ContentMigrationStep::Blocked);
    }
    Ok(ContentMigrationStep::Idle)
}

async fn wait_for_wakeup(cancel: &CancellationToken, retry: Option<Duration>) {
    if let Some(retry) = retry {
        tokio::select! {
            _ = cancel.cancelled() => {}
            _ = MIGRATION_NOTIFY.notified() => {}
            _ = tokio::time::sleep(retry) => {}
        }
    } else {
        tokio::select! {
            _ = cancel.cancelled() => {}
            _ = MIGRATION_NOTIFY.notified() => {}
        }
    }
}

async fn run_content_migration_worker(batch_size: i64, cancel: CancellationToken) {
    let mut progress = MigrationProgress::default();
    loop {
        if cancel.is_cancelled() {
            return;
        }
        let step = match run_content_migration_step(batch_size, &mut progress).await {
            Ok(step) => step,
            Err(error) => {
                tracing::warn!("日志内容迁移步骤失败，稍后重试: {error}");
                wait_for_wakeup(&cancel, Some(ERROR_RETRY)).await;
                continue;
            }
        };
        #[cfg(test)]
        worker_test_gate().await;
        match step {
            ContentMigrationStep::Worked => tokio::task::yield_now().await,
            ContentMigrationStep::Ready => {
                tracing::info!("日志内容寻址迁移与对账完成，详情读取已切换");
                // 切读/切写只是第一步，后面还要压缩历史旧列并回收空间；
                // 短暂让出后继续下一步，不能在这里等下一次重启才做压缩。
                wait_for_wakeup(&cancel, Some(Duration::from_millis(20))).await;
            }
            ContentMigrationStep::Idle => wait_for_wakeup(&cancel, Some(IDLE_RECHECK)).await,
            ContentMigrationStep::Blocked => wait_for_wakeup(&cancel, Some(BLOCKED_RETRY)).await,
        }
    }
}

pub(crate) struct ContentStorageMigration {
    cancel: CancellationToken,
    handle: Option<JoinHandle<()>>,
}

impl ContentStorageMigration {
    pub(crate) fn spawn(batch_size: i64) -> Self {
        let cancel = CancellationToken::new();
        let worker_cancel = cancel.clone();
        let handle = tokio::spawn(run_content_migration_worker(batch_size, worker_cancel));
        Self {
            cancel,
            handle: Some(handle),
        }
    }

    pub(crate) async fn stop(mut self) {
        self.cancel.cancel();
        let Some(handle) = self.handle.take() else {
            return;
        };
        // 每个步骤都是有界数据库工作；关停必须等已开始步骤真正释放连接和锁。
        handle.await.expect("日志内容迁移任务异常退出");
    }
}

#[cfg(test)]
static WORKER_READY: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>> =
    std::sync::Mutex::new(None);
#[cfg(test)]
static WORKER_RELEASE: std::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
async fn worker_test_gate() {
    let release = WORKER_RELEASE.lock().expect("worker release").take();
    if let Some(release) = release {
        let ready = WORKER_READY.lock().expect("worker ready").take();
        if let Some(ready) = ready {
            let _ = ready.send(());
        }
        let _ = release.await;
    }
}

#[cfg(test)]
static RECONCILE_READY: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>> =
    std::sync::Mutex::new(None);
#[cfg(test)]
static RECONCILE_RELEASE: std::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
async fn reconcile_step_test_gate() {
    let release = RECONCILE_RELEASE.lock().expect("reconcile release").take();
    if let Some(release) = release {
        let ready = RECONCILE_READY.lock().expect("reconcile ready").take();
        if let Some(ready) = ready {
            let _ = ready.send(());
        }
        let _ = release.await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jitter_core::db::{self, NewLogInput, NewTaskInput, RequestParts};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    static SEQ: AtomicU32 = AtomicU32::new(0);

    fn temp_db() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jitter-content-worker-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir.join("app.db")
    }

    fn seed_pending_log(path: &std::path::Path) {
        db::init_db(Some(&path.to_string_lossy())).expect("init");
        db::create_task(
            &NewTaskInput {
                name: "content migration".into(),
                schedule_kind: Some("interval".into()),
                interval_seconds: Some(3600),
                request: RequestParts {
                    url: "http://127.0.0.1:1/".into(),
                    method: "GET".into(),
                    headers: Some("{}".into()),
                    body: None,
                    options: Some("{}".into()),
                },
                ..Default::default()
            },
            "migration-task",
            1000,
        )
        .expect("task");
        db::insert_log(&NewLogInput {
            task_id: "migration-task".into(),
            executed_at: 1000,
            request_url: Some("http://127.0.0.1:1/".into()),
            request_method: Some("GET".into()),
            request_headers: Some("{}".into()),
            response_status: Some(200),
            response_body: Some("legacy body".into()),
            ..Default::default()
        })
        .expect("legacy log");
    }

    fn cleanup(path: &std::path::Path) {
        db::close_db();
        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[tokio::test]
    async fn migration_backfills_small_batches_and_switches_reads_only_after_reconcile() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        let path = temp_db();
        seed_pending_log(&path);
        enable_content_storage_writes()
            .await
            .expect("enable dual write");

        let mut progress = MigrationProgress::default();
        assert_eq!(
            run_content_migration_step(1, &mut progress)
                .await
                .expect("first batch"),
            ContentMigrationStep::Worked
        );
        let status = db::blocking(|| db::content_storage_status())
            .await
            .expect("status");
        assert_eq!(status.backfilled, 1);
        assert_eq!(status.pending, 0);
        assert!(!status.reads_active, "回填完成但尚未对账，不得切读");

        assert_eq!(
            run_content_migration_step(1, &mut progress)
                .await
                .expect("reconcile"),
            ContentMigrationStep::Worked
        );
        assert_eq!(
            run_content_migration_step(1, &mut progress)
                .await
                .expect("reconcile"),
            ContentMigrationStep::Ready
        );
        let status = db::blocking(|| db::content_storage_status())
            .await
            .expect("status");
        assert!(status.reads_active, "对账通过后才允许切读");
        cleanup(&path);
    }

    #[tokio::test]
    async fn reconciliation_yields_the_database_gate_between_batches() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        let path = temp_db();
        seed_pending_log(&path);
        for executed_at in 1001..1003 {
            db::insert_log(&NewLogInput {
                task_id: "migration-task".into(),
                executed_at,
                request_url: Some("http://127.0.0.1:1/".into()),
                request_method: Some("GET".into()),
                response_status: Some(200),
                response_body: Some("legacy body".into()),
                ..Default::default()
            })
            .expect("legacy log");
        }
        enable_content_storage_writes().await.expect("dual write");
        let backfill = db::blocking(|| db::content_backfill_batch(Some(10)))
            .await
            .expect("backfill");
        assert_eq!(
            (backfill.processed, backfill.failed, backfill.remaining),
            (3, 0, 0)
        );
        let (ready_tx, mut ready_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        *RECONCILE_READY.lock().expect("ready") = Some(ready_tx);
        *RECONCILE_RELEASE.lock().expect("release") = Some(release_rx);
        let mut progress = MigrationProgress::default();
        let mut step = Box::pin(run_content_migration_step(1, &mut progress));
        tokio::select! {
            result = step.as_mut() => panic!("reconciliation completed before the test gate: {result:?}"),
            ready = &mut ready_rx => ready.expect("ready"),
        }
        assert_eq!(
            tokio::time::timeout(
                Duration::from_secs(1),
                db::blocking(|| { db::content_storage_status() })
            )
            .await
            .expect("unrelated database work must run between batches"),
            Ok(db::content_storage_status().expect("status"))
        );
        release_tx.send(()).expect("release");
        assert_eq!(
            step.as_mut().await.expect("batch"),
            ContentMigrationStep::Worked
        );
        drop(step);
        for _ in 0..3 {
            if run_content_migration_step(1, &mut progress)
                .await
                .expect("reconcile remaining")
                == ContentMigrationStep::Ready
            {
                break;
            }
        }
        assert!(
            db::blocking(|| db::content_storage_status())
                .await
                .expect("status")
                .reads_active
        );
        cleanup(&path);
    }

    #[tokio::test]
    async fn migration_waits_for_the_restore_gate_before_touching_the_database() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        let path = temp_db();
        db::init_db(Some(&path.to_string_lossy())).expect("init");
        enable_content_storage_writes()
            .await
            .expect("enable dual write");
        let restore_permit = RESTORE_GATE.write().await;
        let mut progress = MigrationProgress::default();
        let step = run_content_migration_step(64, &mut progress);
        tokio::pin!(step);

        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut step)
                .await
                .is_err(),
            "恢复换库期间迁移步骤不能进入数据库"
        );
        assert!(
            !db::blocking(|| db::content_storage_status())
                .await
                .expect("status")
                .reads_ready,
            "被恢复门挡住时不得提前写入对账结论"
        );

        drop(restore_permit);
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), step)
                .await
                .expect("step completes")
                .expect("step task"),
            ContentMigrationStep::Ready
        );
        cleanup(&path);
    }

    #[tokio::test]
    async fn restore_generation_is_rechecked_after_waiting_for_the_gate() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        let path = temp_db();
        seed_pending_log(&path);
        enable_content_storage_writes()
            .await
            .expect("enable dual write");
        db::blocking(|| db::content_backfill_batch(Some(64)))
            .await
            .expect("backfill");
        let mut progress = MigrationProgress {
            reconcile: Some(ReconcileProgress {
                cursor: i64::MAX,
                report: db::ContentReconcileReport {
                    mismatches: 1,
                    ..Default::default()
                },
            }),
            restore_generation: RESTORE_GENERATION.load(std::sync::atomic::Ordering::SeqCst),
        };
        let restore_permit = RESTORE_GATE.write().await;
        let mut step = Box::pin(run_content_migration_step(64, &mut progress));
        assert!(
            tokio::time::timeout(Duration::from_millis(20), step.as_mut())
                .await
                .is_err(),
            "迁移步骤应先进入恢复门等待"
        );
        notify_content_storage_migration();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), step.as_mut())
                .await
                .is_err(),
            "迁移步骤必须等待恢复换库完成"
        );
        drop(restore_permit);
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), step)
                .await
                .expect("step completes")
                .expect("step task"),
            ContentMigrationStep::Worked,
            "等待恢复门期间发生的换库必须作废旧对账进度并重新扫描"
        );
        assert_eq!(
            run_content_migration_step(64, &mut progress)
                .await
                .expect("reconcile replacement"),
            ContentMigrationStep::Ready
        );
        cleanup(&path);
    }

    #[tokio::test]
    async fn worker_continues_from_ready_into_compaction_without_a_restart() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        let path = temp_db();
        seed_pending_log(&path);
        enable_content_storage_writes()
            .await
            .expect("enable dual write");
        let worker = ContentStorageMigration::spawn(64);
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let status = db::blocking(|| db::content_storage_status())
                    .await
                    .expect("status");
                if status.write_mode == "v2"
                    && status.pending == 0
                    && status.uncompacted == 0
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("worker must finish compaction after switching reads/writes");
        worker.stop().await;
        cleanup(&path);
    }

    #[tokio::test]
    async fn stopping_the_worker_waits_for_an_in_flight_step() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        let path = temp_db();
        db::init_db(Some(&path.to_string_lossy())).expect("init");
        enable_content_storage_writes()
            .await
            .expect("enable dual write");
        let (ready, release) = arm_worker_gate();
        let worker = ContentStorageMigration::spawn(64);
        tokio::time::timeout(Duration::from_secs(2), ready)
            .await
            .expect("worker reaches the in-flight gate")
            .expect("worker ready");

        let mut stopping = tokio::spawn(worker.stop());
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut stopping)
                .await
                .is_err(),
            "关停必须等待已经开始的迁移步骤收尾"
        );
        release.send(()).expect("release worker");
        tokio::time::timeout(Duration::from_secs(2), stopping)
            .await
            .expect("worker stop completes")
            .expect("worker stop task");
        cleanup(&path);
    }

    #[tokio::test]
    async fn restore_notification_rechecks_the_replacement_database() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        let path = temp_db();
        db::init_db(Some(&path.to_string_lossy())).expect("init");
        enable_content_storage_writes()
            .await
            .expect("enable dual write");
        let worker = ContentStorageMigration::spawn(64);
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if db::blocking(|| db::content_storage_status())
                    .await
                    .expect("status")
                    .reads_active
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("initial database reaches reads");

        db::close_db();
        std::fs::remove_file(&path).expect("remove old database");
        seed_pending_log(&path);
        enable_content_storage_writes()
            .await
            .expect("enable replacement dual write");
        notify_content_storage_migration();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if db::blocking(|| db::content_storage_status())
                    .await
                    .expect("status")
                    .reads_active
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("replacement database reaches reads");
        worker.stop().await;
        cleanup(&path);
    }

    #[cfg(test)]
    fn arm_worker_gate() -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        *WORKER_READY.lock().expect("worker ready") = Some(ready_tx);
        *WORKER_RELEASE.lock().expect("worker release") = Some(release_rx);
        (ready_rx, release_tx)
    }

    /// 迁移跑完必须做到三件事：新记录改用新模式写入、历史旧正文列被清空、
    /// 详情逐字不变。中途任何一步都不许让正在运行的任务写不进去。
    #[tokio::test]
    async fn migration_switches_writes_to_the_new_mode_and_compacts_history() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        let path = temp_db();
        seed_pending_log(&path);
        enable_content_storage_writes()
            .await
            .expect("enable dual write");

        let before: Vec<(Option<String>, Option<String>)> = db::blocking(|| {
            let rows = db::list_logs("migration-task", 100, None).expect("list");
            Ok(rows
                .into_iter()
                .map(|row| {
                    let detail = db::get_log(row.id).expect("detail").expect("exists");
                    (detail.response_body, detail.request_url)
                })
                .collect())
        })
        .await
        .expect("read before");

        // 跑到迁移彻底结束（Idle）。
        let mut progress = MigrationProgress::default();
        for _ in 0..20 {
            match run_content_migration_step(64, &mut progress).await {
                Ok(ContentMigrationStep::Idle) => break,
                Ok(ContentMigrationStep::Blocked) => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Ok(_) => tokio::task::yield_now().await,
                Err(error) => panic!("迁移步骤失败: {error}"),
            }
        }

        let status = db::blocking(|| db::content_storage_status())
            .await
            .expect("status");
        assert_eq!(status.write_mode, "v2", "新记录必须改用只写内容寻址的模式");
        assert_eq!(status.compacted, 1, "历史旧正文列必须被清空");
        assert_eq!(status.uncompacted, 0);
        assert_eq!(status.pending, 0);
        assert_eq!(status.failed, 0);

        // 详情逐字不变。
        let after: Vec<(Option<String>, Option<String>)> = db::blocking(|| {
            let rows = db::list_logs("migration-task", 100, None).expect("list");
            Ok(rows
                .into_iter()
                .map(|row| {
                    let detail = db::get_log(row.id).expect("detail").expect("exists");
                    (detail.response_body, detail.request_url)
                })
                .collect())
        })
        .await
        .expect("read after");
        assert_eq!(before, after, "压缩后详情必须逐字不变");

        // 新记录只写内容寻址结构：旧列必须为空。
        let new_id = db::blocking(|| {
            Ok(db::insert_log(&db::NewLogInput {
                task_id: "migration-task".into(),
                executed_at: 2000,
                request_url: Some("http://127.0.0.1:1/".into()),
                request_method: Some("GET".into()),
                response_status: Some(200),
                response_body: Some("新记录".into()),
                ..Default::default()
            })
            .expect("insert"))
        })
        .await
        .expect("insert log");
        let legacy: (Option<String>, Option<String>) = db::blocking(move || {
            Ok(db::with_connection(|conn| {
                Ok(conn.query_row(
                    "SELECT request_url, response_body FROM logs WHERE id = ?1",
                    rusqlite::params![new_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?)
            })?)
        })
        .await
        .expect("read legacy columns");
        assert!(
            legacy.0.is_none() && legacy.1.is_none(),
            "新模式的记录不得再写旧正文列：{legacy:?}"
        );
        let detail = db::blocking(move || db::get_log(new_id))
            .await
            .expect("detail")
            .expect("exists");
        assert_eq!(detail.response_body.as_deref(), Some("新记录"));

        cleanup(&path);
    }
}
