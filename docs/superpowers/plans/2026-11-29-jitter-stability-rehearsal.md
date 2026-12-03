# Jitter 稳定性改造实施计划

> **状态：** 2026-11-30 已发布 v2.1.24；发布流水线五平台全绿，10 个 Release 资产已通过 SHA-256、ZIP 成员与匿名下载核验。Windows 原生托盘鼠标操作、真实 OS 重启/登录、电池供电与 Degraded 真机路径仍未验证。
>
> **目标：** 在不改变现有生产任务语义、生产数据与生产路径的前提下，降低 100 个定时任务同时触发时的资源峰值，关闭托盘、自启、防休眠、runtime、存储与前端状态闭环，并保持查询与写入性能不回归。

## 预演基线

- 仓库：`main`，HEAD `14419f8ce2bb623840cf758eecd846f63fce9811`，工作树干净。
- Rust：`cargo test --workspace`，13 个测试目标全部通过，共 353 项，0 失败。
- 前端：Vitest 23 个文件、163 项全部通过；`vue-tsc --noEmit` 通过；Vite 生产构建通过。
- 构建提示：主 JS 约 1.76 MB，Vite 仅给出 chunk 大小提示，不是失败；本轮不做无关拆包。
- 隔离实例：`scripts/dev-instance.ps1 -Port 3117 -DbPath .tmp/preflight/app.db`，PID 44528。
- 只读冒烟：`/api/health`、`/api/tasks`、`/api/metrics`、`/api/config`、`/api/settings`、`/api/system`、`/api/system/environment`、`/api/database/tables` 与首页均正常；内置浏览器无控制台错误。
- 探针：`jitter probe` 正常；读取前后 `app.db` 与 `app.db-wal` 的 SHA-256 均未变化。
- 收尾：只停止已核对路径的 PID 44528，端口 3117 已关闭；删除该实例留下的 stale runtime 文件。

### 预演发现

1. 当前 shell 的 `cd` 被别名到 fnm 钩子，且 fnm 环境变量缺失。验证命令必须使用 `builtin cd`，并净化 PATH；这不是产品缺陷。
2. Windows PowerShell 5.1 以 ANSI 解析无 BOM 的 UTF-8 `scripts/dev-instance.ps1`，中文标点会触发 ParserError；PowerShell 7 正常。该脚本应补 UTF-8 BOM，并加静态字节断言。
3. 开发实例配置目录实际是 `%APPDATA%\Jitter\Jitter-dev`，不是预演记录误写的 `%APPDATA%\Jitter-dev`。生产目录仍为 `%APPDATA%\Jitter`，不需要迁移；修正文档与断言，不改变现有开发目录。
4. 强制终止开发进程后留下 `{"port":3117,"pid":44528}`。这证明 runtime 文件需要身份校验与所有权删除，不能只靠退出钩子。
5. 首次页面加载观察到两次 `/api/tasks`，与已知 `refreshAll()` 无 in-flight gate 一致；前端竞态修复仍按原计划执行。
6. 现有测试没有 100 任务 burst、proxy 隔离、HTTP client 复用、同步 DB 不阻塞 async worker、新存储迁移、托盘双击、标签复用、boot-ID 或防休眠状态机夹具。必须在各阶段先补红测，不能用现有全绿代替新判据。

## 全局约束

- 不重启、不修改、不探测用户安装的 `D:\下载\Compressed\jitter.exe` 与其生产数据。
- 开发只使用 `scripts/dev-instance.ps1` 和 `.tmp/`；禁止用 `JITTER_ALLOW_MULTI_INSTANCE=1` 绕过隔离。
- 生产实例名、生产配置目录、生产数据库路径、生产 mutex 名保持字节兼容。
- 旧任务字段、调度语义、API 返回形状、日志详情内容保持不变。
- 100 个同时到期任务不允许因并发上限被丢弃；等待必须可取消，关闭进程时不悬挂。
- 第一阶段全局并发上限暂定 32，必须由真实负载测试校准；不得用超时或静默丢任务换取绿测。
- SQLite 锁不得跨 `.await`；同步 DB 工作通过 `spawn_blocking` 执行。
- 迁移期 `SCHEMA_VERSION` 保持 1，使用独立迁移账本；旧版必须能打开升级后的库。
- 新表与列只做加法；回填分批提交；任何一步失败都保留旧列可读路径。
- 每个行为先写失败测试并确认红在目标判据上，再实现；测试必须能由对应变异证明不是恒真。
- 用户已授权最终审查通过后创建本地提交并打包，随后明确授权提交发版；已推送 `main` 与 annotated tag `v2.1.24` 并完成 Release。

## 验证环境

每次 Bash 调用先执行：

```bash
export PATH="/c/Users/lhcz-fu/.cargo/bin:/c/Program Files/nodejs:/c/Users/lhcz-fu/AppData/Roaming/npm:/usr/bin:/bin"
```

Rust：

```bash
builtin cd rust
CARGO_TERM_COLOR=never cargo test --workspace
```

前端：

```bash
builtin cd web
pnpm test
pnpm typecheck
pnpm build
```

脚本冒烟使用 PowerShell 7：

```bash
pwsh -NoProfile -File scripts/dev-instance.ps1 -Port 3117 -DbPath 'D:\fwd\code\Jitter\.tmp\preflight\app.db'
```

## 阶段 0：修正预演暴露的工装与文档偏差

**文件：**
- 修改：`scripts/dev-instance.ps1`
- 修改：`rust/crates/jitter-core/src/instance.rs`
- 修改：`rust/crates/jitter-core/tests/system_updater.rs`
- 修改：`HANDOVER.md`、`README.md` 中所有开发配置目录说明

**接口：**
- `config_dir_for("dev")` 的返回值保持不变。
- `scripts/dev-instance.ps1` 可由 Windows PowerShell 5.1 与 PowerShell 7 无解析错误加载。

- [x] 红测：断言脚本前三字节为 UTF-8 BOM；断言开发配置目录等于生产配置目录下的 `Jitter-dev`，而不是其同级目录。
- [x] 运行静态测试，确认两条断言分别因缺 BOM、错误文档/测试形状失败。
- [x] 给脚本加 BOM；修正注释、文档和测试，使它们描述现有真实路径。
- [x] 用 Windows PowerShell 5.1 执行 `-Command "$null = [scriptblock]::Create((Get-Content -Raw scripts/dev-instance.ps1))"` 验证可解析。
- [x] 重跑 Rust 全量测试与前端基线，确认无行为变化。

## 阶段 1：HTTP 代理隔离与 client 复用

**文件：**
- 修改：`rust/crates/jitter-core/src/executor.rs`
- 测试：`rust/crates/jitter-core/tests/proxy_isolation.rs`（独立测试进程，避免代理环境变量污染其它夹具）

**接口：**
- 删除 `clear_env_proxy()` 对进程环境变量的所有写操作。
- `build_client` 接受当前请求的 proxy/TLS/redirect 配置。
- 普通 client 使用 reqwest 环境代理；直连 client 使用 `reqwest::Client::builder().no_proxy()`。
- client 缓存键至少包含 proxy 模式、TLS 校验、redirect 策略；缓存有界，不用无界 map。

- [x] 红测：并发执行“系统代理”和“禁用代理”请求，断言两组都到达各自预期目标，且进程中的代理环境变量保持不变。
- [x] 红测：相同配置连续请求复用 client；不同 proxy/TLS 配置不串用。
- [x] 红测：代理已回响应头但正文断开时，POST 不得直连重发。
- [x] 红测：代理返回 307 后，重定向目标失败或断连时不得重发原始 POST；移除任一守卫都会在目标连接数上变红。
- [x] 补重定向方法/正文语义与最多 10 跳断言，确认 301/302/303 改为 GET，307/308 保留 POST 正文。
- [x] 红测并修复：显式代理仅允许 http/https，拒绝不支持的协议且绝不直连。
- [x] 红测并修复：重定向目标超时后读取共享标记，不得直连重发原始 POST。
- [x] 红测并修复：代理或目标在响应头前复位时，POST 不自动重发；仅连接尚未建立时允许回退。
- [x] 补 100 请求同时到达的 barrier 测试，并分别变异传输重试与直连回退两层保护，确认各自会红。
- [x] 红测：命中 `NO_PROXY` 的直连失败不得被误判为代理失败并重试。
- [x] 补 `ALL_PROXY` 回退、大小写优先级、域名/CIDR/通配符绕过规则测试。
- [x] 用真实自签名 HTTPS 验证 TLS 校验开关隔离，替换原 HTTP 假 TLS 用例。
- [x] 实现普通/直连 client 与有界缓存，保持现有超时、重定向、TLS 行为。
- [x] 红测并修复：调用方已取消时返回 `aborted=true` 与明确中断原因，不发送请求。
- [x] 补无 scheme 环境代理不可达时的直连回退测试，确认当前依赖与产品行为一致。
- [x] 在最终源码上跑 executor/proxy 定向测试、Rust 全量测试、release build 与隔离实例冒烟。
- [x] 用最终源码对应二进制完成真实试跑，核对日志目标地址与状态。

> **资源边界：** client 缓存 32 个、每 host idle 8、idle 30 秒；reqwest/hyper-util 没有公开的进程级 idle 总量硬上限。阶段 4 的 32 个活跃任务上限负责限制并发连接，不把“每 host 上限”冒充成进程级总 idle 上限。
>
> **已登记 Minor 欠账：** 初始 URL 命中 `NO_PROXY` 的幂等请求，重定向到应走环境代理的目标后，若代理连接失败，当前不会回退直连。修复前先补“初始直连 → 307 → 代理不可达 → 幂等 GET 直连成功”的红测；不得放宽 POST/PATCH 的重定向后回退保护。

## 阶段 2：SQLite 异步卸载与清理路径

**文件：**
- 修改：`rust/crates/jitter-core/src/db.rs`
- 调用方：`rust/crates/jitter-app/src/api.rs`、`rust/crates/jitter-app/src/scheduler.rs`
- 测试：`rust/crates/jitter-core/tests/db.rs`

**接口：**
- DB 操作保持现有公开函数；在 async 调用边界使用 `tokio::task::spawn_blocking`。
- `MutexGuard` 不跨 `.await`。
- 请求路径不执行完整 `VACUUM`；保留 WAL checkpoint 与增量 auto-vacuum。
- 手动清理仍返回真实结果并刷新 UI。

- [x] 红测：在 DB 锁被故意占用时，async worker 的独立 tick/heartbeat 仍能推进，证明同步 DB 不占 async worker。
- [x] 红测：API 列表请求等待 DB gate 时 heartbeat 仍推进；更新请求被取消后阻塞闭包继续完成，且准入计数最终释放。
- [x] 红测：断言请求清理路径不调用完整 `VACUUM`，手动清理的数据删除范围不变。
- [x] 将所有 async→DB 调用迁到 blocking 边界；小范围补齐遗漏，不做无关重构。
- [x] 跑 db、api、scheduler 定向测试，再跑 Rust 全量测试。

**阶段 2 实测证据（2026-11-29，最终工作树）：**
- `cargo test --workspace`：403 passed，0 failed；其中 app 45、core lib 39、db 32、guard 28、holiday 5、API 20、scheduler 22。
- `cancelling_blocking_future_keeps_the_database_gate_until_the_closure_exits`：取消外层 future 后，第二个 DB 闭包仍不能越过第一个闭包。
- `cancelling_an_armed_plan_after_its_database_commit_still_installs_the_timer`：SQLite authorizer 证明真实 UPDATE 已启动后取消外层 future，计划仍完成 timer 登记；移除 `install_timer` 的变异准确红。
- `stop_waits_for_a_fire_already_waiting_on_the_database`：停止返回后不得再写入 missed log；修复前准确红。
- `deleting_tasks_releases_completed_reschedule_handles`：32 个已完成收尾句柄修复前残留 32 个，修复后为 0；取消/停止/删除路径均清理对应 background handle。
- `manual_run_distinguishes_missing_tasks_from_busy_tasks`：不存在为 404、忙任务为 409、DB 错误为 500；修复前 DB 错误被误报为 404。
- `cleanup_logs_checkpoints_without_full_vacuum`：作者证人记录到 checkpoint 与 incremental vacuum，完整 `VACUUM` 的 Attach 次数为 0。
- `legacy_auto_vacuum_migration_reclaims_existing_free_pages`：WAL 旧库迁移后主文件小于迁移前一半；迁移失败测试保留旧数据可读。
- `cache_warmup_failure_does_not_prevent_startup`：非核心缓存预热失败不终止启动；async guard 在缓存 miss 等待 DB 时 runtime worker 仍推进。
- 独立复审发现 stop/delete 直接增加 `admission_blocked` 却无释放路径；已改为覆盖整个请求 future 的 `TaskTransitionGuard`。红测覆盖 stop→start、delete 后 `Missing`、请求取消、SQLite 删除失败；修复后 app 53 项全部通过。

## 阶段 3：备份与更新 correctness

**文件：**
- 修改：`rust/crates/jitter-core/src/backup.rs`
- 修改：`rust/crates/jitter-core/src/updater.rs`
- 修改：`rust/crates/jitter-app/src/tray.rs`
- 测试：`rust/crates/jitter-core/tests/backup.rs`、`rust/crates/jitter-core/tests/system_updater.rs`

**接口：**
- 备份目标使用唯一文件名与创建互斥；失败方不得删除成功方文件。
- restore 在替换主库前确认 WAL/SHM 已处理；失败时保留可回滚现场。
- 更新使用唯一 `.new`/`.old` 与 apply mutex；successor 等待 readiness，而不是固定 1500 ms。
- 更新失败必须能报告“未应用/已回滚/已启动待确认”中的真实状态。

- [x] 红测：同一毫秒并发创建两个备份，断言两个目标身份不同且都可用。
- [x] 红测：sidecar 删除失败时 restore 不覆盖主库，并保留失败证据。
- [x] 红测：旧进程未释放实例锁时 successor 有界重试；成功后只应用一次。
- [x] 实现最小修复，保持现有备份格式与 API；更新交接由旧进程持锁、successor 重试，移除会循环等待的 ready-file 方案。
- [x] 跑 backup/updater 定向测试，再跑 Rust 全量测试。

**阶段 3 已取得证据（2026-11-29，更新安装收尾中）：**
- 并发备份旧实现准确红在 `output file already exists`；修复后两个不同目标均存在且通过数据库校验。
- 恢复边车删除旧实现准确红在“边车未清理时不得替换主库”；修复后 replace 调用数为 0、主库字节不变、`.restore-safe-wal` 保留。
- `concurrent_apply_is_serialized_before_file_installation`：旧实现下载并发峰值为 2；apply mutex 后峰值为 1，且同进程只安装一次。
- 启动交接测试：前两次锁占用后第三次成功；普通重复启动不等待；250ms 预算准确尝试 4 次后有界超时。
- `cancelling_update_request_does_not_cancel_a_started_installation`：旧内联 await 在请求 abort 后红在 `RecvError(())`；独立任务后安装仍完成。
- backup 集成 19 passed；updater 8 passed。以上不是最终 workspace 读数。
- 真实 SQLite 写锁红测复现“状态转换写入中取消会拖住准入”；update/delete/stop 的守卫、写入与排期收尾移入独立任务后，该边界测试转绿。
- 同名上传使用唯一 create_new staging 与 hard_link 无覆盖发布；8 线程同名竞争只发布一个完整请求，finalize 返回真实删除错误。
- 更新安装使用 PID + 单调操作 ID 的专属 `.new/.old`；真实文件测试覆盖交换、残留保护、第二 rename 失败回滚及重启失败状态。

## 阶段 4：100 任务 burst 的有界并发

**文件：**
- 修改：`rust/crates/jitter-app/src/scheduler.rs`
- 修改：`rust/crates/jitter-app/src/main.rs` 或 scheduler 状态初始化处
- 测试：`rust/crates/jitter-app/src/scheduler.rs`

**接口：**
- 引入进程级、可取消的 Tokio semaphore，初始 32 permits。
- `begin_task_run` 仍负责单任务 non-overlap；semaphore 只限制跨任务执行数。
- 到期任务先进入等待队列；获得 permit 后才开始 HTTP，不提前标记成功或失败。
- 队列等待被取消时走现有 `ScheduleNextOnDrop`/`RunningGuard` 语义，不悬挂、不错过下一次调度。
- 不引入持久化全局 due 队列，除非真实测试证明现有恢复路径不足。

- [x] 红测：100 个不同任务在同一测试时刻到期，断言 100 个各执行一次、0 丢失、0 重复。
- [x] 红测：本地服务端记录并发峰值，断言峰值不超过配置上限且大于 1。
- [x] 红测：取消一个排队任务不占用 permit，不影响其余任务完成。
- [x] 红测：同一任务上一轮未结束时，下一轮仍不重叠。
- [x] 实现 semaphore 与可取消等待，保持 startup/manual/scheduled 三条入口语义。
- [x] 用真实本地 HTTP 跑 100 任务 burst，记录完成数、峰值并发、P50/P95、DB 完整性与进程存活。
- [x] 跑 Rust 全量测试。

## 阶段 5：托盘、runtime 与标签复用

**文件：**
- 修改：`rust/crates/jitter-app/src/tray.rs`
- 修改：`rust/crates/jitter-app/src/main.rs`
- 修改：`rust/crates/jitter-core/src/instance.rs`
- 修改：`web/src/App.vue` 或独立 runtime bridge 模块
- 测试：`rust/crates/jitter-app/src/main.rs`、`web/tests/`

**接口：**
- Windows tray 显式关闭 `menu_on_left_click`；右键弹菜单。
- 左键双击用手动时间窗口识别；单击不重复开页。
- runtime v2 字段：`schema`、`instance`、`port`、`pid`、`startTime`、`nonce`、`url`、`dbPath`、`lockId`。
- runtime 写入采用同目录临时文件 + rename；删除前校验 nonce/pid/startTime。
- 同 origin 页面通过后端 nonce + `BroadcastChannel` 响应激活；无页面时回退 OS opener。
- 第二实例先验证 runtime 身份与健康，再激活；不得用默认端口猜测。

- [x] 红测：runtime v1 可读；v2 字段完整；错误 nonce 的删除被拒绝；pid/startTime 不匹配时拒绝激活。
- [x] 红测：两个同 origin 页面收到 activation 时只由一个响应；无响应才调用 opener。
- [x] 红测：旧 mutex `Local\JitterSingleInstance` 与当前实例 mutex 都参与 Windows 单实例判断，避免新旧二进制共存。
- [x] 实现托盘事件、runtime v2 和前端 handshake。
- [ ] 在真实 Windows 桌面验证右键、双击、单开、已有标签切换、第二实例激活；标签切换与第二实例激活已通过 Playwright/API 验证，原生托盘鼠标事件因生产与开发图标无法安全区分而未执行。
- [x] 跑 Rust/前端全量测试。

## 阶段 6：自启与 OS boot 启动任务幂等

**文件：**
- 修改：`rust/crates/jitter-core/src/system.rs`
- 修改：`rust/crates/jitter-app/src/scheduler.rs`
- 修改：`rust/crates/jitter-core/src/db.rs`
- 测试：`rust/crates/jitter-core/tests/system_updater.rs`、`rust/crates/jitter-core/tests/db.rs`

**接口：**
- Windows/macOS/Linux 自启入口保留当前 `JITTER_INSTANCE` 与必要环境覆盖。
- `set_autostart(false)` 返回真实删除错误；`is_autostart_enabled` 不只判断文件存在。
- 新表保存 OS boot ID 与已处理 startup task ID；同一 boot 内重复启动应用不重复跑。
- boot ID 不可用时明确降级，不伪造“每 boot 一次”。

- [x] 红测：三平台生成的自启入口包含实例名；dev 与 prod 不互相覆盖。
- [x] 红测：同一 boot 启动两次只处理一次 startup task；新 boot 再处理一次。
- [x] 红测：关闭自启删除失败时返回错误，不显示成功。
- [x] 实现幂等账本与环境保留，旧任务字段不变。
- [x] 跑 Rust 全量测试；同 boot 应用重启已真实验证，真实 OS 重启/登录保留为未验证项。

## 阶段 7：防休眠状态机

**文件：**
- 修改：`rust/crates/jitter-core/src/host.rs`
- 修改：`rust/crates/jitter-app/src/api.rs`
- 修改：`web/src/components/dialogs/SettingsDialog.vue`
- 测试：`rust/crates/jitter-core/tests/`

**接口：**
- 状态：`Desired`、`Active`、`Degraded`、`Unsupported`；设置保存 desired，UI 展示真实 active/degraded。
- Windows 在同一线程完成 enable/disable，并检查 `SetThreadExecutionState` 返回值。
- Unix inhibitor 子进程监控父进程死亡，`Drop` 时终止。
- watcher 启动失败时复位 `WATCHER_STARTED`，允许重试。

- [x] 红测：enable 失败进入 Degraded；disable 后状态回到 Desired=false；重复调用不累积监听。
- [x] 红测：Unix 子进程在父退出后被清理；watcher 线程创建失败可再次尝试。
- [x] 红测：UI 区分“已开启但未生效”和“已生效”，不把 desired 当 active。
- [x] 实现状态机与平台清理，保持现有 AC/电池条件语义。
- [ ] 跑 Rust/前端全量测试；真实 Windows 交流供电 Active→Desired 已验证，电池供电与 Degraded 真机路径未验证。

## 阶段 8：日志内容寻址迁移

**文件：**
- 修改：`rust/crates/jitter-core/src/db.rs`
- 修改：`rust/crates/jitter-app/src/content_migration.rs`
- 修改：`rust/crates/jitter-app/src/main.rs`
- 修改：`rust/crates/jitter-app/src/api.rs`
- 测试：`rust/crates/jitter-core/tests/content_storage.rs`
- 文档：`HANDOVER.md`

**接口：**
- 新表：
  - `request_versions(id, hash, url, method, headers_json, request_body_hash, options_json)`
  - `body_blobs(hash, byte_len, encoding, data)`
- `logs` 加法增加 `request_version_id`、`response_headers_hash`、`response_body_hash`；保留现有 URL/method 摘要列。
- 哈希对象是实际存储的 UTF-8 字节，保证详情 API 字符串逐字一致。
- 写入事务：upsert version/blob + insert log，任何一步失败整体回滚。
- 详情读取优先新结构，迁移未完成时回退旧列；列表仍走 slim summary，不 JOIN 大正文。
- 迁移顺序：建表/列 → 双写 → 分批回填 → 校验计数/哈希 → 读切换 → 观察期 → 后续版本再退役旧列。

- [x] 红测：手写 v1 旧库升级后 `SCHEMA_VERSION` 仍为 1，旧版可打开，旧日志详情不变。
- [x] 红测：相同请求连续执行只新增一个 request_version 和一个 request body blob；不同响应按内容哈希去重。
- [x] 红测：回填中断后重启继续；重复回填不新增重复身份；全部新旧详情逐字相等。
- [x] 红测：迁移计数对账：旧日志数 = 新结构可解析数 + 明确失败数，失败数必须为 0 才允许读切换。
- [x] 红测：1000/10000 条列表与详情查询不比迁移前显著退化；用同机前后读数，不写死一次测量。
- [x] 红测：晚到旧格式日志或失败行存在时不得启用新结构读取。
- [x] 红测：回填失败整行回滚；删除/清理只回收无引用 version/blob，保留共享内容。
- [x] 红测：迁移与恢复换库串行；恢复后重新检查替换库；关停等待已开始步骤。
- [x] 实现加法迁移与双写；本轮不删除旧正文列，不引入 FTS5 或 sqlite-zstd 作为核心抽象。
- [x] 实现分批回填、分批对账、读切换与恢复通知；对账批次间释放数据库锁。
- [x] 内容存储集成测试 9/9、迁移 worker 测试 4/4、jitter-app 测试 120/120 通过。
- [x] 跑 db 定向测试、SQLite `integrity_check`、备份恢复 round-trip，再跑 Rust 全量测试。

## 阶段 8.5：日志正文分块去重与历史压缩

阶段 8 只建立了去重结构，旧正文列仍然逐行保留，物理存储没有下降。本阶段把「重复内容只存一份」
真正做到底，并把历史日志里重复的那份清掉。

**文件：**
- 新增：`rust/crates/jitter-core/src/content.rs`
- 修改：`rust/crates/jitter-core/src/db.rs`
- 修改：`rust/crates/jitter-app/src/content_migration.rs`
- 测试：`rust/crates/jitter-core/tests/content_storage.rs`、`rust/crates/jitter-app/src/content_migration.rs`

**接口：**
- 新表：`content_chunks(hash, byte_len, data, verified_at)`、`blob_chunks(blob_hash, seq, chunk_hash)`、
  `content_blobs(hash, byte_len, encoding, verified_at)`、
  `content_sets(id, request_body_hash, response_headers_hash, response_body_hash)`。
- `logs` 加法增加 `content_set_id`、`compacted`。
- 写入模式 `contentStorageMode`：`legacy` / `dual` / `v2`（`v2` = 只写内容寻址引用）。
- 正文按内容定义分块（gear 哈希，2–16 KiB），小正文（<4 KiB）整体内联。
- 迁移顺序：双写 → 分批回填 → 对账 → 切读 + 切 `v2` → 压缩旧列 → GC → 回收空间。
- 物理回收：WAL 模式下增量回收几乎无效，空闲页占比可观时做全量 `VACUUM`。

- [x] 红测：两份只差一小段的大正文共享绝大多数块（唯一块数 < 块序列数）。
- [x] 红测：压缩后旧正文列清空，详情逐字不变，列表仍能显示请求地址。
- [x] 红测：压缩前校验不过时必须保留旧列原文，不许丢日志。
- [x] 红测：`v2` 模式写入的新记录旧正文列必须为空，详情与列表照常可用。
- [x] 红测：迁移 worker 跑完后新记录走新模式、历史旧列被清空。
- [x] 实现分块存储、内容组合去重、三种写入模式、压缩批次与物理回收。
- [x] 内容存储测试 16/16、迁移 worker 测试 7/7、jitter-core 全量 418 项通过。
- [x] 在真实 `data/app.db` 副本上验证：旧列正文 281,166 → 0 字节，去重后正文占用 77,305 字节，
  落盘总量 504,824 → 303,104 字节（-40%）。

## 阶段 9：前端竞态与状态闭环

**文件：**
- 修改：`web/src/App.vue`
- 修改：`web/src/stores/diagnostics.ts`
- 修改：`web/src/components/dialogs/RuntimeLogsDialog.vue`
- 修改：`web/src/components/task/TaskForm.vue`
- 修改：`web/src/components/dialogs/SettingsDialog.vue`
- 测试：`web/tests/`

**接口：**
- `refreshAll` 合并 in-flight；新请求带 generation，迟到响应不覆盖新状态。
- health polling 在页面不可见时暂停，恢复后立即刷新。
- RuntimeLogsDialog 分块读取有总上限，关闭/切换立即使旧读取失效。
- TaskForm 保存成功后以服务端返回身份刷新列表；刷新失败不得诱导重复创建。
- Settings 加载失败时 TLS switch 不显示为已开启。

- [x] 红测：并发触发两次 `refreshAll` 只发一轮合并请求；迟到的旧 generation 不覆盖新数据。
- [x] 红测：隐藏页面不发 health 请求；恢复后发一轮且只一轮。
- [x] 红测：关闭 RuntimeLogsDialog 后迟到分块不 append；超过总上限停止读取并显示截断。
- [x] 红测：create 成功但列表刷新失败时，重试不创建第二个任务。
- [x] 红测：settings GET 失败时 switch 处于未知/禁用态，而不是 checked。
- [x] 实现最小修复，保持现有布局与交互。
- [x] 跑前端全量测试、类型检查、构建，并在隔离实例用真实浏览器走查。

## 阶段 10：最终预演与发布边界

- [x] 在最终代码树上重跑 Rust 531 项测试、前端 205 项测试、类型检查与生产构建。
- [x] 重建 release，使用最终二进制重跑 100 任务 burst、日志去重与同 boot 启动任务验收；代理直连/代理、备份恢复、标签复用已在隔离实例通过，原生托盘鼠标操作仍未验证。
- [x] 每次读数记录对应 HEAD/工作树、PID、端口、数据库路径与时间；日志早于最终源码修改时间的读数作废。
- [x] 对关键新判据逐条变异：100 任务数量、并发上限、proxy 隔离、runtime 所有权、迁移对账、generation、上限截断；每条必须红在目标断言。
- [ ] 真实 Windows 验证托盘、防休眠、标签复用；标签复用与交流供电防休眠已验证，原生托盘鼠标事件未验证。macOS/Linux 只报告 CI/纯函数证据，不冒充真机验证。
- [ ] 系统重启后的自启与 startup task 幂等，若没有可控重启环境，明确保留为未验证项，不写“已通过”。
- [x] 输出完成报告：已证事实、未证平台项、性能前后读数、数据库完整性、剩余欠账。
- [x] 用户已授权审查通过后创建本地提交并打包；随后明确授权提交发版，版本提升为 v2.1.24 后推送 `main` 与 `v2.1.24` 标签。

## 最终验收与发布记录（2026-11-29 至 2026-11-30）

- 代码基线：`main` @ `14419f8ce2bb623840cf758eecd846f63fce9811`；本轮改动先按授权创建本地提交 `ff1c194` 并打包，随后用户明确授权发版，版本提升为 v2.1.24 后推送 `main` 与 `v2.1.24` 标签。跨平台 CI 修复后的最终发布提交为 `e352e7052bcbbf9857321a35f088b7962ac84eda`。
- 全量 Rust：`cargo test --workspace -- --test-threads=1`，17 个测试目标共 531 项通过，0 失败。
- 前端：Vitest 28 个文件、205 项通过；`vue-tsc --noEmit` 通过；Vite 生产构建通过。构建仅保留既有 chunk 大小提示。
- 最终 release：`cargo build --release -p jitter-app --target x86_64-pc-windows-msvc --jobs 1` 通过。
- 100 任务最终二进制验收：端口 3221，PID 57708，数据库 `.tmp/acceptance-final-20261129/app.db`；100/100 请求与日志均为 HTTP 200，相对计划时间 P50 7.962 秒、P95 8.056 秒，完成跨度 0.593 秒；request version 1 份、body blob 2 份、100 条内容状态完整、`integrity_check=ok`。验收后通过 `/api/quit` 退出，PID 消失且 runtime 文件删除。
- 同 boot 启动任务最终二进制验收：端口 3220，数据库 `.tmp/acceptance-final-ui-20261129/app.db`；应用重启两次后 startup log 始终为 1。保持 SSE 连接调用 `/api/quit`，0.531 秒内 PID 退出且 runtime 文件删除，随后可立即重启；`quick_check=ok`。
- 独立复审：确认恢复门等待后重读 generation、失败行只计 pending、运行日志首读作废旧分块三项修复无新增阻断问题。
- Windows boot ID 最终实现：查询 System 事件通道最新 Event ID 6005，以 EventRecordID + SystemTime 组成身份；查询失败返回 None 并跳过启动任务，避免误判同 boot 重复执行。上述应用重启验收走通真实 Windows EventLog 路径，但不等同于真实 OS 重启/登录验收。
- 标签复用：Playwright 双标签验证一次激活只 focus 一个标签，后端返回 `activated=true`、`openerAllowed=false`。
- 防休眠：真实 Windows 交流供电路径完成 Desired→Active→Desired 转换；自启开发项创建/删除与实例隔离变量均已核对。
- 最终包：`.tmp/release-v2.1.24/jitter-windows-x64.zip`，3,650,243 字节，ZIP SHA-256 `e01216db516af35024bc1bdd77c10c0725e1897101c758042fe1232d4a0acdb9`；二进制 8,993,280 字节，SHA-256 `20ee4e34608bcb5804057f26cb4425f9b16eb9e90963702e4154bda6eb24cfc1`。ZIP 仅含 `jitter.exe`，解压哈希一致，sidecar 校验通过。
- 发布：<https://github.com/wenzo001/jitter/releases/tag/v2.1.24> 已非 draft、非 prerelease 发布；流水线 <https://github.com/wenzo001/jitter/actions/runs/46332737365> 全绿。5 个 ZIP 与 5 个 `.sha256` 全部通过 SHA-256、ZIP 完整性、成员名与匿名 Range 下载核验（HTTP 206）。ZIP 成员分别为 Windows `jitter.exe`、macOS/Linux `jitter`。
- 未验证：Windows 原生托盘右键/双击鼠标事件（避免误触生产实例）、真实 OS 重启/登录、电池供电与 Degraded 真机路径、macOS/Linux 真机行为。
- 剩余欠账：旧正文列的退役与物理压缩已在「阶段 8.5」补齐（见上）；`NO_PROXY` 首跳直连后重定向到代理的幂等请求回退欠账仍保留。

## 执行顺序

1. 阶段 0 → 阶段 1 → 阶段 2 → 阶段 3
2. 阶段 4 → 阶段 5 → 阶段 6 → 阶段 7
3. 阶段 8 → 阶段 9 → 阶段 10

每一阶段完成后先重跑该层测试，再进入下一阶段；出现与计划不符的产品语义变化时停止该阶段，不通过放宽测试或增大超时消音。
