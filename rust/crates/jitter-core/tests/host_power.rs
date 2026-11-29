//! 阶段 7：防休眠状态机回归。
//!
//! 覆盖计划中的红测点：
//! - enable 失败进入 Degraded；disable 后状态回到 Desired=false；重复调用不累积监听；
//! - Unix 子进程在 disable / 父退出后被清理；watcher 线程创建失败可再次尝试；
//! - 真实平台上 status 报告真实 active/degraded，desired 不等于 active。
//!
//! 状态语义（与 `host` 模块一致）：
//! - `Desired`：已保存期望（开或关），但当前没有真正抑制休眠；
//! - `Active`：真实生效，系统当前被阻止空闲休眠；
//! - `Degraded`：期望开启但底层调用失败（Windows API 返回 0 / Unix 拉起失败）；
//! - `Unsupported`：当前平台没有防休眠机制。

use jitter_core::host::{
    prevent_sleep_owner_threads, prevent_sleep_status, set_prevent_sleep, GuardCore,
    KeepAwakeDriver, PlatformDriver, SleepState,
};
use std::sync::{Mutex, OnceLock};

/// 串行化真实全局状态机的用例，避免互相踩 desired。
fn global_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

// ---------------------------------------------------------------------------
// FakeDriver：纯状态机层，注入失败路径
// ---------------------------------------------------------------------------

struct FakeDriver {
    supported: bool,
    /// Some(message) 表示下一次 apply 调用失败。
    fail_next: Mutex<Option<String>>,
    /// 记录每次 apply 的 (thread, keep)。
    calls: Mutex<Vec<(std::thread::ThreadId, bool)>>,
}

impl FakeDriver {
    fn working() -> Self {
        Self {
            supported: true,
            fail_next: Mutex::new(None),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn set_fail(&self, message: Option<&str>) {
        *self.fail_next.lock().unwrap() = message.map(str::to_string);
    }

    fn calls(&self) -> Vec<(std::thread::ThreadId, bool)> {
        self.calls.lock().unwrap().clone()
    }
}

impl KeepAwakeDriver for FakeDriver {
    fn supported(&self) -> bool {
        self.supported
    }

    fn apply(&mut self, keep: bool) -> Result<(), String> {
        self.calls
            .lock()
            .unwrap()
            .push((std::thread::current().id(), keep));
        if let Some(message) = self.fail_next.lock().unwrap().take() {
            return Err(message);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// 红测 1：enable 失败进入 Degraded，恢复后回到 Active
// ---------------------------------------------------------------------------

#[test]
fn enable_failure_enters_degraded() {
    let mut driver = FakeDriver::working();
    let mut core = GuardCore::new(&mut driver);
    core.driver()
        .set_fail(Some("SetThreadExecutionState returned 0"));

    core.set_desired(true);
    core.evaluate(Some(true));
    let status = core.status();
    assert_eq!(status.desired, true, "期望状态必须保留");
    assert_eq!(status.state, SleepState::Degraded, "enable 失败必须降级");
    assert_eq!(status.active, false, "失败时不得谎报生效");
    assert!(status.reason.is_some(), "降级必须带原因");
}

#[test]
fn degraded_recovers_when_apply_succeeds_later() {
    let mut driver = FakeDriver::working();
    let mut core = GuardCore::new(&mut driver);
    core.driver().set_fail(Some("transient"));

    core.set_desired(true);
    core.evaluate(Some(true));
    assert_eq!(core.status().state, SleepState::Degraded);

    // 后续轮询成功：状态回到 Active，原因清空。
    core.evaluate(Some(true));
    let status = core.status();
    assert_eq!(status.state, SleepState::Active);
    assert_eq!(status.active, true);
    assert_eq!(status.reason, None);
}

// ---------------------------------------------------------------------------
// 红测 2：disable 后状态回到 desired=false 且不再谎报生效
// ---------------------------------------------------------------------------

#[test]
fn disable_returns_to_desired_false() {
    let mut driver = FakeDriver::working();
    let mut core = GuardCore::new(&mut driver);

    core.set_desired(true);
    core.evaluate(Some(true));
    assert_eq!(core.status().state, SleepState::Active);

    core.set_desired(false);
    core.evaluate(Some(true));
    let status = core.status();
    assert_eq!(status.desired, false);
    assert_eq!(status.active, false, "disable 后不得仍报告生效");
    assert_eq!(status.state, SleepState::Desired);
}

#[test]
fn disable_failure_reports_degraded_with_active_kept_honest() {
    let mut driver = FakeDriver::working();
    let mut core = GuardCore::new(&mut driver);
    core.set_desired(true);
    core.evaluate(Some(true));
    assert_eq!(core.status().state, SleepState::Active);

    core.driver().set_fail(Some("release failed"));
    core.set_desired(false);
    core.evaluate(Some(true));
    let status = core.status();
    assert_eq!(status.desired, false);
    assert_eq!(status.state, SleepState::Degraded, "释放失败必须报降级");
    assert_eq!(
        status.active, true,
        "释放失败时系统仍在防休眠，必须如实报告"
    );
}

// ---------------------------------------------------------------------------
// 红测 3：AC/电池语义保持不变（电池不 apply(true)，未知按插电）
// ---------------------------------------------------------------------------

#[test]
fn battery_does_not_apply_enable_ac_semantics_unchanged() {
    let mut driver = FakeDriver::working();
    let mut core = GuardCore::new(&mut driver);

    core.set_desired(true);
    core.evaluate(Some(false));
    let status = core.status();
    assert_eq!(status.state, SleepState::Desired, "电池供电：已开启未生效");
    assert_eq!(status.active, false);
    assert_ne!(status.state, SleepState::Degraded);
    // 电池下从未 apply(true)。
    assert!(core.driver().calls().iter().all(|(_, keep)| !*keep));

    // 插电后生效。
    core.evaluate(Some(true));
    assert_eq!(core.status().state, SleepState::Active);
    // 插电→电池：撤销断言。
    core.evaluate(Some(false));
    let status = core.status();
    assert_eq!(status.state, SleepState::Desired);
    assert_eq!(status.active, false);

    // 电源状态未知按已接通处理（旧语义）。
    core.evaluate(None);
    assert_eq!(core.status().state, SleepState::Active);
}

#[test]
fn disabled_core_does_not_touch_driver() {
    let mut driver = FakeDriver::working();
    let mut core = GuardCore::new(&mut driver);
    core.evaluate(Some(true));
    core.evaluate(Some(false));
    assert!(core.driver().calls().is_empty(), "未开启时不得调用底层");
    let status = core.status();
    assert_eq!(status.state, SleepState::Desired);
    assert_eq!(status.desired, false);
}

// ---------------------------------------------------------------------------
// 红测 4：Unsupported 平台
// ---------------------------------------------------------------------------

#[test]
fn unsupported_platform_never_claims_active() {
    let mut driver = FakeDriver {
        supported: false,
        fail_next: Mutex::new(None),
        calls: Mutex::new(Vec::new()),
    };
    let mut core = GuardCore::new(&mut driver);
    core.set_desired(true);
    core.evaluate(Some(true));
    let status = core.status();
    assert_eq!(status.state, SleepState::Unsupported);
    assert_eq!(status.active, false);
    assert_eq!(status.desired, true, "不支持时仍保留期望值");
    assert!(core.driver().calls().is_empty(), "不支持时不得调用底层");
}

// ---------------------------------------------------------------------------
// 红测 5：重复调用不累积监听 / watcher 启动失败可重试（真实全局）
// ---------------------------------------------------------------------------

#[test]
fn repeated_enable_disable_does_not_accumulate_owner_threads() {
    let _serial = global_lock().lock().unwrap();
    for _ in 0..4 {
        set_prevent_sleep(true);
        set_prevent_sleep(false);
    }
    set_prevent_sleep(true);
    let threads = prevent_sleep_owner_threads();
    set_prevent_sleep(false);
    assert!(threads <= 1, "重复开关后监听线程必须 ≤ 1，实际 {threads}");
    assert_eq!(
        prevent_sleep_owner_threads(),
        0,
        "全部关闭后不得残留监听线程"
    );
}

#[test]
fn owner_spawn_failure_resets_flag_and_allows_retry() {
    let _serial = global_lock().lock().unwrap();
    // 注入一次线程启动失败（仅测试可见的钩子）。
    jitter_core::host::__test_fail_next_owner_spawn(true);
    set_prevent_sleep(true);
    let status = prevent_sleep_status();
    assert_eq!(status.desired, true, "期望必须保留");
    assert_eq!(status.state, SleepState::Degraded, "启动失败必须降级");
    assert_eq!(prevent_sleep_owner_threads(), 0, "启动失败不得留下幽灵线程");

    // 复位允许重试：再次开启应成功。
    jitter_core::host::__test_fail_next_owner_spawn(false);
    set_prevent_sleep(true);
    let status = prevent_sleep_status();
    assert_eq!(status.desired, true);
    assert_ne!(status.state, SleepState::Degraded, "重试后不应仍是启动失败");
    assert!(
        prevent_sleep_owner_threads() <= 1,
        "重试成功后只有一个监听线程"
    );
    set_prevent_sleep(false);
}

// ---------------------------------------------------------------------------
// 红测 6：真实平台 status 报告真实 active，desired 不等于 active
// ---------------------------------------------------------------------------

#[test]
fn real_status_reports_truthful_active() {
    let _serial = global_lock().lock().unwrap();
    set_prevent_sleep(false);
    let off = prevent_sleep_status();
    assert_eq!(off.desired, false);
    assert_eq!(off.active, false);
    assert_ne!(off.state, SleepState::Active, "关闭后不得报告生效");

    set_prevent_sleep(true);
    let on = prevent_sleep_status();
    assert_eq!(on.desired, true);
    if let Some(false) = on.on_ac_power {
        assert_eq!(on.active, false, "电池供电时不得报告生效");
        assert_eq!(on.state, SleepState::Desired);
    }
    // 真实生效只允许出现在 Active 状态。
    if on.active {
        assert_eq!(on.state, SleepState::Active);
    }
    let _ = PlatformDriver; // 真实驱动可实例化（编译期保证）。
    set_prevent_sleep(false);
    let off = prevent_sleep_status();
    assert_eq!(off.active, false, "最终必须撤销断言");
    assert_eq!(off.desired, false);
}

// ---------------------------------------------------------------------------
// Windows 专项：真实 SetThreadExecutionState 读数
// ---------------------------------------------------------------------------

#[cfg(windows)]
#[test]
fn windows_enable_on_ac_reports_active() {
    let _serial = global_lock().lock().unwrap();
    set_prevent_sleep(true);
    let status = prevent_sleep_status();
    match status.on_ac_power {
        Some(true) => {
            assert_eq!(
                status.state,
                SleepState::Active,
                "插电且 API 成功时必须报告 Active，reason={:?}",
                status.reason
            );
            assert!(status.active);
        }
        _ => {
            eprintln!("skip: 非插电环境，Active 读数需真机验证");
        }
    }
    set_prevent_sleep(false);
    assert_eq!(prevent_sleep_status().active, false);
    assert_eq!(
        prevent_sleep_owner_threads(),
        0,
        "disable 后监听线程必须撤销断言并退出，不累积"
    );
}

// ---------------------------------------------------------------------------
// Unix 专项：inhibitor 子进程清理（Windows 上不运行）
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn unix_disable_kills_inhibitor_child() {
    use std::time::{Duration, Instant};
    let _serial = global_lock().lock().unwrap();
    set_prevent_sleep(true);
    let deadline = Instant::now() + Duration::from_secs(3);
    let pid = loop {
        if let Some(pid) = jitter_core::host::prevent_sleep_inhibitor_pid() {
            break pid;
        }
        if Instant::now() > deadline || prevent_sleep_status().state == SleepState::Degraded {
            // 环境没有 systemd-inhibit / caffeinate：降级路径已由状态机用例覆盖。
            eprintln!("skip: inhibitor 不可用，跳过子进程清理断言");
            set_prevent_sleep(false);
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    set_prevent_sleep(false);
    let status = prevent_sleep_status();
    assert_eq!(status.desired, false);
    assert_eq!(status.active, false, "disable 后必须报告未生效");
    assert!(
        jitter_core::host::prevent_sleep_inhibitor_pid().is_none(),
        "disable 后不得残留 inhibitor 子进程"
    );
    let alive = unsafe { libc::kill(pid as i32, 0) } == 0;
    assert!(!alive, "inhibitor 子进程 {pid} 必须被清理");
}

#[cfg(target_os = "linux")]
#[test]
fn unix_inhibitor_child_exits_when_parent_dies() {
    // 以「重新执行测试二进制」的方式起一个 helper 进程：
    // helper 开启防休眠并把 inhibitor 子进程 pid 写入 env 指定文件后挂起；
    // 杀掉 helper（父进程）后，被 monitor 的 inhibitor 子进程必须自行退出。
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let _serial = global_lock().lock().unwrap();
    let out = std::env::temp_dir().join(format!("jitter-inhibit-parent-{}", std::process::id()));
    let _ = std::fs::remove_file(&out);

    let exe = std::env::current_exe().expect("test exe");
    let mut helper = Command::new(&exe)
        .arg("--exact")
        .arg("inhibitor_parent_death_helper")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env("JITTER_TEST_INHIBIT_CHILD", "1")
        .env("JITTER_TEST_INHIBIT_OUT", &out)
        .spawn()
        .expect("spawn helper");

    // 等 helper 写出 inhibitor pid。
    let deadline = Instant::now() + Duration::from_secs(5);
    let text = loop {
        if let Ok(text) = std::fs::read_to_string(&out) {
            break text;
        }
        if Instant::now() > deadline {
            let _ = helper.kill();
            let _ = helper.wait();
            eprintln!("skip: helper 未能拉起 inhibitor（环境缺少 systemd-inhibit）");
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let child_pid: u32 = match text.trim().parse() {
        Ok(pid) => pid,
        Err(_) => {
            let _ = helper.kill();
            let _ = helper.wait();
            eprintln!("skip: inhibitor 不可用（helper 输出 `{text}`）");
            return;
        }
    };

    let _ = helper.kill();
    let _ = helper.wait();
    std::fs::remove_file(&out).ok();

    // 父退出后 5 秒内，inhibitor 子进程必须自行退出。
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let alive = std::path::Path::new(&format!("/proc/{child_pid}")).exists()
            && std::fs::read_to_string(format!("/proc/{child_pid}/cmdline"))
                .map(|cmd| cmd.contains("systemd-inhibit"))
                .unwrap_or(false);
        if !alive {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "父进程退出后 inhibitor 子进程 {child_pid} 必须自行清理"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// 仅供上面的 linux 用例以子进程方式执行：开启防休眠并回写子进程 pid，然后挂起。
/// 环境变量 `JITTER_TEST_INHIBIT_CHILD=1` 时才会真正执行，正常测试运行不受影响。
#[cfg(target_os = "linux")]
#[test]
fn inhibitor_parent_death_helper() {
    if std::env::var("JITTER_TEST_INHIBIT_CHILD").ok().as_deref() != Some("1") {
        return;
    }
    set_prevent_sleep(true);
    let out = std::env::var("JITTER_TEST_INHIBIT_OUT").expect("out file");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
    while std::time::Instant::now() < deadline {
        match jitter_core::host::prevent_sleep_inhibitor_pid() {
            Some(pid) => {
                let _ = std::fs::write(&out, pid.to_string());
                break;
            }
            None if prevent_sleep_status().state == SleepState::Degraded => {
                let _ = std::fs::write(&out, "none");
                break;
            }
            None => std::thread::sleep(std::time::Duration::from_millis(100)),
        }
    }
    // 保持存活，等待父用例将其杀死。
    std::thread::sleep(std::time::Duration::from_secs(30));
}
