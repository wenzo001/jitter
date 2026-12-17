//! 主机环境探测：AC 电源状态、本机 IPv4 地址、网络连接状态与「防止系统休眠」。
//!
//! 电源与网卡信息只用于「执行条件」：某些打卡 / 内网 curl 必须在插电、
//! 连着网（WiFi 或网线）、且连在公司网段时才执行。防休眠是全局设置：
//! 只有接通电源时才阻止系统空闲休眠，电池供电时仍然交给系统省电。

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostEnvironment {
    /// `None` 表示无法判断（例如系统不提供电源信息）。
    pub on_ac_power: Option<bool>,
    pub local_ips: Vec<String>,
    /// 当前已连接的网络接口（WiFi / 有线）。
    pub networks: Vec<NetworkConnection>,
}

pub fn current_environment() -> HostEnvironment {
    HostEnvironment {
        on_ac_power: on_ac_power(),
        local_ips: local_ipv4_addresses(),
        networks: network_connections(),
    }
}

/// 是否接通电源。`None` = 无法判断。
pub fn on_ac_power() -> Option<bool> {
    platform::on_ac_power()
}

/// 本机全部非回环 IPv4 地址（已去重）。
pub fn local_ipv4_addresses() -> Vec<String> {
    platform::local_ipv4_addresses()
}

// ---------------------------------------------------------------------------
// 网络连接（WiFi / 网线）
// ---------------------------------------------------------------------------

/// 网络接口类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkKind {
    /// 无线（WiFi）。
    Wifi,
    /// 有线（网线）。
    Ethernet,
    /// 其它（认不出具体类型的网卡）。
    Other,
}

impl NetworkKind {
    pub fn label(self) -> &'static str {
        match self {
            NetworkKind::Wifi => "WiFi",
            NetworkKind::Ethernet => "以太网",
            NetworkKind::Other => "网络",
        }
    }

    /// 稳定的英文标识（前端 / JSON 用）。
    pub fn as_str(self) -> &'static str {
        match self {
            NetworkKind::Wifi => "wifi",
            NetworkKind::Ethernet => "ethernet",
            NetworkKind::Other => "other",
        }
    }
}

/// 一个已连接的网络接口。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkConnection {
    /// 接口名（Windows 是适配器名称，如「WLAN」「以太网」）。
    pub name: String,
    pub kind: NetworkKind,
}

/// 当前**已连接**的网络接口（WiFi 或有线）。
///
/// 只统计「已启用 + 拿到了地址 + 不是虚拟网卡 / 回环」的接口：
/// 拔掉网线、关掉 WiFi 之后这里就会变空。
pub fn network_connections() -> Vec<NetworkConnection> {
    platform::network_connections()
}

// ---------------------------------------------------------------------------
// 防止系统休眠（状态机：Desired / Active / Degraded / Unsupported）
// ---------------------------------------------------------------------------
//
// 「设置」保存的只是期望（desired）；真实是否生效（active / state）由一个
// 常驻监听线程维护：Windows 上 `SetThreadExecutionState` 的 enable / disable
// 必须发生在同一个线程（断言属于线程），因此所有底层调用都收敛进监听线程。
// 监听线程启动失败会复位状态、允许下一次重试，并如实报告 Degraded。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Mutex, MutexGuard};

/// 防休眠状态机的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SleepState {
    /// 期望已保存，但当前没有真正抑制休眠（未开启、电池供电或等待轮询）。
    Desired,
    /// 真实生效：系统当前被阻止空闲休眠。
    Active,
    /// 期望开启但底层调用失败 / 监听线程启动失败；稍后自动重试。
    Degraded,
    /// 当前平台没有防休眠机制。
    Unsupported,
}

impl SleepState {
    /// 稳定的英文标识（API / JSON 用）。
    pub fn as_str(self) -> &'static str {
        match self {
            SleepState::Desired => "desired",
            SleepState::Active => "active",
            SleepState::Degraded => "degraded",
            SleepState::Unsupported => "unsupported",
        }
    }
}

/// 防休眠读数：`desired` 是用户期望，`active` 是**真实**生效状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreventSleepStatus {
    pub desired: bool,
    /// 当前是否真的在抑制休眠；期望开启但失败 / 电池供电时为 false。
    pub active: bool,
    pub state: SleepState,
    /// 最近一次评估时的电源状态；`None` = 未知（按已接通处理）。
    pub on_ac_power: Option<bool>,
    /// Degraded 时的原因。
    pub reason: Option<String>,
}

/// 底层防休眠驱动：真实实现调 OS API，测试可注入失败路径。
pub trait KeepAwakeDriver: Send {
    fn supported(&self) -> bool;
    /// 声明 / 撤销「保持唤醒」。返回 Err 表示底层调用失败。
    fn apply(&mut self, keep: bool) -> Result<(), String>;
}

impl<D: KeepAwakeDriver + ?Sized> KeepAwakeDriver for &mut D {
    fn supported(&self) -> bool {
        (**self).supported()
    }

    fn apply(&mut self, keep: bool) -> Result<(), String> {
        (**self).apply(keep)
    }
}

/// 使用当前平台真实机制的驱动。
pub struct PlatformDriver;

impl KeepAwakeDriver for PlatformDriver {
    fn supported(&self) -> bool {
        platform::SLEEP_SUPPORTED
    }

    fn apply(&mut self, keep: bool) -> Result<(), String> {
        platform::apply_keep_awake(keep)
    }
}

/// 纯状态机：给定期望与电源状态，决定并执行底层断言。
/// 不碰线程与全局，便于注入假驱动做回归。
#[derive(Debug)]
pub struct GuardCore<D: KeepAwakeDriver> {
    driver: D,
    desired: bool,
    /// 驱动当前是否处于「已断言」状态。
    asserted: bool,
    degraded: bool,
    reason: Option<String>,
    last_on_ac: Option<bool>,
}

impl<D: KeepAwakeDriver> GuardCore<D> {
    pub fn new(driver: D) -> Self {
        Self {
            driver,
            desired: false,
            asserted: false,
            degraded: false,
            reason: None,
            last_on_ac: None,
        }
    }

    /// 只读访问驱动（测试用）。
    pub fn driver(&self) -> &D {
        &self.driver
    }

    pub fn set_desired(&mut self, enabled: bool) {
        self.desired = enabled;
    }

    /// 按期望与电源状态评估并执行一次底层调用。
    /// 电源状态未知时按「已接通」处理：宁可多保持唤醒，也不漏掉定时任务。
    pub fn evaluate(&mut self, on_ac: Option<bool>) {
        self.last_on_ac = on_ac;
        if !self.driver.supported() {
            self.asserted = false;
            self.degraded = false;
            self.reason = None;
            return;
        }
        let want = self.desired && on_ac != Some(false);
        if want {
            match self.driver.apply(true) {
                Ok(()) => {
                    self.asserted = true;
                    self.degraded = false;
                    self.reason = None;
                }
                Err(message) => {
                    self.asserted = false;
                    self.degraded = true;
                    self.reason = Some(message);
                }
            }
        } else if self.asserted || self.degraded {
            match self.driver.apply(false) {
                Ok(()) => {
                    self.asserted = false;
                    self.degraded = false;
                    self.reason = None;
                }
                Err(message) => {
                    // 撤销失败：断言可能仍然生效，active 保持如实为 true。
                    self.degraded = true;
                    self.reason = Some(message);
                }
            }
        }
    }

    pub fn status(&self) -> PreventSleepStatus {
        let state = if !self.driver.supported() {
            SleepState::Unsupported
        } else if self.degraded {
            SleepState::Degraded
        } else if self.desired && self.asserted {
            SleepState::Active
        } else {
            SleepState::Desired
        };
        PreventSleepStatus {
            desired: self.desired,
            active: self.asserted,
            state,
            on_ac_power: self.last_on_ac,
            reason: self.reason.clone(),
        }
    }
}

const PREVENT_SLEEP_POLL: std::time::Duration = std::time::Duration::from_secs(30);
const PREVENT_SLEEP_ACK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

enum OwnerMsg {
    /// 立刻重新评估并回报（ack 关闭即完成）。
    Refresh(mpsc::Sender<()>),
    /// 在同一线程撤销断言后退出监听线程，退出完成时回报。
    Stop(mpsc::Sender<()>),
}

struct SleepOwner {
    tx: mpsc::Sender<OwnerMsg>,
    #[allow(dead_code)]
    join: std::thread::JoinHandle<()>,
}

static DESIRED: AtomicBool = AtomicBool::new(false);
static OWNER: Mutex<Option<SleepOwner>> = Mutex::new(None);
/// 监听线程代数：每次新启动尝试递增，旧线程退出时不再覆盖新状态。
static OWNER_GEN: AtomicUsize = AtomicUsize::new(0);
/// 存活的监听线程数量。
static OWNER_THREADS: AtomicUsize = AtomicUsize::new(0);
/// 测试钩子：置位后下一次监听线程启动失败一次。
static FAIL_NEXT_SPAWN: AtomicBool = AtomicBool::new(false);
static STATUS: Mutex<PreventSleepStatus> = Mutex::new(PreventSleepStatus {
    desired: false,
    active: false,
    state: SleepState::Desired,
    on_ac_power: None,
    reason: None,
});

fn lock<T>(slot: &Mutex<T>) -> MutexGuard<'_, T> {
    slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 打开 / 关闭「接通电源时防止系统休眠」（保存的是期望 desired）。
///
/// 开启时确保监听线程存在（线程启动失败会记录 Degraded 并复位，允许重试）；
/// 所有 enable / disable 都在监听线程内执行，保持 Windows 断言同线程语义；
/// 关闭时监听线程撤销断言后退出，线程不累积。
pub fn set_prevent_sleep(enabled: bool) {
    DESIRED.store(enabled, Ordering::SeqCst);
    let (ack_tx, ack_rx) = mpsc::channel();
    let mut should_wait = false;
    {
        let mut slot = lock(&OWNER);
        let mut pending_ack = Some(ack_tx);
        let mut owner_dead = false;
        if slot.is_some() {
            let owner = slot.as_ref().expect("checked above");
            let ack = pending_ack.take().expect("ack consumed once");
            let message = if enabled {
                OwnerMsg::Refresh(ack)
            } else {
                OwnerMsg::Stop(ack)
            };
            match owner.tx.send(message) {
                Ok(()) => {
                    should_wait = true;
                    if !enabled {
                        // 线程撤销断言后自行退出；先摘除句柄，允许后续重建。
                        owner_dead = true;
                    }
                }
                Err(send_error) => {
                    // 监听线程已退出：复位并允许重建重试。
                    let message = send_error.0;
                    pending_ack = Some(match message {
                        OwnerMsg::Refresh(ack) | OwnerMsg::Stop(ack) => ack,
                    });
                    owner_dead = true;
                }
            }
        }
        if owner_dead {
            *slot = None;
        }
        if slot.is_none() {
            match pending_ack {
                Some(ack) if enabled => {
                    start_owner(&mut slot, ack);
                    should_wait = true;
                }
                Some(ack) => {
                    drop(ack);
                    // 没有监听线程在跑：不存在本模块持有的断言。
                    publish_disabled();
                }
                None => {}
            }
        }
    }
    if should_wait {
        // 监听线程先应用（或先撤销退出）再回报；超时按现状读数返回，稍后自动纠正。
        let _ = ack_rx.recv_timeout(PREVENT_SLEEP_ACK_TIMEOUT);
    }
}

fn start_owner(slot: &mut MutexGuard<'_, Option<SleepOwner>>, initial_ack: mpsc::Sender<()>) {
    // 每次启动尝试占用一个代数：即便本次失败，也让任何残留旧线程的收尾发布失效。
    let my_gen = OWNER_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    if FAIL_NEXT_SPAWN.swap(false, Ordering::SeqCst) {
        drop(initial_ack);
        record_degraded("防休眠监听线程启动失败（已复位，可重试）".to_string());
        return;
    }
    let (tx, rx) = mpsc::channel();
    match std::thread::Builder::new()
        .name("jitter-keep-awake".to_string())
        .spawn(move || owner_loop(my_gen, rx, initial_ack))
    {
        Ok(join) => {
            **slot = Some(SleepOwner { tx, join });
        }
        Err(error) => {
            // 启动失败：不留下任何标记，下一次 set_prevent_sleep 会再次尝试。
            record_degraded(format!("防休眠监听线程启动失败：{error}"));
        }
    }
}

fn owner_loop(my_gen: usize, rx: mpsc::Receiver<OwnerMsg>, initial_ack: mpsc::Sender<()>) {
    OWNER_THREADS.fetch_add(1, Ordering::SeqCst);
    let mut core = GuardCore::new(PlatformDriver);
    let mut acks = vec![initial_ack];
    let mut stop_ack: Option<mpsc::Sender<()>> = None;
    loop {
        core.set_desired(DESIRED.load(Ordering::SeqCst));
        core.evaluate(on_ac_power());
        if OWNER_GEN.load(Ordering::SeqCst) == my_gen {
            *lock(&STATUS) = core.status();
        }
        for ack in acks.drain(..) {
            let _ = ack.send(());
        }
        match rx.recv_timeout(PREVENT_SLEEP_POLL) {
            Ok(OwnerMsg::Refresh(ack)) => acks.push(ack),
            Ok(OwnerMsg::Stop(ack)) => {
                stop_ack = Some(ack);
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    // 线程退出前在同一线程撤销断言（Windows 断言属于线程；Unix 会终止子进程）。
    core.set_desired(false);
    core.evaluate(on_ac_power());
    OWNER_THREADS.fetch_sub(1, Ordering::SeqCst);
    if OWNER_GEN.load(Ordering::SeqCst) == my_gen {
        *lock(&STATUS) = core.status();
    }
    if let Some(ack) = stop_ack.take() {
        let _ = ack.send(());
    }
    for ack in acks.drain(..) {
        let _ = ack.send(());
    }
}

fn record_degraded(message: String) {
    let mut status = lock(&STATUS);
    status.desired = DESIRED.load(Ordering::SeqCst);
    status.active = false;
    status.state = SleepState::Degraded;
    status.on_ac_power = on_ac_power();
    status.reason = Some(message);
}

fn publish_disabled() {
    let state = if PlatformDriver.supported() {
        SleepState::Desired
    } else {
        SleepState::Unsupported
    };
    *lock(&STATUS) = PreventSleepStatus {
        desired: false,
        active: false,
        state,
        on_ac_power: on_ac_power(),
        reason: None,
    };
}

/// 防休眠真实读数（desired 之外必须回报 active / state / reason）。
pub fn prevent_sleep_status() -> PreventSleepStatus {
    lock(&STATUS).clone()
}

/// 存活的监听线程数量（常驻至多一个；测试与诊断用）。
#[doc(hidden)]
pub fn prevent_sleep_owner_threads() -> usize {
    OWNER_THREADS.load(Ordering::SeqCst)
}

/// 测试钩子：让下一次监听线程启动失败一次，验证「失败复位可重试」。
#[doc(hidden)]
pub fn __test_fail_next_owner_spawn(fail: bool) {
    FAIL_NEXT_SPAWN.store(fail, Ordering::SeqCst);
}

/// 当前 inhibitor 子进程 pid（仅 Unix；测试与诊断用）。
#[cfg(unix)]
#[doc(hidden)]
pub fn prevent_sleep_inhibitor_pid() -> Option<u32> {
    platform::inhibitor_pid()
}

fn is_useful_ipv4(ip: &str) -> bool {
    ip != "0.0.0.0" && !ip.starts_with("127.") && !ip.starts_with("169.254.")
}

/// 虚拟网卡 / 隧道 / 回环：它们「有地址」不代表真的连着网，一律不算。
fn is_virtual_adapter(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    const VIRTUAL_HINTS: [&str; 17] = [
        "virtual",
        "vmware",
        "virtualbox",
        "hyper-v",
        "vethernet",
        "loopback",
        "tunnel",
        "tap-",
        "wsl",
        "docker",
        "veth",
        "cni",
        "bluetooth",
        "vpn",
        "tailscale",
        "virbr",
        "bridge",
    ];
    const VIRTUAL_PREFIXES: [&str; 5] = ["br-", "wg", "tun", "ppp", "tap"];
    VIRTUAL_HINTS.iter().any(|hint| lower.contains(hint))
        || VIRTUAL_PREFIXES
            .iter()
            .any(|prefix| lower.starts_with(prefix))
}

// ---------------------------------------------------------------------------
// Windows
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod platform {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_UNSPEC, SOCKADDR_IN};
    use windows_sys::Win32::System::Power::{
        GetSystemPowerStatus, SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
        SYSTEM_POWER_STATUS,
    };

    const ERROR_BUFFER_OVERFLOW: u32 = 111;
    /// IANA 的接口类型：6 = 以太网，71 = IEEE 802.11（WiFi）。
    const IF_TYPE_ETHERNET: u32 = 6;
    const IF_TYPE_IEEE80211: u32 = 71;

    pub const SLEEP_SUPPORTED: bool = true;

    pub fn on_ac_power() -> Option<bool> {
        let mut status: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
        let ok = unsafe { GetSystemPowerStatus(&mut status) };
        if ok == 0 {
            return None;
        }
        match status.ACLineStatus {
            0 => Some(false),
            1 => Some(true),
            // 255 = 未知。
            _ => None,
        }
    }

    pub fn local_ipv4_addresses() -> Vec<String> {
        let mut ips: Vec<String> = Vec::new();
        let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
        let mut size: u32 = 15_000;
        for _ in 0..3 {
            let mut buffer: Vec<u8> = vec![0; size as usize];
            let result = unsafe {
                GetAdaptersAddresses(
                    AF_INET as u32,
                    flags,
                    std::ptr::null(),
                    buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH,
                    &mut size,
                )
            };
            if result == 0 {
                collect(&buffer, &mut ips);
                break;
            }
            if result != ERROR_BUFFER_OVERFLOW {
                break;
            }
        }
        ips
    }

    fn collect(buffer: &[u8], ips: &mut Vec<String>) {
        let mut adapter = buffer.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !adapter.is_null() {
            let current = unsafe { &*adapter };
            let mut unicast = current.FirstUnicastAddress;
            while !unicast.is_null() {
                let node = unsafe { &*unicast };
                let socket = node.Address;
                if !socket.lpSockaddr.is_null()
                    && socket.iSockaddrLength >= std::mem::size_of::<SOCKADDR_IN>() as i32
                {
                    let address = unsafe { &*(socket.lpSockaddr as *const SOCKADDR_IN) };
                    if address.sin_family == AF_INET {
                        let bytes = unsafe { address.sin_addr.S_un.S_un_b };
                        let ip = format!(
                            "{}.{}.{}.{}",
                            bytes.s_b1, bytes.s_b2, bytes.s_b3, bytes.s_b4
                        );
                        if super::is_useful_ipv4(&ip) && !ips.contains(&ip) {
                            ips.push(ip);
                        }
                    }
                }
                unicast = node.Next;
            }
            adapter = current.Next;
        }
    }

    /// 声明 / 撤销「保持唤醒」。`SetThreadExecutionState` 的断言属于线程：
    /// enable 与 disable 必须在同一线程调用才能正确撤销，因此该函数只允许
    /// 由防休眠监听线程调用（见 `owner_loop`）。返回 0 视为失败。
    pub fn apply_keep_awake(keep: bool) -> Result<(), String> {
        let flags = if keep {
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED
        } else {
            ES_CONTINUOUS
        };
        let result = unsafe { SetThreadExecutionState(flags) };
        if result == 0 {
            let code = unsafe { GetLastError() };
            return Err(format!(
                "SetThreadExecutionState 调用失败（Win32 错误 {code}）"
            ));
        }
        Ok(())
    }

    /// 已连接的有线 / 无线网卡。
    ///
    /// 判据：适配器处于 Up、接口类型是以太网或 WiFi、并且拿到了可用的 IPv4。
    /// 虚拟网卡（VMware / Hyper-V / WSL…）按名字排除，否则它们会让条件永远成立。
    pub fn network_connections() -> Vec<super::NetworkConnection> {
        let mut out: Vec<super::NetworkConnection> = Vec::new();
        let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
        let mut size: u32 = 15_000;
        for _ in 0..3 {
            let mut buffer: Vec<u8> = vec![0; size as usize];
            let result = unsafe {
                GetAdaptersAddresses(
                    AF_UNSPEC as u32,
                    flags,
                    std::ptr::null(),
                    buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH,
                    &mut size,
                )
            };
            if result == 0 {
                collect_connections(&buffer, &mut out);
                break;
            }
            if result != ERROR_BUFFER_OVERFLOW {
                break;
            }
        }
        out
    }

    fn collect_connections(buffer: &[u8], out: &mut Vec<super::NetworkConnection>) {
        use super::NetworkKind;

        let mut adapter = buffer.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !adapter.is_null() {
            let current = unsafe { &*adapter };
            let if_type = current.IfType;
            let name = wide_string(current.FriendlyName);
            let up = current.OperStatus == IfOperStatusUp;
            let physical = if_type == IF_TYPE_ETHERNET || if_type == IF_TYPE_IEEE80211;
            if up && physical && has_usable_ipv4(current) && !super::is_virtual_adapter(&name) {
                let kind = if if_type == IF_TYPE_IEEE80211 {
                    NetworkKind::Wifi
                } else {
                    NetworkKind::Ethernet
                };
                let label = if name.is_empty() {
                    kind.label().to_string()
                } else {
                    name
                };
                out.push(super::NetworkConnection { name: label, kind });
            }
            adapter = current.Next;
        }
    }

    /// 适配器是否拿到了可用的 IPv4。
    fn has_usable_ipv4(adapter: &IP_ADAPTER_ADDRESSES_LH) -> bool {
        let mut unicast = adapter.FirstUnicastAddress;
        while !unicast.is_null() {
            let node = unsafe { &*unicast };
            let socket = node.Address;
            if !socket.lpSockaddr.is_null()
                && socket.iSockaddrLength >= std::mem::size_of::<SOCKADDR_IN>() as i32
            {
                let address = unsafe { &*(socket.lpSockaddr as *const SOCKADDR_IN) };
                if address.sin_family == AF_INET {
                    let bytes = unsafe { address.sin_addr.S_un.S_un_b };
                    let ip = format!(
                        "{}.{}.{}.{}",
                        bytes.s_b1, bytes.s_b2, bytes.s_b3, bytes.s_b4
                    );
                    if super::is_useful_ipv4(&ip) {
                        return true;
                    }
                }
            }
            unicast = node.Next;
        }
        false
    }

    /// PWSTR → String（读到第一个 NUL 为止）。
    fn wide_string(value: windows_sys::core::PWSTR) -> String {
        if value.is_null() {
            return String::new();
        }
        let mut len = 0usize;
        unsafe {
            while *value.add(len) != 0 {
                len += 1;
                if len > 512 {
                    break;
                }
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(value, len))
        }
    }
}

// ---------------------------------------------------------------------------
// macOS / Linux
// ---------------------------------------------------------------------------

#[cfg(unix)]
mod platform {
    use std::process::{Child, ChildStdin, Command, Stdio};
    use std::sync::Mutex;

    pub const SLEEP_SUPPORTED: bool = true;

    /// 一个 inhibitor 子进程。持有管道写入端：本进程退出（含被强杀）后
    /// 子进程的 `read` 收到 EOF 自行退出，抑制随之释放（父退出清理）。
    /// 正常关闭 / 状态撤销时由 `Drop` 主动终止并回收。
    struct Inhibitor {
        child: Child,
        _parent_hold: ChildStdin,
    }

    impl Drop for Inhibitor {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    static INHIBITOR: Mutex<Option<Inhibitor>> = Mutex::new(None);

    pub fn inhibitor_pid() -> Option<u32> {
        INHIBITOR
            .lock()
            .ok()?
            .as_ref()
            .map(|inhibitor| inhibitor.child.id())
    }

    pub fn apply_keep_awake(keep: bool) -> Result<(), String> {
        let mut slot = INHIBITOR
            .lock()
            .map_err(|_| "防休眠状态锁被破坏".to_string())?;
        if keep {
            if let Some(inhibitor) = slot.as_mut() {
                match inhibitor.child.try_wait() {
                    // 仍在运行：不重复拉起（重复调用不累积子进程）。
                    Ok(None) => return Ok(()),
                    // 已意外退出：回收后重拉。
                    _ => *slot = None,
                }
            }
            *slot = Some(spawn_inhibitor()?);
            Ok(())
        } else {
            // Drop 会终止并回收子进程。
            *slot = None;
            Ok(())
        }
    }

    #[cfg(target_os = "macos")]
    pub fn on_ac_power() -> Option<bool> {
        let output = Command::new("pmset").args(["-g", "batt"]).output().ok()?;
        let text = String::from_utf8_lossy(&output.stdout);
        if text.contains("AC Power") {
            Some(true)
        } else if text.contains("Battery Power") {
            Some(false)
        } else {
            None
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn on_ac_power() -> Option<bool> {
        // Linux：/sys/class/power_supply/*/online。没有任何可读文件时
        // （台式机 / 容器）视为一直接通电源。
        let entries = std::fs::read_dir("/sys/class/power_supply").ok()?;
        let mut saw_online = false;
        let mut saw_offline = false;
        for entry in entries.flatten() {
            if let Ok(text) = std::fs::read_to_string(entry.path().join("online")) {
                match text.trim() {
                    "1" => saw_online = true,
                    "0" => saw_offline = true,
                    _ => {}
                }
            }
        }
        if saw_online {
            Some(true)
        } else if saw_offline {
            Some(false)
        } else {
            Some(true)
        }
    }

    pub fn local_ipv4_addresses() -> Vec<String> {
        let mut ips: Vec<String> = Vec::new();
        unsafe {
            let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
            if libc::getifaddrs(&mut head) != 0 {
                return ips;
            }
            let mut cursor = head;
            while !cursor.is_null() {
                let entry = &*cursor;
                if !entry.ifa_addr.is_null() && (*entry.ifa_addr).sa_family as i32 == libc::AF_INET
                {
                    let address = &*(entry.ifa_addr as *const libc::sockaddr_in);
                    let ip =
                        std::net::Ipv4Addr::from(u32::from_be(address.sin_addr.s_addr)).to_string();
                    if super::is_useful_ipv4(&ip) && !ips.contains(&ip) {
                        ips.push(ip);
                    }
                }
                cursor = entry.ifa_next;
            }
            libc::freeifaddrs(head);
        }
        ips
    }

    /// 已连接的有线 / 无线网卡。
    ///
    /// 判据：接口拿到了可用的 IPv4、不是回环 / 虚拟网卡、且不是隧道。
    /// Linux 上用 `/sys/class/net/<name>` 判断接口类型与是否 up；
    /// macOS 上有线与无线都叫 `en*`，只能判断「有没有连上」。
    pub fn network_connections() -> Vec<super::NetworkConnection> {
        use super::NetworkKind;

        let mut out: Vec<super::NetworkConnection> = Vec::new();
        let mut names: Vec<String> = Vec::new();
        unsafe {
            let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
            if libc::getifaddrs(&mut head) != 0 {
                return out;
            }
            let mut cursor = head;
            while !cursor.is_null() {
                let entry = &*cursor;
                if !entry.ifa_addr.is_null() && (*entry.ifa_addr).sa_family as i32 == libc::AF_INET
                {
                    let address = &*(entry.ifa_addr as *const libc::sockaddr_in);
                    let ip =
                        std::net::Ipv4Addr::from(u32::from_be(address.sin_addr.s_addr)).to_string();
                    if super::is_useful_ipv4(&ip) {
                        let name = c_string(entry.ifa_name);
                        if !names.contains(&name) {
                            names.push(name);
                        }
                    }
                }
                cursor = entry.ifa_next;
            }
            libc::freeifaddrs(head);
        }

        for name in names {
            if super::is_virtual_adapter(&name) || !interface_is_usable(&name) {
                continue;
            }
            #[cfg(target_os = "macos")]
            {
                // macOS 上有线和无线都是 en*，系统接口不暴露介质类型。
                if !name.starts_with("en") {
                    continue;
                }
                out.push(super::NetworkConnection {
                    name,
                    kind: NetworkKind::Other,
                });
            }
            #[cfg(not(target_os = "macos"))]
            {
                let kind =
                    if std::path::Path::new(&format!("/sys/class/net/{name}/wireless")).exists() {
                        NetworkKind::Wifi
                    } else if interface_is_ethernet(&name) {
                        NetworkKind::Ethernet
                    } else {
                        NetworkKind::Other
                    };
                out.push(super::NetworkConnection { name, kind });
            }
        }
        out
    }

    /// Linux：接口是否处于可用状态（operstate 不是 down）。
    fn interface_is_usable(name: &str) -> bool {
        #[cfg(target_os = "macos")]
        {
            let _ = name;
            true
        }
        #[cfg(not(target_os = "macos"))]
        {
            match std::fs::read_to_string(format!("/sys/class/net/{name}/operstate")) {
                Ok(text) => text.trim() != "down",
                // 读不到（例如容器里没有 /sys/class/net）就当它可用。
                Err(_) => true,
            }
        }
    }

    /// Linux：`/sys/class/net/<name>/type` 为 1 表示以太网。
    fn interface_is_ethernet(name: &str) -> bool {
        #[cfg(target_os = "macos")]
        {
            let _ = name;
            false
        }
        #[cfg(not(target_os = "macos"))]
        {
            std::fs::read_to_string(format!("/sys/class/net/{name}/type"))
                .map(|text| text.trim() == "1")
                .unwrap_or(false)
        }
    }

    /// C 字符串 → String。
    fn c_string(value: *const libc::c_char) -> String {
        if value.is_null() {
            return String::new();
        }
        unsafe { std::ffi::CStr::from_ptr(value) }
            .to_string_lossy()
            .to_string()
    }

    /// 子命令阻塞读取继承自父进程的 stdin 管道：父进程一旦退出（包括被强杀），
    /// 写入端关闭 → `read` 收到 EOF → 子命令退出 → 抑制自动释放。
    const PARENT_MONITOR_CMD: &str = "read _";

    #[cfg(target_os = "macos")]
    fn spawn_inhibitor() -> Result<Inhibitor, String> {
        // -s：只在接通电源时阻止系统休眠；-i：阻止空闲休眠。
        // 附带的命令退出即释放抑制，因此用它监听父进程。
        inhibitor_command(Command::new("caffeinate").args([
            "-i",
            "-s",
            "sh",
            "-c",
            PARENT_MONITOR_CMD,
        ]))
    }

    #[cfg(not(target_os = "macos"))]
    fn spawn_inhibitor() -> Result<Inhibitor, String> {
        // 有 systemd 的发行版可用；找不到命令时返回 Err，由状态机报 Degraded。
        inhibitor_command(Command::new("systemd-inhibit").args([
            "--what=sleep:idle",
            "--who=Jitter",
            "--why=接通电源时保持唤醒以执行定时任务",
            "--mode=block",
            "sh",
            "-c",
            PARENT_MONITOR_CMD,
        ]))
    }

    fn inhibitor_command(command: &mut Command) -> Result<Inhibitor, String> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("启动防休眠进程失败：{error}"))?;
        let parent_hold = child
            .stdin
            .take()
            .ok_or_else(|| "无法持有防休眠进程管道".to_string())?;
        Ok(Inhibitor {
            child,
            _parent_hold: parent_hold,
        })
    }
}

// ---------------------------------------------------------------------------
// 其它平台（保持可编译）
// ---------------------------------------------------------------------------

#[cfg(not(any(windows, unix)))]
mod platform {
    pub const SLEEP_SUPPORTED: bool = false;

    pub fn on_ac_power() -> Option<bool> {
        None
    }

    pub fn local_ipv4_addresses() -> Vec<String> {
        Vec::new()
    }

    pub fn network_connections() -> Vec<super::NetworkConnection> {
        Vec::new()
    }

    pub fn apply_keep_awake(_keep: bool) -> Result<(), String> {
        Err("当前平台没有防休眠机制".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::is_virtual_adapter;

    #[test]
    fn virtual_adapters_are_filtered_but_physical_names_are_not() {
        for name in ["virbr0", "br-1234", "veth9a", "docker0", "wg0", "tun0", "ppp0"] {
            assert!(is_virtual_adapter(name), "{name} 应视为虚拟网卡");
        }
        for name in ["eth0", "en0", "wlan0"] {
            assert!(!is_virtual_adapter(name), "{name} 不应被过滤");
        }
    }
}
