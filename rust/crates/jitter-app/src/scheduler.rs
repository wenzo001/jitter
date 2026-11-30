//! 调度器：tokio 定时器驱动的每日窗口 / 循环执行。
//!
//! 语义复用已移植并通过测试的 schedule/window 模块：
//! 计划、恢复、迟到判定、暂停区间全部来自同一套核心。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use tokio::sync::{oneshot, Notify, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use jitter_core::db::NewLogInput;
use jitter_core::executor;
use jitter_core::schedule::{self, StoredSchedule};
use jitter_core::window::PauseInterval;

struct Running {
    cancel: CancellationToken,
    handle: Option<JoinHandle<()>>,
    generation: u64,
    /// 本次执行开始的时刻（ms），任务卡上的「执行中」徽标用它显示时长。
    started_at: i64,
}

pub struct RunningGuard {
    task_id: String,
    generation: u64,
    pub(crate) cancel: CancellationToken,
    permit: Option<OwnedSemaphorePermit>,
    finished: bool,
}

impl Drop for RunningGuard {
    fn drop(&mut self) {
        if !self.finished {
            finish_run(&self.task_id, self.generation);
        }
    }
}

struct ScheduleNextOnDrop {
    task: jitter_core::db::TaskRow,
    spec: jitter_core::schedule::ScheduleSpec,
    target: i64,
    generation: u64,
}

impl Drop for ScheduleNextOnDrop {
    fn drop(&mut self) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let task = self.task.clone();
        let spec = self.spec.clone();
        let target = self.target;
        let generation = self.generation;
        let id = task.id.clone();
        let handle = tokio::spawn(async move {
            schedule_next_after(&task, &spec, target, generation).await;
        });
        let mut guard = state().lock().expect("state");
        guard.background.retain(|_, handle| !handle.is_finished());
        if let Some(old) = guard.background.insert(id.clone(), handle) {
            old.abort();
        }
        if SWEEP_STOP.load(Ordering::SeqCst)
            || guard.schedule_generations.get(&id) != Some(&generation)
        {
            guard
                .background
                .get(&id)
                .expect("background reschedule task")
                .abort();
        }
    }
}

struct ScheduledTimer {
    handle: JoinHandle<()>,
    generation: u64,
}

struct ActiveTimerGuard {
    task_id: String,
    generation: u64,
}

impl Drop for ActiveTimerGuard {
    fn drop(&mut self) {
        let mut guard = state().lock().expect("state");
        if guard
            .timers
            .get(&self.task_id)
            .is_some_and(|timer| timer.generation == self.generation)
        {
            guard.timers.remove(&self.task_id);
        }
    }
}

pub enum RunAdmission {
    Manual,
    Scheduled(u64),
    Startup,
}

pub enum RunAdmissionResult {
    Admitted(RunningGuard, jitter_core::db::TaskRow),
    Missing,
    Busy,
    Blocked,
    Stale,
    Inactive,
    DatabaseError(jitter_core::db::DbError),
}

impl RunAdmissionResult {
    #[cfg(test)]
    pub fn is_admitted(&self) -> bool {
        matches!(self, Self::Admitted(_, _))
    }
}

struct SchedulerState {
    timers: HashMap<String, ScheduledTimer>,
    schedule_generations: HashMap<String, u64>,
    background: HashMap<String, JoinHandle<()>>,
    running: HashMap<String, Running>,
    admission_blocked: HashMap<String, usize>,
    run_semaphore: Arc<Semaphore>,
}

const DEFAULT_RUN_CONCURRENCY: usize = 32;

static STATE: OnceLock<Mutex<SchedulerState>> = OnceLock::new();
static SWEEP_STOP: AtomicBool = AtomicBool::new(false);
static SWEEP_HANDLE: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);
static STARTUP_HANDLE: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);
static HOLIDAY_REFRESH_HANDLE: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);
static ACTIVE_RUNS: AtomicI64 = AtomicI64::new(0);
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);
static NEXT_TIMER_GENERATION: AtomicU64 = AtomicU64::new(1);
static RUNS_IDLE: Notify = Notify::const_new();

fn state() -> &'static Mutex<SchedulerState> {
    STATE.get_or_init(|| {
        Mutex::new(SchedulerState {
            timers: HashMap::new(),
            schedule_generations: HashMap::new(),
            background: HashMap::new(),
            running: HashMap::new(),
            admission_blocked: HashMap::new(),
            run_semaphore: Arc::new(Semaphore::new(DEFAULT_RUN_CONCURRENCY)),
        })
    })
}

fn stored_of(task: &jitter_core::db::TaskRow) -> StoredSchedule {
    StoredSchedule {
        schedule_kind: Some(task.schedule_kind.clone()),
        window_start: Some(task.window_start.clone()),
        window_end: Some(task.window_end.clone()),
        daily_jitter_minutes: Some(task.daily_jitter_minutes),
        interval_seconds: task.interval_seconds,
        interval_jitter_seconds: Some(task.interval_jitter_seconds),
        interval_start_at: task.interval_start_at,
    }
}

fn task_spec(task: &jitter_core::db::TaskRow) -> Option<jitter_core::schedule::ScheduleSpec> {
    schedule::schedule_of(&stored_of(task)).ok()
}

/// 启动：恢复全部 active 任务的计划 + 兜底巡检。
pub async fn start() -> anyhow::Result<usize> {
    let tasks = jitter_core::db::blocking(jitter_core::db::list_tasks).await?;
    SWEEP_STOP.store(false, Ordering::SeqCst);
    let mut recovered = 0usize;
    for task in tasks {
        if task.status == "active" {
            schedule_recovered_task(&task.id).await;
            recovered += 1;
        }
    }
    // 每分钟一次兜底巡检：计划丢失就补上，并做保留清理。
    let sweep = tokio::spawn(async {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            if SWEEP_STOP.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
            sweep_once().await;
        }
    });
    *SWEEP_HANDLE.lock().expect("sweep handle") = Some(sweep);
    Ok(recovered)
}

/// 进程启动后，对勾选「开机后自动执行一次」的任务各执行一次。
/// 只在 main 启动时调用；恢复备份 / 导入后重启调度不会触发。
/// 启动瞬间先固定任务清单，延迟 15 秒等网络就绪后再逐个执行；
/// 执行前重新读取任务，尊重这 15 秒内用户做的停止/取消勾选/暂停。
pub fn spawn_startup_runs() {
    spawn_startup_runs_after(Duration::from_secs(15));
}

fn spawn_startup_runs_after(delay: Duration) {
    let boot_id = jitter_core::system::os_boot_id();
    if boot_id.is_none() {
        tracing::warn!("无法取得 OS boot ID，本次应用启动不执行 startup task，避免重复触发");
        return;
    }
    spawn_startup_runs_for_boot_after(delay, boot_id);
}

fn spawn_startup_runs_for_boot_after(delay: Duration, boot_id: Option<String>) {
    if SWEEP_STOP.load(Ordering::SeqCst) {
        return;
    }
    let mut slot = STARTUP_HANDLE.lock().expect("startup handle");
    if slot.is_some() {
        return;
    }
    let handle = tokio::spawn(async move {
        let Ok(tasks) = jitter_core::db::blocking(jitter_core::db::list_tasks).await else {
            return;
        };
        let ids: Vec<String> = tasks
            .into_iter()
            .filter(|task| task.run_on_startup == 1 && task.status == "active")
            .map(|task| task.id)
            .collect();
        tokio::time::sleep(delay).await;
        if SWEEP_STOP.load(Ordering::SeqCst) {
            return;
        }
        let Some(boot_id) = boot_id else {
            return;
        };
        for id in ids {
            if SWEEP_STOP.load(Ordering::SeqCst) {
                return;
            }
            let read_id = id.clone();
            let Ok(Some(task)) =
                jitter_core::db::blocking(move || jitter_core::db::get_task(&read_id)).await
            else {
                continue;
            };
            if task.run_on_startup == 0 || task.status != "active" {
                continue;
            }
            // 暂停区间内不补跑（与定时调度保持一致）。
            let now = executor::now_ms();
            if let (Some(from), Some(until)) = (task.paused_from, task.paused_until) {
                if now >= from && now < until {
                    continue;
                }
            }
            let RunAdmissionResult::Admitted(run, task) =
                begin_task_run(&task.id, CancellationToken::new(), RunAdmission::Startup).await
            else {
                continue;
            };
            let claim_id = id.clone();
            let claim_boot = boot_id.clone();
            let Ok(claimed) = jitter_core::db::blocking(move || {
                jitter_core::db::claim_startup_task(&claim_boot, &claim_id)
            })
            .await
            else {
                drop(run);
                continue;
            };
            if !claimed {
                drop(run);
                continue;
            }
            tracing::info!("[scheduler] startup run {}", task.id);
            let run_cancel = run.cancel.clone();
            let finish_id = task.id.clone();
            let generation = run.generation;
            let handle = tokio::spawn(async move {
                let _ = executor::execute_task_run(
                    &task,
                    &run_cancel,
                    jitter_core::types::RunSource::Startup,
                )
                .await;
                drop(run);
            });
            attach_run_handle(&finish_id, generation, handle);
            // 多任务错开半秒，避免开机瞬间同时发请求。
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    });
    *slot = Some(handle);
}

pub fn spawn_holiday_refresh() {
    let mut slot = HOLIDAY_REFRESH_HANDLE
        .lock()
        .expect("holiday refresh handle");
    if SWEEP_STOP.load(Ordering::SeqCst) {
        return;
    }
    let handle = tokio::spawn(jitter_core::holiday::refresh_years_silent());
    if let Some(old) = slot.replace(handle) {
        old.abort();
    }
}

pub async fn stop() {
    SWEEP_STOP.store(true, Ordering::SeqCst);
    let mut handles = {
        let mut guard = state().lock().expect("state");
        let mut handles = Vec::new();
        for (_, running) in guard.running.drain() {
            running.cancel.cancel();
            if let Some(handle) = running.handle {
                handles.push(handle);
            }
        }
        for (_, timer) in guard.timers.drain() {
            timer.handle.abort();
            handles.push(timer.handle);
        }
        for (_, background) in guard.background.drain() {
            background.abort();
            handles.push(background);
        }
        guard.schedule_generations.clear();
        guard.admission_blocked.clear();
        handles
    };
    if let Some(handle) = SWEEP_HANDLE.lock().expect("sweep handle").take() {
        handle.abort();
        handles.push(handle);
    }
    if let Some(handle) = STARTUP_HANDLE.lock().expect("startup handle").take() {
        handle.abort();
        handles.push(handle);
    }
    if let Some(handle) = HOLIDAY_REFRESH_HANDLE
        .lock()
        .expect("holiday refresh handle")
        .take()
    {
        handle.abort();
        handles.push(handle);
    }
    for handle in handles {
        let _ = handle.await;
    }
    wait_for_runs_idle().await;
    let _ = jitter_core::db::blocking(|| Ok(())).await;
}

async fn wait_for_runs_idle() {
    loop {
        let notified = RUNS_IDLE.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if ACTIVE_RUNS.load(Ordering::SeqCst) == 0 {
            return;
        }
        notified.await;
    }
}

/// 为一个任务（重新）排下一次执行。
pub async fn schedule_new_task(task_id: &str) {
    if SWEEP_STOP.load(Ordering::SeqCst) {
        return;
    }
    let read_id = task_id.to_string();
    let Ok(Some(task)) =
        jitter_core::db::blocking(move || jitter_core::db::get_task(&read_id)).await
    else {
        return;
    };
    if task.status != "active" {
        return;
    }
    let Some(spec) = task_spec(&task) else {
        return;
    };
    let pause = match (task.paused_from, task.paused_until) {
        (Some(from), Some(until)) => Some(PauseInterval { from, until }),
        _ => None,
    };
    let now = executor::now_ms();
    let target = match schedule::plan_schedule_new(now, &spec, pause, &mut rand()) {
        Ok(target) => target,
        Err(_) => return,
    };
    arm_timer_inner(task_id.to_string(), target, task.next_run_at, None).await;
}

async fn schedule_recovered_task(task_id: &str) {
    if SWEEP_STOP.load(Ordering::SeqCst) {
        return;
    }
    let read_id = task_id.to_string();
    let Ok(Some(task)) =
        jitter_core::db::blocking(move || jitter_core::db::get_task(&read_id)).await
    else {
        return;
    };
    if task.status != "active" {
        return;
    }
    let Some(spec) = task_spec(&task) else {
        return;
    };
    let pause = match (task.paused_from, task.paused_until) {
        (Some(from), Some(until)) => Some(PauseInterval { from, until }),
        _ => None,
    };
    let now = executor::now_ms();
    let Ok(plan) =
        schedule::plan_schedule_recovery(now, &spec, task.next_run_at, pause, &mut rand())
    else {
        return;
    };
    if let Some(missed) = plan.missed_planned_at {
        let missed_log = NewLogInput {
            task_id: task.id.clone(),
            executed_at: now,
            error: Some(format!("错过计划时刻 {missed}（启动恢复）")),
            kind: Some(jitter_core::types::LogKind::Missed),
            run_source: Some("scheduled".to_string()),
            ..Default::default()
        };
        let generation = NEXT_TIMER_GENERATION.fetch_add(1, Ordering::SeqCst);
        if !reserve_schedule_generation(&task.id, generation) {
            return;
        }
        let missed_task_id = task.id.clone();
        let recorded = jitter_core::db::blocking(move || {
            jitter_core::db::record_missed_and_update_next_run_if(
                &missed_task_id,
                task.next_run_at,
                Some(plan.target),
                now,
                &missed_log,
            )
        })
        .await;
        match recorded {
            Ok(true) => {
                arm_timer_inner_after_plan_commit(task.id.clone(), plan.target, generation).await;
            }
            Ok(false) => {
                discard_reserved_schedule_generation(&task.id, generation);
            }
            Err(error) => {
                discard_reserved_schedule_generation(&task.id, generation);
                tracing::warn!("记录错过计划失败，保留原计划等待下次恢复: {error}");
            }
        }
        return;
    }
    arm_timer_inner(task.id.clone(), plan.target, task.next_run_at, None).await;
}

/// 暂停结束时刻的定点恢复。
pub async fn schedule_resume(task_id: &str, resume_at: i64) {
    if SWEEP_STOP.load(Ordering::SeqCst) {
        return;
    }
    let delay = (resume_at - executor::now_ms()).max(0) as u64;
    let id = task_id.to_string();
    let resume_id = id.clone();
    let generation = NEXT_TIMER_GENERATION.fetch_add(1, Ordering::SeqCst);
    let (start_tx, start_rx) = oneshot::channel();
    let handle = tokio::spawn(async move {
        let _ = start_rx.await;
        tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        let current = {
            let mut guard = state().lock().expect("state");
            if guard
                .timers
                .get(&resume_id)
                .is_some_and(|timer| timer.generation == generation)
            {
                guard.timers.remove(&resume_id);
                guard.schedule_generations.remove(&resume_id);
                true
            } else {
                false
            }
        };
        if current {
            schedule_new_task(&resume_id).await;
        }
    });
    let mut guard = state().lock().expect("state");
    if SWEEP_STOP.load(Ordering::SeqCst) {
        handle.abort();
        return;
    }
    if let Some(old) = guard
        .timers
        .insert(id.clone(), ScheduledTimer { handle, generation })
    {
        old.handle.abort();
    }
    guard.schedule_generations.insert(id, generation);
    drop(guard);
    let _ = start_tx.send(());
}

pub fn cancel_schedule(task_id: &str) {
    let mut guard = state().lock().expect("state");
    if let Some(timer) = guard.timers.remove(task_id) {
        timer.handle.abort();
    }
    if let Some(background) = guard.background.remove(task_id) {
        background.abort();
    }
    guard.schedule_generations.remove(task_id);
}

pub fn block_task_runs(task_id: &str) {
    let mut guard = state().lock().expect("state");
    if let Some(timer) = guard.timers.remove(task_id) {
        timer.handle.abort();
    }
    if let Some(background) = guard.background.remove(task_id) {
        background.abort();
    }
    guard.schedule_generations.remove(task_id);
    let blocked = guard
        .admission_blocked
        .entry(task_id.to_string())
        .or_default();
    *blocked += 1;
}

pub(crate) struct TaskTransitionGuard {
    task_id: String,
}

impl TaskTransitionGuard {
    pub(crate) fn new(task_id: &str) -> Self {
        block_task_runs(task_id);
        Self {
            task_id: task_id.to_string(),
        }
    }
}

impl Drop for TaskTransitionGuard {
    fn drop(&mut self) {
        finish_task_transition(&self.task_id);
    }
}

pub fn finish_task_transition(task_id: &str) {
    let mut guard = state().lock().expect("state");
    if let Some(count) = guard.admission_blocked.get_mut(task_id) {
        if *count <= 1 {
            guard.admission_blocked.remove(task_id);
        } else {
            *count -= 1;
        }
    }
}

pub fn cancel_task(task_id: &str) {
    let mut guard = state().lock().expect("state");
    if let Some(timer) = guard.timers.remove(task_id) {
        timer.handle.abort();
    }
    if let Some(background) = guard.background.remove(task_id) {
        background.abort();
    }
    guard.schedule_generations.remove(task_id);
    if let Some(running) = guard.running.remove(task_id) {
        running.cancel.cancel();
        if let Some(handle) = running.handle {
            handle.abort();
        }
    }
}

fn reserve_run_locked(
    guard: &mut SchedulerState,
    task_id: &str,
    cancel: CancellationToken,
) -> RunningGuard {
    let generation = NEXT_GENERATION.fetch_add(1, Ordering::SeqCst);
    guard.running.insert(
        task_id.to_string(),
        Running {
            cancel: cancel.clone(),
            handle: None,
            generation,
            started_at: executor::now_ms(),
        },
    );
    ACTIVE_RUNS.fetch_add(1, Ordering::SeqCst);
    RunningGuard {
        task_id: task_id.to_string(),
        generation,
        cancel,
        permit: None,
        finished: false,
    }
}

#[cfg(test)]
fn begin_run(task_id: &str, cancel: CancellationToken) -> Option<RunningGuard> {
    let mut guard = state().lock().expect("state");
    if SWEEP_STOP.load(Ordering::SeqCst) || guard.running.contains_key(task_id) {
        return None;
    }
    Some(reserve_run_locked(&mut guard, task_id, cancel))
}

pub async fn begin_task_run(
    task_id: &str,
    cancel: CancellationToken,
    admission: RunAdmission,
) -> RunAdmissionResult {
    {
        let guard = state().lock().expect("state");
        if SWEEP_STOP.load(Ordering::SeqCst) || guard.admission_blocked.contains_key(task_id) {
            return RunAdmissionResult::Blocked;
        }
        if guard.running.contains_key(task_id) {
            return RunAdmissionResult::Busy;
        }
    }
    let read_id = task_id.to_string();
    let task = match jitter_core::db::blocking(move || jitter_core::db::get_task(&read_id)).await {
        Ok(Some(task)) => task,
        Ok(None) => return RunAdmissionResult::Missing,
        Err(error) => return RunAdmissionResult::DatabaseError(error),
    };
    let (mut run, semaphore) = {
        let mut guard = state().lock().expect("state");
        if SWEEP_STOP.load(Ordering::SeqCst) || guard.admission_blocked.contains_key(task_id) {
            return RunAdmissionResult::Blocked;
        }
        if guard.running.contains_key(task_id) {
            return RunAdmissionResult::Busy;
        }
        if !matches!(admission, RunAdmission::Manual) && task.status != "active" {
            return RunAdmissionResult::Inactive;
        }
        if let RunAdmission::Scheduled(expected) = admission {
            if guard.schedule_generations.get(task_id) != Some(&expected) {
                return RunAdmissionResult::Stale;
            }
        }
        let run = reserve_run_locked(&mut guard, task_id, cancel);
        let semaphore = guard.run_semaphore.clone();
        (run, semaphore)
    };

    let permit = tokio::select! {
        biased;
        permit = semaphore.acquire_owned() => match permit {
            Ok(permit) => permit,
            Err(_) => return RunAdmissionResult::Blocked,
        },
        _ = run.cancel.cancelled() => return RunAdmissionResult::Blocked,
    };
    if run.cancel.is_cancelled() {
        return RunAdmissionResult::Blocked;
    }
    run.permit = Some(permit);
    RunAdmissionResult::Admitted(run, task)
}

fn attach_run_handle(task_id: &str, generation: u64, handle: JoinHandle<()>) {
    let mut guard = state().lock().expect("state");
    let Some(running) = guard.running.get_mut(task_id) else {
        handle.abort();
        return;
    };
    if running.generation != generation || running.cancel.is_cancelled() {
        handle.abort();
    } else {
        running.handle = Some(handle);
    }
}

/// 一次执行完成：只清理运行状态，**不**排下一次。
/// 定时触发的调用方负责用 schedule_next_after（跑完后的下一次，
/// daily 会排明天，不会在同一窗口内连环重跑）；手动执行不影响计划。
fn finish_run(task_id: &str, generation: u64) {
    let mut guard = state().lock().expect("state");
    if guard
        .running
        .get(task_id)
        .is_some_and(|running| running.generation == generation)
    {
        guard.running.remove(task_id);
    }
    ACTIVE_RUNS.fetch_sub(1, Ordering::SeqCst);
    RUNS_IDLE.notify_waiters();
}

/// 正在执行的任务 → 开始时刻（ms）。
pub fn running_tasks() -> std::collections::HashMap<String, i64> {
    let guard = state().lock().expect("state");
    guard
        .running
        .iter()
        .map(|(id, running)| (id.clone(), running.started_at))
        .collect()
}

pub fn running_count() -> i64 {
    ACTIVE_RUNS.load(Ordering::SeqCst)
}

thread_local! {
    static RAND_STATE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn rand() -> impl FnMut() -> f64 {
    || {
        RAND_STATE.with(|state| {
            let mut seed = state.get();
            if seed == 0 {
                seed = (executor::now_ms() as u64)
                    ^ ((std::process::id() as u64) << 32)
                    ^ 0x9E37_79B9_7F4A_7C15;
            }
            seed ^= seed >> 12;
            seed ^= seed << 25;
            seed ^= seed >> 27;
            state.set(seed);
            let value = seed.wrapping_mul(0x2545_F491_4F6C_DD1D);
            (value >> 11) as f64 / (1u64 << 53) as f64
        })
    }
}

fn reserve_schedule_generation(task_id: &str, generation: u64) -> bool {
    let mut guard = state().lock().expect("state");
    if SWEEP_STOP.load(Ordering::SeqCst) {
        return false;
    }
    // 取号后到登记之间可能被赢家抢先：已安装的更新 generation 属于赢家，
    // 迟到的旧 reserve 不能把它从登记表里抢走，否则赢家的 fire 会被判 Stale。
    if guard
        .timers
        .get(task_id)
        .is_some_and(|timer| timer.generation > generation)
        || guard
            .schedule_generations
            .get(task_id)
            .is_some_and(|current| *current > generation)
    {
        return false;
    }
    guard
        .schedule_generations
        .insert(task_id.to_string(), generation);
    true
}

fn discard_reserved_schedule_generation(task_id: &str, generation: u64) {
    let mut guard = state().lock().expect("state");
    if guard.schedule_generations.get(task_id) != Some(&generation) {
        return;
    }
    // reserve 之后赢家完成了安装：本次 reserve 是 CAS 输家。
    // 必须把登记恢复成赢家的 generation，而不是直接删除，
    // 否则赢家的定时器触发会在准入时被判 Stale，调度链就此中断。
    if let Some(timer) = guard.timers.get(task_id) {
        if timer.generation != generation {
            let winner = timer.generation;
            guard
                .schedule_generations
                .insert(task_id.to_string(), winner);
            return;
        }
    }
    guard.schedule_generations.remove(task_id);
}

fn install_timer(
    task_id: &str,
    handle: JoinHandle<()>,
    generation: u64,
    expected_generation: Option<u64>,
) {
    let mut guard = state().lock().expect("state");
    if SWEEP_STOP.load(Ordering::SeqCst)
        || expected_generation
            .is_some_and(|expected| guard.schedule_generations.get(task_id) != Some(&expected))
        || (expected_generation.is_none()
            && guard.schedule_generations.get(task_id) != Some(&generation))
    {
        handle.abort();
        return;
    }
    if let Some(old) = guard
        .timers
        .insert(task_id.to_string(), ScheduledTimer { handle, generation })
    {
        old.handle.abort();
    }
    guard
        .schedule_generations
        .insert(task_id.to_string(), generation);
}

fn arm_timer_inner(
    task_id: String,
    target: i64,
    expected_next_run_at: Option<i64>,
    expected_generation: Option<u64>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
    arm_timer_inner_with_plan_update(
        task_id,
        target,
        expected_next_run_at,
        expected_generation,
        true,
        None,
    )
}

fn arm_timer_inner_after_plan_commit(
    task_id: String,
    target: i64,
    generation: u64,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
    arm_timer_inner_with_plan_update(
        task_id,
        target,
        None,
        Some(generation),
        false,
        Some(generation),
    )
}

fn arm_timer_inner_with_plan_update(
    task_id: String,
    target: i64,
    expected_next_run_at: Option<i64>,
    expected_generation: Option<u64>,
    update_plan: bool,
    reserved_generation: Option<u64>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
    std::pin::Pin::from(Box::new(async move {
        if SWEEP_STOP.load(Ordering::SeqCst) {
            if let Some(generation) = reserved_generation {
                discard_reserved_schedule_generation(&task_id, generation);
            }
            return;
        }
        let generation = reserved_generation
            .unwrap_or_else(|| NEXT_TIMER_GENERATION.fetch_add(1, Ordering::SeqCst));
        if reserved_generation.is_none()
            && expected_generation.is_none()
            && !reserve_schedule_generation(&task_id, generation)
        {
            return;
        }
        let update_id = task_id.clone();
        let timer_task_id = task_id.clone();
        let updated = jitter_core::db::blocking(move || {
            if update_plan {
                let updated = jitter_core::db::update_task_next_run_if(
                    &update_id,
                    expected_next_run_at,
                    Some(target),
                    executor::now_ms(),
                )?;
                if !updated {
                    return Ok(false);
                }
            }
            // 提交与登记必须同处一个不可被外层 future 取消撤回的阻塞任务。
            let delay = (target - executor::now_ms()).max(0) as u64;
            tracing::info!("[scheduler] arm {timer_task_id}: target={target} delay={delay}ms");
            let fire_id = timer_task_id.clone();
            let (start_tx, start_rx) = oneshot::channel();
            let handle = tokio::runtime::Handle::current().spawn(async move {
                if start_rx.await.is_err() {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                let next: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> =
                    fire(fire_id, target, generation);
                next.await;
            });
            install_timer(&timer_task_id, handle, generation, expected_generation);
            let _ = start_tx.send(());
            Ok(true)
        })
        .await
        .unwrap_or(false);
        if !updated && expected_generation.is_none() {
            discard_reserved_schedule_generation(&task_id, generation);
        }
    }))
}

fn discard_schedule_generation(task_id: &str, expected_generation: u64) {
    let mut guard = state().lock().expect("state");
    if guard.schedule_generations.get(task_id) == Some(&expected_generation) {
        guard.schedule_generations.remove(task_id);
    }
}

fn fire(
    task_id: String,
    target: i64,
    timer_generation: u64,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
    std::pin::Pin::from(Box::new(async move {
        if SWEEP_STOP.load(Ordering::SeqCst) {
            return;
        }
        let is_current = {
            let guard = state().lock().expect("state");
            guard
                .timers
                .get(&task_id)
                .is_some_and(|timer| timer.generation == timer_generation)
        };
        if !is_current {
            return;
        }
        let _active_timer = ActiveTimerGuard {
            task_id: task_id.clone(),
            generation: timer_generation,
        };
        tracing::info!("[scheduler] fire {task_id}: target={target}");
        let read_id = task_id.clone();
        let Ok(Some(task)) =
            jitter_core::db::blocking(move || jitter_core::db::get_task(&read_id)).await
        else {
            discard_schedule_generation(&task_id, timer_generation);
            return;
        };
        if SWEEP_STOP.load(Ordering::SeqCst) {
            discard_schedule_generation(&task_id, timer_generation);
            return;
        }
        if task.status != "active" {
            discard_schedule_generation(&task_id, timer_generation);
            return;
        }
        let Some(spec) = task_spec(&task) else {
            discard_schedule_generation(&task_id, timer_generation);
            return;
        };
        let now = executor::now_ms();

        // 迟到判定：daily 按窗口是否仍开着；interval 按容差。
        let too_late = if spec.kind == schedule::ScheduleKind::Daily {
            let window = match &spec.window {
                Some(window) => window,
                None => return,
            };
            jitter_core::window::classify_timer_fire(now, target, window)
                == jitter_core::window::TimerFireVerdict::Miss
        } else {
            schedule::is_missed_non_daily(now, target, &spec)
        };
        if too_late {
            let missed = NewLogInput {
                task_id: task_id.clone(),
                executed_at: now,
                error: Some(format!("错过计划时刻 {}（进程可能挂起或重启）", target)),
                kind: Some(jitter_core::types::LogKind::Missed),
                run_source: Some("scheduled".to_string()),
                ..Default::default()
            };
            let _ = jitter_core::db::blocking(move || {
                // 排队等门期间 stop 可能已经开始：复查与写入必须在同一个
                // 持门临界区内完成，停止之后不得再落下错过日志。
                if SWEEP_STOP.load(Ordering::SeqCst) {
                    return Ok(0);
                }
                jitter_core::db::insert_log(&missed)
            })
            .await;
            schedule_next_after(&task, &spec, target, timer_generation).await;
            return;
        }

        let RunAdmissionResult::Admitted(run, task) = begin_task_run(
            &task_id,
            CancellationToken::new(),
            RunAdmission::Scheduled(timer_generation),
        )
        .await
        else {
            schedule_next_after(&task, &spec, target, timer_generation).await;
            return;
        };
        tracing::info!("[scheduler] execute {task_id} (定时触发)");
        let run_cancel = run.cancel.clone();
        let run_task_id = task_id.clone();
        let generation = run.generation;
        let handle = tokio::spawn(async move {
            let next = ScheduleNextOnDrop {
                task: task.clone(),
                spec: spec.clone(),
                target,
                generation: timer_generation,
            };
            let _ = executor::execute_task_run(
                &task,
                &run_cancel,
                jitter_core::types::RunSource::Scheduled,
            )
            .await;
            drop(next);
            drop(run);
        });
        attach_run_handle(&run_task_id, generation, handle);
    }))
}

/// 一次执行完成后的下一次计划（防漂移）。
async fn schedule_next_after(
    task: &jitter_core::db::TaskRow,
    spec: &schedule::ScheduleSpec,
    fired_at: i64,
    generation: u64,
) {
    let current_generation = {
        let guard = state().lock().expect("state");
        guard.schedule_generations.get(&task.id).copied()
    };
    if SWEEP_STOP.load(Ordering::SeqCst) || current_generation != Some(generation) {
        return;
    }
    let read_id = task.id.clone();
    let Ok(Some(current)) =
        jitter_core::db::blocking(move || jitter_core::db::get_task(&read_id)).await
    else {
        return;
    };
    if current.status != "active" || task_spec(&current).as_ref() != Some(spec) {
        return;
    }
    let now = executor::now_ms();
    let pause = match (current.paused_from, current.paused_until) {
        (Some(from), Some(until)) => Some(PauseInterval { from, until }),
        _ => None,
    };
    let target = match schedule::plan_schedule_after(now, spec, fired_at, pause, &mut rand()) {
        Ok(target) => target,
        Err(_) => return,
    };
    arm_timer_inner(
        current.id.clone(),
        target,
        current.next_run_at,
        Some(generation),
    )
    .await;
}

/// 兜底巡检：计划丢失就补；顺带做保留清理。
async fn sweep_once() {
    let Ok(tasks) = jitter_core::db::blocking(jitter_core::db::list_tasks).await else {
        return;
    };
    let now = executor::now_ms();
    for task in tasks {
        if task.status != "active" {
            continue;
        }
        let Some(spec) = task_spec(&task) else {
            continue;
        };
        let needs_plan = !state().lock().expect("state").timers.contains_key(&task.id);
        if needs_plan {
            let pause = match (task.paused_from, task.paused_until) {
                (Some(from), Some(until)) => Some(PauseInterval { from, until }),
                _ => None,
            };
            let plan =
                schedule::plan_schedule_recovery(now, &spec, task.next_run_at, pause, &mut rand());
            if let Ok(plan) = plan {
                if let Some(missed) = plan.missed_planned_at {
                    let missed_log = NewLogInput {
                        task_id: task.id.clone(),
                        executed_at: now,
                        error: Some(format!("错过计划时刻 {missed}（启动恢复）")),
                        kind: Some(jitter_core::types::LogKind::Missed),
                        run_source: Some("scheduled".to_string()),
                        ..Default::default()
                    };
                    let generation = NEXT_TIMER_GENERATION.fetch_add(1, Ordering::SeqCst);
                    if !reserve_schedule_generation(&task.id, generation) {
                        continue;
                    }
                    let missed_task_id = task.id.clone();
                    let recorded = jitter_core::db::blocking(move || {
                        jitter_core::db::record_missed_and_update_next_run_if(
                            &missed_task_id,
                            task.next_run_at,
                            Some(plan.target),
                            now,
                            &missed_log,
                        )
                    })
                    .await;
                    match recorded {
                        Ok(true) => {
                            arm_timer_inner_after_plan_commit(
                                task.id.clone(),
                                plan.target,
                                generation,
                            )
                            .await;
                        }
                        Ok(false) => {
                            discard_reserved_schedule_generation(&task.id, generation);
                        }
                        Err(error) => {
                            discard_reserved_schedule_generation(&task.id, generation);
                            tracing::warn!("记录错过计划失败，保留原计划等待下次恢复: {error}");
                            continue;
                        }
                    }
                    continue;
                }
                arm_timer_inner(task.id.clone(), plan.target, task.next_run_at, None).await;
            }
        }
    }
    // 保留清理（分批）。
    let config = jitter_core::config::get_active_config();
    let _ = jitter_core::db::blocking(move || {
        let days = jitter_core::db::get_effective_retention_days(config.log_retention_days)?;
        jitter_core::db::prune_logs(now, days, config.log_max_rows_per_task)?;
        Ok(())
    })
    .await;

    // 每月 1 号静默刷新节假日数据（内部有节流；失败不做任何提示）。
    if jitter_core::holiday::refresh_if_monthly_due(now) {
        spawn_holiday_refresh();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_id(label: &str) -> String {
        format!("scheduler-test-{label}-{}", std::process::id())
    }

    fn replace_run_limit(limit: usize) {
        let mut guard = state().lock().expect("state");
        assert!(guard.running.is_empty(), "replace limit only while idle");
        guard.run_semaphore = Arc::new(Semaphore::new(limit));
    }

    async fn wait_for_admission_reservation(
        task_id: &str,
        admission: &mut tokio::task::JoinHandle<RunAdmissionResult>,
    ) {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if state().lock().expect("state").running.contains_key(task_id)
                    || admission.is_finished()
                {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("admission reserves a slot or completes");
    }

    fn interval_input(seconds: i64) -> jitter_core::db::NewTaskInput {
        jitter_core::db::NewTaskInput {
            name: "scheduler lifecycle".to_string(),
            curl_command: Some("curl http://127.0.0.1:1".to_string()),
            request: jitter_core::db::RequestParts {
                url: "http://127.0.0.1:1".to_string(),
                method: "GET".to_string(),
                headers: Some("{}".to_string()),
                body: None,
                options: Some("{}".to_string()),
            },
            schedule_kind: Some("interval".to_string()),
            interval_seconds: Some(seconds),
            window_start: "10:10".to_string(),
            window_end: "10:20".to_string(),
            ..Default::default()
        }
    }

    fn create_interval_task(label: &str, seconds: i64) -> String {
        let id = test_id(label);
        jitter_core::db::create_task(&interval_input(seconds), &id, 1000).expect("create task");
        id
    }

    async fn admit_manual(task_id: &str) -> RunningGuard {
        match begin_task_run(task_id, CancellationToken::new(), RunAdmission::Manual).await {
            RunAdmissionResult::Admitted(run, _) => run,
            _ => panic!("manual admission should succeed"),
        }
    }

    fn init_interval_task(label: &str, seconds: i64) -> (std::path::PathBuf, String) {
        let dir = std::env::temp_dir().join(format!("jitter-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("app.db");
        let mut config = jitter_core::config::AppConfig::default();
        config.db_path = path.to_string_lossy().to_string();
        jitter_core::config::set_active_config(config);
        jitter_core::db::init_db(Some(path.to_str().expect("path"))).expect("init db");
        let id = test_id(label);
        jitter_core::db::create_task(&interval_input(seconds), &id, 1000).expect("create task");
        (path, id)
    }

    fn cleanup_interval_task(path: &std::path::Path) {
        jitter_core::db::close_db();
        jitter_core::config::set_active_config(jitter_core::config::AppConfig::default());
        let _ = std::fs::remove_dir_all(path);
    }

    #[tokio::test]
    async fn startup_recovery_keeps_a_future_plan() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let (path, id) = init_interval_task("recovery-future", 60);
        let future = executor::now_ms() + 30_000;
        jitter_core::db::update_task_next_run(&id, Some(future), executor::now_ms())
            .expect("set future plan");

        schedule_recovered_task(&id).await;

        let task = jitter_core::db::get_task(&id).expect("read task").expect("task");
        assert_eq!(task.next_run_at, Some(future), "启动恢复不得重排未来计划");
        cleanup_interval_task(&path);
    }

    #[tokio::test]
    async fn startup_recovery_records_a_missed_plan_without_catching_up() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let (path, id) = init_interval_task("recovery-missed", 60);
        let now = executor::now_ms();
        let stale = now - 3_600_000;
        jitter_core::db::update_task_next_run(&id, Some(stale), now).expect("set stale plan");

        schedule_recovered_task(&id).await;

        let logs = jitter_core::db::list_logs(&id, 10, None).expect("list logs");
        assert_eq!(logs.len(), 1, "错过的计划只写一条 missed 日志");
        assert_eq!(logs[0].kind, "missed");
        assert!(logs[0].error.as_deref().unwrap_or_default().contains("启动恢复"));
        assert!(logs[0].request_url.is_none(), "missed 日志不得伪装成真实请求");
        let task = jitter_core::db::get_task(&id).expect("read task").expect("task");
        assert!(task.next_run_at.is_some_and(|target| target > now), "错过之后只安排下一次");
        cleanup_interval_task(&path);
    }

    #[tokio::test]
    async fn older_reserve_cannot_overwrite_a_newer_pending_reservation() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let id = test_id("pending-reservation");
        let older = NEXT_TIMER_GENERATION.fetch_add(1, Ordering::SeqCst);
        let newer = NEXT_TIMER_GENERATION.fetch_add(1, Ordering::SeqCst);

        assert!(reserve_schedule_generation(&id, newer));
        assert!(!reserve_schedule_generation(&id, older));
        assert_eq!(state().lock().expect("state").schedule_generations.get(&id), Some(&newer));
        discard_reserved_schedule_generation(&id, newer);
    }

    #[tokio::test]
    async fn committed_plan_cannot_install_over_a_newer_pending_reservation() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let id = test_id("committed-plan-race");
        let older = NEXT_TIMER_GENERATION.fetch_add(1, Ordering::SeqCst);
        let newer = NEXT_TIMER_GENERATION.fetch_add(1, Ordering::SeqCst);
        assert!(reserve_schedule_generation(&id, newer));

        arm_timer_inner_after_plan_commit(id.clone(), executor::now_ms() + 30_000, older).await;

        let guard = state().lock().expect("state");
        assert!(!guard.timers.contains_key(&id), "旧计划不得覆盖较新的未安装预留");
        assert_eq!(guard.schedule_generations.get(&id), Some(&newer));
        drop(guard);
        discard_reserved_schedule_generation(&id, newer);
    }

    #[tokio::test]
    async fn a_timer_that_loses_the_run_slot_still_gets_a_future_plan() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let (path, id) = init_interval_task("timer-conflict", 60);
        let manual = begin_run(&id, CancellationToken::new()).expect("manual run holds the slot");
        let target = executor::now_ms();

        arm_timer_inner(id.clone(), target, None, None).await;
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let task = jitter_core::db::get_task(&id)
                    .expect("read task")
                    .expect("task");
                let timer_finished = state()
                    .lock()
                    .expect("state")
                    .timers
                    .get(&id)
                    .is_some_and(|timer| timer.handle.is_finished());
                if timer_finished || task.next_run_at.is_some_and(|next| next > target) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("timer must finish or replace its missed plan");

        sweep_once().await;
        let next = jitter_core::db::get_task(&id)
            .expect("read task")
            .expect("task")
            .next_run_at
            .expect("next plan");
        assert!(
            next > executor::now_ms(),
            "槽位冲突后不能留下已触发的死计划"
        );

        drop(manual);
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        cleanup_interval_task(path.parent().expect("temp parent"));
    }

    #[tokio::test]
    async fn a_stale_fire_error_cannot_discard_a_new_schedule_generation() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let (path, id) = init_interval_task("stale-fire-generation", 60);
        let target = executor::now_ms() + 60_000;
        arm_timer_inner(id.clone(), target, None, None).await;
        let old_generation = *state()
            .lock()
            .expect("state")
            .schedule_generations
            .get(&id)
            .expect("old generation");
        let (locked_tx, locked_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        let holder = tokio::spawn(jitter_core::db::blocking(move || {
            locked_tx.send(()).expect("signal database gate");
            release_rx.blocking_recv().expect("release database gate");
            Ok(())
        }));
        tokio::time::timeout(Duration::from_secs(1), locked_rx)
            .await
            .expect("database gate timeout")
            .expect("database gate held");
        let fire_id = id.clone();
        let stale_fire = tokio::spawn(async move { fire(fire_id, target, old_generation).await });
        tokio::task::yield_now().await;
        let new_generation = NEXT_TIMER_GENERATION.fetch_add(1, Ordering::SeqCst);
        assert!(reserve_schedule_generation(&id, new_generation));
        jitter_core::db::close_db();
        release_tx.send(()).expect("release database gate");
        tokio::time::timeout(Duration::from_secs(1), stale_fire)
            .await
            .expect("stale fire exit timeout")
            .expect("stale fire");
        holder.await.expect("database gate holder").expect("gate");

        let current = *state()
            .lock()
            .expect("state")
            .schedule_generations
            .get(&id)
            .expect("new generation");
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        cleanup_interval_task(path.parent().expect("temp parent"));

        assert_eq!(
            current, new_generation,
            "旧 fire 的错误路径不得删掉新 generation"
        );
    }

    #[tokio::test]
    async fn cancelling_an_armed_plan_after_its_database_commit_still_installs_the_timer() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let (path, id) = init_interval_task("cancel-arm", 60);
        let target = executor::now_ms() + 60_000;
        let (update_tx, update_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let paused = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let witness_paused = paused.clone();
        jitter_core::db::with_connection(|conn| {
            conn.authorizer(Some(move |context: rusqlite::hooks::AuthContext<'_>| {
                if matches!(
                    context.action,
                    rusqlite::hooks::AuthAction::Update {
                        table_name: "tasks",
                        ..
                    }
                ) && witness_paused
                    .compare_exchange(
                        false,
                        true,
                        std::sync::atomic::Ordering::SeqCst,
                        std::sync::atomic::Ordering::SeqCst,
                    )
                    .is_ok()
                {
                    update_tx.send(()).expect("signal task update");
                    release_rx.recv().expect("release task update");
                }
                rusqlite::hooks::Authorization::Allow
            }));
            Ok(())
        })
        .expect("install update witness");
        let arm_id = id.clone();
        let arming = tokio::spawn(async move {
            arm_timer_inner(arm_id, target, None, None).await;
        });
        tokio::task::yield_now().await;
        update_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("task update started");
        arming.abort();
        release_tx.send(()).expect("release task update");

        let installed = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if state().lock().expect("state").timers.contains_key(&id) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .is_ok();
        let stored_target = jitter_core::db::get_task(&id)
            .expect("read task")
            .expect("task")
            .next_run_at;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        cleanup_interval_task(path.parent().expect("temp parent"));

        assert!(
            installed,
            "已提交的计划必须完成 timer 登记，不能等待巡检补救"
        );
        assert_eq!(stored_target, Some(target));
    }

    #[tokio::test]
    async fn a_stale_plan_that_loses_cas_keeps_the_new_timer() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let (path, id) = init_interval_task("stale-plan-cas", 60);
        let expected = jitter_core::db::get_task(&id)
            .expect("read task")
            .expect("task")
            .next_run_at;
        let now = executor::now_ms();
        arm_timer_inner(id.clone(), now + 60_000, expected, None).await;
        let winning_generation = *state()
            .lock()
            .expect("state")
            .schedule_generations
            .get(&id)
            .expect("winning generation");

        arm_timer_inner(id.clone(), now + 120_000, expected, None).await;

        let timer = state()
            .lock()
            .expect("state")
            .timers
            .get(&id)
            .map(|timer| (timer.generation, timer.handle.is_finished()));
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        cleanup_interval_task(path.parent().expect("temp parent"));

        assert_eq!(
            timer,
            Some((winning_generation, false)),
            "旧计划 CAS 失败时不得撤掉已经安装的新定时器"
        );
    }

    #[tokio::test]
    async fn a_late_reservation_whose_cas_lost_keeps_the_winner_generation() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let (path, id) = init_interval_task("late-reserve-cas", 60);
        let original = jitter_core::db::get_task(&id)
            .expect("read task")
            .expect("task")
            .next_run_at;

        // 新定时器先完成安装，成为赢家。
        let target = executor::now_ms();
        arm_timer_inner(id.clone(), target + 60_000, original, None).await;
        let winning_generation = {
            let guard = state().lock().expect("state");
            guard.schedule_generations.get(&id).copied()
        }
        .expect("winner generation");

        // 迟到的旧调度尝试此刻才 reserve（覆盖了赢家登记），随后 CAS 必然失败。
        let now = executor::now_ms();
        arm_timer_inner(id.clone(), now + 120_000, original, None).await;

        let current = {
            let guard = state().lock().expect("state");
            guard.schedule_generations.get(&id).copied()
        };

        let scheduled = begin_task_run(
            &id,
            CancellationToken::new(),
            RunAdmission::Scheduled(winning_generation),
        )
        .await;
        let admitted = scheduled.is_admitted();
        if let RunAdmissionResult::Admitted(run, _) = scheduled {
            drop(run);
        }
        let running_zero = running_count();
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        cleanup_interval_task(path.parent().expect("temp parent"));

        assert_eq!(
            current,
            Some(winning_generation),
            "输家的 discard 不得删掉已安装 timer 的 schedule generation"
        );
        assert!(
            admitted,
            "赢家的定时触发必须能通过 Scheduled 准入，而不是被判 Stale"
        );
        assert_eq!(running_zero, 0);
    }

    #[tokio::test]
    async fn a_preempted_older_reservation_cannot_steal_the_installed_timer() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let (path, id) = init_interval_task("preempted-reserve", 60);
        let original = jitter_core::db::get_task(&id)
            .expect("read task")
            .expect("task")
            .next_run_at;

        // 旧尝试先取号（受控时序：模拟在 fetch_add 与 reserve 之间被抢占），
        // 之后新定时器才完整安装。
        let losing_generation = NEXT_TIMER_GENERATION.fetch_add(1, Ordering::SeqCst);
        let target = executor::now_ms();
        arm_timer_inner(id.clone(), target + 60_000, original, None).await;
        let winning_generation = {
            let guard = state().lock().expect("state");
            guard.schedule_generations.get(&id).copied()
        }
        .expect("winner generation");
        assert!(winning_generation > losing_generation);

        // 迟到的旧 reserve 不得抢占已安装 timer 的登记。
        let reserved = reserve_schedule_generation(&id, losing_generation);
        // 无论 reserve 是否得逞，它的 CAS 失败路径照常 discard。
        assert!(
            !reserved,
            "已安装更新 generation 的定时器后，旧 reserve 不得抢占登记"
        );
        discard_reserved_schedule_generation(&id, losing_generation);
        // 走带 expected_generation 的完整失败路径，也不能破坏赢家状态。
        arm_timer_inner(
            id.clone(),
            target + 120_000,
            original,
            Some(losing_generation),
        )
        .await;

        let (timer_generation, current) = {
            let guard = state().lock().expect("state");
            (
                guard.timers.get(&id).map(|timer| timer.generation),
                guard.schedule_generations.get(&id).copied(),
            )
        };

        let stale = begin_task_run(
            &id,
            CancellationToken::new(),
            RunAdmission::Scheduled(losing_generation),
        )
        .await;
        let stale_is_stale = matches!(stale, RunAdmissionResult::Stale);
        let winner = begin_task_run(
            &id,
            CancellationToken::new(),
            RunAdmission::Scheduled(winning_generation),
        )
        .await;
        let winner_admitted = winner.is_admitted();
        if let RunAdmissionResult::Admitted(run, _) = winner {
            drop(run);
        }
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        cleanup_interval_task(path.parent().expect("temp parent"));

        assert_eq!(timer_generation, Some(winning_generation));
        assert_eq!(
            current,
            Some(winning_generation),
            "被抢占的旧 reserve 与它的 CAS 失败清理都必须保留赢家登记"
        );
        assert!(stale_is_stale, "输家 generation 的触发必须被判 Stale");
        assert!(winner_admitted, "赢家 generation 的定时准入必须成功");
    }

    #[tokio::test]
    async fn an_old_scheduled_run_cannot_overwrite_a_new_schedule() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let (path, id) = init_interval_task("stale-schedule", 60);
        let old_task = jitter_core::db::get_task(&id)
            .expect("read task")
            .expect("task");
        let old_spec = task_spec(&old_task).expect("old spec");
        schedule_new_task(&id).await;
        let old_target = jitter_core::db::get_task(&id)
            .expect("read task")
            .expect("task")
            .next_run_at
            .expect("old target");
        let old_generation = *state()
            .lock()
            .expect("state")
            .schedule_generations
            .get(&id)
            .expect("old schedule generation");

        jitter_core::db::update_task_config(&id, &interval_input(300), executor::now_ms())
            .expect("update schedule");
        schedule_new_task(&id).await;
        let new_target = jitter_core::db::get_task(&id)
            .expect("read task")
            .expect("task")
            .next_run_at
            .expect("new target");

        drop(ScheduleNextOnDrop {
            task: old_task,
            spec: old_spec,
            target: old_target,
            generation: old_generation,
        });

        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let finished = state()
                    .lock()
                    .expect("state")
                    .background
                    .get(&id)
                    .is_some_and(|handle| handle.is_finished());
                if finished {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("old run reschedule task must finish");

        let actual = jitter_core::db::get_task(&id)
            .expect("read task")
            .expect("task")
            .next_run_at
            .expect("next plan");
        assert_eq!(actual, new_target, "旧执行收尾不能覆盖用户刚保存的新计划");

        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        cleanup_interval_task(path.parent().expect("temp parent"));
    }

    #[tokio::test]
    async fn a_failed_restart_keeps_run_admission_closed() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        let (path, id) = init_interval_task("failed-restart", 60);
        jitter_core::db::close_db();
        let error = start()
            .await
            .expect_err("closed database must fail restart");
        assert!(!error.to_string().is_empty());
        jitter_core::db::init_db(Some(path.to_str().expect("path"))).expect("reopen db");

        let admitted = begin_task_run(&id, CancellationToken::new(), RunAdmission::Manual)
            .await
            .is_admitted();
        let admission_opened = admitted;

        stop().await;
        cleanup_interval_task(&path);
        assert!(!admission_opened, "重启失败后不得提前打开手动执行准入门");
        SWEEP_STOP.store(false, Ordering::SeqCst);
    }

    #[test]
    fn task_admission_waiting_for_the_database_does_not_block_the_async_worker() {
        use std::sync::mpsc;
        use std::time::Duration;

        let _serial = crate::api::tests::TEST_CONFIG_LOCK.blocking_lock();
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let (path, id) = init_interval_task("db-heartbeat", 60);
        let task_id = id.clone();
        let (locked_tx, locked_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let holder = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("holder runtime");
            runtime
                .block_on(jitter_core::db::blocking(move || {
                    locked_tx.send(()).expect("signal database lock");
                    release_rx
                        .recv_timeout(Duration::from_secs(10))
                        .expect("release database lock");
                    Ok(())
                }))
                .expect("hold database lock");
        });
        locked_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("database lock holder");

        let (heartbeat_tx, heartbeat_rx) = mpsc::channel();
        let (admitted_tx, admitted_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .max_blocking_threads(1)
                .enable_all()
                .build()
                .expect("runtime")
                .block_on(async move {
                    let mut admission = tokio::spawn(async move {
                        let admitted = begin_task_run(
                            &task_id,
                            CancellationToken::new(),
                            RunAdmission::Manual,
                        )
                        .await
                        .is_admitted();
                        admitted
                    });
                    tokio::task::yield_now().await;
                    let mut heartbeat = tokio::time::interval(Duration::from_millis(10));
                    loop {
                        tokio::select! {
                            admitted = &mut admission => {
                                admitted_tx.send(admitted.expect("admission task")).expect("send admission");
                                break;
                            }
                            _ = heartbeat.tick() => {
                                if heartbeat_tx.send(()).is_err() {
                                    break;
                                }
                            }
                        }
                    }
                });
        });

        let heartbeat_arrived = heartbeat_rx.recv_timeout(Duration::from_secs(2)).is_ok();
        let _ = release_tx.send(());
        holder.join().expect("database lock holder thread");
        worker.join().expect("async worker thread");
        let admitted = admitted_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("admission result");
        cleanup_interval_task(path.parent().expect("temp parent"));

        assert!(heartbeat_arrived, "数据库等待期间 async worker 心跳停止了");
        assert!(admitted, "数据库释放后原手动执行应获准");
    }

    #[tokio::test]
    async fn begin_run_reserves_the_slot_atomically() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let id = test_id("atomic");
        let first = begin_run(&id, CancellationToken::new()).expect("first run starts");
        assert!(running_tasks().contains_key(&id));

        assert!(
            begin_run(&id, CancellationToken::new()).is_none(),
            "第二个调用必须在检查的同一把锁里看到已预留的运行槽"
        );

        drop(first);
        assert!(!running_tasks().contains_key(&id));
    }

    #[tokio::test]
    async fn overlapping_lifecycle_transitions_keep_admission_blocked_until_both_finish() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let (path, id) = init_interval_task("overlapping-transitions", 60);

        block_task_runs(&id);
        block_task_runs(&id);
        finish_task_transition(&id);
        assert!(
            !begin_task_run(&id, CancellationToken::new(), RunAdmission::Manual)
                .await
                .is_admitted(),
            "另一个停止/删除转换仍可能写库时，准入门不能提前打开"
        );

        finish_task_transition(&id);
        let RunAdmissionResult::Admitted(run, _) =
            begin_task_run(&id, CancellationToken::new(), RunAdmission::Manual).await
        else {
            panic!("all lifecycle transitions finished");
        };
        drop(run);
        stop().await;
        cleanup_interval_task(&path);
    }

    #[tokio::test]
    async fn cancelling_future_schedule_does_not_cancel_the_current_request() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let id = test_id("stop");
        let run = begin_run(&id, CancellationToken::new()).expect("run starts");

        cancel_schedule(&id);

        assert!(running_tasks().contains_key(&id));
        assert!(!run.cancel.is_cancelled(), "停止任务不能中断当前请求");
        drop(run);
    }

    #[tokio::test]
    async fn deleting_a_task_cancels_the_current_request() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let id = test_id("delete");
        let run = begin_run(&id, CancellationToken::new()).expect("run starts");

        cancel_task(&id);

        assert!(run.cancel.is_cancelled());
        assert!(!running_tasks().contains_key(&id));
        drop(run);
        assert!(!running_tasks().contains_key(&id), "清理必须幂等");
    }

    #[tokio::test]
    async fn cancelling_and_restarting_a_task_keeps_the_new_run_slot() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let id = test_id("generation-guard");
        let first = begin_run(&id, CancellationToken::new()).expect("first run starts");

        cancel_task(&id);
        let second = begin_run(&id, CancellationToken::new()).expect("second run starts");

        drop(first);
        assert!(
            running_tasks().contains_key(&id),
            "旧 Guard 不能删掉新运行槽"
        );
        assert!(!second.cancel.is_cancelled());
        drop(second);
        assert!(!running_tasks().contains_key(&id));
    }

    #[tokio::test]
    async fn a_stale_handle_is_not_attached_to_a_replacement_run() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let id = test_id("stale-handle");
        let first = begin_run(&id, CancellationToken::new()).expect("first run starts");
        cancel_task(&id);
        let second = begin_run(&id, CancellationToken::new()).expect("replacement starts");
        let handle = tokio::spawn(std::future::pending::<()>());

        attach_run_handle(&id, first.generation, handle);

        let attached = state()
            .lock()
            .expect("state")
            .running
            .get(&id)
            .and_then(|running| running.handle.as_ref())
            .is_some();
        assert!(!attached, "旧执行的句柄不能挂到新运行槽");
        assert!(!second.cancel.is_cancelled());
        drop(first);
        drop(second);
    }

    #[tokio::test]
    async fn idle_wait_does_not_finish_until_the_last_guard_is_released() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let id = test_id("idle-wait");
        let run = begin_run(&id, CancellationToken::new()).expect("run starts");
        let mut idle = Box::pin(wait_for_runs_idle());

        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), &mut idle)
                .await
                .is_err(),
            "还有 RunningGuard 时，停止流程不能提前返回"
        );
        drop(run);
        tokio::time::timeout(std::time::Duration::from_secs(1), idle)
            .await
            .expect("最后一个 Guard 释放后必须唤醒等待者");
    }

    #[tokio::test]
    async fn a_panicking_run_releases_its_slot() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let id = test_id("panic");
        let task_id = id.clone();
        let handle = tokio::spawn(async move {
            let _run = begin_run(&task_id, CancellationToken::new()).expect("run starts");
            panic!("simulated executor panic");
        });

        assert!(handle.await.is_err());
        assert!(!running_tasks().contains_key(&id));
    }

    #[tokio::test]
    async fn stop_awaits_aborted_timers() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;

        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        stop().await;
        let dropped = Arc::new(AtomicBool::new(false));
        let task_flag = Arc::clone(&dropped);
        let handle = tokio::spawn(async move {
            let _flag = DropFlag(task_flag);
            std::future::pending::<()>().await;
        });
        tokio::task::yield_now().await;
        state().lock().expect("state").timers.insert(
            test_id("await-timer"),
            ScheduledTimer {
                handle,
                generation: 0,
            },
        );

        stop().await;

        assert!(
            dropped.load(Ordering::SeqCst),
            "停止流程必须等被 abort 的定时器真正退出"
        );
        SWEEP_STOP.store(false, Ordering::SeqCst);
    }

    #[tokio::test]
    async fn stop_waits_for_started_blocking_database_work() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        use std::sync::mpsc;

        let (locked_tx, locked_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let holder = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("holder runtime");
            runtime
                .block_on(jitter_core::db::blocking(move || {
                    locked_tx.send(()).expect("signal blocking work");
                    release_rx.recv().expect("release blocking work");
                    Ok(())
                }))
                .expect("blocking database work");
        });
        locked_rx.recv().expect("blocking work started");

        let mut stopping = tokio::spawn(stop());
        let stopped_early = tokio::time::timeout(Duration::from_millis(100), &mut stopping)
            .await
            .is_ok();
        release_tx.send(()).expect("release blocking work");
        holder.join().expect("blocking database worker");
        if !stopped_early {
            tokio::time::timeout(Duration::from_secs(1), stopping)
                .await
                .expect("blocking work 完成后停止必须返回")
                .expect("scheduler stop");
        }
        SWEEP_STOP.store(false, Ordering::SeqCst);
        assert!(
            !stopped_early,
            "已启动的 blocking DB 闭包退出前，停止不能关闭数据库"
        );
    }

    #[tokio::test]
    async fn deleting_tasks_releases_completed_reschedule_handles() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let (path, id) = init_interval_task("background-cleanup", 60);
        let task = jitter_core::db::get_task(&id)
            .expect("read task")
            .expect("task");
        let spec = task_spec(&task).expect("spec");
        let mut ids = Vec::new();
        for index in 0..32 {
            let mut task = task.clone();
            task.id = format!("deleted-background-{index}");
            ids.push(task.id.clone());
            drop(ScheduleNextOnDrop {
                task,
                spec: spec.clone(),
                target: executor::now_ms(),
                generation: u64::MAX,
            });
        }
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if state()
                    .lock()
                    .expect("state")
                    .background
                    .values()
                    .all(|handle| handle.is_finished())
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("reschedule tasks finish");
        for id in &ids {
            cancel_task(id);
        }
        let remaining = state().lock().expect("state").background.len();
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        cleanup_interval_task(path.parent().expect("temp parent"));

        assert_eq!(remaining, 0, "删除任务必须释放已完成的收尾句柄");
    }

    #[tokio::test]
    async fn stop_waits_for_a_fire_already_waiting_on_the_database() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let (path, id) = init_interval_task("stop-fire", 60);
        let target = executor::now_ms() - 60_000;
        arm_timer_inner(id.clone(), target, None, None).await;
        let generation = *state()
            .lock()
            .expect("state")
            .schedule_generations
            .get(&id)
            .expect("timer generation");
        let (locked_tx, locked_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        let holder = tokio::spawn(jitter_core::db::blocking(move || {
            locked_tx.send(()).expect("signal database gate");
            release_rx.blocking_recv().expect("release database gate");
            Ok(())
        }));
        locked_rx.await.expect("database gate held");
        let fire_id = id.clone();
        let firing = tokio::spawn(async move { fire(fire_id, target, generation).await });
        tokio::task::yield_now().await;

        let mut stopping = tokio::spawn(stop());
        let stopped_early = tokio::time::timeout(Duration::from_millis(100), &mut stopping)
            .await
            .is_ok();
        release_tx.send(()).expect("release database gate");
        if stopped_early {
            stopping.await.expect("scheduler stop");
            firing.await.expect("fire task");
        } else {
            firing.await.expect("fire task");
            stopping.await.expect("scheduler stop");
        }
        holder.await.expect("gate holder").expect("gate");
        let logs_after_stop = jitter_core::db::list_logs(&id, 10, None).expect("read logs");
        SWEEP_STOP.store(false, Ordering::SeqCst);
        cleanup_interval_task(path.parent().expect("temp parent"));

        assert!(!stopped_early, "fire 已开始后的停止必须等待它退出");
        assert!(
            logs_after_stop.is_empty(),
            "停止返回后，在途 fire 不得再写入错过日志"
        );
    }

    #[tokio::test]
    async fn a_fire_past_its_stop_check_cannot_write_missed_log_after_stop() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let (path, id) = init_interval_task("stop-fire-log-window", 60);
        let generation = NEXT_TIMER_GENERATION.fetch_add(1, Ordering::SeqCst);
        // 手工登记一个 timer 条目让 fire 通过 is_current 校验；它的句柄本身不执行 fire。
        let sleeper = tokio::spawn(std::future::pending::<()>());
        state().lock().expect("state").timers.insert(
            id.clone(),
            ScheduledTimer {
                handle: sleeper,
                generation,
            },
        );

        // 占住数据库门，让 fire 停在 get_task 等待上。
        let (locked_tx, locked_rx) = oneshot::channel();
        let (gate1_release_tx, gate1_release_rx) = oneshot::channel();
        let holder1 = tokio::spawn(jitter_core::db::blocking(move || {
            locked_tx.send(()).expect("signal first database gate");
            gate1_release_rx
                .blocking_recv()
                .expect("release first database gate");
            Ok(())
        }));
        tokio::time::timeout(Duration::from_secs(1), locked_rx)
            .await
            .expect("first database gate timeout")
            .expect("first database gate held");

        let fire_id = id.clone();
        let target = executor::now_ms() - 60_000;
        let firing = tokio::spawn(async move { fire(fire_id, target, generation).await });
        // 让 fire 走到 get_task 排队；随后摘掉 timer 条目，模拟 ActiveTimerGuard
        // 移除登记后 stop 的快照已经看不到这个在途 fire。
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        state().lock().expect("state").timers.remove(&id);

        // 第二个持门者必须排在 fire 的 get_task 之后，用来把 fire 精确停在
        // 788 行停止检查之后、missed log 请求之前。
        let (gate2_locked_tx, gate2_locked_rx) = oneshot::channel();
        let (gate2_release_tx, gate2_release_rx) = oneshot::channel();
        let holder2 = tokio::spawn(jitter_core::db::blocking(move || {
            gate2_locked_tx
                .send(())
                .expect("signal second database gate");
            gate2_release_rx
                .blocking_recv()
                .expect("release second database gate");
            Ok(())
        }));
        gate1_release_tx
            .send(())
            .expect("release first database gate");
        tokio::time::timeout(Duration::from_secs(1), gate2_locked_rx)
            .await
            .expect("second database gate timeout")
            .expect("second database gate held");

        // fire 现在停在 insert_log 的门排队处，且已越过停止检查。
        let mut stopping = tokio::spawn(stop());
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        let stopped_early = tokio::time::timeout(Duration::from_millis(100), &mut stopping)
            .await
            .is_ok();
        gate2_release_tx
            .send(())
            .expect("release second database gate");
        stopping.await.expect("scheduler stop");
        holder1
            .await
            .expect("first gate holder")
            .expect("first gate");
        holder2
            .await
            .expect("second gate holder")
            .expect("second gate");
        let fire_after_stop = tokio::time::timeout(Duration::from_secs(1), firing).await;
        let logs_after_stop = jitter_core::db::list_logs(&id, 10, None).expect("read logs");
        let timers_left = state().lock().expect("state").timers.contains_key(&id);
        SWEEP_STOP.store(false, Ordering::SeqCst);
        cleanup_interval_task(path.parent().expect("temp parent"));

        assert!(!stopped_early, "fire 仍卡在数据库等待时，stop 不得提前返回");
        assert!(fire_after_stop.is_ok(), "解除门之后 fire 必须收尾");
        assert!(
            logs_after_stop.is_empty(),
            "越过停止检查后的 fire，在 stop 启动之后不得再写入错过日志"
        );
        assert!(!timers_left, "fire 收尾后不得残留 timer 登记");
    }

    #[tokio::test]
    async fn stopping_the_scheduler_also_stops_holiday_refresh() {
        use std::time::Duration;

        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let (started_tx, started_rx) = oneshot::channel();
        let handle = tokio::spawn(async move {
            started_tx.send(()).expect("signal refresh start");
            std::future::pending::<()>().await;
        });
        let observer = handle.abort_handle();
        *HOLIDAY_REFRESH_HANDLE
            .lock()
            .expect("holiday refresh handle") = Some(handle);
        tokio::time::timeout(Duration::from_secs(1), started_rx)
            .await
            .expect("refresh start timeout")
            .expect("refresh started");

        stop().await;

        assert!(observer.is_finished(), "节假日刷新任务必须随调度器停止");
        assert!(HOLIDAY_REFRESH_HANDLE
            .lock()
            .expect("holiday refresh handle")
            .is_none());
    }

    #[tokio::test]
    async fn repeated_startup_dispatch_does_not_run_the_same_boot_task_twice() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let _config_lock = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let (path, id) = init_interval_task("startup-repeat", 3600);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("fixture listener");
        let address = listener.local_addr().expect("fixture address");
        let requests = Arc::new(AtomicUsize::new(0));
        let fixture_requests = requests.clone();
        let fixture = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                fixture_requests.fetch_add(1, Ordering::SeqCst);
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer).await;
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await;
            }
        });
        let mut input = interval_input(3600);
        input.run_on_startup = true;
        input.curl_command = Some(format!("curl http://{address}/"));
        input.request.url = format!("http://{address}/");
        jitter_core::db::update_task_config(&id, &input, executor::now_ms())
            .expect("enable startup run");

        spawn_startup_runs_for_boot_after(Duration::ZERO, Some("test-boot-a".to_string()));
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if requests.load(Ordering::SeqCst) > 0 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("first startup run must send its request");
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        spawn_startup_runs_for_boot_after(Duration::ZERO, Some("test-boot-a".to_string()));
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let finished = STARTUP_HANDLE
                    .lock()
                    .expect("startup handle")
                    .as_ref()
                    .is_some_and(|handle| handle.is_finished());
                if finished {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("startup dispatcher must finish");
        wait_for_runs_idle().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        spawn_startup_runs_for_boot_after(Duration::ZERO, Some("test-boot-b".to_string()));
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if requests.load(Ordering::SeqCst) > 1 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("new OS boot must run startup task again");
        wait_for_runs_idle().await;

        let logs = jitter_core::db::list_logs(&id, 10, None).expect("list startup logs");
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        fixture.abort();
        cleanup_interval_task(path.parent().expect("temp parent"));

        assert_eq!(logs.len(), 2, "同一 boot 不得重复，新 boot 必须再执行一次");
    }

    #[tokio::test]
    async fn startup_tasks_are_skipped_when_the_boot_id_is_unavailable() {
        let _config_lock = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let (path, id) = init_interval_task("startup-no-boot", 3600);
        let mut input = interval_input(3600);
        input.run_on_startup = true;
        input.curl_command = Some("curl http://127.0.0.1:1".to_string());
        input.request.url = "http://127.0.0.1:1".to_string();
        jitter_core::db::update_task_config(&id, &input, executor::now_ms())
            .expect("enable startup run");

        spawn_startup_runs_for_boot_after(Duration::ZERO, None);
        wait_for_runs_idle().await;
        let logs = jitter_core::db::list_logs(&id, 10, None).expect("list startup logs");
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        cleanup_interval_task(path.parent().expect("temp parent"));

        assert!(logs.is_empty(), "无法确认 boot 身份时不得执行 startup task");
    }

    #[tokio::test(start_paused = true)]
    async fn restoring_the_scheduler_cancels_the_pending_startup_run() {
        let _config_lock = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        let dir =
            std::env::temp_dir().join(format!("jitter-startup-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("app.db");
        jitter_core::config::set_active_config(jitter_core::config::AppConfig::default());
        jitter_core::db::init_db(Some(path.to_str().expect("path"))).expect("db");
        let id = test_id("startup-cancel");
        let input = jitter_core::db::NewTaskInput {
            name: "startup".to_string(),
            curl_command: Some("curl http://127.0.0.1:1".to_string()),
            request: jitter_core::db::RequestParts {
                url: "http://127.0.0.1:1".to_string(),
                method: "GET".to_string(),
                headers: Some("{}".to_string()),
                body: None,
                options: Some("{}".to_string()),
            },
            window_start: "10:10".to_string(),
            window_end: "10:20".to_string(),
            run_on_startup: true,
            ..Default::default()
        };
        jitter_core::db::create_task(&input, &id, 1000).expect("create");
        let created = jitter_core::db::get_task(&id)
            .expect("read")
            .expect("exists");
        assert_eq!(created.run_on_startup, 1);
        assert_eq!(created.status, "active");
        let clock_guard = tokio::spawn(std::future::pending::<()>());

        spawn_startup_runs();
        tokio::task::yield_now().await;
        stop().await;
        start().await.expect("restart scheduler");
        assert!(!SWEEP_STOP.load(Ordering::SeqCst));
        tokio::time::advance(Duration::from_secs(16)).await;
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        let stale_run = running_tasks().contains_key(&id);
        let startup_logs = jitter_core::db::list_logs(&id, 100, None).expect("list startup logs");
        assert!(
            startup_logs.is_empty(),
            "恢复备份不能放行进程启动时遗留的自动执行记录"
        );

        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        clock_guard.abort();
        jitter_core::db::close_db();
        jitter_core::config::set_active_config(jitter_core::config::AppConfig::default());
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!stale_run, "恢复备份不能放行进程启动时遗留的自动执行");
    }

    #[tokio::test]
    async fn a_hundred_due_interval_tasks_are_queued_and_each_runs_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::task::JoinSet;

        struct RequestGuard(Arc<AtomicUsize>);
        impl Drop for RequestGuard {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }

        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        replace_run_limit(4);
        let (path, first_id) = init_interval_task("hundred-due", 3600);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("fixture listener");
        let address = listener.local_addr().expect("fixture address");
        let total = Arc::new(AtomicUsize::new(0));
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let fixture_total = total.clone();
        let fixture_active = active.clone();
        let fixture_peak = peak.clone();
        let fixture_stop = CancellationToken::new();
        let fixture_cancel = fixture_stop.clone();
        let fixture = tokio::spawn(async move {
            let mut connections: JoinSet<()> = JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let Ok((mut stream, _)) = accepted else {
                            break;
                        };
                        fixture_total.fetch_add(1, Ordering::SeqCst);
                        let active = fixture_active.clone();
                        let peak = fixture_peak.clone();
                        connections.spawn(async move {
                            let _request = RequestGuard({
                                active.fetch_add(1, Ordering::SeqCst);
                                active.clone()
                            });
                            let in_flight = active.load(Ordering::SeqCst);
                            peak.fetch_max(in_flight, Ordering::SeqCst);
                            let mut buffer = [0u8; 4096];
                            let _ = stream.read(&mut buffer).await;
                            tokio::time::sleep(Duration::from_millis(200)).await;
                            let _ = stream.write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                            ).await;
                        });
                    }
                    _ = fixture_cancel.cancelled() => break,
                }
            }
            connections.abort_all();
            while connections.join_next().await.is_some() {}
        });

        let url = format!("http://{address}/");
        let mut ids = Vec::with_capacity(100);
        for index in 0..100 {
            let id = if index == 0 {
                first_id.clone()
            } else {
                test_id(&format!("hundred-due-{index}"))
            };
            if index != 0 {
                let mut input = interval_input(3600);
                input.request.url = url.clone();
                input.curl_command = Some(format!("curl {url}"));
                jitter_core::db::create_task(&input, &id, 1000).expect("create due task");
            } else {
                let mut input = interval_input(3600);
                input.request.url = url.clone();
                input.curl_command = Some(format!("curl {url}"));
                jitter_core::db::update_task_config(&id, &input, executor::now_ms())
                    .expect("configure first due task");
            }
            ids.push(id);
        }
        let target = executor::now_ms() + 2_000;
        for id in &ids {
            arm_timer_inner(id.clone(), target, None, None).await;
        }

        let completed = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let read_ids = ids.clone();
                let done = jitter_core::db::blocking(move || {
                    Ok(read_ids.iter().all(|id| {
                        jitter_core::db::list_log_summaries(
                            id,
                            2,
                            None,
                            None,
                            jitter_core::db::LogOutcome::Success,
                        )
                        .is_ok_and(|logs| {
                            logs.len() == 1 && logs[0].run_source.as_deref() == Some("scheduled")
                        })
                    }))
                })
                .await
                .expect("read due task logs");
                if done {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await;
        let runs_idle = tokio::time::timeout(Duration::from_secs(5), wait_for_runs_idle())
            .await
            .is_ok();
        let read_ids = ids.clone();
        let logs = jitter_core::db::blocking(move || {
            Ok(read_ids
                .iter()
                .map(|id| {
                    jitter_core::db::list_logs(id, 10, None).expect("read completed task logs")
                })
                .collect::<Vec<_>>())
        })
        .await
        .expect("read all logs");
        let request_total = total.load(Ordering::SeqCst);
        let request_peak = peak.load(Ordering::SeqCst);
        let completed_tasks = logs
            .iter()
            .filter(|task_logs| {
                task_logs.len() == 1
                    && task_logs[0].run_source.as_deref() == Some("scheduled")
                    && task_logs[0].matched == Some(1)
                    && task_logs[0].error.is_none()
            })
            .count();

        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        replace_run_limit(DEFAULT_RUN_CONCURRENCY);
        fixture_stop.cancel();
        tokio::time::timeout(Duration::from_secs(5), fixture)
            .await
            .expect("fixture stop timeout")
            .expect("fixture shutdown");
        cleanup_interval_task(path.parent().expect("temp parent"));

        println!(
            "100-task burst: requests={request_total}, completed={completed_tasks}, peak={request_peak}"
        );
        completed.expect("all 100 due tasks must finish within 30 seconds");
        assert!(runs_idle, "all guards must be released after completion");
        assert_eq!(
            request_total, 100,
            "each due task must send exactly one request"
        );
        assert_eq!(completed_tasks, 100, "each due task must log one success");
        assert!(logs.iter().all(|task_logs| task_logs.len() == 1));
        assert!(request_peak > 1, "due tasks should execute concurrently");
        assert!(
            request_peak <= 4,
            "test process concurrency must not exceed 4"
        );
    }

    #[tokio::test]
    async fn admissions_queue_at_the_limit_and_cancellation_returns_permits() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        replace_run_limit(2);
        let (path, first_id) = init_interval_task("permit-queue", 60);
        let second_id = create_interval_task("permit-queue-second", 60);
        let third_id = create_interval_task("permit-queue-third", 60);
        let fourth_id = create_interval_task("permit-queue-fourth", 60);
        let first = admit_manual(&first_id).await;
        let second = admit_manual(&second_id).await;
        let queued_id = third_id.clone();
        let mut third = tokio::spawn(async move {
            begin_task_run(&queued_id, CancellationToken::new(), RunAdmission::Manual).await
        });
        wait_for_admission_reservation(&third_id, &mut third).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut third)
                .await
                .is_err(),
            "the third task must wait for a permit instead of being rejected"
        );
        assert!(running_tasks().contains_key(&third_id));

        first.cancel.cancel();
        drop(first);
        let third = tokio::time::timeout(Duration::from_secs(1), third)
            .await
            .expect("released permit admits the queued task")
            .expect("queued admission task");
        let third = match third {
            RunAdmissionResult::Admitted(run, _) => run,
            _ => panic!("queued task should be admitted after cancellation"),
        };
        drop(third);
        let fourth = tokio::time::timeout(Duration::from_secs(1), admit_manual(&fourth_id))
            .await
            .expect("dropped guard returns its permit");
        let available_while_held = state()
            .lock()
            .expect("state")
            .run_semaphore
            .clone()
            .available_permits();

        drop(fourth);
        drop(second);
        let available_after_drop = state()
            .lock()
            .expect("state")
            .run_semaphore
            .available_permits();
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        replace_run_limit(DEFAULT_RUN_CONCURRENCY);
        cleanup_interval_task(path.parent().expect("temp parent"));
        assert_eq!(
            available_while_held, 0,
            "the second and fourth tasks should hold both permits"
        );
        assert_eq!(
            available_after_drop, 2,
            "dropping both guards should return every permit"
        );
        assert_eq!(running_count(), 0, "no running slot may leak");
    }

    #[tokio::test]
    async fn cancelling_a_queued_admission_releases_its_slot_without_a_permit() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        replace_run_limit(1);
        let (path, first_id) = init_interval_task("queued-cancel", 60);
        let queued_id = create_interval_task("queued-cancel-second", 60);
        let next_id = create_interval_task("queued-cancel-third", 60);
        let first = admit_manual(&first_id).await;
        let spawned_id = queued_id.clone();
        let mut queued = tokio::spawn(async move {
            begin_task_run(&spawned_id, CancellationToken::new(), RunAdmission::Manual).await
        });
        wait_for_admission_reservation(&queued_id, &mut queued).await;
        assert!(
            !queued.is_finished(),
            "queued admission must still be waiting"
        );

        cancel_task(&queued_id);
        let cancelled = tokio::time::timeout(Duration::from_secs(1), queued)
            .await
            .expect("cancellation must wake the queued admission")
            .expect("queued admission task");
        assert!(matches!(cancelled, RunAdmissionResult::Blocked));
        assert_eq!(running_count(), 1, "only the first run should remain");
        assert_eq!(
            state()
                .lock()
                .expect("state")
                .run_semaphore
                .available_permits(),
            0,
            "a cancelled waiter must not consume or leak a permit"
        );

        drop(first);
        let next = tokio::time::timeout(Duration::from_secs(1), admit_manual(&next_id))
            .await
            .expect("the next task can use the returned permit");
        drop(next);
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        replace_run_limit(DEFAULT_RUN_CONCURRENCY);
        cleanup_interval_task(path.parent().expect("temp parent"));
        assert_eq!(running_count(), 0);
    }

    #[tokio::test]
    async fn stop_waits_for_queued_admissions_to_exit() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        replace_run_limit(1);
        let (path, first_id) = init_interval_task("stop-queued", 60);
        let queued_id = create_interval_task("stop-queued-second", 60);
        let first = admit_manual(&first_id).await;
        let spawned_id = queued_id.clone();
        let mut queued = tokio::spawn(async move {
            begin_task_run(&spawned_id, CancellationToken::new(), RunAdmission::Manual).await
        });
        wait_for_admission_reservation(&queued_id, &mut queued).await;
        assert!(
            !queued.is_finished(),
            "queued admission must still be waiting"
        );
        let mut stopping = tokio::spawn(stop());

        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut stopping)
                .await
                .is_err(),
            "stop must still wait for the held run guard"
        );
        drop(first);
        tokio::time::timeout(Duration::from_secs(1), stopping)
            .await
            .expect("stop must finish after the queued admission exits")
            .expect("scheduler stop");
        let cancelled = tokio::time::timeout(Duration::from_secs(1), queued)
            .await
            .expect("queued admission must observe stop cancellation")
            .expect("queued admission task");
        assert!(matches!(cancelled, RunAdmissionResult::Blocked));
        assert_eq!(
            running_count(),
            0,
            "stop must not leave queued running slots"
        );
        assert_eq!(
            state()
                .lock()
                .expect("state")
                .run_semaphore
                .available_permits(),
            1,
            "stop must not leak permits"
        );

        SWEEP_STOP.store(false, Ordering::SeqCst);
        replace_run_limit(DEFAULT_RUN_CONCURRENCY);
        cleanup_interval_task(path.parent().expect("temp parent"));
    }

    #[test]
    fn the_default_run_concurrency_limit_is_effective() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.blocking_lock();
        assert_eq!(
            DEFAULT_RUN_CONCURRENCY, 32,
            "生产默认并发额度是 32，改动必须显式更新这里"
        );
        let semaphore = state().lock().expect("state").run_semaphore.clone();
        assert_eq!(
            semaphore.available_permits(),
            DEFAULT_RUN_CONCURRENCY,
            "空闲状态下的默认并发额度必须完整"
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let wave = tokio::time::timeout(
                Duration::from_secs(1),
                semaphore
                    .clone()
                    .acquire_many_owned(DEFAULT_RUN_CONCURRENCY as u32),
            )
            .await
            .expect("DEFAULT_RUN_CONCURRENCY 个并发槽必须可直接领满")
            .expect("acquire wave");
            let extra =
                tokio::time::timeout(Duration::from_millis(100), semaphore.acquire_owned()).await;
            assert!(
                extra.is_err(),
                "领满 DEFAULT_RUN_CONCURRENCY 后第 33 个并发请求必须排队"
            );
            drop(wave);
        });
    }

    #[tokio::test]
    async fn a_held_guard_keeps_the_same_task_busy() {
        let _serial = crate::api::tests::TEST_CONFIG_LOCK.lock().await;
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        let (path, id) = init_interval_task("guard-busy", 60);
        let first = match begin_task_run(&id, CancellationToken::new(), RunAdmission::Manual).await
        {
            RunAdmissionResult::Admitted(run, _) => run,
            other => panic!("first admission failed: {}", other.is_admitted()),
        };

        let second = begin_task_run(&id, CancellationToken::new(), RunAdmission::Manual).await;

        drop(first);
        stop().await;
        SWEEP_STOP.store(false, Ordering::SeqCst);
        cleanup_interval_task(path.parent().expect("temp parent"));
        assert!(matches!(second, RunAdmissionResult::Busy));
    }
}
