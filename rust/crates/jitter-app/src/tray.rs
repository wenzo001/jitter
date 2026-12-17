//! Windows 托盘：程序生成的 RGBA 占位图标 + 菜单。
//!
//! 菜单（右键）：打开界面 / 重启 / 开机自启（勾选）/ 退出。
//! 左键行为：**只有双击**触发「打开界面」——直接用系统默认浏览器打开
//! `http://127.0.0.1:<端口>`，不判断是否已有页面在开着（多开浏览器/多标签页
//! 下按「是否已有页面」去 focus 很容易找不到人，用户看到的就是双击没反应）。
//! 单击不做任何事（`with_menu_on_left_click(false)` 也防止左键弹菜单）。
//! muda 的菜单项是 Rc（不可跨线程），因此菜单事件与 Win32 消息统一在
//! 托盘线程的一个循环里处理，不做跨线程转发。

/// 托盘鼠标的语义动作（纯映射，跨平台可单测）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayButton {
    Left,
    Right,
    Middle,
    Unknown,
}

/// 托盘点击语义（只保留有动作意义的两种抬起事件）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayClick {
    Up,
    DoubleClickUp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    /// 直接用系统默认浏览器打开当前界面（不判断是否已有页面）。
    OpenBrowser,
    Ignore,
}

/// 托盘动作映射：左键双击才打开浏览器；单击 / 右键一律忽略（右键交给系统菜单）。
pub fn tray_action_for(button: TrayButton, click: TrayClick) -> TrayAction {
    match (button, click) {
        (TrayButton::Left, TrayClick::DoubleClickUp) => TrayAction::OpenBrowser,
        _ => TrayAction::Ignore,
    }
}

#[cfg(windows)]
mod imp {
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, Ordering};

    use muda::{CheckMenuItem, IsMenuItem, Menu, MenuEvent, MenuItem};
    use tokio_util::sync::CancellationToken;
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    use super::{tray_action_for, TrayAction, TrayButton, TrayClick};

    /// 启动托盘线程。失败只打日志：托盘是增强件，不阻塞主服务。
    pub fn spawn(port: u16, quit: CancellationToken) {
        std::thread::spawn(move || {
            if let Err(error) = run(port, quit) {
                tracing::warn!("托盘不可用: {error}");
            }
        });
    }

    fn run(port: u16, quit: CancellationToken) -> Result<(), Box<dyn std::error::Error>> {
        let icon = Icon::from_rgba(icon_rgba(64), 64, 64)?;
        let menu = Menu::new();

        let open = MenuItem::new("打开界面", true, None);
        let restart = MenuItem::new("重启", true, None);
        let autostart = CheckMenuItem::new(
            "开机自启",
            true,
            jitter_core::system::is_autostart_enabled(),
            None,
        );
        let exit = MenuItem::new("退出", true, None);
        let items: [&dyn IsMenuItem; 4] = [&open, &restart, &autostart, &exit];
        menu.append_items(&items)?;
        // 必须持有：TrayIcon 掉了托盘就消失。
        // 左键显式不弹菜单：单击忽略，双击直接开浏览器。
        let _tray = TrayIconBuilder::new()
            .with_icon(icon)
            .with_tooltip("Jitter")
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()?;

        event_loop(port, &quit, &open, &restart, &autostart, &exit);
        Ok(())
    }

    /// 统一事件循环：菜单事件（全局频道）+ 托盘鼠标 + Win32 消息。
    /// 全部在托盘线程上处理，菜单项（Rc）不需要跨线程。
    fn event_loop(
        port: u16,
        quit: &CancellationToken,
        open: &MenuItem,
        restart: &MenuItem,
        autostart: &CheckMenuItem,
        exit: &MenuItem,
    ) {
        let open_id = open.id().0.clone();
        let restart_id = restart.id().0.clone();
        let autostart_id = autostart.id().0.clone();
        let exit_id = exit.id().0.clone();
        // 与 Web 设置页共用系统事件通道：任一侧切换开机自启，另一侧立即同步。
        let mut system_events = crate::runtime::subscribe_system_events();
        loop {
            while let Ok(event) = system_events.try_recv() {
                if event.get("type").and_then(|value| value.as_str()) == Some("system")
                    && event.get("scope").and_then(|value| value.as_str()) == Some("autostart")
                {
                    if let Some(enabled) = event.get("enabled").and_then(|value| value.as_bool()) {
                        autostart.set_checked(enabled);
                        tracing::info!("开机自启状态已同步: {enabled}");
                    }
                }
            }
            while let Ok(event) = MenuEvent::receiver().try_recv() {
                let id = event.id.0.clone();
                if id == open_id {
                    reveal_ui(port);
                } else if id == restart_id {
                    restart_app(quit);
                } else if id == autostart_id {
                    let enabled = jitter_core::system::is_autostart_enabled();
                    match jitter_core::system::set_autostart(!enabled) {
                        Ok(()) => {
                            let actual = jitter_core::system::is_autostart_enabled();
                            autostart.set_checked(actual);
                            crate::runtime::publish_autostart_changed(actual);
                        }
                        Err(error) => tracing::warn!("切换开机自启失败: {error}"),
                    }
                } else if id == exit_id {
                    quit.cancel();
                }
            }
            while let Ok(event) = TrayIconEvent::receiver().try_recv() {
                let action = match &event {
                    // 原生双击事件（Windows 上托盘双击就是它），不做手动计时。
                    TrayIconEvent::DoubleClick { button, .. } => {
                        tray_action_for(tray_button(*button), TrayClick::DoubleClickUp)
                    }
                    TrayIconEvent::Click {
                        button,
                        button_state: MouseButtonState::Up,
                        ..
                    } => tray_action_for(tray_button(*button), TrayClick::Up),
                    // 单击 / 按下 / 右键 / 拖动：一律不动作（右键由系统菜单处理）。
                    _ => TrayAction::Ignore,
                };
                if action == TrayAction::OpenBrowser {
                    open_browser(port);
                }
            }
            unsafe { pump_messages_nonblocking() };
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    // 通配分支在当前 tray-icon 版本不可达，但保留 Unknown 映射可
    // 前向兼容新增鼠标按键，并供纯逻辑测试覆盖。
    #[allow(unreachable_patterns)]
    fn tray_button(button: MouseButton) -> TrayButton {
        match button {
            MouseButton::Left => TrayButton::Left,
            MouseButton::Right => TrayButton::Right,
            MouseButton::Middle => TrayButton::Middle,
            _ => TrayButton::Unknown,
        }
    }

    static REVEAL_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

    /// 唤醒期间的防重入标记：线程退出或 panic 时自动复位，避免连续点菜单
    /// 同时唤醒导致打开多个标签（托盘双击不经过这里，按用户要求每次双击都开新页）。
    struct RevealGuard;

    impl Drop for RevealGuard {
        fn drop(&mut self) {
            REVEAL_IN_FLIGHT.store(false, Ordering::SeqCst);
        }
    }

    /// 激活已有界面：先让页面自己 focus（SSE + 单标签选举 + ack），
    /// 没有任何页面接住时才回退 OS opener。放后台线程做，不阻塞消息泵。
    fn reveal_ui(port: u16) {
        if REVEAL_IN_FLIGHT.swap(true, Ordering::SeqCst) {
            return;
        }
        let guard = RevealGuard;
        std::thread::spawn(move || {
            let _guard = guard;
            if !crate::runtime::reveal_primary_window(crate::runtime::ACK_BUDGET_MS) {
                open_browser(port);
            }
        });
    }

    /// 重启：子进程等待单实例锁交接，不走 cmd 辅助脚本。
    fn restart_app(quit: &CancellationToken) {
        let Some(current) = jitter_core::system::get_binary_path() else {
            quit.cancel();
            return;
        };
        let mut command = Command::new(&current);
        command
            .args(std::env::args().skip(1))
            .env(
                jitter_core::updater::STARTUP_HANDOFF_ENV,
                jitter_core::updater::startup_handoff_ms().to_string(),
            )
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let db_path = jitter_core::config::get_active_config().db_path;
        if !db_path.trim().is_empty() {
            command.env(jitter_core::config::DB_PATH_ENV, db_path);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0000_0008); // DETACHED_PROCESS
        }
        if let Err(error) = command.spawn() {
            tracing::warn!("启动重启实例失败: {error}");
        }
        quit.cancel();
    }

    /// 程序生成的图标：紫→蓝渐变圆角方块 + 白色圆环（4× 超采样抗锯齿）。
    /// 与 web/src/assets/favicon.svg、exe 资源图标（build.rs 嵌入 jitter.ico）
    /// 为同一设计，三处保持统一。
    fn icon_rgba(size: u32) -> Vec<u8> {
        const SS: u32 = 4; // 每像素 4×4 子采样
        let b = (size * SS) as f64;
        let margin = b * 0.052;
        let corner = b * 0.26;
        let cx = b / 2.0;
        let cy = b / 2.0;
        let half = b / 2.0 - margin;
        let ring_r = b * 0.295;
        let ring_w = b * 0.078;
        let mut out = vec![0u8; (size * size * 4) as usize];
        for py in 0..size {
            for px in 0..size {
                let (mut r, mut g, mut bl, mut al) = (0f64, 0f64, 0f64, 0f64);
                for sy in 0..SS {
                    for sx in 0..SS {
                        let x = (px * SS + sx) as f64 + 0.5;
                        let y = (py * SS + sy) as f64 + 0.5;
                        if sd_round_rect(x, y, cx, cy, half, corner) > 0.0 {
                            continue;
                        }
                        // 顶部紫罗兰 #B44DFF → 底部蓝 #5F7BFF 的竖向渐变。
                        let t = (y / b).clamp(0.0, 1.0);
                        let mut color = (
                            180.0 + (95.0 - 180.0) * t,
                            77.0 + (123.0 - 77.0) * t,
                            255.0 + (255.0 - 255.0) * t,
                        );
                        let d_center = dist(x, y, cx, cy);
                        let d_ring = (d_center - ring_r).abs() - ring_w / 2.0;
                        if d_ring <= 0.0 {
                            color = (255.0, 255.0, 255.0);
                        }
                        r += color.0;
                        g += color.1;
                        bl += color.2;
                        al += 255.0;
                    }
                }
                let n = (SS * SS) as f64;
                let idx = ((py * size + px) * 4) as usize;
                out[idx] = (r / n) as u8;
                out[idx + 1] = (g / n) as u8;
                out[idx + 2] = (bl / n) as u8;
                out[idx + 3] = (al / n) as u8;
            }
        }
        out
    }

    fn dist(x: f64, y: f64, cx: f64, cy: f64) -> f64 {
        ((x - cx).powi(2) + (y - cy).powi(2)).sqrt()
    }

    /// 圆角矩形的有符号距离（<= 0 在内部）。
    fn sd_round_rect(x: f64, y: f64, cx: f64, cy: f64, half: f64, corner: f64) -> f64 {
        let dx = (x - cx).abs() - (half - corner);
        let dy = (y - cy).abs() - (half - corner);
        let outside = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt();
        outside + dx.max(dy).min(0.0) - corner
    }

    fn open_browser(port: u16) {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::Shell::ShellExecuteW;

        let url: Vec<u16> = std::ffi::OsStr::new(&format!("http://127.0.0.1:{port}"))
            .encode_wide()
            .chain(Some(0))
            .collect();
        let operation: Vec<u16> = "open\0".encode_utf16().collect();
        // ShellExecuteW 直接交给系统默认浏览器，不经过 cmd /c start；
        // 少一次进程中转，也避免无控制台环境下 start 偶发不生效。
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                operation.as_ptr(),
                url.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1, // SW_SHOWNORMAL
            )
        };
        if result as isize <= 32 {
            tracing::warn!("打开界面失败: ShellExecuteW 返回 {}", result as isize);
        }
    }

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct Msg {
        hwnd: isize,
        message: u32,
        wparam: usize,
        lparam: isize,
        time: u32,
        pt: Point,
        private: usize,
    }

    const PM_REMOVE: u32 = 1;

    extern "system" {
        fn PeekMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32, flags: u32) -> i32;
        fn TranslateMessage(msg: *const Msg) -> i32;
        fn DispatchMessageW(msg: *const Msg) -> isize;
    }

    /// 非阻塞泵：把当前排队中的窗口消息全部分发（tray-icon / muda 靠它们）。
    unsafe fn pump_messages_nonblocking() {
        let mut msg: Msg = std::mem::zeroed();
        while PeekMessageW(&mut msg, 0, 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(windows)]
pub use imp::spawn;

/// 非 Windows：没有原生事件循环可用，托盘暂缺，程序以纯服务形态运行。
#[cfg(not(windows))]
pub fn spawn(_port: u16, _quit: tokio_util::sync::CancellationToken) {}

#[cfg(test)]
mod tests {
    use super::{tray_action_for, TrayAction, TrayButton, TrayClick};

    #[test]
    fn left_double_click_opens_browser() {
        // 双击托盘图标：直接用默认浏览器打开当前界面，不做「是否已有页面」判断。
        assert_eq!(
            tray_action_for(TrayButton::Left, TrayClick::DoubleClickUp),
            TrayAction::OpenBrowser
        );
    }

    #[test]
    fn single_click_opens_nothing() {
        assert_eq!(
            tray_action_for(TrayButton::Left, TrayClick::Up),
            TrayAction::Ignore,
            "左键单击不得开页"
        );
    }

    #[test]
    fn right_and_other_buttons_never_activate() {
        for button in [TrayButton::Right, TrayButton::Middle, TrayButton::Unknown] {
            assert_eq!(
                tray_action_for(button, TrayClick::DoubleClickUp),
                TrayAction::Ignore
            );
            assert_eq!(tray_action_for(button, TrayClick::Up), TrayAction::Ignore);
        }
    }
}
