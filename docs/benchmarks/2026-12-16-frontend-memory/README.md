# 2026-12-16 前端内存基准数据

这里保存 2026-12-16「693 MB 内存」专项复查的原始测量结果。复现脚本在仓库
`scripts/frontend-memory-bench.mjs` 与 `scripts/frontend-memory-soak.mjs`，
分析报告在 `docs/design/2026-12-16-frontend-memory-profile.md`。

## 环境

- Windows，Node v26.15.0。
- Chromium 1248（Playwright 自带，`--headless`，版本 `156.0.8078.4`），
  视口 1440×900，`--enable-precise-memory-info`。
- 每次采样前执行两次 `HeapProfiler.collectGarbage`，再等待 300ms。
- `heapMB` 来自 CDP `Runtime.getHeapUsage().usedSize`；`dom` 来自
  `Memory.getDOMCounters`；`processes.*.privateMB` 来自 Windows
  `Get-Process.PrivateMemorySize64`（按 CDP `SystemInfo.getProcessInfo` 的进程 ID 汇总）。
- 这组数字是 Chromium 进程/堆指标，不等同于 Chrome 界面上的标签悬停提示
  「内存用量」；后者还受浏览器版本、扩展、GPU 与统计口径影响。相对对比在同一
  环境下完成。

## 数据集与运行方式

- 基线：复制生产库快照到隔离目录，在隔离参数（`JITTER_INSTANCE=memtest`，
  独立端口 3113）下用 v2.1.48 发布二进制启动；副本里 12 个任务全部改为
  `stopped`，不触发调度。生产实例 `D:\下载\jitter` 的库、进程、配置全程未动。
- 修复版：从当前工作区 `bun run build`，用 `vite preview`（4173）提供静态产物，
  代理（5180）把 `/api` 转发到 3113；本机 node_modules 偏 antdv-next 1.8.3，
  `bun.lock` 锁 1.8.2，Tabs/Spin DOM 未变（CI 会用锁文件再验证）。
- 大任务 `公司DeepSeek额度` 有约 3170 条成功日志；不同 run 之间在 3168–3172
  之间波动（隔离副本早期有 2 条手工执行记录，且保留了清理；不影响结论）。
- 生产上 `jitter.logsOutcome` 与 `jitter.mergeLogs` 会持久化。截图场景 =
  `jitter.logsOutcome=success` + `jitter.mergeLogs=false`：启动后直接挂出
  3170 条筛选结果。`07-persisted-filter-reload` 就是重载后的这个状态。
- 基准与浸泡脚本都拒绝默认连接 3000 端口，并在浏览器里拦截除
  `GET` 和只读 `POST /api/schedule/preview` 之外的 API 请求（记录在 `blockedRequests`）；
  场景基准与虚拟长稳的运行里 `blockedRequests` 均为空；两条 60 分钟主浸泡在加拦截前启动，
  原始 JSONL 里没有该字段。脚本只应指向隔离实例。

## 文件

| 文件 | 内容 |
| --- | --- |
| `baseline-scenarios.json` | v2.1.48 基线：初始、20 个详情、筛选大列表、滚到底、重置、持久化筛选重载；含空页 floor |
| `fixed-scenarios.json` | 修复版同一组场景 |
| `baseline-soak.jsonl` | v2.1.48：启动时加载大列表一次后重置回 50 条，再跑 60 分钟轮询/互动 |
| `fixed-soak.jsonl` | 修复版：同一 60 分钟脚本 |
| `fixed-virtual-soak.jsonl` | 修复版（含轮询增量）：`--keep-filtered=true`，大列表持续挂载 20 分钟，每 10 分钟滚动 + 开关设置 + 开关详情 |

## 复现命令

```powershell
$env:PLAYWRIGHT_CORE_PATH = '<...>/node_modules/playwright-core'
$env:CHROME_PATH = '<...>/chrome.exe'

# 场景基准（基线改 --url=http://127.0.0.1:3113，输出改 baseline-scenarios.json）
node scripts/frontend-memory-bench.mjs `
  --url=http://127.0.0.1:5180 --task=公司DeepSeek额度 --label=fixed `
  --out=docs/benchmarks/2026-12-16-frontend-memory/fixed-scenarios.json

# 60 分钟长稳
node scripts/frontend-memory-soak.mjs `
  --url=http://127.0.0.1:5180 --task=公司DeepSeek额度 --minutes=60 --label=fixed `
  --out=docs/benchmarks/2026-12-16-frontend-memory/fixed-soak.jsonl

# 大列表常驻长稳
node scripts/frontend-memory-soak.mjs `
  --url=http://127.0.0.1:5180 --task=公司DeepSeek额度 --minutes=20 --label=fixed-virtual `
  --keep-filtered=true `
  --out=docs/benchmarks/2026-12-16-frontend-memory/fixed-virtual-soak.jsonl
```

## 说明

- 两条 60 分钟主浸泡（11:13–12:16 CST）与 20 分钟虚拟长稳（约 12:10–12:31）跑过；
  JS heap、DOM、listeners 是每页独立的，进程 private 会受机器调度/分配器影响，因此报告里
  同时给出 JS heap 与 renderer private，不把单个数字当唯一真相。
- 修复版最终构建在虚拟列表 + `shallowRef` 之外，还把筛选/时间范围列表的周期轮询改为
  「只拉最新一页并合并」；`fixed-virtual-soak.jsonl` 就是这版构建的结果。更早一轮
  （未含增量轮询、大列表常驻）曾观察到 renderer private 约 16 MB/min 的 native 增长，
  因此追加了这项修复；该轮临时数据没有作为最终记录保留，诊断数据摘要写在设计报告第七节。
- 原始 JSON 里的任务名、PID 均来自本机隔离环境；仓库外分享前请按内部数据政策处理。
