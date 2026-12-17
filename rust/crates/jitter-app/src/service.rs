//! 服务管理：命令行的 `start / stop / restart / status`，以及进程内自重启用到的
//! 「拉起新进程」。
//!
//! ## 为什么需要这一层
//!
//! Linux 上跑服务时，运维要的是三件确定性的事：
//! 1. **能在后台起来**（不是挂在 SSH 会话里，关掉终端就死）；
//! 2. **能一条命令停、一条命令重启**（不用去翻 PID、不用 `kill -9`）；
//! 3. **能查它现在到底在不在跑、在哪个端口**。
//!
//! ## 谁在做「停」和「重启」
//!
//! 真正的动作在**运行中的进程里**执行：它知道自己监听哪个端口、用的是哪个库、
//! 用什么参数起的（`std::env::args()`），拉起替代进程比外部猜参数可靠得多。
//! 命令行的角色只是「找到它、让它做、等结果」。
//!
//! 进程之间的控制通道复用已有的本地 IPC 约定：回环 HTTP + 运行时文件里的 nonce。
//! 不引入信号处理以外的依赖，Windows / Linux 走同一条路径。
//!
//! ## 为什么不用 `kill` / 信号做 CLI
//!
//! Windows 没有 SIGTERM；Unix 的 `kill` 又区分不了「这个 PID 还是不是 Jitter」。
//! 走 nonce 校验的回环请求，两个平台一套代码，并且顺带验证了「对面确实是它」。

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use jitter_core::config::AppConfig;

use crate::runtime::{self, ParsedRuntime, RuntimeRecord};

/// 控制接口路径。挂在 `/api/runtime/*` 下：那一组只对回环放行，
/// 且每个动作都要校验运行时文件里的 nonce。
pub const CONTROL_PATH: &str = "/api/runtime/control";

/// 等进程起/停的上限。启动要读库、建表、恢复调度器，给足预算。
const START_TIMEOUT: Duration = Duration::from_secs(25);
const STOP_TIMEOUT: Duration = Duration::from_secs(20);

/// 轮询间隔。
const POLL: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceCommand {
    Start,
    Stop,
    Restart,
    Status,
}

impl ServiceCommand {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "start" => Some(ServiceCommand::Start),
            "stop" => Some(ServiceCommand::Stop),
            "restart" => Some(ServiceCommand::Restart),
            "status" => Some(ServiceCommand::Status),
            _ => None,
        }
    }


}

// ---------------------------------------------------------------------------
// 运行时状态探测
// ---------------------------------------------------------------------------

/// 当前正在运行的实例（读运行时文件）。
///
/// 返回 `None` 表示「没有在跑或文件不可用」；`Err` 表示文件在但版本太旧（v1 没有 nonce，
/// 无法做控制），调用方要给出可执行的提示而不是当成成功。
pub fn running_instance() -> Result<Option<RuntimeRecord>, String> {
    match runtime::read_runtime_file() {
        ParsedRuntime::V2(record) => Ok(Some(record)),
        ParsedRuntime::V1 { .. } => Err(
            "运行时文件是旧格式（没有控制令牌）。请先停掉旧进程、用新版本启动一次。".to_string(),
        ),
        ParsedRuntime::Unreadable => Ok(None),
    }
}

/// 该实例上的 Jitter 是否活着（使用运行时文件记录的实际监听地址）。
fn healthy(record: &RuntimeRecord) -> bool {
    let client = match reqwest::blocking::Client::builder()
        .timeout(Duration::from_millis(1500))
        .no_proxy()
        .build()
    {
        Ok(client) => client,
        Err(_) => return false,
    };
    client
        .get(format!("{}/api/health", record.base_url()))
        .send()
        .map(|response| response.status().is_success())
        .unwrap_or(false)
}

fn health_info(record: &RuntimeRecord) -> Option<serde_json::Value> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_millis(1500))
        .no_proxy()
        .build()
        .ok()?;
    client
        .get(format!("{}/api/health", record.base_url()))
        .send()
        .ok()?
        .json::<serde_json::Value>()
        .ok()
}

/// 访问密码是否已开启（不需要凭据就能判断）。
///
/// 判断依据：受保护的数据接口在未登录时是 401，未开启密码时是 200。
/// 只发一次 GET、不读响应体，够用且不碰任何数据。
fn access_password_enabled(record: &RuntimeRecord) -> Option<bool> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_millis(1500))
        .no_proxy()
        .build()
        .ok()?;
    let response = client
        .get(format!("{}/api/tasks", record.base_url()))
        .send()
        .ok()?;
    Some(response.status().as_u16() == 401)
}

/// 进程是否还活着。
///
/// Windows 上没有廉价且无依赖的做法，返回 `None` 表示「不知道」，调用方用 HTTP 判断；
/// Unix 上用 `kill(pid, 0)`（不发送信号，只做存在性检查）。
#[cfg(unix)]
fn pid_alive(pid: u32) -> Option<bool> {
    if pid == 0 {
        return Some(false);
    }
    // SAFETY: 信号 0 不发送任何信号，只做权限与存在性检查。
    let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if result == 0 {
        return Some(true);
    }
    // EPERM = 进程在，但不属于当前用户。
    matches!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::EPERM)
    )
    .then_some(true)
    .or(Some(false))
}

#[cfg(not(unix))]
fn pid_alive(_pid: u32) -> Option<bool> {
    None
}

/// 请求运行中的进程执行某个动作。
fn send_control(record: &RuntimeRecord, action: &str) -> Result<(), String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(5))
        .no_proxy()
        .build()
        .map_err(|error| format!("创建本地客户端失败：{error}"))?;
    let response = client
        .post(format!("{}{CONTROL_PATH}", record.base_url()))
        .json(&serde_json::json!({ "action": action, "nonce": record.nonce }))
        .send()
        .map_err(|error| format!("无法连接正在运行的 Jitter（端口 {}）：{error}", record.port))?;
    if response.status().is_success() {
        return Ok(());
    }
    let status = response.status();
    let body = response.text().unwrap_or_default();
    Err(format!(
        "Jitter 拒绝了 {action} 请求（HTTP {status}）：{}",
        body.trim()
    ))
}

fn wait_until_stopped(record: &RuntimeRecord) -> bool {
    let deadline = Instant::now() + STOP_TIMEOUT;
    while Instant::now() < deadline {
        let still_healthy = healthy(record);
        // Windows 上没有廉价且无依赖的「进程是否还在」判断（pid_alive 返回 None）。
        // 那时以 HTTP 是否还应答为准——端口不再应答就等于服务停了，
        // 这跟运维的直觉一致，也不会让 stop 永远等满超时。
        let pid_gone = match pid_alive(record.pid) {
            Some(alive) => !alive,
            None => true,
        };
        if !still_healthy && pid_gone {
            return true;
        }
        std::thread::sleep(POLL);
    }
    false
}

fn wait_until_started(previous_pid: Option<u32>) -> Option<(RuntimeRecord, serde_json::Value)> {
    let deadline = Instant::now() + START_TIMEOUT;
    while Instant::now() < deadline {
        if let Ok(Some(record)) = running_instance() {
            if Some(record.pid) != previous_pid && healthy(&record) {
                if let Some(info) = health_info(&record) {
                    return Some((record, info));
                }
            }
        }
        std::thread::sleep(POLL);
    }
    None
}

// ---------------------------------------------------------------------------
// 拉起新进程
// ---------------------------------------------------------------------------

/// 用于「重启」的进程启动器。
///
/// - 参数原样沿用当前进程的（`std::env::args()`）：它最清楚自己是怎么被起的；
/// - Unix 用 `setsid` 脱离当前会话，避免终端一关就被 SIGHUP 带走；
/// - Windows 用 `DETACHED_PROCESS`；
/// - 新进程会带着「等旧进程让出端口与单实例锁」的环境变量启动（既有交接机制）。
pub fn spawn_replacement() -> Result<u32, String> {
    spawn_replacement_with_io(true)
}

/// 托盘等无控制台场景使用：同样的参数/脱离逻辑，只是不继承标准输出。
pub fn spawn_replacement_silent() -> Result<u32, String> {
    spawn_replacement_with_io(false)
}

fn spawn_replacement_with_io(inherit_stdio: bool) -> Result<u32, String> {
    let exe = std::env::current_exe().map_err(|error| format!("无法定位可执行文件：{error}"))?;
    let args: Vec<String> = std::env::args().skip(1).collect();
    // 继承标准输出：systemd / journald 下重启后日志还能接到原来的流里，
    // 而不是从这一刻起只剩文件日志。
    let db_path = jitter_core::config::get_active_config().db_path;
    spawn_detached(&exe, &args, Some(&db_path), None, inherit_stdio)
}

/// 后台启动一个 Jitter（`jitter start` 用）：参数是命令行剩下的部分。
fn spawn_background(config: &AppConfig, args: &[String]) -> Result<u32, String> {
    let exe = std::env::current_exe().map_err(|error| format!("无法定位可执行文件：{error}"))?;
    let log_dir = jitter_core::logging::log_dir(&config.db_path);
    let _ = std::fs::create_dir_all(&log_dir);
    let console = log_dir.join("console.log");
    spawn_detached(&exe, args, Some(&config.db_path), Some(console), false)
}

/// 统一的「脱离式」启动。
///
/// `console`：`None` 表示丢弃输出（重启场景）；`Some(path)` 表示追加到文件
/// （后台启动场景，启动失败的报错要留痕，否则用户只能看到「没起来」）。
fn spawn_detached(
    exe: &std::path::Path,
    args: &[String],
    db_path: Option<&str>,
    console: Option<std::path::PathBuf>,
    inherit_stdio: bool,
) -> Result<u32, String> {
    let mut command = Command::new(exe);
    command
        .args(args)
        .env(
            jitter_core::updater::STARTUP_HANDOFF_ENV,
            jitter_core::updater::startup_handoff_ms().to_string(),
        )
        .stdin(Stdio::null());
    if let Some(db_path) = db_path.map(str::trim).filter(|path| !path.is_empty()) {
        command.env(jitter_core::config::DB_PATH_ENV, db_path);
    }

    if inherit_stdio {
        command.stdout(Stdio::inherit()).stderr(Stdio::inherit());
    } else {
        match console.as_ref() {
            Some(path) => {
                let out = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
                    .map_err(|error| format!("无法写入 {}：{error}", path.display()))?;
                let err = out
                    .try_clone()
                    .map_err(|error| format!("无法复制日志句柄：{error}"))?;
                command.stdout(Stdio::from(out)).stderr(Stdio::from(err));
            }
            None => {
                command.stdout(Stdio::null()).stderr(Stdio::null());
            }
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: pre_exec 里只调用 async-signal-safe 的 setsid()。
        unsafe {
            command.pre_exec(|| {
                // 0 = 成功；失败也不阻断启动（最坏情况是被终端 SIGHUP 带走）。
                let _ = libc::setsid();
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB
        //
        // 最后一位是为了「在任务对象里也能脱离」：Windows Terminal、任务计划程序、
        // 以及各种 CI 都会把子进程放进 job 对象，默认情况下 job 关闭时会把整棵树带走。
        // 有些 job 不允许 breakaway（CreateProcess 直接失败），所以下面还有一次
        // 不带该标志的重试。
        command.creation_flags(0x0000_0008 | 0x0000_0200 | 0x0100_0000);
    }

    let child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            #[cfg(windows)]
            {
                // 5 = ERROR_ACCESS_DENIED：当前 job 不允许 breakaway，退回普通脱离启动。
                if error.raw_os_error() == Some(5) {
                    let mut retry = Command::new(exe);
                    retry
                        .args(args)
                        .env(
                            jitter_core::updater::STARTUP_HANDOFF_ENV,
                            jitter_core::updater::startup_handoff_ms().to_string(),
                        )
                        .stdin(Stdio::null());
                    if let Some(db_path) =
                        db_path.map(str::trim).filter(|path| !path.is_empty())
                    {
                        retry.env(jitter_core::config::DB_PATH_ENV, db_path);
                    }
                    if inherit_stdio {
                        retry.stdout(Stdio::inherit()).stderr(Stdio::inherit());
                    } else {
                        match console.as_ref() {
                            Some(path) => {
                                let out = std::fs::OpenOptions::new()
                                    .create(true)
                                    .append(true)
                                    .open(path)
                                    .map_err(|error| {
                                        format!("无法写入 {}：{error}", path.display())
                                    })?;
                                let err = out.try_clone().map_err(|error| {
                                    format!("无法复制日志句柄：{error}")
                                })?;
                                retry.stdout(Stdio::from(out)).stderr(Stdio::from(err));
                            }
                            None => {
                                retry.stdout(Stdio::null()).stderr(Stdio::null());
                            }
                        }
                    }
                    use std::os::windows::process::CommandExt as _;
                    retry.creation_flags(0x0000_0008 | 0x0000_0200);
                    return retry
                        .spawn()
                        .map(|child| child.id())
                        .map_err(|error| format!("启动 {} 失败：{error}", exe.display()));
                }
            }
            return Err(format!("启动 {} 失败：{error}", exe.display()));
        }
    };
    Ok(child.id())
}

// ---------------------------------------------------------------------------
// 命令入口
// ---------------------------------------------------------------------------

/// 执行一个服务管理命令，返回进程退出码（0 成功）。
pub fn run(command: ServiceCommand, extra_args: &[String], config: &AppConfig) -> i32 {
    match command {
        ServiceCommand::Start => start(extra_args, config),
        ServiceCommand::Stop => stop(),
        ServiceCommand::Restart => restart(extra_args, config),
        ServiceCommand::Status => status(),
    }
}

fn start(args: &[String], config: &AppConfig) -> i32 {
    match running_instance() {
        Ok(Some(record)) if healthy(&record) => {
            println!(
                "Jitter 已在运行：pid {}，端口 {}，数据库 {}",
                record.pid, record.port, record.db_path
            );
            println!("如果要重启：jitter restart");
            return 0;
        }
        Ok(_) => {}
        Err(message) => {
            eprintln!("{message}");
            return 1;
        }
    }

    let child = match spawn_background(config, args) {
        Ok(pid) => pid,
        Err(message) => {
            eprintln!("{message}");
            return 1;
        }
    };
    match wait_until_started(None) {
        Some((record, info)) => {
            println!(
                "Jitter 已在后台启动：pid {}（约 {}），端口 {}",
                record.pid,
                info.get("version").and_then(|v| v.as_str()).unwrap_or("?"),
                record.port
            );
            println!("访问地址：{}", record.base_url());
            println!("数据库：{}", record.db_path);
            println!("日志：{}", jitter_core::logging::log_dir(&config.db_path).display());
            println!("停止：jitter stop ｜ 重启：jitter restart ｜ 状态：jitter status");
            0
        }
        None => {
            // 起了但没等到健康检查：把控制台输出最后几行打出来，别让用户猜。
            eprintln!("已在后台拉起进程（pid {child}），但 {START_TIMEOUT:?} 内没等到健康检查通过。");
            let console = jitter_core::logging::log_dir(&config.db_path).join("console.log");
            if let Ok(text) = std::fs::read_to_string(&console) {
                let tail: Vec<&str> = text.lines().rev().take(15).collect();
                if !tail.is_empty() {
                    eprintln!("--- {} 最后几行 ---", console.display());
                    for line in tail.into_iter().rev() {
                        eprintln!("{line}");
                    }
                }
            }
            1
        }
    }
}

fn stop() -> i32 {
    let record = match running_instance() {
        Ok(Some(record)) => record,
        Ok(None) => {
            println!("没有正在运行的 Jitter。");
            return 0;
        }
        Err(message) => {
            eprintln!("{message}");
            return 1;
        }
    };
    if let Err(message) = send_control(&record, "stop") {
        // 文件在但连不上：多半是上次异常退出留下的残留。
        eprintln!("{message}");
        eprintln!("提示：可以检查 `jitter status`；确认没有进程后删掉运行时文件再试。");
        return 1;
    }
    if wait_until_stopped(&record) {
        println!("已停止 Jitter（pid {}，端口 {}）。", record.pid, record.port);
        0
    } else {
        eprintln!(
            "已发出停止请求，但 {} 秒内进程仍在（pid {}）。请检查 `jitter status` 或系统日志。",
            STOP_TIMEOUT.as_secs(),
            record.pid
        );
        1
    }
}

fn restart(args: &[String], config: &AppConfig) -> i32 {
    let record = match running_instance() {
        Ok(Some(record)) => record,
        Ok(None) => {
            println!("没有正在运行的 Jitter，直接启动。");
            return start(args, config);
        }
        Err(message) => {
            eprintln!("{message}");
            return 1;
        }
    };
    let previous_pid = record.pid;
    if let Err(message) = send_control(&record, "restart") {
        eprintln!("{message}");
        return 1;
    }
    // 旧进程先停、新进程再拿到端口与单实例锁；这里等的是「新的 pid」。
    match wait_until_started(Some(previous_pid)) {
        Some((record, info)) => {
            println!(
                "已重启：pid {}（原 pid {previous_pid}），版本 {}，端口 {}",
                record.pid,
                info.get("version").and_then(|v| v.as_str()).unwrap_or("?"),
                record.port
            );
            0
        }
        None => {
            eprintln!(
                "重启没有完成：{} 秒内没等到新实例健康。请用 `jitter status` 和日志确认。",
                START_TIMEOUT.as_secs()
            );
            1
        }
    }
}

fn status() -> i32 {
    let record = match running_instance() {
        Ok(Some(record)) => record,
        Ok(None) => {
            println!("Jitter 未运行。");
            return 3;
        }
        Err(message) => {
            eprintln!("{message}");
            return 1;
        }
    };
    let info = health_info(&record);
    let alive = pid_alive(record.pid);
    if let Some(info) = info {
        let version = info.get("version").and_then(|v| v.as_str()).unwrap_or("?");
        let uptime = info
            .get("uptimeMs")
            .and_then(|v| v.as_u64())
            .map(format_uptime)
            .unwrap_or_else(|| "?".to_string());
        println!("状态：运行中");
        println!("  实例：{}", record.instance);
        println!("  PID：{}", record.pid);
        println!("  端口：{}（{}）", record.port, record.base_url());
        println!("  版本：{version}");
        println!("  已运行：{uptime}");
        println!("  数据库：{}", record.db_path);
        println!(
            "  访问密码：{}",
            match access_password_enabled(&record) {
                Some(true) => "已开启（浏览器首次访问需输入密码）",
                Some(false) => "未开启",
                None => "未知",
            }
        );
        0
    } else {
        // 运行时文件还在但端口不应答：典型是上次被强杀留下的残留。
        println!("状态：未运行（运行时文件是残留）");
        println!("  记录 PID：{}，端口 {}，进程存在：{}",
            record.pid,
            record.port,
            match alive {
                Some(true) => "是",
                Some(false) => "否",
                None => "未知",
            }
        );
        println!(
            "  清理：确认没有进程后删除 {}",
            runtime::resolved_runtime_file_path().display()
        );
        3
    }
}

fn format_uptime(ms: u64) -> String {
    let seconds = ms / 1000;
    if seconds < 60 {
        format!("{seconds} 秒")
    } else if seconds < 3600 {
        format!("{} 分 {} 秒", seconds / 60, seconds % 60)
    } else if seconds < 86_400 {
        format!("{} 小时 {} 分", seconds / 3600, seconds % 3600 / 60)
    } else {
        format!("{} 天 {} 小时", seconds / 86_400, seconds % 86_400 / 3600)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_service_subcommands() {
        assert_eq!(ServiceCommand::parse("start"), Some(ServiceCommand::Start));
        assert_eq!(ServiceCommand::parse(" stop "), Some(ServiceCommand::Stop));
        assert_eq!(
            ServiceCommand::parse("restart"),
            Some(ServiceCommand::Restart)
        );
        assert_eq!(ServiceCommand::parse("status"), Some(ServiceCommand::Status));
        assert_eq!(ServiceCommand::parse("run"), None);
        assert_eq!(ServiceCommand::parse(""), None);
    }

    #[test]
    fn formats_uptime_for_humans() {
        assert_eq!(format_uptime(5_000), "5 秒");
        assert_eq!(format_uptime(65_000), "1 分 5 秒");
        assert_eq!(format_uptime(3_600_000), "1 小时 0 分");
        assert_eq!(format_uptime(90_000_000), "1 天 1 小时");
    }
}
