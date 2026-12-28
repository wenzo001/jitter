# Jitter 交接说明（维护者用）

> 最后更新：2026-12-28 · v3.0.1 · 单主线（Rust 后端 + Vue 前端）
> 面向用户的使用说明在 [README.md](README.md)，两者不要各写各的。

---

## 一、一句话现状

Jitter 是一个常驻本机的定时 HTTP 请求工具：粘 curl → 定时间 → 到点自动发 → 判定成功 → 可选再发一条通知 curl。
**仓库只有一条代码线**：Rust 后端（axum + tokio + rusqlite）+ Vue 3 前端（`web/`），
前端产物通过 `include_dir!` 嵌进二进制，发布出来是单文件程序。

早期那条 Bun/TypeScript 后端（根目录 `src/`、`bun.lock`、`tsconfig.json`、`ecosystem.config.cjs`）已**彻底删除**，
Dockerfile / CI / 发布流水线都走 Rust 主线。不要把它捡回来。

**当前版本号：v3.0.1**，改动：修复 Windows 中文安装路径下开机自启把 `JITTER_DB_PATH` 按 GBK 误解码、重启后打开旧库导致任务列表变少的问题；新增启动期乱码路径自动还原与旧库保留提示：<https://github.com/wenzo001/jitter/releases/tag/v3.0.1>。上一版 v3.0.0：<https://github.com/wenzo001/jitter/releases/tag/v3.0.0>。上一版 v2.1.55：<https://github.com/wenzo001/jitter/releases/tag/v2.1.55>。上一版 v2.1.54：<https://github.com/wenzo001/jitter/releases/tag/v2.1.54>；上一版 v2.1.53：<https://github.com/wenzo001/jitter/releases/tag/v2.1.53>；上一版 v2.1.52：<https://github.com/wenzo001/jitter/releases/tag/v2.1.52>；上一版 v2.1.51：<https://github.com/wenzo001/jitter/releases/tag/v2.1.51>；上一版 v2.1.50：<https://github.com/wenzo001/jitter/releases/tag/v2.1.50>；上一版 v2.1.49：<https://github.com/wenzo001/jitter/releases/tag/v2.1.49>；上一版 v2.1.48：<https://github.com/wenzo001/jitter/releases/tag/v2.1.48>；上一版 v2.1.47：<https://github.com/wenzo001/jitter/releases/tag/v2.1.47>；上一版 v2.1.46：<https://github.com/wenzo001/jitter/releases/tag/v2.1.46>；上一版 v2.1.45：<https://github.com/wenzo001/jitter/releases/tag/v2.1.45>；上一版 v2.1.44：<https://github.com/wenzo001/jitter/releases/tag/v2.1.44>。
发布走 `v*` 标签，标签打在哪一版 README 里就写哪一版。
接手第一件事：跑一遍第五节的构建与测试，确认基线是绿的，再决定要不要提交。

---

## 二、目录地图

```
rust/
  crates/jitter-core/   纯逻辑库（无 HTTP、无 UI），可单测
    config.rs           配置：内置默认 < 配置文件 < 环境变量
    db.rs               SQLite schema / CRUD / 保留清理 / 只读浏览
    schedule.rs         调度模型（daily 窗口 / 精确时间±抖动 / interval）
    window.rs           跨午夜窗口、暂停区间
    guard.rs            本地条件（星期 / 时段 / 工作日）
    condition.rs        表达式求值器（受限的类 JS，不执行任意代码）
    curl_parser.rs      curl 命令解析
    executor.rs         传输层 + 前置判断 + 判定 + 通知（含连接重置重试）
    holiday.rs          中国法定节假日（含调休上班日）
    logging.rs          运行日志落盘 / 按天轮转 / 清理
    backup.rs / updater.rs / host.rs / system.rs / testbench.rs / metrics
    instance.rs          实例隔离：实例名 → 配置目录 / 自启项 / 互斥体名
    probe.rs             只读探针（SQLITE_OPEN_READ_ONLY 打开生产库读数据）
  crates/jitter-app/    可执行程序
    main.rs             启动顺序、panic 兜底、启动失败弹窗、tracing 初始化、probe 分流
    api.rs              全部 HTTP 路由
    scheduler.rs        调度器（定时器 + 执行编排）
    content_migration.rs 日志内容寻址迁移 worker（与备份恢复共用 RESTORE_GATE）
    runtime.rs          单实例 runtime 握手、页面激活与标签复用
    tray.rs             Windows 托盘（macOS / Linux 为空实现）
    probe_cli.rs        `jitter probe` 子命令（只读查生产库）
scripts/                dev-instance.ps1：起隔离开发实例
web/                   前端（Vue 3 + TS + antdv-next + Vite + Pinia + vue-i18n + vueuse）
  src/api/              请求封装（client.ts 是统一入口）
  src/components/       组件
  src/stores/           Pinia（app / tasks / logs / diagnostics）
  src/locales/          zh-CN / en-US 文案
  tests/                vitest 单测
```

---

## 三、不能随便碰的约定

1. **接口路径与 JSON 字段是契约**。前端 `web/src/api/*.ts` 与后端 `rust/crates/jitter-app/src/api.rs` 必须一一对应，
   `web/src/types/*.ts` 是类型侧的同一份契约。改任何 `/api/*` 路径或字段名，三处一起改。
2. **`web/dist` 会被编译进二进制**。改前端后必须先 `cd web && bun run build`，再 `cargo build`。
3. **release profile 是 `panic = "unwind"`**，不是 abort。abort 会让任意一处 panic 直接杀掉整个进程；
   unwind 之后单个请求里的 panic 只结束那一次连接。这条不要改回去。
4. **数据库只读浏览是严格只读的**。`list_database_rows` 的表名必须命中白名单，否则 400。不要为了方便放开。
5. **手动执行跳过执行条件**。`executor.rs` 里 `RunSource::Manual` 会跳过所有前置判断。这是有意设计，
   改之前先确认 UI 文案同步。
6. **节假日判定在服务端**。前端不重复实现节假日语义，一切以 `/api/system/holiday*` 为准。
7. **日志按本地日期轮转**（`jitter-YYYY-MM-DD.log`，保留 14 天，`JITTER_LOG_DAYS` 可调）。
   **不要换成 `tracing-appender`**：它按 UTC 换文件，国内用户早上 8 点就"昨天的日志"跑到今天去了。
8. **相对 `dbPath` 的基准是「配置文件目录 → exe 目录 → CWD」，不是 CWD**（`config.rs` 的 `base_dir_for` /
   `resolve_db_path_absolute`）。这条是为了避免"在仓库根目录跑开发版，把用户正式库 `data/app.db` 直接写坏"。
   仓库根 `jitter.config.json` 是**开发/容器默认配置**：`port` 3111、`dbPath` `.tmp/dev/app.db`，
   改它之前先确认 Docker 的 `PORT` / `JITTER_DB_PATH` 环境变量没被绕过。
9. **生产实例的路径必须与旧版逐字节相同**（`instance.rs` 里 `DEFAULT_INSTANCE = "prod"`）：
   配置目录仍叫 `Jitter`、自启项仍叫 `Jitter.cmd`。升级不能动用户已有的设置与自启注册。
10. **只读探针必须用连接层的只读标志**（`SQLITE_OPEN_READ_ONLY`），
    不是「代码里不写 INSERT」。后者拦不住误操作，前者从连接上就拒绝写。
11. **不要用 `JITTER_ALLOW_MULTI_INSTANCE=1` 起开发实例**：那只绕过互斥体，
    隔离不了 runtime 文件和开机自启注册项，会直接破坏用户正式实例。走 `scripts\dev-instance.ps1`。
12. **执行记录的筛选必须在 SQL 层做**（`db::list_log_summaries` 的 `outcome` 参数）。
    在前端筛已取回的记录解决不了用户的真实问题：他每分钟跑一次、只有一小时真执行，
    成功记录被几万个跳过记录挤到列表后面，翻页才能看到。
13. **curl 参数表要对着官方全量维护**。curl 8.x 有 270+ 个长选项，
    漏一个就会让「粘一条 curl 就用不了」。改这个表时用本机 `curl.exe --help all` 对一遍。
14. **🔴 不要替用户升级生产环境**（2026-12-04 用户明确要求）。生产实例是
    `D:\下载\jitter\jitter.exe`，升级（替换 exe / 重启实例）一律**由用户自己操作**：
    维护者只负责改代码、跑测试、构建、打 tag 发 Release，并写清楚升级方式。
    只有用户当次明确说「你直接帮我装/重启」才可以动；验证请用隔离开发实例或单元测试。
15. **数据目录切换保护不能拆**（v2.1.42 起）。`data/app.db` 按「配置文件目录 → exe 目录」解析，
    用户把新版本解压到新文件夹再启动时，新目录下会新建空库，看起来就像任务丢了。
    现在启动时读 `%APPDATA%\Jitter(jitter.lastdb.json)`（`instance::read_last_db_path`）：
    **当前库文件不存在、上次的库还在** → 自动沿用旧库，并通过健康检查 `lastError` 在界面顶部提示。
    升级交接（`updater::spawn_successor`）还会把 `JITTER_DB_PATH` 显式传给新进程。
    改动相关逻辑时必须保留这两道保险，并跑 `instance` / `updater` 的单元测试。
    注意：这道保护只在“新目录还没有库文件”时触发；如果已经在新目录启动过一次（空库已生成），
    不会自动切换（避免覆盖用户主动选择的新目录），需要人工把旧 `data/` 拷回来。

---

## 四、踩过的坑（别再踩一遍）

### 4.1 Windows 上 `append(true)` 打开的文件，目录项里的大小是 0
只开 `FILE_APPEND_DATA` 权限时，Windows 要等句柄关闭才更新目录项里的文件大小，
于是「运行日志」面板读到的文件大小一直是 0 字节。
**修法**：打开日志文件时同时给 `.write(true)`；`list_files` 用 `fs::metadata(path)` 而不是 `DirEntry::metadata()`。

### 4.2 `panic = "abort"` 会让整个进程死掉
一次请求里的 panic 直接杀掉服务，用户看到的是「程序没了」。改成 unwind 后单请求失败不影响其它功能，
再配合 `main.rs` 的 panic hook（落盘 + stderr）和启动失败弹窗，异常才看得见、救得回来。

### 4.3 Windows 发布版没有控制台
`#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]`。
发布版里日志文件是**唯一**的线索，所以 `init_tracing` 必须同时写控制台和文件，文件写失败也不能影响启动。

### 4.4 本机编译会 os error 1455
Windows 页面文件不够。编译前设 `CARGO_PROFILE_DEV_DEBUG=0`，并用 `--jobs 1`。

### 4.5 只有一个实例能跑
`acquire_single_instance()` 抢命名互斥体。要同时跑两个实例时设 `JITTER_ALLOW_MULTI_INSTANCE=1`。
互斥体句柄是 `isize`（Copy 类型），`mem::forget` 对它没作用——**不关闭句柄**才是让它活到进程结束的关键。

### 4.6 vue-i18n 的文案里不能出现裸的 `|`
vue-i18n 消息语法把 `|` 当复数分隔符。文案里写逻辑或 `||` 会在**编译期**抛
`SyntaxError: Plural must have messages`（@intlify 错误码 11），用到那条文案的组件直接渲染失败。
**症状极其隐蔽**：只有在切换语言、真正渲染到那条文案时才炸，页面看起来还挺正常。
**修法**：文案里不写裸 `|`（改用"逻辑或"这种文字）。
**防回归**：`web/tests/i18n-compile.test.ts` 用 `@intlify/message-compiler` 把两份文案逐条编译一遍，改文案后必须跑。

### 4.7 vueuse 的 `useIntervalFn` 默认 `immediate: true`
写 `{ immediate: false }` 会让**定时器根本不启动**（`if (immediate && isClient) resume()`）。
`stores/diagnostics.ts` 的健康轮询曾经这么写，结果「后台没响应」横幅永远不会出现——
用户看到的是界面卡在旧数据上，没有任何提示。
**防回归**：`web/tests/diagnostics.test.ts` 里用 fake timers 断言轮询真的在跑。

### 4.8 Vue 模板里的空格会被折叠
`<span>{{ label }} </span>{{ value }}` 渲染出来是 `labelvalue`。要间距就用 CSS margin 或 `&nbsp;`，
别指望模板里的空格。

### 4.9 手工 vite codeSplitting 会造成循环依赖
手动拆 antd / vue chunk 后运行时报 `TypeError: nt is not a constructor`。
字节数与自动分包相同，已放弃手工分包。**别再试。**

### 4.10 `tracing_subscriber` 的 `Filter` trait 路径
`tracing_subscriber::filter::Filter` 不存在，正确是 `tracing_subscriber::layer::Filter`；
`enabled` 的第二个参数是 `Context`（不是 `&Context`）。

### 4.11 配置文件坏了不等于要换数据库
相对 `dbPath` 的基准是「配置文件目录 → exe 目录 → CWD」。
如果配置文件解析失败时把基准退回 exe 目录，用户自定义的 `dbPath` 就被丢掉了，
程序会拿默认的 `data/app.db` 指向另一个库——界面看上去"任务全没了"。
**规则**：只要找到了配置文件，基准目录就按它算，跟配置内容读没读出来无关。
**防回归**：`main.rs` 的 `a_broken_config_keeps_its_own_directory_as_the_data_base`。

### 4.12 4xx 不等于"后台故障"
接口 400/404（查一张刚被删掉的表、翻页游标坏了）是请求本身的问题，
把它记进 `LAST_ERROR` 会让界面永久挂着"后台降级"横幅。
**规则**：只有 5xx 才算后台故障；4xx 只写日志。
**防回归**：`api.rs` 的 `only_server_errors_mark_the_service_as_degraded`。

### 4.13 按字节分页读日志会切碎中文
`read_file` 按字节偏移读，`String::from_utf8_lossy` 会把被切断的中文字变成 `�`。
**修法**：读完先算出"完整字符前缀"，残缺的那几个字节留给下一段（`next_offset` 只算完整部分）。
**防回归**：`logging.rs` 的 `utf8_prefix_keeps_only_complete_characters`。

### 4.14 dayjs 默认是英文，vue-i18n 切中文不会带上它
dayjs 的语言包**要单独注册**，而且注册 ≠ 切换：`import 'dayjs/locale/zh-cn'` 只是把语言包装进去，
还得 `dayjs.locale('zh-cn')` 才会真的用它。
本项目只注册语言包、不改全局 locale（`web/src/i18n.ts`），因为界面语言由 vue-i18n 管，
dayjs 只在「日历弹窗」里被用到（antd 的 `a-calendar` 会按 locale 自己设 dayjs 的语言，
所以英文界面下日历仍然是英文月份）。
**症状**：界面全中文，但日历里的月份是 `Jan Feb Mar`、星期是 `Su Mo Tu`。
**防回归**：改日历或日期格式化时，确认 `zh-cn` 语言包还在 `i18n.ts` 的 import 里。

### 4.15 antdv-next 的 `a-dropdown` 不支持 `#overlay` 插槽
写 `<template #overlay>` 会被 vue-tsc 报 `Property 'overlay' does not exist`。
**正确写法**：`:menu="menuProps"` + 在 menu 上挂 `onClick` 分发（参考 `App.vue` 的 `moreMenu`）。
antdv-next 的 `Menu` 也没有 `selectedKeys` prop，想标出「当前语言」只能在 label 里自己加 `✓`。

### 4.16 自动化脚本里匹配 antd 按钮要先去空格
antd 会把两个中文字之间自动插一个空格（「更多」渲染成 `更 多」）。
脚本里按文本找按钮时用 `textContent.replace(/\s/g, '')` 再比。
另外 **Dropdown / Modal 的触发器必须用真实 `page.mouse.click(x, y)`**，`el.click()` 或 `dispatchEvent` 不会打开
（普通按钮用 `el.click()` 倒是能触发 Vue 的 `@click`）。

### 4.17 日历的星期表头默认右对齐
antd 的 `th` 是 `text-align: end`，而 `fullCellRender` 里我们把日期数字放在格子左边，
两者不对齐，看起来就是「周几往右歪」。
**修法**：`CalendarDialog.vue` 里 `.cal-panel :deep(.ant-picker-panel .ant-picker-body thead th) { text-align: left; padding: 0 6px 4px 7px; }`，
内边距跟 `.cal-cell`（1px 边框 + 6px padding）对上。
注意选择器要比 antd 的 `.ant-picker-calendar.ant-picker-calendar-full .ant-picker-panel .ant-picker-body th`（0,4,1）更具体才盖得住。

### 4.18 antd 日历的「年」视图跟 fullCellRender 不兼容
`fullCellRender` 是按「一个月里的每一天」写的，切到整年网格后每个格子都会渲染错（只剩一堆乱码）。
**规则**：这个日历只需要按月看，把 antd 的视图切换藏掉：
`.cal-panel :deep(.ant-picker-calendar-mode-switch) { display: none; }`。
年份/月份的选择器（`.ant-picker-calendar-year-select` / `-month-select`）保留，还能换年月。

### 4.19 highlight.js 要按需注册语言，不要全量引入
`import hljs from 'highlight.js'` 会把全部 ~190 种语言打进包里。
**正确写法**：`import hljs from 'highlight.js/lib/core'` + 逐个 `registerLanguage`
（json / bash / xml / sql / yaml / javascript / python / powershell / ini / dockerfile），
再 `import 'highlight.js/styles/github.css'` 取配色（包内没有独立 css 文件，主题在 `styles/` 目录）。
主题类是 `.hljs-*`，跟组件 scoped 样式冲突时要用 `:deep()` 并把选择器写具体一点。

### 4.20 判断「连着网」不能只看有没有 IPv4
虚拟网卡（VMware / Hyper-V / vEthernet / WSL / Docker / 蓝牙 / VPN / 隧道）几乎总是带 IPv4 地址，
只看「有没有地址」会让「已连接网络」这个条件**永远成立**，等于没加。
**正确口径**：适配器 Up + 类型是物理网卡 + 拿到可用 IPv4（排除 `0.0.0.0` / `127.*` / `169.254.*`）+ 名字不含虚拟网卡关键字。
Windows 上类型看 `IP_ADAPTER_ADDRESSES_LH::IfType`：6 = 以太网，71 = IEEE 802.11（WiFi）；
**windows-sys 0.59 没有 `IF_TYPE_*` 常量**，得自己定义（`host.rs` 里的 `IF_TYPE_ETHERNET` / `IF_TYPE_IEEE80211`）。
Linux 上类型看 `/sys/class/net/<name>/type`（1 = 以太网）和 `wireless` 目录；macOS 有线无线都叫 `en*`，只能判断「有没有连上」。

### 4.21 执行条件之间是「与」，单个条件内部是「或」
多个执行条件同时启用时必须**全部满足**才执行（后端 `evaluate_local_guard` / `evaluate_host_guard` / 前置 curl
在 `executor.rs` 与 `testbench.rs` 里都是任一失败即 early return）。
但**一个条件内部的多值是「或」**：星期多选、本机 IP 多模式、WiFi / 网线二选一都属于该条件自身的备选。
前端文案也按这个口径写（`condition.conjunctionHint` / `condition.badgeNote`），不要改成含糊的「满足其一」。

### 4.22 跨平台断言别写死目录名

v2.1.18 第一次发 CI 时挂在 `ubuntu-latest`：`instance` 的单测断言
「生产配置目录名包含 `Jitter`」——**Linux 上是 `$XDG_CONFIG_HOME/jitter`（小写）**，Windows / macOS 才是 `Jitter`。

写死字面量的断言只在本机（Windows）绿，CI 上才炸。正确写法是断言**语义**：
「生产目录名 == 平台默认目录名」（`instance::base_config_dir_name()`），
而不是断言它等于某个字符串。

> 顺带记住：**本机测试全绿 ≠ CI 会绿**。CI 里跑 `cargo test -p jitter-core`（含跨平台集成测试），
> 改动路径、目录名、平台分支时要想一遍另外两个平台。

### 4.23 内容寻址迁移必须与备份换库串行，且不能提前切读

`request_versions` / `body_blobs` / `content_sets` / `content_chunks` / `blob_chunks` /
`content_blobs` 是日志正文的内容寻址结构（阶段 9 起）。启动与恢复换库后都会启用双写，
由 `jitter-app/src/content_migration.rs` 分批回填、对账、切换写入模式并压缩旧列。
迁移步骤与恢复换库共用 `RESTORE_GATE`：普通写持读锁，恢复持写锁；迁移不能在数据库被
替换时进入旧连接。

写入模式有三种（`contentStorageMode`）：`legacy` 只写旧列、`dual` 旧列 + 内容寻址引用、
`v2` 只写内容寻址引用。迁移顺序固定为：**双写 → 分批回填 → 对账 → 切读 + 切 `v2` 模式 →
压缩旧列 → 回收空间**。对账通过后新记录立刻改用 `v2`，历史旧列由压缩步骤逐行清空。

切读条件不是单个「对账完成」标记，而是「对账完成 + 无 pending + 无不匹配」。
**迁移失败行不算 pending**：它保留旧列原文、照样可读，因此不阻塞「新记录改用新模式」，
只单独计数并在后续批次重试。对账或回填失败时继续读旧列，worker 退避重试；
恢复替换数据库后会重新检查新库。对账按批次释放数据库锁，避免长扫描堵住正常读写。
每条回填行独立事务，失败不得留下半个 version/blob/内容组合。

压缩旧列前必须证明「新结构能逐字读回旧内容」，读不出来或对不上就跳过并保留旧列——
**任何情况下都不许因为压缩丢日志正文**。

删除任务、按保留策略清理日志时会回收**仍未被任何日志引用**的 request version、
内容组合与正文块；共享的必须保留。清理只在确有删除发生时执行，避免无意义扫描。

WAL 模式下 `PRAGMA incremental_vacuum` 一次只能挪走一页，几乎不省空间；
`reclaim_space()` 因此在空闲页占全库四分之一以上（且 ≥256 KiB）时做一次全量 `VACUUM`，
否则只做增量回收 + 截断 WAL。迁移 worker 收尾时调用它，空闲状态下每 10 分钟复查一次。


### 4.24 URL 里的中文：执行前统一编码，界面保持中文

HTTP 请求行必须是纯 ASCII，而用户会在 query 里写中文（`?关键词=中文`）。
约定：**界面与存储一律保留中文原样，只有真正发出去的那一行是 percent-encode 后的**。

- 编码只发生在**执行那一刻**：`curl_parser::encode_url_for_request` → `executor::perform_request`
  是所有出站请求的唯一出口（主请求 / 通知 / 前置判断 / 测试台 / 试跑都走它）。
  任务表与 `logs.request_url` 存的是中文，表单、任务卡片、执行记录里显示的也是中文。
- 要编的不只是中文：空格、`"`、`<`、`>`、`` ` ``、`{`、`}`、`|`、`^`、`\` 和控制字符
  同样不符合 RFC 3986，`http::Uri` 与部分网关/代理会直接拒绝（v2.1.31 起一并编码；
  `[` `]` 保留给 IPv6 主机）。
- 编码**必须幂等**：已经是 `%E4%B8%AD` 的片段原样保留，不能二次编码
  （用户从浏览器地址栏复制的 URL 本来就是编码过的）。
- 纯 ASCII **且每个字符都符合 RFC 3986** 的 URL 原样返回，不做任何额外解析。
- 环境代理探测（`environment_has_proxy`）必须用**编码后**的 URL，
  否则探测口径和实际请求不一致。
- 请求体与请求头里的中文**不编码**：body 按 UTF-8 原样发送；header 值允许 obs-text。
- 平滑升级：纯执行期改动，不动 schema、不动存量数据，升级后老任务直接生效。

全角标点（`？` `：` `＆`）**不做**半角转换——那是另一个语义问题，
用户自己写进去的字符按原样编码即可。

### 4.25 Windows 发布版是 GUI 子系统程序，probe 的输出行为和别的程序不一样

`main.rs` 顶上那行 `#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]`
是为了双击 exe 不弹黑窗口。代价是**发布版的 `jitter.exe` 是 GUI 子系统程序**：

- 直接在终端跑 `jitter.exe probe ...`：**输出正常显示**（stdout 句柄继承自父进程，写入有效）；
- 重定向到文件 `jitter.exe probe ... > probe.txt`：**完整写入**（实测 1698 B，exit=0）；
- 但 `$x = & jitter.exe probe ...` 这种**捕获到变量**的写法拿不到任何东西——
  PowerShell 对 GUI 子系统程序不等待、也不接管它的输出。

排查时要么直接看屏幕，要么重定向到文件。别在脚本里指望 `$(...)` 捕获。
Rust 侧的 `stdout.is_terminal()` 在 GUI 程序里也会返回 `false`（没 AttachConsole），
别拿它判断「输出到哪去了」。

### 4.26 托盘自己订阅页面 SSE，会把「有没有页面开着」算错

「页面开着没有」是用 `ActivationHub::event_subscriber_count()` 判断的
（= `events` 通道上的 receiver 数 = 真实浏览器页面的 SSE 连接数）。
**这个数只许包含页面**。

踩过的坑：第一版把托盘也接到同一条 SSE 通道上收系统事件，于是托盘自己算一个订阅者，
`event_subscriber_count()` 永远 ≥ 1，「没有页面就立刻开浏览器」的快速路径**永远不生效**，
实测 `/api/runtime/activate` 仍然要等满 824ms——看代码全对，就是不生效，最容易查不出来。

修法：托盘走独立的进程内通道（`ActivationHub.system`），页面订阅数只统计 `events` 通道。
新增「进程内组件要订阅页面 SSE」这类需求时，先想清楚会不会污染订阅计数。

### 4.27 托盘双击不再做「是否已有页面」判断（v2.1.43，用户明确要求）

托盘双击原来走「SSE 广播激活 + 800ms 内等页面 ack，没人接才回退默认浏览器」。
用户开着多个浏览器/多个窗口时，这个判断经常找不到该 focus 的页面，
表现就是**双击托盘图标没反应**。

现在的行为（`tray.rs` 的 `tray_action_for` → `TrayAction::OpenBrowser`）：
左键双击托盘图标 = 直接 `ShellExecuteW` 用系统默认浏览器打开 `http://127.0.0.1:<端口>`，
**不做任何判断**，每次双击都开新标签页。鼠标映射的用意为「双击=打开界面」，不再隐含
「复用已有标签」。`runtime::reveal_primary_window` 仍保留给「重复启动 exe」的交接路径
（`handoff_to_existing_instance`）和托盘菜单的「打开界面」项使用。

### 4.28 Windows 自启 `.cmd`：`chcp 65001` 必须早于任何非 ASCII 内容

Windows 的 `cmd.exe` 按控制台 OEM 代码页（简体中文是 CP936/GBK）逐行读 `.cmd`，
而我们写出的 `Jitter.cmd` 是 UTF-8 无 BOM。**UTF-8 中文如果排在 `chcp 65001 >nul`
之前，会被 cmd 当成 GBK 解码成乱码，再原样传进进程环境**。

2026-12-27 的真实事故：v3.0.0 升级交接把正确的
`set "JITTER_DB_PATH=D:\下载\jitter\data/app.db"` 写进了 `Jitter.cmd`，但排在
`chcp 65001` 前面。重启电脑后它被读成 `D:\涓嬭浇\jitter\data/app.db`，程序于是打开了
该目录下一份 12/10 的旧库（12 个任务）；真正的 13 任务库在
`D:\下载\jitter\data\app.db`，看起来就是「重启后丢了一个任务」。
更阴的是旧版每次启动都会把当前环境里的 `JITTER_DB_PATH` 再写回 `.cmd`：如果第一层
乱码路径也真实存在，它会被继续写回 `.cmd`，下一次开机再错解一层（乱码套乱码）。

因此三处必须一起保留：

1. `system::build_autostart_entry_for_with_env` 的 Windows 分支固定顺序：
   `@echo off` → `chcp 65001 >nul` → env_lines → exe/start。回归测试
   `windows_autostart_switches_to_utf8_before_any_non_ascii_content` 锁死
   「`chcp` 之前全是 ASCII」。不要把 `env_lines` 挪回 `chcp` 前面。
2. `windows_path::repair_mojibake_path` 沿「OEM 代码页编码回字节 → 严格 UTF-8 解码」
   的链条**反复还原到不动点**（最多 64 层），只接受链条上真实存在的文件（`is_file`），
   且只处理绝对路径。它被用于
   启动时修 `JITTER_DB_PATH` / `JITTER_CONFIG`（并同步 `set_var`，否则旧值还会被写回
   `.cmd` / `jitter.lastdb.json`；修 `JITTER_DB_PATH` 时还会把链上保留的旧库路径写进
   启动错误，健康检查的 `lastError` 可见）、`instance::read_last_db_path_in` 与 runtime 兜底。
   不要改回单层还原：第一层乱码路径（`D:\涓嬭浇`）可能也真实存在，单层会停在旧库上。
   正常中文名（例如「图片」的 GBK 字节恰好也是合法 UTF-8）在反解候选不存在时不会动；
   但 `JITTER_DB_PATH` 如果真指向一个名字像乱码的旧库，也会被自愈逻辑改走——确实要用那份库，
   请写 `jitter.config.json` 的 `dbPath`（配置文件里的路径不走乱码修复）。
3. 已被写坏的机器可人工处理：把自启 `Jitter.cmd` 里的 `set "JITTER_DB_PATH=..."` 删掉
   （并把 `chcp 65001 >nul` 放到 `@echo off` 后面）。生产默认库就是 exe 同目录的
   `data/app.db`，下次启动后程序会重写 `jitter.lastdb.json` / `Jitter.cmd` 为正确值。

---

## 五、构建与测试

```bash
# 前端
cd web && bun install && bun run typecheck && bun run test && bun run build

# 后端
cd rust && cargo test -p jitter-core --jobs 1
cd rust && cargo check --workspace --all-targets --jobs 1
cd rust && cargo build --release -p jitter-app --jobs 1
```

Windows 本机编译不用再手动设 `CARGO_PROFILE_DEV_DEBUG=0`：仓库 `rust/Cargo.toml` 已经写了
`[profile.dev] debug = 0` / `[profile.test] debug = 0`（当初是为了避免 os error 1455，顺带让 CI 编译更快）。
不要再把 debuginfo 改回来；临时要行号时可以 `CARGO_PROFILE_DEV_DEBUG=2 cargo test ...` 覆盖。

**改动落点与对应测试**：

| 改动 | 必须跑的测试 |
| --- | --- |
| `rust/crates/jitter-core/**` | `cargo test -p jitter-core --jobs 1` |
| `web/src/**` | `cd web && bun run typecheck && bun run test` |
| `web/src/locales/**` | 必须包含 `bun run test`（i18n-compile 用例会逐条编译文案） |
| `web/src/**` 界面相关 | 改完还要开浏览器实测（见下） |
| 接口路径 / 字段 | 前后端一起改，并同步 `web/src/types/*` |

### 界面回归怎么测

起一个**隔离开发实例**（绝不能动用户自己的 `data/app.db`）：

```powershell
# v2.1.18 起：一律用这个脚本（实例名 dev，端口 3111，库在 .tmp\dev\app.db）
cd D:/fwd/code/Jitter
.\scripts\dev-instance.ps1
```

想看真实数据（但**只读**）就另开一个探针，不要把生产库挂到跑着的实例上：

```powershell
.\rust\target\release\jitter.exe probe --db "D:\下载\jitter\data\app.db" `
    --logs "D:\下载\jitter\data\logs" --limit 20
```

> ⚠️ v2.1.17 之前那段手工设 `JITTER_ALLOW_MULTI_INSTANCE=1` + `JITTER_CONFIG` / `JITTER_DB_PATH`
> 的做法**已经不要再用**：那些全局共享状态（runtime 文件、开机自启注册项、互斥体）当时都是共用的，
> 手工起实例会直接踩到用户的正式实例（尤其会把正式实例的 `Startup\Jitter.cmd` 覆盖成开发版路径）。

然后用内置浏览器打开 `http://127.0.0.1:3111` 逐个点：顶栏时钟 / 日历 / 数据库 / 运行日志 / 诊断 / 设置 /
任务表单 / 试跑 curl / 任务卡「更多」/「立即执行」，
最后用浏览器控制台查询（console kind）确认没有 error。

> 用户自己还有一个真实实例在跑：`D:\下载\jitter\jitter.exe`（端口 3000）。
> **不要擅自重启它**，需要时先问用户。

### ⚠️ 起开发实例一律用 `scripts\dev-instance.ps1`（v2.1.18 起）

```powershell
.\scripts\dev-instance.ps1                    # 实例名 dev，端口 3111，库 .tmp\dev\app.db
.\scripts\dev-instance.ps1 -Instance test -Port 3112
```

**不要再手动设 `JITTER_ALLOW_MULTI_INSTANCE=1` 起开发实例**——v2.1.18 之前那些全局共享状态
（runtime 文件、开机自启注册项、互斥体）都是共用的，手工起实例会踩到用户正式实例：

- 开发实例退出时把 `%APPDATA%\Jitter\jitter.runtime.json` 删掉 → 正式实例的端口记录没了；
- **开发实例在设置里点一次「开机自启」，就把正式实例的 `Startup\Jitter.cmd` 覆盖成开发版路径**
  → 用户开机自启会跑开发版，且界面上完全看不出来。

现在 `JITTER_INSTANCE` 把这些按实例隔开了（详见 `rust/crates/jitter-core/src/instance.rs`）：

| 共享状态 | 生产（`prod`） | 开发（`dev`） |
| --- | --- | --- |
| 配置 / 运行时文件 | `%APPDATA%\Jitter\` | `%APPDATA%\Jitter\Jitter-dev\` |
| 开机自启注册项 | `Startup\Jitter.cmd` | `Startup\Jitter-dev.cmd` |
| 单实例互斥体 | `Local\JitterSingleInstance-prod` | `Local\JitterSingleInstance-dev` |

**生产实例的路径与升级前逐字节相同**（配置目录仍叫 `Jitter`、自启项仍叫 `Jitter.cmd`），
升级不会动到用户已有的设置。唯一变化是互斥体名统一加了 `-prod` 后缀——
这样「每个实例各自互斥、实例之间互不干扰」才自洽。

### 只读看生产数据：`jitter probe`（v2.1.18 起）

```powershell
& rust\target\release\jitter.exe probe --db "D:\下载\jitter\data\app.db" `
    --logs "D:\下载\jitter\data\logs" --limit 20
```

只读打开（`SQLITE_OPEN_READ_ONLY`），输出任务列表、设置、最近执行记录、运行日志尾部。
不会写入数据库，也不会修改 `app.db` / `app.db-wal` 的内容；WAL 模式下 SQLite 可能更新
`app.db-shm` 的读标记。正式实例可以照常在跑。
实现见 `rust/crates/jitter-core/src/probe.rs` 与 `rust/crates/jitter-app/src/probe_cli.rs`。

---

## 六、本轮已经做完的事（可以直接接手）

### 6.0.38 v3.0.1 发布记录（Windows 自启脚本编码修复：重启后不再打开旧库）

发布：tag `v3.0.1`（2026-12-28 09:32 CST），Release 非 draft、非 prerelease，5 平台资产齐（共 10 个 ZIP + `.sha256`）：

| 资产 | 字节 | ZIP SHA-256（与 sidecar 一致） | ZIP 成员 |
| --- | --- | --- | --- |
| `jitter-windows-x64.zip` | 4,498,798 | `ee08090e2b4ba0595a4149cbad6742007f5c2d4c614366ea10bbc582a69d1ecc` | `jitter.exe`（11,368,448 B） |
| `jitter-macos-arm64.zip` | 3,963,216 | `3e6e8fe4aed7e544adf47ec5f7ac7a588c6729f3ac13f5f2d011a667c1934d7f` | `jitter`（8,234,464 B） |
| `jitter-macos-x64.zip` | 4,041,095 | `19f42008e428b0e0ff5ef49ea646f4a3c84d24a0215891acedaa670985597f43` | `jitter`（9,182,008 B） |
| `jitter-linux-x64.zip` | 4,228,456 | `240c2ec97c395e6c4b9fd2ee56c70926c1c83c3ff8c0a5814d009126aa003a7f` | `jitter`（10,093,360 B） |
| `jitter-linux-arm64.zip` | 4,206,882 | `2d66242b6b42980cdc8abcddb1a8489246eaadf1c6306e93fd1d39a5f6084b42` | `jitter`（9,334,592 B） |

提交 `fa7bbba`（fix(windows)：修复中文安装路径下自启脚本把 `JITTER_DB_PATH` 按 GBK 误解码、重启后打开旧库）+
`56b5dfd`（chore(release)：prepare v3.0.1）；annotated tag `v3.0.1`。
主分支 CI #52199628177 全绿；发布流水线 #52200094096 全绿（macOS runner 排队 15 分钟被取消，`gh run rerun --failed` 重试后成功）。

- **根因**：`Jitter.cmd` 是 UTF-8 无 BOM，`set "JITTER_DB_PATH=D:\下载\jitter\data/app.db"` 排在 `chcp 65001 >nul` 之前；cmd 按 CP936 读成 `D:\涓嬭浇\...`，12/27 重启后打开该目录的旧 12 任务库（真正的 13 任务库在 `D:\下载\jitter\data\app.db`）；旧版每次启动还会把乱码值写回 `.cmd`，多次开机会逐层加深。
- **修复**：Windows 自启生成固定 `@echo off` → `chcp 65001 >nul` → env_lines → exe/start；新增 `windows_path::repair_mojibake_path`（OEM/ACP/936 → 严格 UTF-8、最多 64 层、只接受绝对且真实存在的文件；正常中文名如「图片/目录」不误改）；启动时修 `JITTER_DB_PATH` / `JITTER_CONFIG` 并 `set_var`，同时修 `jitter.lastdb.json`、runtime 兜底与自启重写；恢复时保留旧库并把旧库路径写进健康检查 `lastError`（`db_recovered_from` 同样走该横幅）。
- **验证**：前端 `bun run typecheck`、`bun run test` **49 文件 404 项**、`bun run build` 通过；Rust `cargo +1.100.0 test --workspace --jobs 1` **802 项**、release 构建通过；7 项变异测试全部被捕获；隔离的 gen-2 环境自愈 + 自启重写 E2E 用**发布包里的 `jitter.exe`** 实测通过（v3.0.1，`dbPath` 还原、13 任务、`lastError` 提示、`lastdb` 重写、`.cmd` chcp 在前）；5 平台发布包逐一下载核对 sidecar SHA-256 与 ZIP 成员。
- **现场恢复**：生产实例已切回 `D:\下载\jitter\data\app.db`（13 任务），备份与恢复记录在 `D:\下载\jitter\recovery-20261228\`；错误实例 `D:\涓嬭浇\` 保留未删。生产 exe 仍是 v3.0.0（本次发布不替换用户程序，由用户自行升级 v3.0.1；升级前在旧版里点「重启/更新」仍可能把 `JITTER_DB_PATH` 写回 chcp 之前）。
- **已知行为**：自动恢复后本次进程内诊断会显示「后台可用但有异常」横幅（`lastError` 保留旧库路径）；进程重启后消失；无数据库 schema 变化，旧库/旧备份/回退旧版兼容。

### 6.0.37 v3.0.0 发布记录（接口调试与请求管理工作区 P0）

发布：tag `v3.0.0`（2026-12-23），Release 非 draft、非 prerelease，5 平台资产齐（共 10 个 ZIP + `.sha256`）：

| 资产 | 字节 | ZIP SHA-256（与 sidecar 一致） | ZIP 成员 |
| --- | --- | --- | --- |
| `jitter-windows-x64.zip` | 4,533,504 | `d1018fc05d3a7021f7ac3e9084a6e39e7359501902ea296926324ab49fc1ad20` | `jitter.exe` |
| `jitter-macos-arm64.zip` | 3,974,927 | `d1ae3837056052c7b9f8b5443799a75a70a6b480d1067517b7d7833f69b72c3f` | `jitter` |
| `jitter-macos-x64.zip` | 4,061,836 | `ee333cde8c1741345514505ad3ab24587ec91a92af41549b149c9e3ece64b435` | `jitter` |
| `jitter-linux-x64.zip` | 4,245,408 | `f95c6b9d49b538452fc26041664ac111b96effc2b86122a7e4750eebccccf77f` | `jitter` |
| `jitter-linux-arm64.zip` | 4,214,719 | `aabeb425ac143072cc4a142bd1abd18eceb52cfe2fcd2955a4278e478883a488` | `jitter` |

提交 `aa32fe4`（feat：接口调试与请求管理工作区 P0，含发布前审查修复与 v3.0.0 版本号）；annotated tag `v3.0.0`。
主分支 CI #51291715349 全绿；发布流水线 #51291900319 全绿（首次 macOS runner 排队超时取消，重试后全部成功）。

- **内容**：完整 P0（统一请求编辑器 / cURL 双向 / 独立调试页 / 参数自由编辑 / 历史置顶与回放 / 接口库分组 / 三层变量与环境 / 任务固定值转换与同步 / 升级恢复验证），详见 `docs/design/2026-12-23-api-debug-workspace-implementation-report.md`。
- **验证**：前端 `bun run typecheck`、`bun run test` **49 文件 404 项**、`bun run build` 通过；Rust `cargo +1.100.0 test --workspace --jobs 1` **786 项**、release 构建通过；隔离后端验收 **85/85**；真实浏览器（Brave + Playwright）**28/28 + 30/30**；旧库升级 / 新老备份恢复 / 旧版回退读取 **22/22**；5 平台发布包已逐个下载核对 sidecar SHA-256 与 ZIP 成员。
- **发布前独立审查**：`/ponytail-review` 三路审查确认并修复 23 个真实问题（后端 8、解析核心 8、前端 7；含 pending 历史保护、中断 attempt 409、发送锁竞态、CMD `^"` 解析、变量 fan-out 预算、同步 options 保留等），回归测试已并入最终数字；详见实施报告第 6 节。
- **兼容/回退**：`SCHEMA_VERSION` 仍为 1，只加法建 5 表；旧库自动升级、旧备份可在新版恢复、旧版二进制可读取升级库（新表忽略）；回退前保留完整 `app.db` 与 `backups/`。
- **已知限制**：`TaskForm` 内联前置 / 通知仍是 cURL 文本；`TestBenchDialog` 嵌入编辑新 URL 用 cURL 视图；调试正文 4 MiB 上限、无流式 / 外置分片；旧 `test_runs` 无草稿不可重放；Linux / macOS 本机未实跑（由 CI 构建 / 测试覆盖）；Docker 未实跑。
- 发布资产下载与核验记录在 `.tmp/release-v3/`、`.tmp/v3-release-watch2.log` 等（Git 忽略）；用户生产实例未升级 / 未重启（发布由用户按更新机制决定）。

### 6.0.36 v2.1.55 发布记录（任务列表刷新按钮防闪烁）

发布：tag `v2.1.55`（2026-12-18 16:51 CST），Release 非 draft、非 prerelease，5 平台资产齐（共 10 个 ZIP + `.sha256`）。抽查 windows-x64：ZIP SHA-256 `f669c1907db45d9db2744620d2699c50f75c6ccf140ae78f11336389314da4c8` 与旁车一致，ZIP 内只有 `jitter.exe`（10,034,176 字节，SHA-256 `98cd65d07ab63dce861c31310832eff5f3f0dd54a2bcd238d0af98b898765ce8`）。主分支 CI #50259364581 全绿，发布流水线 #50259721347 全绿。

提交：`d669361`（fix(ui)：刷新按钮加载时保持宽度稳定）、`dadbc1b`（chore(release)：prepare v2.1.55）；annotated tag `v2.1.55`。

- **刷新按钮**：去掉 `:loading` 图标替换，刷新图标与文字始终占位；加载时按钮禁用并原地旋转图标，禁用态保留原文字颜色，轮询刷新不再改变按钮宽度、不再挤压「新建任务」按钮。
- **验证**：本机前端 `vue-tsc --noEmit`、Vite production build 通过；`logs-virtual-list.test.ts` 单文件 30s 超时复跑通过；主分支 CI 前端 40 文件 295 项全绿，Rust 工作区测试全绿，发布流水线五平台构建全绿。
- **影响**：纯前端 UI 改动，无接口、无数据库 schema/数据迁移；Rust 代码未改（仅版本号 bump）；生产实例未动。

### 6.0.35 v2.1.54 发布记录（日志面板 UI 与按任务独立筛选/合并设置）

发布：tag `v2.1.54`（2026-12-18 11:48 CST），Release 非 draft、非 prerelease，5 平台资产齐（共 10 个 ZIP + `.sha256`）。抽查 windows-x64：ZIP SHA-256 `7de7ed26f86eab1871018dda183296b21f1e07b55a7aa15bbfc446b07bb26588` 与旁车一致，ZIP 内只有 `jitter.exe`（10,034,176 字节，SHA-256 `323e338af484a205c956dcaf4de907f0f36f4b52cf1be3bddaf1a0f8375be67d`）。主分支 CI #50218865119 全绿，发布流水线 #50219289315 全绿。
提交：`baff1de`（fix：修正日志卡片分隔线并支持按任务保存筛选与合并设置）、`69126e2`（chore(release)：prepare v2.1.54）；annotated tag `v2.1.54`。

- **日志列表 UI**：顶层日志组之间的分隔线改为行内留白居中展示，卡片与分隔线上下间距对称；「详情」按钮去掉重复渲染的箭头，文案本身只保留一个 `›`。
- **按任务独立设置**：合并重复记录、结果筛选（全部/成功/失败/跳过）、时间范围按任务 ID 存入 `jitter.logsSettingsByTask`，切换任务自动恢复且互不覆盖；切任务/重置筛选时时间选择器同步显示当前任务范围。旧全局键 `jitter.logsOutcome` / `jitter.mergeLogs` 首次迁移给第一个打开的任务并移除。
- **存储可靠性**：设置表读取做结构归一化并容忍损坏/不可用 localStorage，写入失败不影响当前内存状态；只在值变化时落盘，避免轮询重复写入。
- **测试**：新增 `web/tests/logs-task-settings.test.ts` 覆盖任务间隔离、持久化恢复、旧键迁移与面板切换；`cargo test --workspace` 688 项全绿；前端 `vue-tsc --noEmit`、Vite production build、`vitest` 40 文件 295 项全绿；主分支 CI 与发布流水线全绿。
- **生产实例**：未改动用户正式安装目录，需用户自行替换安装新版。

### 6.0.34 v2.1.53 发布记录（第二轮审计全量修复：数据迁移 / 备份恢复 / 鉴权部署 / 暂停调度 / 前端竞态）

发布：tag `v2.1.53`（2026-12-17 22:03 CST），Release 非 draft、非 prerelease，5 平台资产齐（共 10 个 ZIP + `.sha256`）。抽查 windows-x64：ZIP SHA-256 `6b0707fa79d8fdb514bbe2f98c01208083a985dd875b89e732be78ac2621fd72` 与旁车一致，ZIP 内只有 `jitter.exe`（10,030,080 字节，SHA-256 `d181ff1ff27e844ce7472f52489ff6e1c01519c3e4ae02cd9e09bc5e56b47a7b`）。主分支 CI #50069114735 全绿，发布流水线 #50069660522 全绿。
提交：`d534fbb`（fix：全量修复第二轮审计问题并补齐回归测试）、`746badf`（chore(release)：prepare v2.1.53）；annotated tag `v2.1.53`。

- **数据与恢复**：迁移重试只处理无内容引用的失败行，已有引用但被误标失败的行深度校验后恢复状态，不再用空旧列覆盖 V2 正文；缺失正文改用空串标记并兼容旧哨兵哈希；保留清理按任务条数排除 `notify` 并清理孤儿通知；恢复证据增加 replace 后提交标记，启动恢复只在已提交且现场库有效时 finalize，其余回滚旧库/WAL 并清理 staging。
- **调度与执行**：暂停从明天开始时保留今天计划；恢复按已算好的目标时刻直接排期；启动恢复跳过暂停日；暂停/恢复写库错误不再吞掉；显式 `insecure:false` 生效；重复 `-x/--proxy` 清空旧代理凭据；`$json` 支持标量、属性与 JSON `null`；测试请求超时上限压过 curl 显式超时。
- **安全与部署**：首次开启访问密码仅允许本机（回环或绑定地址本机来源），新增 `jitter auth set --password-stdin`；登录并发尝试原子限额，改密/关密码复用限速；登录门打开时不恢复 401 轮询；systemd 增加 `XDG_CONFIG_HOME=/var/lib/jitter` 并支持 CLI 兜底读取，绑定具体地址时 CLI 控制与健康探测走实际地址；Docker Compose 内外端口统一为 `JITTER_PORT`；修复 HTTPS 443 / 反代无端口 Host 与 Origin 校验；安装脚本强制 SHA-256 校验并等待健康检查，失败打印日志返回非 0；release 流水线增加 tag 与 Cargo/web 版本一致 gate；脚本补可执行位与 `.gitattributes`。
- **前端**：清理日志弹窗范围切换加请求序号并绑定预览范围；数据看板折叠后不再自动查询；日志 store 清理详情缓存并使在途详情响应失效，切换任务立即清旧错误；健康检查关闭默认 GET 重试且旧轮次失败仍计入连续失败；任务排序乐观更新并串行请求、旧响应不回滚新顺序。
- **测试**：`cargo test --workspace` 688 项全绿；前端 `vue-tsc --noEmit`、Vite production build、`vitest` 39 文件 291 项全绿；`bash -n deploy/install-linux.sh` 通过；主分支 CI 与发布流水线全绿。
- **生产实例**：未改动用户正式安装目录，需用户自行替换安装新版。

### 6.0.33 v2.1.52 发布记录（审计修复：鉴权 / 更新重启 / 调度边界 / 前端竞态）

发布：tag `v2.1.52`（2026-12-17 13:49 CST），Release 非 draft、非 prerelease，5 平台资产齐（共 10 个 ZIP + `.sha256`）。抽查 windows-x64：ZIP SHA-256 `0022c114908e236ae4704c8e093498a4cd5024be654013c4706836b9a77e590c` 与旁车一致，ZIP 内只有 `jitter.exe`（10,020,864 字节，SHA-256 `4586b52ac2db330f86c450383bbfb0e04d0a1324f4802b6d92efd087034f1af6`）。主分支 CI #49986150332 全绿，发布流水线 #49986158731 全绿。
提交：`915620e`（fix(ui)：小开关滑块垂直居中并收紧分段控件选中描边）、`04c1c86`（fix：修复鉴权/更新重启/调度与前端竞态并补齐回归测试）、`b28a79c`（chore(release)：prepare v2.1.52）；annotated tag `v2.1.52`。

- **鉴权与自启**：`/api/runtime/identity` 不再对回环请求无条件放行，需已登录会话或正确 nonce（第二实例交接自动携带），`events` 需登录；`jitter auth` 必须显式 `reset`；开机自启模板带的 `--background` 参数被 CLI 接受。
- **更新与重启**：升级安装成功但重启失败返回 `should_shutdown=false`，旧进程不退出；后继进程等锁上限延长到 10 分钟且不再唤醒旧实例后退出；升级后继补 `setsid`/脱离 job 对象；重启/升级沿用原命令行参数与 `JITTER_DB_PATH`；启动后清理所有旧 `.old` 程序副本。
- **调度与数据**：成功判定统一按 `matched`（旧数据 `matched IS NULL` 回退 2xx）；精确时间抖动校验 `HH:mm`；DST 跳过时段解析到之后第一个有效时刻且窗口开始按自然日重新计算；内容迁移重试失败行且持续失败不再空跑 VACUUM；日志 UTF-8 分页保证推进且 `limit` 不被放大；版本比较按 semver 处理预发布数字段与构建元数据；`probe` 兼容缺列旧库且 `--help` 退出 0；非法 `port` 仅忽略该字段不再丢弃整个配置；容器/虚拟网桥网络判定修正。
- **前端**：401 必定进入登录门，恢复带密码备份后先回登录门不再误报失败；弹窗确认失败关闭并显示错误；数据展示手动刷新排队且不被 3 秒去重吞掉；日历、数据库浏览、模板预览、测试台历史/详情、任务编辑/复制/试跑加入请求序号保护；数据库浏览首开不再双请求。
- **测试**：`cargo test --workspace` 672 项全绿；`cargo check --workspace --all-targets` 通过；前端 `vue-tsc --noEmit`、Vite production build、`vitest` 38 文件 283 项全绿（jsdom 冷启动较慢，30s 超时下全绿）；主分支 CI 与发布流水线全绿。
- **生产实例**：未改动用户正式安装目录，需用户自行替换安装新版。

### 6.0.32 v2.1.51 发布记录（默认直连 + TLS 异常断开兼容 + 日志迁移卡死修复）

发布：tag `v2.1.51`（2026-12-17 11:36 CST），Release 非 draft、非 prerelease，5 平台资产齐（共 10 个 ZIP + `.sha256`）。抽查 windows-x64：ZIP SHA-256 `5447bf6d4fd8b01193b40bb989a0eba127c6a84457a7a279dd9dbcd1ac807762` 与旁车一致，ZIP 内只有 `jitter.exe`（10,009,600 字节）。主分支 CI #49968010943 全绿，发布流水线 #49968336220 全绿（macos-arm64 首次被 runner 取消，`gh run rerun --failed` 后五平台全绿）。
提交：`1c7d655`（fix(net)：默认直连并兼容 TLS 异常断开；修复日志迁移卡死）、`088a5e8`（chore(release)：prepare v2.1.51）；annotated tag `v2.1.51`。

- **默认直连**：未配置代理的任务不再读取 `HTTP_PROXY` / `HTTPS_PROXY`，全部直连；需要代理时在对应 curl 显式写 `-x/--proxy`（主请求、通知、前置条件各自独立），`--noproxy '*'` 强制直连；`request_options.proxy = "env"` 仅作为显式跟随环境代理的内部入口保留。
- **TLS 不规范连接兼容**：对端未发送 TLS `close_notify` 就断开（rustls `unexpected-eof`）时，幂等请求（通知 GET 等）自动重试 2 次并带退避；响应正文已完整（`Content-Length` 满足或 `Connection: close` 定界）时按正常结束读取；最终仍失败时错误信息明确提示请求可能已送达。
- **日志迁移卡死修复**：`content_backfill_batch` 在 `id > 游标` 为空时会回头从 0 重扫游标前遗留的待迁移行，并排除 `content_state = 2`；`content_migration` 的 `Ready` 分支不再永久等待，切读写后自动继续压缩历史旧列与回收空间。生产库 4668 条日志已完成压缩，旧正文列清空，WAL 从约 4 MB 降到约 90 KB，每分钟告警消失。
- **测试**：`cargo test -p jitter-core --jobs 1` 全绿；`cargo test -p jitter-app --jobs 1` 155 项全绿；`cargo check --workspace --all-targets` 通过；主分支 CI 与发布流水线全绿。
- **生产实例**：已升级为官方 v2.1.51 构建（pid 94372，`dbOk=true`，12 个任务、10 个 active），升级前备份 `jitter-20261217-115548.db`；「一般联网」「刁钻联网」保留 `--noproxy '*'` 与直连选项，通知默认直连。

### 6.0.31 v2.1.50 发布记录（弹窗单层内边距 + 任务表单延迟挂载）

发布：tag `v2.1.50`（2026-12-16 13:56 CST），Release 非 draft、非 prerelease，
5 平台资产齐（共 10 个 ZIP + `.sha256`）。抽查 windows-x64：ZIP SHA-256 与旁车一致，ZIP 内只有 `jitter.exe`。
主分支 CI #49729347649 全绿，发布流水线 #49729794697 全绿。
提交：`b60f7f1`（fix(ui)：弹窗单层内边距 + TaskForm 延迟挂载）、`82a2f17`（chore(release)：prepare v2.1.50）；annotated tag `v2.1.50`。

- **根因**：antdv-next 默认给 `.ant-modal .ant-modal-container` 24px padding，与我们的
  header/body/footer 24px 叠加成 48px；header 还带 Ant 的 10px 下外边距。设置页再叠侧栏/
  内容/卡片；新增/编辑弹窗标题和表单从距弹窗 48px 开始；手机端容器 24 + header 24 + 内容 14/16。
- **修复**：容器 padding 归零、header margin 归零；body 统一 16 24 24（数据库/运行日志/模板等保留
  自己的工具条 padding）；手机端全屏 Sheet header 横向 16，设置弹窗 16/14。设置窗口侧栏与标题栏
  贴弹窗边缘，内容 24、卡片只留内部 16；创建/编辑/复制任务标题、表单、按钮同一条 24px 轴。
- **复核**：13 类弹窗 + 日志抽屉逐项检查标题/正文/底部/第一块内容坐标；桌面全部单层 24px inset，
  手机 390×844 下 16px（设置内容 14），无横向溢出、无双层 padding；`docs/design/2026-12-16-modal-spacing-audit.md`。
- **Apple 规范判断**：修复前双层 inset 不符合 Apple HIG（应为每层一个内容边距 + 卡片自身内边距）；
  修复后侧栏/标题栏全出血、内容单层 24、分组卡片只有内部 padding，已符合。
- **顺带启动优化**：TaskForm 改为首次打开才挂载，首屏不再生成隐藏弹窗的约 203 个 DOM 节点和表单样式；
  同数据冷启动 TBT 约 0.45–0.56s → 0.36–0.45s、ready 约 0.86–1.02s → 0.74–0.88s（仍有约 0.36–0.45s
  Vue+antdv 启动成本；上一轮 3170 行重负载的 4s+ 冻结已由 v2.1.49 解决）。
- **测试**：前端 38 文件 282 项、typecheck、build、Rust workspace（CI）全通过；创建/编辑/复制/关闭重开、
  中英文设置页签、桌面与手机均手动验证。生产实例 `D:\下载\jitter` 发布时仍为 v2.1.49，全程未重启、未升级。

### 6.0.30 v2.1.49 发布记录（执行记录虚拟列表 + 筛选轮询增量，693 MB 内存专项）

发布：tag `v2.1.49`（2026-12-16 12:42 CST），Release 非 draft、非 prerelease，
5 平台资产齐（共 10 个 ZIP + `.sha256`）。抽查 windows-x64：ZIP SHA-256 与旁车一致，ZIP 内只有 `jitter.exe`。
主分支 CI #49719441859 全绿，发布流水线 #49719842957 全绿。
提交：`e2459aa`（perf(ui)：虚拟列表 + 增量轮询 + 基准/报告）、`b8663c7`（chore(release)：prepare v2.1.49）；annotated tag `v2.1.49`。

- **根因（隔离复现）**：`jitter.logsOutcome=success` + `jitter.mergeLogs=false` 持久化后，
  最大任务约 3170 条日志在启动时全部挂载：旧版 JS heap 428–482 MB、DOM 14.8万–15.1万、
  listeners 6.8k–6.9k、renderer private 747–817 MB（与 693 MB 截图同量级）；
  另外筛选模式下 4 秒轮询每轮重拉 5000 条，即使虚拟化后也让 renderer native 内存约 +16 MB/min 上涨。
  不是对象泄漏：筛选/重置循环后 heap 回到约 28 MB，DOM/listeners 不累积。
- **修复**：按行虚拟列表（可变行高、只挂视口约 13 行）；日志数组 `shallowRef`；
  筛选/时间范围列表轮询改为只拉最新一页并合并（仍每 4 秒轮询、上限仍 5000）；
  行高缓存按查询清空 + 1 万条硬上限；跨标签 scrollTop 同步。
- **结果（同数据/同浏览器）**：截图场景 heap 428.69→21.27 MB（20.2x）、DOM 148,266→3,131（47.4x）、
  listeners 6,809→492（13.8x）、renderer private 746.97→155.97 MB（4.8x）；
  筛选加载场景 481.77→28.89 MB（16.7x）；大列表带来的增量 heap 在截图场景归零、最坏约 94x。
- **长稳**：60 分钟主长稳 heap 斜率 baseline +0.016 / 修复版 +0.004 MB/min，nodes/listeners 在
  首次隐藏弹窗/抽屉加载后保持稳定；20 分钟大列表常驻最终构建：heap 22–28 MB、
  renderer private 157→198 MB（斜率 +1.46 MB/min，与常规页同量级，不再 ~16 MB/min）。
  detachedness 检查：滚动 + 开关 5 次详情后仅比 fresh 多 30 个节点 / 3.4 KB。
- **100x 边界**：总内存 ≤7 MB 物理不可达（`about:blank` renderer private 83.5 MB；
  Jitter 常规页 heap 基线约 24 MB）。100x 只在「大列表增量 heap」口径达到（截图场景归零；
  最坏路径约 94x）。逐项预算与限制见报告。
- **测试**：前端 38 文件 282 项、Rust workspace、typecheck、production build、CI 全通过。
- 详细记录：`docs/design/2026-12-16-frontend-memory-profile.md`；基准脚本 `scripts/frontend-memory-bench.mjs`
  / `scripts/frontend-memory-soak.mjs`；原始数据 `docs/benchmarks/2026-12-16-frontend-memory/`。
  生产实例 `D:\下载\jitter` 全程未重启、未升级、未改数据（发布时仍为 v2.1.48）。

### 6.0.29 v2.1.48 发布记录（设置窗口重做 + 运行日志单滚动 + 全局嵌套滚动清理）

发布：tag `v2.1.48`（2026-12-16 10:15 CST），Release 非 draft、非 prerelease，
5 平台资产齐（共 10 个 ZIP + `.sha256`）。抽查 windows-x64：ZIP SHA-256 与旁车一致，ZIP 内只有 `jitter.exe`。
主分支 CI #49698817432 全绿，发布流水线 #49699254252 全绿。
提交：`f753be3`（fix(ui)：设置窗口重做 / 运行日志单滚动 / 全局嵌套滚动清理）、`94b13f3`（chore(release)：prepare v2.1.48）；annotated tag `v2.1.48`。

- **设置窗口**：改为 macOS System Settings 风格（定高窗口、左侧图标导航、分组卡片）；
  只有当前页签的 `.ant-tabs-content-active` 滚动；手机端切顶部页签，英文页签用 Password / System 收紧；
  切换页签滚动复位；补 safe-area 顶部偏移。
- **运行日志**：弹窗定高，工具栏 / 路径 / 页脚固定，只有 `.log-view` 滚动；切换文件、刷新、重开时回到顶部。
- **全局滚动**：移除 CodeBlock、日志详情 pre、诊断列表/堆栈、设置更新说明、数据库表体的内层 max-height 滚动；
  数据库改为工具条与分页固定、仅表体滚动（保留 sticky 表头）；模板管理桌面分栏 / 手机单滚动。
- **验证**：自动化扫描桌面 / 手机所有弹窗与抽屉，未发现嵌套竖向滚动；中文与英文 390 / 375 宽度设置页签均完整显示。
- **测试**：前端 36 文件 271 项；Rust workspace 655 项；本机 typecheck / test / build 通过。
- 详细复查记录见 `docs/design/2026-12-16-global-ui-audit.md`；生产实例 `D:\下载\jitter\jitter.exe` 全程未重启、未升级、未改数据。

### 6.0.28 v2.1.47 发布记录（Apple 风格界面全局重构）

发布：tag `v2.1.47`（2026-12-16 00:26 CST），Release 非 draft、非 prerelease，
5 平台资产齐（Windows x64 / macOS arm64 / macOS x64 / Linux x64 / Linux arm64，共 10 个 ZIP + `.sha256`）。
抽查 windows-x64：ZIP SHA-256 与旁车一致，ZIP 内只有 `jitter.exe`。
主分支 CI #49586138887 全绿，发布流水线 #49588026851 全绿（macOS runner 排队约 12 分钟后五平台全部构建成功）。
提交：`b778070`（feat(ui)：前端整体重构）、`5870593`（chore(release)：prepare v2.1.47）；annotated tag `v2.1.47`。

- **设计令牌**：`web/src/theme/tokens.ts` 集中浅/深色系统色、字体、圆角、控件高度、阴影、玻璃材质与动效，
  通过 antdv-next ConfigProvider 的 `token` / `components` / `darkAlgorithm` 统一下发，并同步导出 CSS 变量；
  `web/src/theme/appearance.ts` 管 system/light/dark 与持久化。
- **界面与响应式**：毛玻璃顶栏与浮层、统一面板/卡片/弹窗/抽屉材质；任务卡操作重排、日志详情按钮；
  <=980px 单栏 +「任务 / 执行记录」切换；<=640px 复杂弹窗全屏 Sheet；移动端抽屉全宽；safe-area 适配。
- **交互**：任务拖拽排序改用 Pointer Events（触屏可用、1:1 跟随、动量投影、80ms 静默归零、
  `lostpointercapture` 与窗口级兜底）；键盘可达、焦点环、`prefers-reduced-motion/transparency/contrast`。
- **测试**：前端 36 文件 271 项（新增主题令牌 / CSS 变量覆盖测试）；Rust workspace 655 项；
  本机 `vue-tsc`、Vite production build、`cargo +1.100.0 test --workspace --jobs 1` 均通过。
  （本机 `rust-toolchain.toml` 固定的 `stable` 工具链缺 cargo 组件，故显式使用已安装的 1.100.0。）
- **验证**：隔离开发实例实测 1440/1024/768/375 宽度、浅/深色、移动端 Sheet、任务拖拽（鼠标与触屏）与抽屉全宽；
  生产实例 `D:\下载\jitter\jitter.exe`（3000 端口）全程未重启、未升级、未改数据。
- 详细审查与设计说明见 `docs/design/2026-12-15-apple-design-refresh.md`。

### 6.0.27 v2.1.45 发布记录（访问密码 / 服务管理 CLI / Linux 部署）

发布：tag `v2.1.45`（2026-12-14 13:01 CST），Release 非 draft、非 prerelease，
5 平台资产齐（windows-x64 / macos-arm64 / macos-x64 / linux-x64 / linux-arm64，
每个 ZIP 87–90B 的 `.sha256` 旁车文件）。抽查 linux-x64：sha256 与旁车一致，ZIP 内只有 `jitter`。

- **访问密码**（可选，默认关；不开时行为与 2.1.44 一致）：
  `jitter-core/src/auth.rs`（Argon2id、会话校验/续期、模式缓存）+ `jitter-app/src/auth.rs`
  （Cookie、`require_session` 中间件、6 个接口、按 IP 退避限速）+ 设置页「访问密码」tab。
  30 天滑动会话、HttpOnly/SameSite=Strict、库里只存 `SHA-256(token)`、绑定来源 IP。
- **服务管理**：`jitter start/stop/restart/status`；后台启动 `setsid` 脱离终端；
  本地控制走回环 HTTP + 运行时文件 nonce；SIGTERM 走优雅关停；页面「重启 Jitter」。
- **部署**：`--port/--host`（显式端口时关闭自增）、Host 放行内网域名 + `allowedHosts`、
  `deploy/`（systemd unit、服务器配置档、安装脚本、手册）、Docker 非 root。
- **修复的 9 个复查问题**见 `docs/design/2026-12-11-lan-access-review.md`，
  其中最重要的是「恢复备份后密码模式缓存不刷新」（会锁死或让鉴权失效）与
  「鉴权路径同步查库」（改走 `db::blocking`）。
- 测试：workspace 650 项（新增 core 12 + app 8 + 控制通道/迁移用例）；
  前端 265 项；Linux 实机冒烟 36 项（start/status/restart/stop、SIGTERM、密码全链路、
  备份恢复、`auth reset`）；CI ubuntu-latest 与 windows-latest 全绿。

### 6.0.26 v2.1.44 发布记录（执行详情一键复制）

- 新增 `components/common/CopyButton.vue`：优先 `navigator.clipboard.writeText`，
  失败降级 `document.execCommand('copy')`，复制后 1.5s 内显示「已复制」。
- `CodeBlock.vue` 增加可选头部条（语言标签 + 复制按钮），默认 `copyable`，复制的是
  展示出来的文本（JSON 为排版后的）；空内容不渲染按钮。日志详情里的请求头/请求体/
  响应头/响应体、试跑对话框的响应体都因此获得一键复制。
- `LogDetailDrawer.vue` 的请求行（方法 + URL）、错误信息、通知请求/错误也加了复制按钮。
- i18n：`common.copy` / `common.copied` / 新增 `common.copyContent`（中英双语）。
- 测试：`tests/code-block.test.ts` +5、`tests/log-detail-drawer.test.ts` +4（共 264 条全绿）；
  另用 Playwright 实机验证：请求头 / 响应头 / 响应体（排版后 JSON）/ 请求行复制内容与
  界面一致、按钮显示「已复制」、无页面异常。无 schema / 后端改动。

### 6.0.25 v2.1.43 发布记录（托盘双击直接开浏览器）

- 用户反馈：开着多个浏览器时，双击托盘图标有时没反应——原来的「SSE 激活 + 等页面 ack」
  在多浏览器/多窗口下会 focus 到一个用户注意不到的标签，看起来像没响应。
- 改为：左键双击托盘图标**直接**用系统默认浏览器打开 `http://127.0.0.1:<端口>`，
  不做任何「是否已有页面」判断，每次双击开新标签页（`tray.rs`：`TrayAction::OpenBrowser`）。
- 保留：托盘菜单「打开界面」、以及「重复启动 exe」的交接，仍走 `reveal_primary_window` 激活协议。
- 测试：`tray::tests::left_double_click_opens_browser`；`cargo test -p jitter-app` 142 条全绿；
  无 schema/数据变更。

### 6.0.24 v2.1.34 数据展示任务（声明式模板看板）

- **定位**：任务多一个 `view_enabled` 开关。开启后，最近一次「判定成功」（`logs.matched = 1 AND error IS NULL`）的响应体会被一份**声明式 JSON 模板**渲染成：任务卡上的 1–3 个指标徽标 + 右栏顶部的看板。「立即查询」对这类任务**不弹二次确认**。
- **核心文件**：
  - `rust/crates/jitter-core/src/view.rs`：模板解析/校验、路径取值（`$.a.b`、`[0]`、`[*]`、`[key=value]`）、12 种格式化、6 种块（kpi/fields/table/status/trend/text）、`compare: prev_success`、趋势点、自动推断、4 个内置模板。
  - `rust/crates/jitter-core/src/db.rs`：`view_templates` 表、`tasks` 新增 4 列（`view_enabled/view_template_id/view_template/view_card_fields`）、`success_log_samples`、模板 CRUD、内置模板 seed。
  - `rust/crates/jitter-app/src/api.rs`：8 个新路由（看板/预览/模板 CRUD/另存为/恢复内置/自动推断）、`task_view` 注入 `view_card`。
  - `web/src/components/view/**`、`web/src/api/view.ts`、`web/src/types/view.ts`、`web/src/stores/view.ts`。
- **不能踩的约束**：
  1. **正文一定走内容寻址**（`load_log_content`），不要 `SELECT response_body`——阶段 8/9 迁移后旧列可能是 NULL。读不出来时 `success_log_samples` 会自己回退旧列并跳过该条。
  2. **样本只取 matched=1**；最近一次失败时看板显示上一次成功的数据并置 `stale`。
  3. **百分比**：先算 `used/limit*100` 再 `{:.2}`，不要先 round 再 format（两次舍入会漂）。
  4. **时区**：`start`/`reset_at` 是 UTC（带 Z）要转本地；`current_window.end` 是**已经格式化好的本地串**，再转一次就错 8 小时。
  5. **性能护栏**：列表里只给前 20 个展示任务算徽标（`VIEW_CARD_CAP`），结果按 `task_id + 最近成功日志 id + 模板 token` 缓存 5 秒；看板每 10 秒拉一次。
  6. **刷新语义（只针对展示任务）**：打开页面/选中任务→**立即执行一次查询**；可见且选中→按右侧间隔（10/30/60/300 秒）**反复执行查询**；页面不可见/关掉→界面零请求（任务本身仍按计划跑）；切回前台→补查一次。自动查询是静默的：不弹确认、不清空旧数据、失败保留旧值。**停用/暂停中的任务不自动查询**（只能手动刷新或立即查询）；「刷新」按钮=立即查询一次。
  7. **模板 JSON 直接写在任务里**（前端任务表单第 6 段，保存时随任务落库，不依赖模板库）；模板库只是「片段收藏」，可一键导入。内置模板**只放 3 份通用的**（自动推断 / 键值列表 / 数据表格）；「璇玑额度」这类具体接口模板不内置，由用户点「插入示例」自己加。`view::BUILTIN_TEMPLATE_REVISION` 管内置模板的刷新（自建模板永远保留）。
- **验证**：`cargo test -p jitter-core --test view`（28 项，含真实 `/v1/quota` 夹具逐字断言）+ `cargo test -p jitter-core --test db`（41 项）+ `bun run test`（33 个文件 244 项）。
- **界面细节（按用户反馈定的）**：
  - 看板面板不吃 `flex:1`（`styles.css` 里 `.column > .panel.data-view-panel { flex: 0 1 auto; max-height: 62% }`），内容多时面板内部滚动，不再把「执行记录」挤到屏幕外；
  - 面板正文有 16px 左右内边距；
  - 表格里**百分比单独成字段**（`percentText`，前端 13.5px 粗体主色），`used / limit` 降为次要小字；对比箭头也挂在百分比上；
  - 模板字段支持**副行** `subPath` / `subFormat` / `subPrefix`：每个窗口列下面直接显示自己的重置时间，不再单独占一列；\n  - 数字单位可选：字段加 `"tokenUnit"` 后 `token` / `used_of_limit` 按中文输出。取值：`zh`（自动 亿/千万/万/千）、`ge`/`个`（原始整数）、`qian`/`千`、`wan`/`万`、`qianwan`/`千万`、`yi`/`亿`；不写仍是 K/M/B（向后兼容）。中文单位不加千分位（`7164万`、`3.12亿`）；`ge` 保留千分位。
  - **静默降级**：字段取不到值→该格显示 `—`；表格没行/路径不是数组、趋势点不足 2 个、卡片徽标取不到值→**对应块直接不显示**；界面不再提示「缺少某数据 / 路径不存在 / 统计中」。只有响应体整体解析失败这类真正的错误才留提示。
  - **三层兜底（模板永不影响主流程）**：①后端渲染包 `catch_unwind`（`guard_view`），panic 只降级成空看板并写 error 日志；②前端 `normalizeTaskView` 把所有字段收敛成安全类型，组件对 rows/items/points 再做防御；③`resolve_never_panics_on_hostile_data` 用脏数据×合法模板×极端时区做回归。
  - **内置模板只有 3 份通用的**（自动推断 / 键值列表 / 数据表格）；「璇玑额度」不内置，任务表单里「插入示例」一键填入 + 5 句话填写说明。内置模板内容改动时 bump `view::BUILTIN_TEMPLATE_REVISION`，启动会先清旧内置再写新的（自建不受影响）。
- **手工验证**：起 `scripts/dev-instance.ps1` → 新建任务，URL 指向公司网关 `/v1/quota`（或本地 mock `http://127.0.0.1:3999/v1/quota`）→ 表单第 6 段开启「数据展示」、模板选「璇玑额度」→ 点「立即查询」→ 任务卡出现 `flash 1.81%` 徽标，右栏出现「模型 × 5h/本周/本月」表格。
- **已知限制**：模板 `models` 里写死的模型名来自实测（`deepseek-flash` / `deepseek-v4-pro` / `glm-5.3-flash`）；公司改模型名时过滤会回退成「显示全部」并给 warning。
- **同轮修复的既有 bug（重要）**：V2 写入模式（正文只存内容寻址、旧列为 NULL）下，压缩前的「新旧一致」校验要求 `NULL == Some(...)`，于是每一行新日志都会被判成不一致、标记 `content_state = 2`，之后**详情正文与看板数据全部读不出来**。修法：
  1. `content_matches_legacy` 只比较「旧列确实有内容」的字段（旧列为 NULL 视为无可保护、算一致）；
  2. 新增 `load_log_content_resilient`：信任标记读不到时，做一次深度校验（逐字节重算哈希）再读，给历史上已被误标的行兜底；
  3. `get_log` / `success_log_samples` / `view_sample_for_log` 都改走宽松读取，最后才回退旧列。
  回归测试：`tests/content_storage.rs` 的 `v2_rows_are_not_marked_failed_by_compaction` 与 `rows_falsely_marked_failed_are_still_readable`。

### 6.0.23 v2.1.33 发布记录（试跑对话框的节假日选项）

- 提交：`71241ce`（fix(testbench)：补上节假日就绪状态）、`e3e9a34`（chore(release)：prepare v2.1.33）；annotated tag `v2.1.33`。
- 现象：用户明明有当年节假日数据（顶栏显示「工作日」、设置里数据齐全），但「试跑 curl → 模拟执行条件 → 执行日期类型」里「仅工作日 / 仅休息日」被禁用，还提示「节假日数据未就绪」。
- 根因：`ConditionFields` 用 `holidayReady` 决定是否禁用，`TaskForm` 传了这个 prop，**`TestBenchDialog` 漏传**（`undefined` → falsy → 永久禁用）。不是数据问题，是组件装配漏了一个 prop。
- 修法：`TestBenchDialog` 补 `:holiday-ready="holidayReady"`，其中 `holidayReady = computed(() => app.holiday?.hasCurrentYear === true)` —— 与 `TaskForm` 完全同一份判断。
- 测试：新增 `tests/testbench-holiday.test.ts`（挂载真实对话框 + 真实 `ConditionFields`，data ready 时无「未就绪」且单选可用；数据缺失时禁用并提示）。已确认**去掉 prop 后该用例会红**，避免写成永远通过的假测试。
- 验证：`vue-tsc` 通过；前端 30 文件 **225 项测试**全绿；隔离开发实例（3113，独立 `.tmp` 库）里拉取节假日数据（`hasCurrentYear: true`）后实测：选项可点、选中「仅工作日」出现「依据中国法定节假日数据…」提示；生产实例全程未动。
- 发布：CI #47323256833（<https://github.com/wenzo001/jitter/actions/runs/47323256833>）全绿；发布流水线 #47324190224（<https://github.com/wenzo001/jitter/actions/runs/47324190224>）一次全绿。
- Release 非 draft、非 prerelease，发布时间 `2026-12-04T11:24:46Z`：<https://github.com/wenzo001/jitter/releases/tag/v2.1.33>；10 个资产，Windows 包 3,786,851 字节，sidecar SHA-256 `14252d1e…1959` 与实际一致，ZIP 只含 `jitter.exe`。

### 6.0.22 v2.1.32 发布记录（任务卡灰化 + 状态标签）

- 提交：`8ea1418`（feat(task-card)：停用与暂停的任务整卡灰化并加状态标签）、`a5c1d85`（chore(release)：prepare v2.1.32）；annotated tag `v2.1.32`。
- 需求：用户复制出一个新任务后，不知道它没启动 —— 复制出来的任务默认 `status=stopped`（`TaskForm` 的 copyDraft 分支，避免立刻产生真实请求），但卡片和启用中的任务长得一模一样，只有脚注一行小字「调度已停用」。
- 改动：
  - 卡片标题行加状态标签：**已启用**（绿）/ **执行中**（蓝）/ **暂停中**（橙）/ **已停止**（灰）。
  - 停用 / 暂停的卡片**整卡灰化**（`#e6e9ee` 底 + 左侧灰条 + 文字转灰），暂停额外用琥珀色左边条区分；「立即执行」按钮在非启用态降级为默认按钮，避免蓝色主按钮破坏「没在跑」的观感。
  - 状态判定抽成纯函数 `utils/taskStatus.ts::taskStatusKind`（优先级：执行中 > 暂停中 > 已停止 > 已启用），`TaskCard` 改用 `props.now` 计算，暂停到期会自动回到「已启用」。
  - 新增 5 个单测（`tests/task-status.test.ts`）：停用优先、执行中优先、暂停区间内/未开始/已结束、无暂停。
- 验证：`vue-tsc` 通过；前端 29 文件 **223 项测试**全绿；在隔离开发实例（3111/3112，`.tmp` 独立库）里造了启用/暂停/停用三种任务，中英两种语言截图确认灰化与标签；生产实例全程未动（`/api/health` 一直 200）。
- 发布：先推 main 跑 CI #47262849945（<https://github.com/wenzo001/jitter/actions/runs/47262849945>）全绿，再打 tag。发布流水线 #47263534573（<https://github.com/wenzo001/jitter/actions/runs/47263534573>）一次全绿。
- Release 非 draft、非 prerelease，发布时间 `2026-12-04T04:06:26Z`：<https://github.com/wenzo001/jitter/releases/tag/v2.1.32>；10 个资产（5 ZIP + 5 `.sha256`），Windows 包 3,786,702 字节，sidecar SHA-256 `a08dfa8c…c4d5` 与实际一致，ZIP 只含 `jitter.exe`。

### 6.0.21 v2.1.31 发布记录（URL 里不合规的字符全部编码）

- 提交：`19fffa8`（fix(url)：编码 URL 里所有不符合 RFC 3986 的 ASCII 字符）、`7730990`（chore(release)：prepare v2.1.31）；annotated tag `v2.1.31`。
- 起因：用户生产环境的打卡通知（上班 / 下班）连续失败。**排障结论：不是编码问题** ——
  通知日志里 `response_status=412`，响应正文是 `{"isSuccess":false,"result":{"error":"title and body is necessary"}}`，
  即 notifyme 服务端要求 `title` 与 `body` **同时存在**，而用户编辑 URL 时把 `body` 参数删掉了。
  请求确实发出去了（能拿到 nginx + 业务 JSON 响应就说明请求行合法），编码链路没有故障。
  处理：把 `body` 参数补回两条任务的 notify curl（`body=上班成功` / `body=下班成功`，与历史成功记录一致），
  走 `PUT /api/tasks/:id` 更新并做了「保存前后全字段 diff」，除通知相关字段外无任何变化。
- 但排障中发现编码确实有一个**真实的 ASCII 漏洞**：`encode_url_for_request` 原本对
  「全 ASCII」的 URL 直接原样返回，于是空格、`|`、`{`、`}`、`^` 这些不符合 RFC 3986 的字符不会被编码。
  后果：`http::Uri` 解析失败 → 环境代理被静默跳过（请求直连）；部分网关直接 400/拒绝。
  修法：快速路径改成「每个字符都符合 RFC 3986 才原样返回」，`Url::parse` 之后再补一遍
  `percent_encode_invalid_ascii`（幂等，`%XX` 与 `[` `]` 不动）。
- 测试：新增 `invalid_ascii_characters_are_encoded`（空格 / `|` / `{}` / 幂等 / 合规 URL 零改动）；
  既有 `chinese_query_is_encoded_only_at_request_time`、`url_encoding_is_idempotent`、
  `unparsable_urls_still_get_their_chinese_encoded` 全部保持通过。
- 发布：先推 main 跑 CI #47253327018（<https://github.com/wenzo001/jitter/actions/runs/47253327018>）确认前端 + Ubuntu + Windows Rust 门禁全绿，再打 tag。发布流水线 #47254589873（<https://github.com/wenzo001/jitter/actions/runs/47254589873>）一次全绿，五平台构建成功。
- Release 非 draft、非 prerelease，发布时间 `2026-12-04T02:54:10Z`：<https://github.com/wenzo001/jitter/releases/tag/v2.1.31>；共 10 个资产（5 个 ZIP + 5 个 `.sha256`），Windows 包 3,785,404 字节。
- 本机复验：Windows 包 sidecar SHA-256 与实际一致（`68faa9b5…d44b`），ZIP 成员只有 `jitter.exe`。
- 本地验证：Rust 全工作区 568 项测试全绿；本机已安装 v2.1.31（PID 23404），开机自启保持开启。
- 经验：**通知发失败先看 `logs` 的响应正文**（执行记录 → 详情 → 通知 → 响应正文），
  412/400 这类业务错误在正文里写得比状态码清楚得多；不要一上来就怀疑编码。

### 6.0.20 v2.1.30 发布记录（托盘自启同步 + 双击秒开页面）

- 提交：`f128010`（fix(tray)：同步开机自启状态并让托盘唤醒秒开页面）、`1a1f839`（chore(release)：prepare v2.1.30）、`35e9b74`（test(executor)：锁住通知与前置判断 curl 的中文 query 编码）；annotated tag `v2.1.30`。
- 改动内容：
  - **开机自启状态双向同步**。runtime 广播 `system/autostart` 事件：Web 端切了设置页开关 → 托盘菜单的勾选立刻跟着变；托盘里改了 → 设置页的开关自动刷新（复用页面已有的 SSE 连接，不新增连接）。
  - **托盘事件走独立通道**。`ActivationHub` 增加 `system` 广播通道给托盘用；**踩过的坑**：托盘若订阅页面 SSE 通道，会把「页面订阅数」算成 1，导致「没有页面就立刻开浏览器」的快速路径永远不生效（第一版就是这么写的，实测 activate 仍要 824ms）。拆开通道后降到 ~2ms。
  - **双击打开页面不再空等**。没有页面订阅 SSE 时直接判定可回退系统 opener；`/api/runtime/activate` 端点同样加快速判定（实测 824ms → 2ms）。
  - **打开浏览器改用 `ShellExecuteW`**（`windows-sys` 的 `Win32_UI_Shell`），不再走 `cmd /c start`：少一次进程中转，无控制台环境下 `start` 偶发不生效的问题一并消失；失败时写 `tracing::warn!`。
  - 唤醒加进程内防重入标记（`REVEAL_IN_FLIGHT` + Drop 复位），连续双击不会打开多个标签。
- 本机端到端复验（全部实测，不是推断）：SSE 收到 `{"type":"system","scope":"autostart",...}`；托盘日志出现「开机自启状态已同步: false / true」；Playwright 观察设置页开关随外部切换实时变化（关闭 → 开关变灰，opening → 开关恢复）；`/api/runtime/activate` 无页面时 2ms 返回 `openerAllowed:true`；`ShellExecuteW` 返回 42（>32 即成功），默认浏览器确实被拉起。
- 中文 URL 编码的全局复查（用户提问触发）：`curl_parser::encode_url_for_request` + `executor::perform_request` 仍是**唯一出站出口**，主请求 / 通知 / 前置判断 / 试跑 / 测试台五条路径全走它，**实现上没有漏**；缺的是测试覆盖 —— 原先只有主请求有端到端用例，本次补了通知与前置判断两条（`tests/executor.rs` 新增 `spawn_request_line_log` 逐条记录请求行），并锁住「发出去的是 `%E4%B8%AD%E6%96%87`、任务与执行记录里仍是中文」两条断言。请求体与请求头里的中文不编码（body 按 UTF-8 原样发）。
- 发布：先推 main 跑 CI #47080523140（<https://github.com/wenzo001/jitter/actions/runs/47080523140>）确认前端 + Ubuntu + Windows Rust 门禁全绿，再打 tag。发布流水线 #47081624522（<https://github.com/wenzo001/jitter/actions/runs/47081624522>）第一次跑时 **macos-arm64 作业被取消**（macOS runner 被回收），`gh run rerun --failed` 重跑该作业后五平台全绿。
- Release 非 draft、非 prerelease，发布时间 `2026-12-03T10:04:29Z`：<https://github.com/wenzo001/jitter/releases/tag/v2.1.30>；共 10 个资产（5 个 ZIP + 5 个 `.sha256`），Windows 包 3,785,503 字节。
- 本机复验：下载 Windows 包后 sidecar SHA-256 与实际一致（`60de570f…844a`）；ZIP 成员只有 `jitter.exe`；解包出来的 exe 能正常启动并按单实例协议退出；匿名 Range 请求返回 206（Content-Length 1024）。其余四个平台的 sidecar 与 ZIP 未在本机逐个下载复验。
- 本地验证：Rust 全工作区 567 项测试全绿（jitter-core 427 + jitter-app 140）；前端 28 文件 218 项测试全绿；`vue-tsc` 通过；Vite production build 通过。
- 已知影响：无 schema 变更、无存量数据迁移，老任务升级后直接生效。托盘唤醒在「页面刚断线、EventSource 正在重连」的极小窗口内可能多开一个标签（此时页面订阅数为 0）。

### 6.0.19 v2.1.29 发布记录（日志正文去重 + 中文 URL 自动编码）

- 提交：`e39a6ed`（feat(storage)：存一份日志正文并把历史重复内容清掉）、`0cc24b0`（fix(url)：发请求前把 URL 里的中文 percent-encode）、`abeb9e3`（chore(release)：prepare v2.1.29）；annotated tag `v2.1.29`。
- 先推 main 跑 CI #47060961171（<https://github.com/wenzo001/jitter/actions/runs/47060961171>）确认前端 + Windows + Ubuntu Rust 门禁全绿，再打 tag。发布流水线 #47061798659（<https://github.com/wenzo001/jitter/actions/runs/47061798659>）全绿，五平台构建成功。
- Release 非 draft、非 prerelease，发布时间 `2026-12-03T07:58:36Z`：<https://github.com/wenzo001/jitter/releases/tag/v2.1.29>；共 10 个资产（5 个 ZIP + 5 个 `.sha256`），Windows 包 3,784,019 字节。
- 本机复验（上一版因网络不通没能做的项这次补上了）：下载 Windows 包后 sidecar SHA-256 与实际一致（`3eb75d5a…19fb`），ZIP 成员只有 `jitter.exe`，符合发布契约；其余四个平台的 sidecar 与 ZIP 未在本机逐个下载复验。
- 本地验证：Rust 全工作区 561 项测试全绿（含内容存储 18 项、执行器 28 项）；前端 28 文件 215 项测试全绿；`vue-tsc` 通过；Vite production build 通过。
- 审查中发现并修掉的问题：GC 的 `NOT IN (SELECT …)` 混进了可空列（`request_versions.request_body_hash`），子查询里有 NULL 会让条件恒为 NULL、正文永远不回收（已加 `IS NOT NULL` 过滤并补回归用例）；压缩读不出新结构的行原本既不压缩也不标记失败，会被反复重试拖住整批（现在标记 `content_state=2` 并保留旧列）；worker 在「没有进展但仍有剩余」时会空转（改为退避重试）；诊断探针读最近执行记录时改从请求版本表取地址，并对没有该表的旧库自动回退。
- 已知影响：压缩后旧版 Jitter 打开这个库看不到已压缩日志的正文（正文只在内容寻址结构里）；这是「把历史重复内容移除」的既定代价，schema 未变、`SCHEMA_VERSION` 仍为 1。

### 6.0.16 执行记录的查询条件条重做（v2.1.28）

- 查询条件从标题行里拆出来，独立成 `.logs-filters` 一条：`var(--bg)` 浅底 + 下边框，和下面的日志列表明确分层。标题行只留标题/调度信息 + 视图操作（合并重复记录、清理本任务日志、刷新），操作按钮统一靠右（`.panel-actions-end`）。
- 条件条左右分布：左侧「结果」分段控件（全部 / 只看成功 / 只看失败 / 只看跳过），右侧「时间范围」RangePicker + 重置 + 匹配条数。外层 `justify-content: space-between`，够宽时两组分别贴左右边；面板窄到约 600px 以下时右侧整组换行并自然左对齐，标签与控件包在 `.logs-filter-field` 里一起换行，不会再出现「标签留一行、控件掉一行」。
- RangePicker 固定 252px 宽 + `size="small"`，不再忽宽忽窄把后面的按钮挤走；时间选择口径不变（分钟级 `YYYY-MM-DD HH:mm`，后端仍转开区间）。
- 「清除时间范围」改为「重置」，一次清掉结果口径 + 时间范围；结果口径切换的重载从 `watch(() => logs.outcome)` 移到 `onOutcomeChange` 里直接触发，重置只发一次请求。
- 匹配条数从标题下的元信息挪到条件条右侧（「筛选出 N 条」）；时间检索期间元信息不再显示「仅显示最近 N 天」，避免和「时间检索绕过保留窗口」自相矛盾。
- 文案：删除不再使用的 `logs.rangeClear` / `logs.rangeActive` / `logs.rangeEarliest` / `logs.rangeNow`，新增 `logs.filterLabel` / `logs.rangeLabel` / `logs.resetFilters`，中英同步。
- 顺带修既有偶发失败：`refresh-race` 里两个整棵挂载 App 的用例在 28 个并行 jsdom 环境下会顶到默认 5s 上限（本次新增日期控件后更容易命中，基线连跑 3 次全绿、改后 4 次挂 2 次），给这两个用例加 20s 超时上限，断言未改。
- 验证：`vue-tsc` 通过；前端 28 文件 215 项测试连跑 3 次全绿；Vite production build 通过；vite dev + Playwright 在 1440 / 1120 两种宽度、中英两种语言下实测，覆盖默认态、只看失败的筛选态、重置与条数显示，未见裁切或错位。
- 发布：提交 `806b84016ddf884fc88493d63a59df1db2211d4e`，annotated tag `v2.1.28`；先推 main 跑 CI #89（<https://github.com/wenzo001/jitter/actions/runs/46807691368>）确认 Windows + Ubuntu Rust 门禁全绿，再打 tag。发布流水线 #59（<https://github.com/wenzo001/jitter/actions/runs/46809400374>）全绿，五平台构建成功。Release 非 draft、非 prerelease，发布时间 `2026-12-02T04:26:36Z`；共 10 个资产（5 个 ZIP + 5 个 `.sha256`），名称与字节数经 Release API 核对（Windows 包 3,768,589 字节）。
- 未复验项：本机 GitHub 下载通道（`github.com/.../releases/download` → `objects.githubusercontent.com`）仍然不通（node fetch `fetch failed`，连续 40 次重试全失败），ZIP 哈希、ZIP 完整性与成员名、匿名 Range 请求**未在本机复验**；网络恢复后需补 sidecar SHA-256 与 Range 206 校验。

### 6.0.15 日志时间范围检索（v2.1.27）

- 日志面板新增分钟级时间范围选择（Ant Design RangePicker，`YYYY-MM-DD HH:mm`，`show-time` 只到分钟），与「结果筛选」取交集；下方显示当前范围摘要，选中后出现「清除时间范围」，清空回落到默认检索。中英文案同步补齐（`logs.range*`、`logs.loadMoreMatches`、`logs.allMatchesLoaded`）。
- 时间范围查询**绕过 300 条上限与保留窗口**：`from`/`to` 以毫秒时间戳下发，后端向下取整到分钟；`to` 转成开区间（`executed_at < to + 60s`），只填一端也成立。参数非数字、负数、`to + 60s` 溢出 i64、`from > to` 均返回 400 且文案指明是哪个参数。
- 时间范围检索**按页加载**（单页 500 条，`db::list_log_summaries_between` / `count_log_summaries_between`），前端点「加载更多」可一直取到全部匹配，「已显示加载数 / 匹配总数」实时可见；`matched_total` 只在首页回报。普通结果筛选维持原口径（5000 条一次取全），默认仍为 300 条。
- 新增索引 `idx_logs_notify_parent (kind, parent_log_id, executed_at DESC, id DESC)`（建表与 `migrate` 两处），`list_notify_summaries` 改为按 500 一条 SQL 分块，避开 SQLite 变量上限；父行通知聚合由原来的 `find` 线性扫描改成按 `(executed_at, id)` 取最新的哈希查找，长列表不再 O(n²)。
- 验证：前端 28 个文件 **215 项测试**（新增 5 项：分钟级选择、范围+筛选组合查询、内置清空不报错、清除后恢复默认、按页加载到全部匹配）、`vue-tsc`、Vite production build 通过；`jitter-core` **414 项测试**全绿（新增时间区间取交集与索引存在性断言）。本机无法编译 `jitter-app`（`build.rs` 嵌 Windows 图标需 `reg.exe` 定位 SDK，被本机沙箱程序黑名单拦截），该部分由流水线覆盖。
- 发布：提交 `8bdea0a98e3342b8f279f781a14107bab05c06d1`，annotated tag `v2.1.27`；先推 main 跑 CI #87（<https://github.com/wenzo001/jitter/actions/runs/46552641474>）确认 Windows + Ubuntu Rust 门禁全绿，再打 tag。发布流水线 #58（<https://github.com/wenzo001/jitter/actions/runs/46554064850>）全绿，五平台构建成功。Release 非 draft、非 prerelease，发布时间 `2026-12-01T01:36:14Z`；共 10 个资产（5 个 ZIP + 5 个 `.sha256`），名称与字节数经 Release API 核对。
- 未复验项：本机 GitHub 下载通道（`github.com/.../releases/download` → `objects.githubusercontent.com`）当时不可达，ZIP 哈希、ZIP 完整性与成员名、匿名 Range 请求均**未在本机复验**，与前几版不同；网络恢复后需补一遍 sidecar SHA-256 与 Range 206 校验。

### 6.0.14 升级交接与启动恢复（v2.1.26）

- 修复 Windows 单实例 mutex 句柄泄漏：`CreateMutexW` 返回“已存在”句柄时立即 `CloseHandle`，旧进程退出后新进程可以重新抢锁；真实 Win32 回归测试验证句柄释放。
- 升级成功不再直接 `process::exit`，改为 300ms 后触发 `quit_token`，走现有优雅关停：停止调度、取消并等待在途任务、写日志、关闭 SSE、删除 runtime、释放锁。
- 新进程记录锁等待与交接失败原因；已有实例健康检查失败、runtime 缺失/不可读或身份不符时，重新尝试获取实例锁，不再把身份不符当成交接成功。
- 启动恢复改用 `plan_schedule_recovery`：未来 `next_run_at` 原样保留；容差内到点执行；超过容差写 missed 日志并安排下一次，不补跑。
- missed 日志与计划推进在同一事务中提交，日志失败会回滚计划更新；启动恢复/sweep 在事务前预留 generation，较新的未安装计划不会被旧 committed plan 覆盖。
- 验证：Rust workspace 全绿；前端 28 个文件共 210 项测试、`vue-tsc` 与 Vite production build 通过。隔离实测 v2.1.25 → v2.1.26 自动升级成功，新进程约 0.4 秒就绪，任务的未来 `next_run_at` 原样保留。
- 发布：提交 `90f136a0347994870110c97b4ba485fb1d3692d2`，annotated tag `v2.1.26`；流水线 <https://github.com/wenzo001/jitter/actions/runs/46374124809> 全绿，五平台构建成功。Release 非 draft、非 prerelease，发布时间 `2026-11-30T07:34:06Z`；10 个资产通过 sidecar SHA-256、ZIP 完整性与成员名校验，匿名 Range 请求均返回 HTTP 206。
- Windows 包：`.tmp/release-v2.1.26/remote/jitter-windows-x64.zip`（3,763,375 字节），ZIP SHA-256 `54b2755baf99d125bb4c30aaf336dd84e735d520a4de974aa0ed66f805bf6684`；`jitter.exe` 8,990,208 字节，SHA-256 `bae68d0483cd661bccc6c9f35e5c521286b8376cd809e4d69fb57945e4acc2b5`。
- 生产实例未在本次修复中重启或升级；上述升级复现全部使用 `.tmp` 隔离副本。

### 6.0.13 表单校验错误可感知（v2.1.25）

- curl 多目标错误改为可执行提示：说明 URL 可能有未加引号空格或重复 curl，并给出单引号 / `%20` 写法；补有引号与编码 URL 的正向测试。
- 任务保存解析错误返回稳定 `code=TASK_CURL_INVALID` 与 `field`，覆盖主请求 `curl`、通知 `notifyCurl`、前置检查 `condCurl`；旧客户端仍只读 `error` 文案。
- 前端将错误写入对应字段：输入框标红、字段下显示原因、自动滚动聚焦；主请求不再误聚焦“试跑”按钮，Ant 隐藏测量 textarea 也不会被选中。
- 保存请求期间切换模式或关闭通知/条件导致字段被隐藏时，错误回退到对话框顶部，并在下一帧滚动、聚焦 alert。
- 验证：Rust workspace 全绿；前端 28 个文件共 210 项测试通过，`vue-tsc` 与 Vite production build 通过。真实浏览器点击验收因 Qoder 内置浏览器面板未打开而未完成。
- 发布：提交 `1f88956cd6e3a54c7cac66553947df2eb4a4e57c`，annotated tag `v2.1.25`；流水线 <https://github.com/wenzo001/jitter/actions/runs/46353071585> 全绿，五平台构建成功。Release 非 draft、非 prerelease，发布时间 `2026-11-30T04:29:12Z`；10 个资产通过 sidecar SHA-256、ZIP 完整性与成员名校验，匿名 Range 请求均返回 HTTP 206。
- Windows 包：`.tmp/release-v2.1.25/remote/jitter-windows-x64.zip`（3,752,846 字节），ZIP SHA-256 `39569f25dbbf5eb295a165d52db964e0e4d4ff8c1b7c6df7c5a1f3177112c1ab`；`jitter.exe` 8,962,048 字节，SHA-256 `9a61a8379becaf2e2ac253b235665315ff9272104b5acf70fa4245a553f4d250`。

### 6.0.12 稳定性闭环与最终隔离验收（v2.1.24）

- 调度执行改为进程级有界并发（默认 32）；100 个同时到期任务进入可取消队列，不因上限丢弃。最终二进制隔离验收 100/100 成功，相对计划时间 P50 7.962 秒、P95 8.056 秒，完成跨度 0.593 秒。
- Windows 托盘关闭左键弹菜单，使用原生双击事件；runtime v2 以完整身份、nonce 与 `BroadcastChannel` 选出唯一响应标签，无响应才回退系统 opener。Playwright 双标签验证只 focus 一个标签，`openerAllowed=false`。
- 防休眠增加 `Desired/Active/Degraded/Unsupported` 状态机；真实交流供电验证 Active→Desired。自启开发项已验证创建、隔离环境变量与删除。
- startup task 使用 `(boot_id, task_id)` 幂等账本。Windows boot ID 不再依赖 uptime 或时间估算，改为查询 System 事件通道最新的 Event ID 6005，以 EventRecordID + SystemTime 组成身份；查询失败返回 None 并跳过启动任务，避免误判同 boot 重复执行。同 boot 内应用重启两次，启动任务日志始终为 1。
- 修复打开页面时 `/api/quit` 被 SSE 长连接拖住的问题：关停先停止 scheduler，再关闭 SSE，Axum 优雅关闭才能返回并清理 runtime 文件。最终二进制保持 SSE 时实测 0.531 秒退出。
- 审查修复：失败回填行可独立于游标重试，单批失败不再导致永久阻塞，对账时只计入 pending、不重复计入 mismatches；对账拆为有界批次，批次间释放全局异步数据库门；恢复换库后重置对账进度，且 generation 必须在取得恢复门后读取，避免等待期间换库沿用旧游标；关停等待已开始的有界迁移与任务状态转换，不再超时后脱离；深度对账即使存在 `verified_at` 也重算 blob，正常详情读取保留验证缓存以维持性能。
- 审查修复：运行日志列表、分块读取和诊断健康检查使用轮次号丢弃迟到响应；刷新同一运行日志文件也会作废旧分块；页面隐藏时暂停健康轮询、恢复可见后补一轮，停止时清理监听器。独立复审确认以上三项修复无新增阻断问题。
- 最终工作树验证：Rust 17 个测试目标共 531 项、前端 28 个文件共 205 项全绿；类型检查、前端生产构建、Windows release 构建均通过。最终二进制 100 任务验收同时确认 request version 1 份、body blob 2 份、100 条内容状态完整、SQLite `integrity_check=ok`；启动任务两次应用重启后日志始终为 1，`quick_check=ok`。
- 最终包：`.tmp/release-v2.1.24/jitter-windows-x64.zip`（3,650,243 字节），ZIP SHA-256 `e01216db516af35024bc1bdd77c10c0725e1897101c758042fe1232d4a0acdb9`；`jitter.exe` 8,993,280 字节，SHA-256 `20ee4e34608bcb5804057f26cb4425f9b16eb9e90963702e4154bda6eb24cfc1`。ZIP 仅含 `jitter.exe`，解压后哈希与 release 二进制一致，sidecar 校验通过。
- 发布状态：v2.1.24 已发布，发布提交 `e352e7052bcbbf9857321a35f088b7962ac84eda`，Release 非 draft、非 prerelease，发布时间 `2026-11-30T01:08:57Z`。发布流水线 <https://github.com/wenzo001/jitter/actions/runs/46332737365> 全绿，Windows x64、macOS arm64/x64、Linux x64/arm64 五平台构建成功。Release 共 10 个资产（5 个 ZIP + 5 个 `.sha256`），全部通过 sidecar SHA-256、ZIP 完整性与成员名校验；匿名 Range 请求均返回 HTTP 206。
- 未验证：Windows 原生托盘鼠标操作、真实 OS 重启/登录、电池供电与 Degraded 真机路径、macOS/Linux 真机行为。

### 6.0.17 阶段 9：日志正文分块去重 + 历史压缩（v2.1.29）

在阶段 8 的内容寻址之上把「只存一份」真正做到底：

- **分块存储**：新增 `content_chunks`（全局唯一正文块）、`blob_chunks`（整份正文 → 块序列）、
  `content_blobs`（分块正文目录）、`content_sets`（请求体+响应头+响应体的组合去重）。
  大正文按**内容定义分块**（gear 哈希，2–16 KiB，平均 8 KiB）切分，
  只有末尾一小段不同的两份响应能共享绝大部分块；小正文（<4 KiB）整体内联，避免块序号表的
  额外开销。内容组合相同的日志共享一行引用，于是「每条日志只存自己不同的内容」。
- **写入模式**：`contentStorageMode` = `legacy` / `dual` / `v2`。`v2` 模式下日志行不再写
  任何正文副本，只留 `request_version_id` + `content_set_id` 两个引用。
- **历史迁移**：回填 → 对账 → 切读切 `v2` → 压缩旧列 → 回收空间。每行压缩前必须证明
  新结构能逐字读回旧内容，对不上就跳过并保留旧列，**绝不丢日志**。
- **物理回收**：WAL 模式下 `incremental_vacuum` 一次只挪一页，几乎无效；
  `reclaim_space()` 在空闲页占全库四分之一以上且 ≥256 KiB 时做全量 `VACUUM`，
  否则只做增量回收 + 截断 WAL。
- **实测**（本机 `data/app.db` 真实副本，39 条日志）：旧列正文 281,166 → 0 字节；
  去重后正文实际占用 77,305 字节；落盘总量 504,824 → 303,104 字节（-40%）。
- **测试**：`jitter-core/tests/content_storage.rs` 16 项 + `jitter-app` 迁移 worker 7 项全绿
  （新增：分块共享、压缩清空旧列、压缩校验不过时保留旧列、`v2` 模式不再写旧列、
  端到端 worker 迁移后新记录走新模式）。

### 6.0.18 URL 里的中文：执行前统一 percent-encode（v2.1.29）

- 需求：query 参数里有中文时，执行前先把中文 URI 编码再发出去，表单界面仍然显示中文，
  用户全程无感知、不再出现「发送失败」。
- 实现：`curl_parser::encode_url_for_request`（幂等、ASCII URL 零开销）+
  `executor::perform_request` 统一在出站前编码。**所有**出站请求（主请求 / 通知 /
  前置判断 / 测试台 / 试跑）都经过这一个出口，所以不需要在各处零散处理。
- 全局复查结论：表单解析、任务存储、执行记录、任务卡片、详情抽屉、诊断探针
  全部保持中文原样；环境代理探测改用编码后的 URL，口径与实际请求一致；
  请求体与请求头里的中文不编码（body 按 UTF-8 原样发，header 值允许 obs-text）。
- 平滑升级：纯执行期改动，无 schema 变更、无存量数据迁移，老任务升级后直接生效。
- 测试：`curl_parser` 单测 3 项（编码规则、幂等、解析失败也不丢中文）+
  `tests/executor.rs` 端到端 1 项（线上是 `%E4%B8%AD%E6%96%87`、任务与执行记录里仍是中文）。

### 6.0.11 阶段 8：日志内容寻址迁移（未发布）

按 `docs/superpowers/plans/2026-11-29-jitter-stability-rehearsal.md` 阶段 8 落地：

- `SCHEMA_VERSION` 保持 1，纯加法迁移：新表 `request_versions`（身份哈希 UNIQUE，
  长度前缀编码 + SHA-256 防拼接歧义）与 `body_blobs`（hash 主键、不可变，同哈希
  不同字节直接报错、绝不覆盖）；`logs` 增加 `request_version_id`、三组
  `*_hash/*_present`、`content_state/content_error` 列，旧正文列全部保留，
  旧版程序仍可读写。
- 写入：`insert_log` / `insert_log_with_content` 在同一事务里写日志行 + 版本 +
  blob，任一失败整体回滚；双写默认关闭（`contentStorageDualWrite`）。
- 回填：`content_backfill_batch/once` 游标持久化、可中断续跑、重入不新增身份；
  单行事务失败标 `content_state=2`，不留下部分版本或 blob，也不拖垮整批；失败行可独立于游标重试。
- 对账：`content_reconcile_batch/finish` 分批深校验（blob 重算哈希 + UTF-8 + 与旧列逐字节比对，
  即使 `verified_at` 已存在也重新计算）；`pending=0 且 mismatches=0` 才置就绪标记，任何失败
  都撤销就绪并阻止读切换。读切换会再次检查未回填/失败行，阻止并发新写入造成的竞态。
- 读取：`get_log` 正常路径只读版本与 blob（旧正文列用 NULL 占位），复杂 JOIN
  使用缓存语句避免每次重复准备；新结构不完整或损坏时回读旧列并逐字段合并。
  列表仍是 slim 旧列，无 JOIN，详情逐字不变。
- GC：删除任务、按保留策略清理日志时，只回收没有任何日志/版本引用的版本和
  blob；共享内容不会误删。恢复数据库与迁移通过 `RESTORE_GATE` 串行，迁移批之间
  释放全局 DB 锁，退出时先停止迁移再关闭数据库。
- 测试：`jitter-core/tests/content_storage.rs` 12 项全绿（旧库升级、双写去重与
  回滚、可重入回填、计数对账、双写详情一致、1000/10000 性能对照、失败行回滚与重试、
  GC 安全、读切换竞态、新结构损坏回退、已校验 blob 深度复检）。全量 workspace 测试通过；最近一次
  n=10000 列表 113→104ms、详情 1181→1384ms（2x + 20ms 阈值内）。
- 本轮不做：旧正文列退役与物理压缩。当前双写仍保留完整旧列，因此本阶段建立
  去重结构、安全迁移与 GC，但尚不减少物理存储；`LogContent.options_json` 仅预留，
  日志行不携带请求选项，executor 不重复写入该敏感数据。开启顺序应为：双写 →
  回填 → 对账 → 读切换 → 观察期。

升级交接同时移除 ready 文件等待：旧进程持有单实例锁，successor 必须等旧进程
退出才能启动并写 ready，父进程等待 ready 会形成循环等待。现在 spawn 成功即视为
已交接，successor 通过 `JITTER_STARTUP_HANDOFF_MS` 有界等待实例锁。

### 6.0.10 v2.1.21：修正探针只读边界说明

远程 Windows 发布包实测发现：WAL 模式下 `SQLITE_OPEN_READ_ONLY` 会更新 `app.db-shm`
的读标记。它不会写业务数据，也不会修改 `app.db` / `app.db-wal` 内容，但此前“三个文件
连 mtime 都不变”的承诺过强。

- 代码注释、终端收尾文案、README 与本交接文档统一改成可证明的边界。
- 新增 WAL 回归测试：必须读到尚未 checkpoint 的记录，且 `app.db` / `app.db-wal`
  字节保持不变。
- 版本号统一升到 `2.1.21`；产品执行逻辑未改。

### 6.0.9 v2.1.20：执行、恢复、更新与本机边界加固

- 执行准入统一走 `begin_task_run`：停止期间拒绝新执行，取消、删除、恢复与 generation
  都有明确语义；运行槽用 RAII 释放，panic 也不会漏占槽。
- 备份恢复先 staging + 安全副本，失败回滚并报告具体边车；更新包流式下载、限大小、
  SHA256 校验后只解出当前平台唯一二进制。
- 浏览器边界校验 Host / Origin，阻止跨站与 DNS rebinding 访问本机接口。
- 前端补齐请求失败反馈、通知真实状态、复制失败反馈与窄屏可用性。
- CI / Release 的 Rust job 先下载前端 artifact，再跑完整 workspace，避免 Linux 上
  `include_dir!` 缺文件造成假失败。
- 首次 v2.1.20 发布暴露两个测试隔离问题：Linux backup 夹具让 WAL 边车保持为目录，
  以及 scheduler 测试共享 `SWEEP_STOP`。分别由 `3eab076`、`e4f35bb` 修复；修复后
  Ubuntu / Windows / 前端 CI 全绿。

### 6.0.8 v2.1.19：执行记录结果筛选（只看成功）+ curl 参数全覆盖

用户需求两条：

1. 执行记录加一个「只看成功」的过滤按钮，而且点一次就要**全量**查出来过滤好的结果——
   不要还要点「加载更多」才看得到。用户场景：每分钟跑一次、只在半夜 0–1 点真执行，
   于是攒下一大堆「跳过」记录，第二天想看成功记录时得一路翻页。
2. curl 要尽量支持 bash 里 curl 的所有参数。

**一、执行记录结果筛选**

| 改动 | 落点 |
| --- | --- |
| 新增 `LogOutcome`（All / Success / Failed / Skipped），过滤条件是**代码里写死的 SQL 常量** | `rust/crates/jitter-core/src/db.rs` |
| `list_log_summaries` 重构：WHERE 动态拼接（保留窗口 + 翻页游标 + 结果口径），参数一律走占位符 | `db.rs` |
| 新增 `count_log_summaries`：统计窗口内符合口径的**总条数**（不含翻页游标） | `db.rs` |
| `GET /api/tasks/:id/logs?outcome=success`：非法值 400；返回 `outcome` 与 `matched_total` | `rust/crates/jitter-app/src/api.rs` |
| 筛选模式一次性取回全部匹配记录（上限 `FILTERED_LOG_LIMIT = 5000`），不筛选时仍按页翻 | `api.rs` |
| store 新增 `outcome`（记住选择）、`matchedTotal`、`maxRows`；筛选时 limit 放大到 5000、显示上限从 300 放宽到 5000 | `web/src/stores/logs.ts` |
| 面板顶部加 `a-segmented`（全部 / 只看成功 / 只看失败 / 只看跳过），切换即重拉 | `web/src/components/logs/LogsPanel.vue` |
| 标题栏显示「筛选出 N 条」；筛选后为空时显示专门的空状态文案 | `LogsPanel.vue`、`web/src/locales/*.ts` |
| 单测：结果口径的 SQL 行为、计数、筛选 + 翻页叠加、解析非法值 | `rust/crates/jitter-core/tests/db.rs` |
| 单测：store 的 outcome 行为、筛选时 limit 放大、300 / 5000 两条上限 | `web/tests/log-outcome-filter.test.ts`（新增） |

**约定**：
- **筛选必须发生在 SQL 层**，不能把已取回的记录在前端筛——那样「只看成功」依然会被
  大量跳过记录挤到列表后面去，正是用户要解决的问题。
- 口径定义：成功 = `kind = 'task' AND matched = 1`；失败 = `kind = 'task' AND matched = 0`；
  跳过 = `kind IN ('skipped', 'missed')`（主请求根本没发）。通知行（`kind = 'notify'`）
  永远不单独出现，也不被任何口径选中。
- 筛选的 SQL 片段是**常量**，不是用户输入；用户输入（任务 id、时间戳）一律参数化。
- 筛选模式给足上限（5000 条），不筛选时维持原来的 300 条 + 「加载更早的记录」。

**二、curl 参数全覆盖**

现状：curl 官方有 269–274 个长选项（随版本增长），解析器原来只分类了 179 个，
**其余全部落到「不支持的 curl 参数: --xxx」直接失败**——粘一条带冷门参数的 curl 就整条不能用。

做法：把官方长选项逐个归入五张表。

| 档 | 含义 | 数量（改后） |
| --- | --- | --- |
| `LONG_FLAGS` | 无值、真正生效 | 8（+`follow`） |
| `LONG_MAPPED` | 带值、真正生效 | 23（+`proto-default`、`proto`、`proto-redir`） |
| `LONG_NOOP` | 无值、忽略（只影响 curl 本地行为） | 94 |
| `LONG_NOOP_WITH_VALUE` | 带值、忽略 | 54 |
| `LONG_REJECT` | 做不到，明确报错并给中文原因 | 107 |

- 短选项表一行没动（curl 的 32 个短选项本来就 100% 覆盖）。
- 旧名 `http0.9` / `http1.0` / `http1.1` / `tlsv1.0`–`tlsv1.3` 全部保留（兼容老 curl 脚本），
  同时补上 curl 8.x 的新名 `http0` / `http1` / `tlsv1`。
- 真正新增支持的只有三个：`--follow`（等同 `--location`）、`--proto` / `--proto-redir` /
  `--proto-default`（统一近似成「只允许 http/https」的白名单，非 http/https 直接报错）。
  其余「真支持」的参数（方法、头、体、cookie、代理、超时、TLS 跳过校验）本来就有。
- `reject_message()` 给每条拒绝项配了具体中文原因，不再是干巴巴一句「不支持」。
- **自检**：临时写了一个调用本机 `curl.exe --help all` 的测试，把 274 个官方长选项逐个喂给解析器，
  落进通用「不支持」分支的数量为 **0**（验证完已删除，别把它留在代码里——CI 上没有 curl.exe）。
  同时留了一个纯 Rust 常量表自检 `every_official_long_option_is_classified`（CI 安全）。

### 6.0.7 v2.1.18：实例隔离 + 只读探针（`jitter probe`）

用户需求：开发测试用的实例要和正式实例**完全分开、互不影响**，并且开发者要能**只读**查看生产数据来排查问题。

**问题根因**：旧版假设「一台机器只有一个实例」，三类全局状态写死在同一个地方，
开发实例一碰就会破坏正式实例：

| 共享状态 | 旧路径 | 旧版冲突后果 |
| --- | --- | --- |
| 配置 / 运行时文件 | `%APPDATA%\Jitter\jitter.runtime.json` | 开发实例覆盖正式实例的端口记录；开发实例退出时把它删掉 |
| 开机自启注册 | `Startup\Jitter.cmd` | **开发实例点一次「开机自启」，就把正式实例的注册覆盖成开发版路径**，界面上完全看不出来 |
| 单实例互斥体 | `Local\JitterSingleInstance` | 开发实例只能靠 `JITTER_ALLOW_MULTI_INSTANCE=1` 绕过，多开就乱 |

**解法**：用环境变量 `JITTER_INSTANCE` 声明实例名（默认 `prod`），把上面三类状态全部按实例派生。

| 改动 | 落点 |
| --- | --- |
| 新增实例模块：实例名规范化 + 配置目录 / 运行时文件 / 自启文件名 / 互斥体名派生 | `rust/crates/jitter-core/src/instance.rs`（新增） |
| 配置目录改为按实例派生（生产仍是 `%APPDATA%\Jitter`） | `system.rs`（`get_config_dir`） |
| 自启注册项按实例命名（Windows `Jitter.cmd` / `Jitter-dev.cmd`；macOS `com.jitter.app.plist` / `com.jitter-dev.app.plist`；Linux `jitter.desktop` / `jitter-dev.desktop`） | `system.rs`（`build_autostart_entry_for`） |
| 互斥体名按实例派生（`Local\JitterSingleInstance-prod` / `-dev`） | `rust/crates/jitter-app/src/main.rs` |
| `SystemInfo` 增加 `instance` / `default_instance` 字段 | `system.rs`、`api.rs` |
| 只读探针核心：`SQLITE_OPEN_READ_ONLY` 打开 + 读任务 / 设置 / 最近记录 / 运行日志尾部（表名走白名单防注入） | `rust/crates/jitter-core/src/probe.rs`（新增） |
| 新增 `probe` CLI 子命令（**在 `main()` 最开头分流**：不起服务、不占端口、不抢互斥体、不初始化自己的数据库） | `rust/crates/jitter-app/src/probe_cli.rs`（新增） |
| 顶栏显示实例标记（仅非默认实例显示橙色「实例 dev」） | `web/src/App.vue`、`web/src/styles.css`、`web/src/stores/app.ts` |
| 设置页「运行信息」增加「实例」行 | `web/src/components/dialogs/SettingsDialog.vue`、`web/src/types/system.ts` |
| 一键起隔离开发实例的脚本 | `scripts/dev-instance.ps1`（新增） |
| 集成测试：自启项按实例隔离、生产路径与旧版逐字节一致、互斥体名按实例隔离 | `rust/crates/jitter-core/tests/system_updater.rs`（新增 3 个） |
| 前端单测：实例标记的显示条件 | `web/tests/instance-badge.test.ts`（新增） |

**约定**：
- **生产实例的路径必须与旧版逐字节相同**（配置目录仍叫 `Jitter`、自启项仍叫 `Jitter.cmd`），
  升级不动用户已有设置。唯一的行为变化是互斥体名统一加了 `-prod` 后缀——
  这是有意的：生产沿用旧名而开发用新名的话，「按实例互斥」不自洽。
- 实例名规范化：只保留字母数字 / `-` / `_`，其它字符换成 `-`，截断 32 字符，全非法回落 `prod`
  （绝不能变成空名字，否则路径会塌回生产目录）。
- **只读必须做在连接层**（`SQLITE_OPEN_READ_ONLY`），不是「代码里不写 INSERT」——
  后者拦不住误操作，前者从连接上就拒绝写。
- 探针**不能起服务**：它在 `main()` 最开头分流，避免占端口、抢互斥体、
  甚至初始化自己的数据库把生产库当自己的写。
- 开发实例一律用 `scripts\dev-instance.ps1` 起，不要再手工设 `JITTER_ALLOW_MULTI_INSTANCE=1`
  （那只绕过了互斥体，隔离不了 runtime 文件和自启注册）。

### 6.0.6 v2.1.17：日志清理分层 + 每个任务单独设保留时长

用户需求（三条）：
1. 选中某个任务后点「清理日志」→ 清理的是**该单个任务**的日志；
2. 设置里可以**清理全部任务**的日志；
3. 支持**每个任务单独设置日志保留时长**（某任务只留 1 天，某任务留一个月甚至更久），
   并且清理 / 保留的交互要清晰，让用户知道怎么操作。

| 改动 | 落点 |
| --- | --- |
| `tasks` 表新增 `log_retention_days INTEGER`（只走迁移 `ensure_column`，NULL = 跟随全局，0 = 永久） | `rust/crates/jitter-core/src/db.rs`（`TaskRow` / `NewTaskInput` / `TaskColumns` / INSERT `?41` / UPDATE `?41`） |
| 保留清理**逐任务**按有效天数删：任务自定义优先于全局，0 = 永久保留 | `db.rs`（`prune_logs`） |
| 清理预检 / 清理支持按任务范围（`task_id` 可选）；`all:true` + `task_id` = 清空该任务全部日志 | `db.rs`（`count_logs` / `get_log_cleanup_preview` / `cleanup_logs`）、`api.rs`（`/api/logs/cleanup`） |
| 清理范围 id 一律走**参数化** SQL（`count_logs` 改写为 `Vec<Box<dyn ToSql>>` + `params_from_iter`，不再拼 where 子句） | `db.rs` |
| API 解析任务级 `log_retention_days`（null/缺省 = None；数字须 0..=3650，否则 400） | `api.rs` |
| **查询窗口也按任务算**：任务自设的保留期决定这条任务能看到多旧的记录（否则设了 30 天却只显示全局 10 天） | `api.rs`（`list_logs`） |
| 任务表单新增第 5 段「日志保留」：跟随全局设置 / 保留 N 天 / 永久保留 | `web/src/components/task/TaskForm.vue`、`web/src/utils/log-retention.ts`（新增） |
| 清理弹窗加「清理范围」切换（只清这个任务 / 清理全部任务），顶部用 alert 明示当前范围，切换范围重拉预检 | `web/src/components/dialogs/CleanupLogsDialog.vue`、`web/src/utils/cleanup-scope.ts`（新增） |
| 执行记录面板按钮改成「清理本任务日志」（没选中任务时禁用） | `web/src/components/logs/LogsPanel.vue` |
| 设置里按钮改成「清理全部任务日志」 | `web/src/components/dialogs/SettingsDialog.vue` |
| 任务卡上挂保留策略标签（「日志保留 30 天」/「日志永久保留」）；没单独设置的不显示 | `web/src/components/task/TaskCard.vue` |
| 单测：任务级清理、任务级保留天数、前端选项与范围映射 | `rust/crates/jitter-core/tests/db.rs`、`web/tests/log-retention.test.ts`、`web/tests/cleanup-scope.test.ts`（新增） |

**约定**：
- 语义统一：**`null` = 跟随全局设置，`0` = 永久保留，`N` = N 天**。前端下拉用 `'inherit'` ↔ `null` 映射。
- `prune_logs` **必须逐任务**处理：全局规则不能把「保留更久」那条任务的旧日志删掉，所以不能先按全局一刀切。
- 保留期同时管**删除**和**查询窗口**：只改删除会出现「设了 30 天但界面只显示 10 天」的割裂。
- 清理范围 id 一律参数化，不拼进 SQL 字符串。
- 弹窗打开时抑制一次 `scope` 的 watch，避免同一次打开拉两遍预检。

### 6.0.5 v2.1.16：跳过 / 错过的记录不可点详情

用户反馈：跳过（skipped）和错过（missed）的记录本来就没发过请求，点「详情 ›」打开抽屉里也没有内容，
应该直接禁掉点击，并用视觉告诉用户「这条没有详情」。

| 改动 | 落点 |
| --- | --- |
| 跳过 / 错过的行不可点：点击不发 `select` 事件，末尾「详情 ›」换成灰色「无详情」，整行头部淡显 | `web/src/components/logs/LogRow.vue`（`noDetail` 计算属性）、`web/src/styles.css`（`.log-item.is-disabled` / `.log-no-detail`） |
| 文案 | `locales/zh-CN.ts` / `en-US.ts`（`logs.noDetail` / `logs.noDetailHint`） |
| 单测：普通记录可点、跳过不可点、错过不可点、合并标记仍能展开 | `web/tests/log-row.test.ts` |

**约定**：
- 只有 `kind = 'skipped'` 和 `kind = 'missed'` 没有详情；`task` / `notify` 照旧可点。
- **合并标记「× N」不受影响**：跳过组也要能展开看每一条，所以它是 `stop` 传播，不走行的点击。

### 6.0.4 v2.1.15：执行记录合并显示

用户反馈：连续重复的执行记录（截图里是一串「不在执行时段被跳过」）刷屏，渲染压力大也不好读，
要求能合并显示，并且**合并后还能点开看**。

| 改动 | 落点 |
| --- | --- |
| 归组规则：相邻且「结构性字段」完全一致才算同型；错误文本只把**第一个**时间戳抹掉（「当前 18:55」→「当前 \<now\>」），后面的时间窗保持原样 | `web/src/utils/log-merge.ts`（`logGroupKey` / `normalizeLogError` / `groupLogs`） |
| 记录行抽成组件，主行与展开后的子行共用 | `web/src/components/logs/LogRow.vue`（新增） |
| 面板头部加「合并重复记录」开关（默认开，偏好存 localStorage），行上显示「× N」，点它展开 / 收起 | `web/src/components/logs/LogsPanel.vue` |
| 合并组展开区用浅底 + 左边线区分（v2.1.49 起改为逐行 `.log-row-sub`，供虚拟列表按行卸载） | `web/src/styles.css`（`.log-row-top` / `.log-row-sub` / `.merge-tag`） |
| 单测覆盖归一化、同因合并、不同窗口不合并、中间断开、耗时不影响归组 | `web/tests/log-merge.test.ts` |

**约定**：
- **只合并相邻**记录；中间夹了一条别的类型就断开分组。
- 归组键**不含耗时和记录 id**——它们每次都在变，带上就永远合并不了。
- 合并只影响显示：记录一条不少，展开后每条都能单独看详情。
- 跳过原因里的时间窗（「不在执行时段 23:55–01:05 内」）必须留在归组键里，
  只抹掉「当前 HH:MM」这一个时间戳，否则不同的时段会被误并成一组。

### 6.0.3 v2.1.14：复制任务

用户需求：能复制一条已经建好的任务，再新建一条。

| 改动 | 落点 |
| --- | --- |
| 任务卡「更多」新增「复制任务」菜单项 | `web/src/components/task/TaskCard.vue`（`act('copy')` → `emit('copy')`） |
| 列表把 copy 事件往上抛 | `web/src/components/task/TaskList.vue` |
| 表单新增 `loadDraft(task)`：用 `formModelFromTask` 整份填好，**清掉 editingId**（提交走 create 而不是 update），名字加「 - 副本」 | `web/src/components/task/TaskForm.vue` |
| App 层：拉完整任务 → `loadDraft` → 弹窗标题「复制任务」 | `web/src/App.vue`（`formMode` 多了 `'copy'`） |
| 复制后的默认名字（超 200 字截断原名、按码点切不切坏 emoji） | `web/src/types/form.ts`（`copiedTaskName`） |
| 中英文文案 | `locales/zh-CN.ts` / `en-US.ts`（`task.menuCopy` / `task.copyTitle` / `task.copiedStatus` / `taskForm.copySuffix`） |

**约定**：复制是**纯前端**行为，不加后端接口——复制的本质是「用旧任务填新建表单」。
复制来的内容就是这次的起点，所以 `baseline` 也按复制后的内容算，**不改动不算「有未保存的修改」**。

### 6.0.2 v2.1.13：新增执行条件「已连接网络」

用户需求：执行条件里加一条「已连接网络」（连着 WiFi **或**插了网线都算），
并明确所有执行条件之间是**「与」**——任意一个不满足就不执行。

| 改动 | 落点 |
| --- | --- |
| 主机环境新增网络探测：列出已连接的物理网卡（WiFi / 有线），排除虚拟网卡 | `rust/crates/jitter-core/src/host.rs`（`NetworkKind` / `NetworkConnection` / `network_connections()`） |
| 电源 / 网络 / 本机 IP 三个环境条件统一按「与」判定，网络不满足时跳过并写明原因 | `rust/crates/jitter-core/src/guard.rs`（`HostGuardConfig.require_network` / `evaluate_host_guard`） |
| 数据库新增 `precheck_require_network` 列（只走迁移，不进 `CREATE TABLE`，与 `precheck_day_type` 一致） | `rust/crates/jitter-core/src/db.rs`（`ensure_column` / `TaskRow` / `NewTaskInput` / INSERT `?35` / UPDATE `?35`） |
| API 解析 `precheck_require_network`；`/api/system/environment` 额外返回 `networks` | `rust/crates/jitter-app/src/api.rs` |
| 调度执行与测试台都把当前网卡列表喂给条件判定 | `executor.rs` / `testbench.rs` |
| 任务表单「执行条件」新增复选框「只在已连接网络时执行」，并写明条件之间是「与」 | `web/src/components/task/ConditionFields.vue` |
| 任务卡条件摘要 / 明细新增「网络」一行；环境提示里显示当前网络 | `web/src/utils/condition.ts` / `web/src/utils/environment.ts` |
| 中英文文案补齐（`condition.requireNetwork` / `condition.conjunctionHint` / `env.network*`） | `web/src/locales/zh-CN.ts` / `en-US.ts` |

**约定**：网络条件算一个条件，它内部的「WiFi 或网线」是「或」；它和其它条件之间是「与」（见 4.21）。

### 6.0.1 v2.1.11：细节打磨（v2.1.10 发布后的反馈）

| 改动 | 落点 |
| --- | --- |
| 执行记录一行的状态 tag（HTTP 状态 / 成功 / 已通知）挪到**请求地址后面**，读起来是「做了什么 → 结果如何」 | `components/logs/LogsPanel.vue`（`.log-head` 顺序）、`styles.css`（`.log-request` 改成 `flex: 0 1 auto`，不然地址会把 tag 顶到下一行） |
| JSON / 代码内容改用 `highlight.js`：JSON 缩进 2 空格 + 高亮，脚本按对应语言高亮，长行折行 | `components/common/CodeBlock.vue`（新增，替换 v2.1.10 的 `JsonViewer`） |
| 代码字体换成 JetBrains Mono（只内嵌 latin 子集 40 KB） | `styles.css`（`@font-face` + `--mono`） |
| 日历藏掉 antd 的「月 / 年」视图切换（年视图跟我们的按天渲染对不上，切过去是乱的） | `components/dialogs/CalendarDialog.vue`（`.ant-picker-calendar-mode-switch`） |
| 顶栏「更多」改成鼠标悬停即展开（点击也保留，触屏设备还得靠点击） | `App.vue`（`:trigger="['hover', 'click']"`） |

### 6.0 v2.1.10：界面精简与信息分层（电脑端优先）

本轮只动前端（`web/src/**`），Rust 代码一行没改（只有 `Cargo.toml` 的版本号跟着 bump）。目标是「电脑端体验优先，最多兼容平板端」。

| 改动 | 落点 |
| --- | --- |
| 中文下日历月份/星期不再是英文 | `web/src/i18n.ts` 注册 `dayjs/locale/zh-cn` |
| 任务卡「上次执行」压成一行（结果 tag + 「几小时前」），其余进 title 提示 | `components/task/TaskCard.vue`（新增 `lastRunTitle`） |
| 调休上班日按工作日标注：主标签「工作」+ 副标签「调休 · 节日名」，图例「工作日」计数含调休 | `components/dialogs/CalendarDialog.vue`（`cellLabel` / `cellNote` / `summary`） |
| 详情抽屉里通知详情挪到**最下面**，独立成「通知详情」分区 | `components/logs/LogDetailDrawer.vue`（`notify-section`） |
| JSON / 代码内容改用 `highlight.js` 渲染：JSON 自动缩进 2 空格 + 高亮，脚本按对应语言高亮，全部用 JetBrains Mono 等宽字体 | `components/common/CodeBlock.vue`（新增），用在详情抽屉和测试台 |
| 日历星期表头跟日期列对齐（antd 默认右对齐，看着是歪的） | `components/dialogs/CalendarDialog.vue`（`:deep(.ant-picker-content th)`） |
| 顶栏只留品牌 + 状态位 + 时钟 + 指标 + 「试跑 curl」+「更多」，次要入口和语言切换收进下拉 | `App.vue`（`moreMenu` / `onMoreClick`） |
| 宽屏铺满（去掉 1500px 上限），执行记录把请求 URL 并进首行 | `styles.css`（`.page` / `.topbar-inner` / `.layout` / `.log-request`）、`components/logs/LogsPanel.vue` |

**设计约定**（改之前先读，免得改回去）：
- **调休上班日是工作日**，服务端 `holiday` 数据里的 `dayType: 'makeup'` 落在周末但性质是上班，
  所以 UI 的「工作日」计数必须包含它；不要为了「计数加起来等于天数」而把它从工作日里减掉。
- 任务卡的「上次执行」只保留一行；准确时刻、触发来源、HTTP 状态码、耗时统一进 `title` 提示，
  **信息不删，只是不常驻显示**。
- 通知详情固定排在抽屉**最末尾**，且与任务执行记录视觉分区，不要再插回中间。
- 顶栏用 `a-dropdown` 的 `:menu` prop（**不是 `#overlay` 插槽**，见 4.15），菜单项走 `onClick` 分发。

### 6.1 v2.1.9 及更早：后端健壮性
- panic 兜底：`panic = "unwind"` + `main.rs` 的 panic hook 落盘 + 启动失败弹 `MessageBoxW`。
- `/api/health` 扩展：version / uptimeMs / dbOk / dbPath / logDir / lastError。
- 错误响应带 `hint` 字段，前端能直接显示「下一步该做什么」。
- 新增 `/api/system/logs` 与 `/api/system/logs/:name`，前端「运行日志」面板可读、可复制。
- 运行日志按本地日期落盘轮转，保留 14 天。
- `executor.rs` 补齐了「连接被重置自动重试」（之前只是死常量 + README 吹牛），含 3 个单测。

**前端健壮性**
- `api/client.ts` 重写：`ApiError`、错误分类、GET 自动重试 2 次、默认 hint。
- `stores/diagnostics.ts`：全局异常收集（上限 60 条）、服务状态 ok/degraded/down、诊断报告。
- `main.ts`：`app.config.errorHandler` + `unhandledrejection` + `error` 全局捕获，并 `console.error` 打完整堆栈。
- `ErrorBoundary.vue` / `DiagnosticsDialog.vue` / `RuntimeLogsDialog.vue`：错误边界、诊断面板、运行日志面板。
- `App.vue`：后台无响应横幅（重新检测 / 查看运行日志）、主界面错误边界包裹。

**国际化 / 依赖**
- vue-i18n 11 接入，684 条文案中英各一份，`MessageSchema = typeof zhCN` 保证 key 一致。
- 顶栏语言切换走「更多」下拉菜单（`a-dropdown` 的 `:menu` prop），立即生效 + localStorage 持久化 + 同步 `<html lang>`，antdv-next locale 同步。
- **后端返回的动态数据不翻译**（任务名、schedule_description、日志内容、后端错误文本），这是有意约定。
- vueuse 14 接入：剪贴板、localStorage、定时器、可见性都用 vueuse，不再手写。
- RUST_LOG 回到标准 `tracing_subscriber::EnvFilter`（自写 LogFilter 已删）。

**本轮修掉的三个真 bug**
1. vue-i18n 文案里的 `||` 触发编译崩溃（见 4.6）。
2. vueuse `useIntervalFn({ immediate: false })` 导致「后台没响应」检测从未生效（见 4.7）。
3. 任务卡 `Schedule每天 …` 少一个分隔符（模板空格被折叠，见 4.8）。

**其它**：README 重写为用户使用文档；Bun/TS 旧代码线彻底删除；CI 门禁加上 `bun run test`；
Dockerfile 改成三阶段 Rust 主线；cargo 警告清零（`cargo check --workspace --all-targets` 0 warning）。

---

## 七、还没做完的事（接手从这里开始）

1. **用户自己的实例的更新**：安装版带产品自带的检查升级机制，会自动升级
   （v2.1.18 发布后已自动升到 2.1.18，并重写了一次 `Jitter.cmd` 自启项——仍指向生产 exe，属预期行为）。
   之后由用户自己点更新即可；**不要擅自重启 `D:\下载\jitter\jitter.exe`**（见第三节第 14 条：生产升级一律由用户操作）。
2. **未实跑验证的**：`docker build`（本机没有 docker 命令），Dockerfile 改动后没跑过。
3. **本地 vite dev server 起不来**（`bun run dev` 后台无响应），本机调试只能走
   `bun run build` + `cargo build --release` + `scripts\dev-instance.ps1` 起的隔离实例，
   别在 dev server 上浪费时间。

## 七之二、本轮最终状态（已实测）

**测试与发布（2026-11-27 实测，v2.1.21）**

| 项目 | 结果 |
| --- | --- |
| `cargo test --workspace --jobs 1` | **353 项全绿** |
| `pnpm exec vitest run` | **23 文件 / 163 用例全绿** |
| `pnpm exec vue-tsc --noEmit` | 退出码 0 |
| `pnpm exec vite build` | 成功；保留既有大 chunk 警告 |
| `cargo build --release -p jitter-app` | 成功 |
| CI run `46016319132`（`e4f35bb`） | 前端 / Ubuntu / Windows 全绿 |
| Release run `46017492246`（`53e2236`） | 全绿，v2.1.21 非 draft、非 prerelease |
| 发布资产 | 5 个 ZIP + 5 个 `.sha256`，名称、ZIP 成员、SHA256 全部核验通过 |
| 远程 Windows 包 `probe` | 退出码 0；新边界文案存在；`app.db` / `app.db-wal` 字节不变 |

发布包大小：Windows 3,392,555 B、macOS arm64 3,040,680 B、macOS x64 3,106,170 B、
Linux x64 3,257,891 B、Linux arm64 3,229,429 B。

> 本机未实跑 macOS / Linux 二进制，也未实跑 Docker；这两个限制仍然存在。

**测试（2026-11-27 实测，v2.1.19）**

| 项目 | 结果 |
| --- | --- |
| `cargo test --workspace --jobs 1` | **core + app 全绿**（core 285 项：lib 30 / curl_parser 56 / db 22 / system_updater 10 …） |
| `bun run typecheck` | 退出码 0 |
| `bun run test` | **15 文件 / 117 用例全绿**（新增 `tests/log-outcome-filter.test.ts`） |
| `cargo build --release -p jitter-app --jobs 1` | 成功（v2.1.19，含新前端产物） |
| 浏览器实测（dev 实例 3111） | 见下方 v2.1.19 实测结论 |

**发布体积（2026-11-27 实测，Release v2.1.19）**

| 项 | 大小 |
| --- | --- |
| `jitter-windows-x64.zip` | **3,347,254 B（3.19 MB）** |
| `jitter-linux-x64.zip` | 3,215,445 B |
| `jitter-macos-x64.zip` | 3,065,531 B |
| `jitter-macos-arm64.zip` | 3,001,021 B |
| `jitter-linux-arm64.zip` | 3,188,050 B |
| `web/dist/assets/index-*.js` | ≈1,756 kB（gzip ≈492 KB） |

> 发布包解出来的 `jitter.exe` 是 7,752,704 B。
> sha256 校验一致，发布产物跑 `probe` 正常（对生产库输出 5 个任务 / 749 条记录）。

**筛选实测结论（v2.1.19）**

造了一个「每 60 秒循环 + 时段条件限定 00:00–01:00」的任务（当前不在时段内 → 定时器每次都写跳过记录），
再手动执行 60 次（手动执行不受条件限制 → 成功记录），最后共 61 条（60 成功 + 1 跳过）。

| 请求 | 返回条数 | has_more | matched_total |
| --- | --- | --- | --- |
| 全部（默认一页 50 条） | 50 | **true**（要翻页才看得到剩下 10 条成功记录） | 0 |
| `outcome=success` | **60（一次全出）** | **false** | 60 |
| `outcome=skipped` | 1 | false | 1 |
| `outcome=failed` | 0 | false | 0 |
| `outcome=xxx` | **HTTP 400**「outcome 只能是 all / success / failed / skipped」 | — | — |

界面实测：

- 面板顶部渲染出分段控件「全部 / 只看成功 / 只看失败 / 只看跳过」。
- 点「只看成功」→ 标题栏出现「筛选出 60 条」，列表是一条合并组「× 60」，
  **「加载更早的记录」按钮消失**（一次全量到了，不用再翻页）。
- 点「只看跳过」→ 「筛选出 2 条」，列表是「× 2」，跳过原因照常显示
  （「当前 13:49 不在执行时段 00:00–01:00 内；已跳过主请求 …」）。
- 切回「全部」→ 标题栏不再显示匹配数，**「加载更早的记录」按钮重新出现**（原分页行为没被破坏）。
- 页面 0 console error / 0 warn。

**curl 参数实测结论（v2.1.19）**

用「试跑 curl」的真实解析路径（`POST /api/test`）验证四种情况：

| 输入 | 结果 |
| --- | --- |
| `curl 'http://…/api/health' --compressed --proto-default https --follow --local-port 8080 --trace-time --http2 --tlsv1.2 --no-keepalive --silent --globoff --fail` | **解析通过并真的跑通**（HTTP 200） |
| `curl --proto ftp 'http://…'` | 「不支持的协议：ftp（本程序只发 http/https 请求）」 |
| `curl -F 'a=1' 'http://…'` | 「不支持的 curl 参数: -F（不支持 multipart/form-data，请改用 --data-binary/--json 或结构化表单）」 |
| `curl --not-a-real-option 'http://…'` | 「不支持的 curl 参数: --not-a-real-option」（真正不认识的参数仍然失败） |

**测试（2026-11-26 实测，v2.1.18）**

| 项目 | 结果 |
| --- | --- |
| `cargo test -p jitter-core --jobs 1` | **全绿**（新增 `autostart_entries_are_isolated_per_instance` / `production_instance_paths_match_the_legacy_layout` / `mutex_names_are_isolated_per_instance`） |
| `cargo test --workspace --jobs 1` | core + app 全绿 |
| `bun run typecheck` | 退出码 0 |
| `bun run test` | **14 文件 / 110 用例全绿**（新增 `tests/instance-badge.test.ts`） |
| `cargo build --release -p jitter-app --jobs 1` | 成功（含新前端产物） |
| 浏览器实测（dev 实例 3111） | 见下方 v2.1.18 实测结论 |

**发布体积（2026-11-26 实测，Release v2.1.18）**

| 项 | 大小 |
| --- | --- |
| `jitter-windows-x64.zip` | **3,343,878 B（3.19 MB）** |
| `jitter-linux-x64.zip` | 3,212,063 B |
| `jitter-macos-x64.zip` | 3,062,332 B |
| `jitter-macos-arm64.zip` | 2,997,386 B |
| `jitter-linux-arm64.zip` | 3,184,898 B |
| `web/dist/assets/index-*.js` | ≈1,753 kB（gzip ≈491 KB） |
| `web/dist/assets/jetbrains-mono-latin-wght-normal.woff2` | 40.4 KB |

> release profile 已是 `opt-level="z" + lto + codegen-units=1 + strip=true`，没有进一步空间。
> 发布包解出来的 `jitter.exe` 是 7,744,512 B。

**发布产物实测（v2.1.18）**

- 从 Release 下载 `jitter-windows-x64.zip` + `.sha256`，**sha256 完全一致**
  （`e3e3f85ea5496e0a32b04a56622eff52bf43f09d7946beabc3aa51ba81fc0b17`）。
- 解压出的 `jitter.exe` 对生产库跑 `probe`：exit=0，输出完整（1698 B），
  生产库 `app.db` / `app.db-wal` / `app.db-shm` 指纹不变，生产实例 3000 端口照常响应。

**实例隔离实测结论（v2.1.18）**

- 以 `JITTER_INSTANCE=dev` 起实例：`config_dir` = `%APPDATA%\Jitter\Jitter-dev`、
  `autostart_path` = `Startup\Jitter-dev.cmd`、runtime 文件独立（端口 3111 / PID 独立）。
- **正式实例的 runtime 文件一字未动**：仍是 `{"port":3000,"pid":40004}`，3000 端口照常响应。
- **最关键的一条**：在 dev 实例的设置里点「开机自启」，
  正式实例的 `Startup\Jitter.cmd`（298 B，mtime 8:43:56）**一个字节都没变**；
  新增的是 `Jitter-dev.cmd`（334 B，指向开发版 exe）。关掉 dev 自启后只剩正式的那份。
- dev 实例退出后，正式实例的 runtime 文件仍在、3000 仍正常。
- `scripts\dev-instance.ps1` 实际跑通（脚本里曾把 health 接口的 `url` 字段取错，已修）。

**只读探针实测结论（v2.1.18）**

- 对正式库跑 `probe --db "D:\下载\jitter\data\app.db" --logs "…\data\logs" --limit 5`，
  正常输出 4 个任务、364 条记录（其中 258 条出错）、全局设置、任务明细、最近记录、运行日志尾部。
- **探针前后 `app.db`(684032 B) / `app.db-wal`(4169472 B) / `app.db-shm`(32768 B)
  的大小与 mtime 全部不变**，正式实例全程照常在跑。
- 探针不占端口、不抢互斥体、不初始化自己的数据库。

**界面实测结论（v2.1.18，dev 实例 3111）**
- 顶栏版本号旁出现橙色「实例 dev」标记；正式实例不显示（默认实例不标）。
- 设置页「运行信息」区有「实例」行，显示
  `dev （非生产实例，配置 / 数据 / 开机自启都与生产实例互相独立）`。
- 设置页同时显示 dev 实例自己的安装目录 / 数据文件 / 开机自启文件路径，都是 dev 专属的。
- 页面 0 console error / 0 warn。

> ✅ **副本实例的副作用已根治**：v2.1.17 之前所有实例共用 `%APPDATA%\Jitter\jitter.runtime.json`，
> 副本实例启动会覆盖它、退出时会删掉它，测完还得手工改回 `{"port":3000,"pid":<用户实例PID>}`。
> v2.1.18 起配置目录按实例隔离，这个坑不复存在。

**界面实测结论（v2.1.17，副本实例 3111）**
- 任务表单第 5 段「日志保留」正常渲染，下拉共 8 项：跟随全局设置 / 保留 1、7、30、90、180、365 天 / 永久保留。
- 保存后落库正确：`/api/tasks` 返回 `log_retention_days`：设 30 天的任务 = 30，没设的 = null。
- 任务卡上出现「日志保留 30 天」标签；没单独设置的任务**不显示**标签（避免每张卡都挂噪音）。
- 从执行记录面板进清理弹窗：默认范围 = **只清理任务「上🚗」**，预检 15 条 / 21.5 KB。
- 从设置进清理弹窗：默认范围 = **清理全部任务**，预检 40 条 / 281 KB。
- 弹窗内切换范围会重新统计：15 条 ↔ 40 条，档位文案也跟着变（「只保留这个任务最近 10 天」↔「保留最近 10 天」）。
- 实跑一次任务级清理（保留最近 10 天）：删掉 2 条、剩 13 条；**另外两个任务的日志条数完全没变**。
- 保留天数确实驱动**查询窗口**（不只是删除）：设 1 天的任务可见条数 0；设「永久保留」(0) 的任务窗口返回 0、条数回到 10；没设的返回全局 30。
- 页面 0 console error / 0 warn。

> ✅ 副本实例的副作用已根治（见上文 v2.1.18 小节）：v2.1.18 起配置目录按实例隔离，
> `jitter.runtime.json` 不再共用，测完副本实例不需要手工改回端口与 PID。

**界面实测结论（v2.1.10 / v2.1.11）**- 顶栏单行：品牌 + 版本、状态位、时钟、指标、「试跑 curl」、「更多」；次要入口与语言切换都在「更多」下拉里，当前语言前带 ✓。
- 1920 宽屏下左右两栏铺满可用宽度，右侧执行记录不再只剩半屏。
- 任务卡「上次执行」单行（结果 tag + 「几小时前」），完整信息在悬停提示里。
- 日历中文下月份/星期正常（`Jan/Sun` → `1月/一`）；调休上班日显示「工作」+「调休 · 节日名」，图例「工作日」计数已含调休（2026-02：工作日 16 / 休息日 3 / 法定节假日 9 / 调休上班 2）。
- 日历星期表头与日期列**偏移 0px**（antd 默认右对齐，已改成左对齐并对齐内边距）。
- 日历只保留「月」视图，antd 的「月 / 年」切换已藏掉（年视图跟按天渲染对不上）。
- 详情抽屉里「通知详情」在最末尾独立分区，请求/响应各块顺序不变。
- JSON（请求头/请求体/响应头/响应体/通知响应体）走 `highlight.js`：JSON 缩进 2 空格 + 高亮，脚本按语言高亮，JetBrains Mono 等宽字体，长行折行。
- 执行记录一行：任务 → 时间 → 耗时 → 触发方式 → 请求地址 → 状态标签（HTTP 状态 / 成功 / 已通知）→ 「详情 ›」。
- 执行条件区新增「只在已连接网络时执行」复选框，下方实时显示当前网络（本机实测为「以太网」）；
  底部固定一行「多个执行条件是「与」的关系：必须全部满足才执行，任意一个不满足就跳过本次。」。


---

## 八、发布

- 打 `v*` 标签触发 `.github/workflows/release.yml`。
- **资产名必须保持 `jitter-<platform>-<arch>.zip`**（platform ∈ windows/macos/linux，arch ∈ x64/arm64），
  内置升级逻辑按这个名字找包，改名会让升级找不到。
- 包内只有 `jitter.exe`（Windows）或 `jitter`（其它平台），同时发布同名 `.sha256`。
- 五个平台：windows-x64、macos-arm64、macos-x64、linux-x64、linux-arm64。
- `Dockerfile` 是三阶段（前端 → Rust 构建 → debian-slim 运行），别把 `rust/target` 拷进构建上下文（本地有十几 GB）。
- 本机没有 docker 命令，Dockerfile 改动后未实跑验证过。

---

## 九、文档同步约定

- **README.md 面向用户**（怎么用、怎么排查、怎么升级），**本文面向维护者**（架构与约定）。
- 改动命令、路径、字段名、环境变量、配置项时，两份文档都要核对。
- 文档里不写「以后补」这类空洞句子；拿不准就去读代码。
---

## 十、访问密码 / 服务器部署（2026-12-11）

设计文档：`docs/design/2026-12-11-lan-access-and-password-gate.md`（含决策记录与实施记录）。

### 10.1 一句话结构

- 领域逻辑在 `jitter-core/src/auth.rs`（Argon2id、会话校验/续期、模式缓存）；
  SQL 在 `db.rs` 的「访问密码与会话」一节（`auth_credential` / `auth_sessions` 两张表）；
- HTTP 层在 `jitter-app/src/auth.rs`（Cookie、`require_session` 中间件、限速、6 个接口）；
- 前端：`stores/auth.ts` + `components/auth/LoginGate.vue` + `SettingsDialog` 的「访问密码」tab。

### 10.2 必须记住的约定

| 约定 | 原因 |
| --- | --- |
| `authMode` 缺省/读不到 = `disabled` | 老库升级上来行为零变化；写坏配置也不会把人锁在门外 |
| **不要 bump `SCHEMA_VERSION`** | 新表全是 `IF NOT EXISTS`，旧版程序能继续打开新库（可回退约定） |
| 密码永远不进日志、不回显 | 错误文案统一成「密码不正确」；`login` 只记来源 IP |
| 会话只存 `SHA-256(token)` | 库被拷走也换不回可用 Cookie；明文 token 只在浏览器里 |
| 中间件读库失败 → 放行 | 密码哈希在同一个库，失败成「拦住」会让所有人（含管理员）彻底进不去 |
| 改密码/开关密码后必须 `auth::invalidate_mode_cache()` | 否则中间件会按旧模式放行/拦截 |
| `--port` 会同时关掉端口自增 | 服务器上「悄悄换端口」是最难排查的故障 |
| `/api/runtime/*` 仅对回环放行 | 第二实例交接走本机回环、不带 Cookie；这些接口只有「唤起页面」类动作 |
| **恢复备份后必须 `invalidate_mode_cache()`** | 恢复会换掉整个库：不失效会让进程继续按旧模式判断（旧 enabled → 全站登不进去；旧 disabled → 鉴权失效）。已在 `restart_service_after_restore` 里做，并预热新库模式 |
| 鉴权路径的库访问一律走 `db::blocking` | 只有 2 个 tokio worker；Argon2 一次 30–80ms，在 worker 上跑会拖慢所有请求 |
| `auth_credential` / `auth_sessions` 对数据库浏览器隐藏 | 需求是「库里扫不出来」，应用自己的浏览功能也不该显示哈希 |
| `enable` 在已开启时返回 409 | 改密码必须先证明知道旧密码；否则被盗用的会话可以直接换掉密码把人锁死 |

### 10.3 中间件位置

`build_router` 里三个 `.layer` 的顺序不能动：

```rust
.merge(crate::runtime::runtime_router())   // 必须 merge 在 auth 层之前
.merge(crate::auth::auth_router())
.layer(middleware::from_fn(crate::auth::require_session))
.layer(middleware::from_fn(local_boundary_middleware))   // 最外层：Host/Origin 先挡
```

漏掉 auth 层 = 内网裸奔；把 auth 层放 `merge` 之前 = 运行时路由绕过鉴权。

### 10.4 新增的配置项（`jitter.config.json`）

| 键 | 默认 | 作用 |
| --- | --- | --- |
| `allowedHosts` | `[]` | 非空时只放行名单里的主机名（+ 回环）。空 = 绑定通配地址时放行任意 IP / 合法主机名 |
| `bindSessionToIp` | `true` | 会话是否绑定登录时的 IP；NAT 场景可关 |
| `cookieSecure` | `false` | 反代 HTTPS 时置 true |
| `trustProxy` | `false` | 读 `X-Forwarded-For` 当客户端 IP；只有「只有反代能连进来」时才开 |

### 10.5 命令行

```bash
jitter --port 8080 --host 0.0.0.0     # 端口 > PORT 环境变量 > 配置文件 > 3000
jitter auth reset [--db <路径>]       # 只清密码与会话，不碰任务/日志
jitter probe [--db …]                 # 既有只读诊断
```

`auth` 子命令在 `main()` 里于配置解析之后、日志初始化之前分流（和 `probe` 一样不起服务、不抢锁）。

### 10.6 已知未验证

- Linux 真机：systemd / `deploy/install-linux.sh` / Docker 均未实跑（沿用既有约束，本机是 Windows）。
- 反向代理 + TLS 只做了 Host 校验的单元级验证。
- 浏览器实机点击未做（只过 typecheck + build + 接口冒烟）。
- `cargo clippy` 在 rustc 1.100 下会因既有 `tray.rs` 的 `255.0 - 255.0` 报 `eq_op` 错误（与本次改动无关）。

### 10.7 服务管理（start / stop / restart / status，2026-12-11）

- 入口：`jitter-app/src/service.rs`（命令行 + 拉进程），控制端点：
  `runtime.rs` 的 `POST /api/runtime/control`，页面：`POST /api/restart`。
- **停止/重启的执行者是被管理的进程本身**，命令行只负责「找到它、让它做、等结果」：
  CLI 读运行时文件拿 port/nonce → 回环 POST → 服务端校验 nonce → 取消退出令牌
  （restart 时先 `spawn_replacement()`）。
- **控制通道的两道闸**：只接受回环来源 + nonce 必须等于 `instance_nonce()`。
  Unix 上运行时文件是 `0600`（`create_unique_temp` 里设的），所以能控制服务的人
  等价于「能读该用户文件的人或 root」，与 `kill` 的权限面相当。
- **SIGTERM 现在走优雅关停**（`wait_for_shutdown_signal`）：`systemctl stop` / `docker stop`
  会等在途请求收尾、清运行时文件；以前是直接被干掉（WAL 不坏，但收尾不跑）。
- CLI 与 systemd 的关系：**systemd 托管时用 `systemctl stop|restart`**，不要用
  `jitter stop|restart`（后者退出后 `Restart=always` 会把它拉起来，看起来像停不掉）。
  `jitter status` 任何时候都可用。
- `jitter start` 的守护进程用 `setsid`（Unix）/ `DETACHED_PROCESS + CREATE_BREAKAWAY_FROM_JOB`
  （Windows，失败自动退回不带 breakaway）脱离父进程；输出写 `logs/console.log`。
  **Windows 上如果 shell 捕获了 stdout，命令会一直挂到守护进程退出**（句柄继承），
  这是已知限制，文档里已写明改用 `Start-Process` / 任务计划程序。
- 退出码约定：`status` 运行中 0、未运行 3；`stop` 幂等（本来就没跑也返回 0）。

### 10.8 跨端验证状态（2026-12-11）

报告：`docs/design/2026-12-11-cross-platform-verification.md`。

| 平台 | 编译（含测试） | 测试 | 运行 |
| --- | --- | --- | --- |
| Windows x64 | ✅ 0 warning | ✅ 650 项 | ✅ 压测/重启压测/备份恢复 |
| Linux x64 | ✅ `--target x86_64-unknown-linux-gnu` | CI 会跑 | ❌ 未实测 |
| macOS arm64/x64 | ✅ 两个 target | CI 会跑 | ❌ 未实测 |
| 前端 | ✅ typecheck + build | ✅ 265 项 | ⚠️ 未真实点击 |

做法：交叉检查时用桩 C 编译器（`CC/AR`）跳过 ring/SQLite 的本地编译，只做类型检查。
**这不是运行时验证**，上线前请按报告第五节的清单在服务器上跑一遍（start/status/restart/stop、
SIGTERM、auth reset、旧备份恢复）。

两处测量教训（写下来免得再犯）：
- `GET /api/tasks` 返回 `{tasks:[...]}`，数条数要取 `.tasks.Count`；直接 `.Count` 得到的是对象属性个数（恒为 1）。
- 重启压测里 handles 短暂上涨是连接churn，空闲后会回落；判断泄漏要看空闲后的读数。

### 10.9 兼容性结论（已用真实数据验证）

- 用改动前的真实库（`data/app.db`，2026-11-24）副本启动：任务/日志/看板可读，两张新表自动补齐，
  `authMode` 缺省为 `disabled`。
- 旧备份往返（做备份 → 开密码 → 恢复那份旧备份）：恢复后立刻回到开放状态、数据完整、
  不需要重启（这是 F1 修复的直接验证）。
- 新库给旧版程序：不 bump `SCHEMA_VERSION`，旧版忽略新表照常启动（构造保证，未实跑旧二进制）。
- 复查报告：`docs/design/2026-12-11-lan-access-review.md`（9 个问题的定位、修复与剩余风险）。

---

## 十一、v3.0.0：接口调试工作区 P0（2026-12-23）

需求与验收：`docs/design/2026-12-21-api-debug-workspace.md`。发布版本 **v3.0.0**；
交付前已用隔离实例（`ci-workspace-e2e` 端口 18092、`ci-upgrade-e2e` 端口 18093）和本机回显验证。

### 11.1 入口与用户路径

- 顶栏新增一级页签「定时任务 / 接口调试」，默认定时任务；`ApiWorkspace.vue` 用 `v-show` 常驻，切页不丢任务状态 / 草稿 / 结果 / 历史筛选。
- 接口调试：左栏新建、导入 cURL、从任务导入、搜索、历史 / 接口库；主区环境 / 方法 / URL / 发送 / 预览 / 保存 / 另存 / 转为任务 / 同步到已有任务；统一编辑器（Query / Headers / Cookie / Auth / Body JSON 源码与树 / 请求级变量 / 高级 / 执行条件 / 成功判定 / 通知）；结果区复用 `ResponseViewer`。
- 任务快捷试跑（顶栏 / 任务卡 / 任务表单）改走草稿模式：主请求 / 前置请求 / 通知请求三个分段共用统一 `RequestEditor`（前置 / 通知新建 URL 用 cURL 视图），记录独立调试历史（`source=debug|task`），不写正式 `logs`；旧 `test_runs` 仍可回看，标记「旧记录」、不补全/不重放。
- 任务 → 工作区通过「从任务导入」或 `GET /api/requests/task-draft/:taskId`；旧 cURL 优先，结构化字段回退，限制写入 `warnings`（旧 cURL 非法时不能当无损配置自动重发）。
- 工作区 → 任务：「转为任务」把预览后的固定值预填进 `TaskForm`（`applyResolvedTaskPayload`）；「同步到已有任务」由 `TaskSyncDialog` 处理，默认仅主请求，差异并排、可取消零写入，确认时带 `expected_updated_at`，保留排期 / 启停 / 展示 / 日志等旧字段。

### 11.2 后端与数据

- `jitter-core/src/request_draft.rs`（约 3300 行，纯函数）：版本化 `RequestDraft` / `HttpDraft`、cURL 双向解析与 CMD/Bash 续行、变量三层解析与按字段编码、JSON 类型化替换、Header 合并计划、模板/实际 cURL 导出、预览/校验、旧任务转草稿。`curl_parser.rs` 仅把既有辅助函数改为 `pub(crate)` 并导出分类辅助，旧解析行为不变。
- `db.rs` 加法迁移（`SCHEMA_VERSION` 仍为 1）：`request_history`、`saved_requests`、`request_collections`、`request_environments`、`request_variables`；`init_db` 事务内幂等建表并把未完成 `request_history` 标成 `interrupted`；`request_history` 列表 SQL 不选正文 / 步骤；清理只动 `request_history`；删除任务沿用旧约定删 logs/test_runs，但不删独立调试历史。
- `api.rs` 新增：`/api/requests/{parse,preview,task-draft/:taskId}`、`/api/request-history*`、`/api/request-collections*`、`/api/saved-requests*`、`/api/request-environments*`、`/api/request-variables`、`/api/tasks/:id/request-history`；`/api/test/run` 新增 `mode:"draft"` 分支（attemptId 幂等占位、失败也留档、留档失败不重发、`history_id/history_saved/history_error/sent/duplicate`）；旧载荷 `{curl, ...}` 完全走原逻辑、旧 `test_runs` / 10 条策略不变。
- draft 执行走 `run_test_bench_resolved` + `ResolvedRequest`（主 / 前置 / 通知各自 options），仍复用同一执行器 / 条件 / 通知 / 超时链路；`debugBodyLimitBytes`（默认 4 MiB）只用于 draft 试跑，旧载荷仍用 `logBodyLimitBytes`。`parse_task_input` 支持可选 `request_options/precheck_options/notify_options`；`PUT /api/tasks/:id` 支持可选 `expected_updated_at`（冲突 409 `TASK_VERSION_CONFLICT`）。
- 新响应字段 / 路由细节见 `.tmp/workspace-contract.md`（本地实施契约）；错误沿用 `{error, code?, field?, hint?}`。环境被接口引用默认 409 `ENVIRONMENT_IN_USE`，force 删除会清 `environmentId` 且接口 version+1；历史置顶删除需 `confirm_pinned`；清理默认 `keepDays=180`、排除置顶，`all/before/source/taskId/savedRequestId/includePinned` 可选。

### 11.3 前端新文件

- `web/src/types/workspace.ts`、`api/workspace.ts`、`stores/workspace.ts`；`components/workspace/` 19 个组件（`ApiWorkspace`、`RequestEditor`、`KeyValueEditor`、`BodyEditor`、`JsonTreeEditor`、`CurlEditor`、`CurlImportDialog`、`HttpDraftEditor`、`ConditionsEditor`、`ResponseViewer`、`HistoryPanel`、`HistoryDetailDrawer`、`HistoryCleanupDialog`、`SavedPanel`、`EnvironmentDialog`、`TaskSyncDialog`、`ExtractVariableDialog`、`SaveRequestDialog`、`copy.ts`）。
- `utils/draftBridge.ts`（任务表单 ↔ 草稿）；`TaskForm.vue` 保留旧模式并新增 options 保留 / `applyResolvedTaskPayload` / 草稿回填；`TestBenchDialog.vue` 改用统一 `RequestEditor` + `ResponseViewer`，支持草稿试跑、历史回看与旧记录说明；`App.vue` 一级入口 / 转为任务 / 同步后刷新；两套 locale 各新增约 790 行（无裸 `|`）。
- 关键 `data-testid`：`nav-tasks/nav-workspace`、`ws-*`（发送、导入、预览、历史、接口库、环境、同步、清理、抽取等）。验证脚本依赖其中核心 id；改 UI 时尽量保留。

### 11.4 验证结果（2026-12-23，最终 release 构建）

- 前端：`bun run typecheck` exit 0；`bun run test` **49 文件 / 404 项全绿**（基线 40 / 295；新增 workspace pure 28 / store 36 / components 21 / page 5 / dialogs 5 / keyboard 3，以及 task-workspace-bridge 7、task-form-options 2、testbench-race 2）；`bun run build` 成功（chunk 2.21 MB / gzip 611 KB，保留既有大 chunk 警告）。
- Rust：`cargo +1.100.0 test --workspace --jobs 1` **786 passed / 0 failed**（基线 688；request_draft 69、request_workspace 12、testbench_draft 6、app 176）。`cargo +1.100.0 build --release -p jitter-app --jobs 1` 成功。
- 隔离后端验收：`scripts/workspace-acceptance.mjs` 在最终 release 上 **85/85**；真实浏览器（Brave + Playwright）：`e2e-workspace-browser.mjs` **28/28**、`e2e-workspace-advanced.mjs` **30/30**（A01–A11、A13 主要交互 + 试跑前置跳过；无 console/page error、无 5xx）。
- 升级/备份/回退：`scripts/verify-upgrade-backup.mjs` **22/22**——旧版 v2.1.51 建旧库（task/log/test_run）→ 新版升级补齐 5 表且旧内容不变 → 重复启动幂等 → 旧备份恢复 → 新备份恢复 → 旧版二进制回退可读 → 新版重开仍保留新历史/置顶/正文。
- 重启/中断：主实例重启前后 pinned=1 / tasks / saved / envs 保持；插入 pending 历史后重启自动标 `interrupted`（错误「程序异常退出，结果未知；不会自动补发」），回显调用数 0→0，不补发。
- 日志 / 证据：`.tmp/final-cargo-test.log`、`.tmp/final-vitest.log`、`.tmp/ci-workspace-e2e/acceptance-release-final.log`、`browser-release-final.log`、`browser-advanced-final.log`、`.tmp/ci-upgrade-e2e-result.log`；截图在 `.tmp/ci-workspace-e2e/screens/`。详细 A01–A14 报告见 `docs/design/2026-12-23-api-debug-workspace-implementation-report.md`。
- 发布前独立审查（`/ponytail-review`）确认并修复 23 个真实问题（后端 8、解析核心 8、前端 7），新增/更新回归后上述最终数字；新增错误码 `ATTEMPT_INTERRUPTED`（409，中断 attempt 重试不再返回伪造成功）、`ENVIRONMENT_NOT_FOUND`（400，保存接口引用不存在环境）、pending 历史 DELETE 409 `ATTEMPT_IN_PROGRESS`、page 越界 400 `INVALID_QUERY`；详见实施报告第 6 节。

### 11.5 已知限制与回退

- `TestBenchDialog` 的主 / 前置 / 通知已分段共用 `RequestEditor`（嵌入时新建前置 / 通知 URL 用 cURL 视图；无工作区顶部 URL 栏）；`TaskForm` 内联的前置、通知仍使用 cURL 文本输入，完整参数表编辑在接口调试工作区内完成。任务下复杂的非 cURL 旧配置在统一编辑器里可能有损，界面通过 `warnings` 明示并避免自动重放。
- 调试正文默认 4 MiB 上限，超过即截断并标记；未实现流式 / 外置正文分片（与正式日志的内容寻址存储相互独立）。
- 旧版回退：停止新进程后直接换回旧二进制即可；新增表保留，旧版忽略它们。恢复旧备份到新版会自动补齐新表；恢复备份前系统仍会生成安全快照。
- 清理：本轮测试实例 / 回显服务应全部停止；本次 `ci-workspace-e2e`、`ci-upgrade-e2e` 进程已停，临时数据 / 截图留在 `.tmp/` 作为证据（`git` 忽略），未触碰用户生产实例与真实业务库。
