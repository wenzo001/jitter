# 前端内存专项复查：693 MB 从哪来、是不是泄漏、100x 能做到多少

2026-12-16，用户反馈 127.0.0.1:3000 的 Jitter 页面在 Chrome 里占到约 **693 MB**，
要求功能不变、查清是否泄漏、尽量把内存压缩 100 倍。本文记录测量口径、根因、修复、
前后对比、60 分钟长稳与物理下限证明。原始数据在 `docs/benchmarks/2026-12-16-frontend-memory/`，
复现脚本在 `scripts/frontend-memory-bench.mjs` / `scripts/frontend-memory-soak.mjs`。

> 基线版本：v2.1.48；修复随 v2.1.49 发布：https://github.com/wenzo001/jitter/releases/tag/v2.1.49

## 一、结论（先看这 6 条）

1. **693 MB 来自两个叠加机制，不是经典的对象泄漏：**
   ① 生产上 `jitter.logsOutcome` 与 `jitter.mergeLogs` 会持久化；当筛选停在
   「只看成功」、合并关闭时，最大任务（约 3170 条）在页面启动后就被全部挂载；
   ② 即使首次挂载做了虚拟化，4 秒轮询在筛选模式下还会每轮重新拉取 5000 条并
   重建数组，长时运行会让 renderer 的 native/private 内存继续上涨。
2. 用 v2.1.48 发布二进制 + 生产库快照在隔离实例复现该状态：
   **JS heap 428.7–481.8 MB、DOM 节点 148k–151k、事件监听器 6.8k–6.9k、
   renderer private 747–817 MB**，与截图里 693 MB 的 Chrome 标签统计同量级。
3. 过滤后退回默认 50 条，heap 会回到约 28 MB；连续 3 次「加载大列表 → 重置」
   每次都能回落，没有 JS 对象累积。**没有经典泄漏**；但大列表 + 全量轮询确有
   可复现的 native 内存增长，因此两处都修了。
4. 修复是**按行虚拟列表**（只挂视口附近的 13 行左右）+ 日志数组 `shallowRef`
   （不再为 3170 条记录建深度响应式代理）+ **筛选列表的轮询只增量拉最新一页并合并**
   （轮询仍是 4 秒一次，不降频、不停用）。功能、数据量、筛选/合并/展开/加载更早/
   详情抽屉全部保留。
5. 截图对应场景（启动即加载筛选结果）：**heap 428.69 → 21.27 MB（20.2x）、
   DOM 148,266 → 3,131（47.4x）、listeners 6,809 → 492（13.8x）、
   renderer private 746.97 → 155.97 MB（4.8x）**；加载 3170 条相对常规 50 条页面的
   **增量 heap 从 +404.7 MB 变成 0（甚至低于常规页面）**。
6. **「总内存 ≤ 7 MB」物理上做不到**：同一浏览器里 `about:blank` 空页的
   renderer private 已是 **83.5 MB**（JS heap 0.55 MB），空页整棵 Chrome 进程树
   private 约 200 MB；Jitter 常规 50 条页面的 JS heap 基线本身约 24 MB。
   7 MB 甚至装不下一个空渲染器。下面给出逐项预算与真实下限；100x 只在
   「大列表带来的增量内存」这个口径下达到（截图场景直接归零），绝对总量是 4.8–20x。

## 二、测量口径与隔离环境

- 机器：Windows；浏览器：Playwright 自带 Chromium 1248（`156.0.8078.4`，headless），
  视口 1440×900，启动参数 `--enable-precise-memory-info`。
- 每次采样前执行两次 `HeapProfiler.collectGarbage`，等待 300ms。
- 指标：
  - `heapMB` = CDP `Runtime.getHeapUsage().usedSize`；
  - DOM nodes / listeners = CDP `Memory.getDOMCounters`；
  - renderer private / working set = Windows `Get-Process` 的
    `PrivateMemorySize64` / `WorkingSet64`，按 CDP `SystemInfo.getProcessInfo` 的进程 ID 汇总。
- 这组数字不是 Chrome 标签悬停提示里的「内存用量」原值；后者还受 Chrome 版本、
  扩展、GPU、缓存和统计口径影响。基线与修复版在同一浏览器/同一脚本下对比。
- **未触碰生产**：基线用 v2.1.48 发布二进制 + 生产库快照（SQLite backup API
  只读拷贝到隔离目录），以 `JITTER_INSTANCE=memtest`、端口 3113 启动；副本里
  12 个任务全部改成 `stopped`，不触发调度。生产 `D:\下载\jitter` 的库、进程、
  配置全程没有重启、升级或写数据。
- 修复版：当前工作区 `bun run build`，`vite preview`（4173）+ 本机代理（5180）转发
  `/api` 到 3113。本机 `node_modules` 是 antdv-next 1.8.3，CI 用 `bun.lock` 的 1.8.2；
  两者 Tabs/Spin DOM 一致，CI 以锁文件为准再次验证。
- 大任务 `公司DeepSeek额度` 约 3170 条成功记录；不同 run 在 3168–3172 之间。
  基准场景见 `benchmark README`。

## 三、复现截图场景与「为什么」

持久化状态（`web/src/stores/logs.ts` 的 `useStorage`、`LogsPanel.vue` 的
`jitter.mergeLogs`）让页面在重载后保留「只看成功」+「合并关闭」。默认选中的最大
任务有约 3170 条成功日志，于是启动后一次挂出 3170 个 `LogRow`，每行约 4 个 Ant Tag
和 1 个详情按钮；实测 DOM 约 150k 节点、6.9k 监听器、heap 约 430–480 MB。
单独把合并打开（同样加载 3170 条、但只挂 25 组）时旧版 heap 只有约 30–35 MB，
说明大头不是日志数据本身，而是**逐行组件/DOM 的挂载成本**。

**第二个机制（虚拟化之后才暴露）**：`App.vue` 的 4 秒轮询会调
`logs.load(..., { reset:false })`。在 `outcome=success` 时，`logs.ts` 把请求的
`limit` 放大到 5000；也就是每 4 秒重新下载并解析约 3170 条记录、重建数组。
JS heap 在 GC 后仍只有约 23 MB，但 renderer private 在 9 分钟内从 155 MB 涨到
312 MB；把 `/api/tasks/*/logs` 轮询临时拦截后，2.5 分钟里 private 只从 79 MB
到 84 MB（不拦时 80→120 MB）。这是 Chrome/Blink 侧对高频大响应分配的原生内存
增长，不是 JS 可达对象累积；只做虚拟列表而不改轮询，长时仍会把页面推高。

基线场景（`baseline-scenarios.json`，v2.1.48 隔离实例）：

| 场景 | JS heap | DOM nodes | listeners | renderer private |
| --- | ---: | ---: | ---: | ---: |
| 常规 50 条（合并关） | 24.00 MB | 4,844 | 552 | 149.81 MB |
| 浏览 20 条详情后 | 27.21 MB | 4,923 | 579 | 160.75 MB |
| 筛选成功，加载约 3170 条 | **481.77 MB** | **150,645** | **6,934** | **814.78 MB** |
| 大列表滚到底 | 480.51 MB | 150,649 | 6,932 | 817.40 MB |
| 重置回 50 条 | 34.91 MB | 7,233 | 690 | 196.48 MB |
| **启动即持久化筛选（截图场景）** | **428.69 MB** | **148,266** | **6,809** | **746.97 MB** |

## 四、到底是不是泄漏？

- 连续 3 次「筛选大列表 → 重置」的独立循环（相同隔离环境）：
  峰值 heap 473 → 427 → 475 MB，重置后分别回到 27.8 / 28.0 / 28.2 MB，
  DOM 节点每次回到 4,857，listeners 每次回到 578。**没有跨轮累积**。
- heap snapshot（修复版、3170 条列表、滚动并开关 5 次详情）：
  非零 `detachedness` 节点从 fresh 的 2,563 个（298.2 KB 自大小）到操作后的
  2,593 个（301.6 KB），只多 30 个节点 / 3.4 KB；没有随 3170 行列表增长。
  详细数据见 `fixed-heap-snapshot-summary.json`。
- 60 分钟主长稳（见第七节）：轮询、切可见性、开关设置、开关日志详情后，
  节点数与监听器数在打开隐藏弹窗/抽屉的那次跳变后保持稳定；GC 后 heap 在
  小范围内波动（60 分钟斜率约 0.004–0.016 MB/min），没有线性增长；
  renderer private 有 native/allocator 漂移（约 1.6 MB/min），baseline 与修复版同趋势。
- 结论：**没有经典的对象泄漏**。693 MB 是两处可复现的机制叠加：首次全量挂载 +
  筛选状态下 4 秒轮询重复拉全量；修掉这两处后，截图场景的 JS heap 峰值降到
  21 MB，且大列表常驻时 native 内存也不再被大响应轮询推高（见第七节虚拟长稳）。

## 五、修复内容

### 1. 按行虚拟列表（`LogsPanel.vue` + `utils/virtual-list.ts`）

- 把合并组展开成「组头 + 展开子行」的扁平 `displayRows`；同一套 `displayRows`
  同时供虚拟与非虚拟路径使用。
- 行数 > 80 时启用虚拟窗口：外层 `.log-list` 仍是唯一滚动容器，内部用
  `log-virtual-content` 撑总高度、`log-virtual-window` 用 `translateY` 移到
  当前窗口；只挂视口附近的行（典型 306px 高视口 + 6 行 overscan → 13 行）。
- 行高可变（错误行、换行文本、展开子行）：先用估算高度，再用 `ResizeObserver`
  测量已挂载行并修正；`virtualRange` 用前缀和 + 二分找窗口（纯函数，有单测）。
- 展开大合并组不会一次挂几千个子行：例如展开 753 条的组，实测仍只挂 13 行、
  滚动高度 3.5 万 px。
- 原有功能保留：合并/展开、加载更早、结果筛选、时间范围检索、合并开关、
  详情抽屉、`只看成功/失败/跳过`、空态/错误态、滚动复位。
- DOM 类名从 `.log-group/.log-group-body` 改为按行 `.log-row-top/.log-row-sub`，
  视觉上用 padding/border 复刻原来的组间距、分隔线、左侧缩进与浅底。

### 2. 日志数组 `shallowRef`（`stores/logs.ts`）

日志行只整体替换、不原地改单条。把 `logs` 从 `ref` 改为 `shallowRef`，避免对
3170 条记录逐个创建深度响应式代理；`groups/displayRows` 依赖数组引用变化，
现有读取和测试语义不变。筛选大列表时 heap 从约 30 MB 进一步降到约 21–29 MB。

### 3. 筛选列表轮询改为增量合并（4 秒轮询不变）

- `logs.load` 新增 `incremental` 选项；`App.vue` 的周期轮询
  `refreshLogs(false)` 传入。筛选 / 时间范围模式下的轮询仍然每 4 秒发起，
  但只请求最新一页（`pageSize`，默认 50）并合并进现有列表，不再每轮拉 5000 条。
- 首次筛选、切换任务/口径/时间范围、手动刷新仍走 `reset=true` 的全量拉取；
  `load older` / 时间范围翻页逻辑不变，显示上限 5000 仍保留。
- 合并语义与原来一致：新记录按 id 覆盖/追加、按时间倒序、更新 `matched_total`；
  原本就不从合并结果里剔除未返回的旧 id，所以不会引入新的「旧记录消失」问题。
- 实测（修复版、筛选 3170 条常驻）：拦截日志轮询时 renderer private 2.5 分钟
  80→84 MB；不拦截时 80→120 MB。加上增量后，20 分钟常驻虚拟长稳中 private
  从 157 MB 到 198 MB（中间打开设置/详情后有一次约 +27 MB 的固定 DOM 跳变），
  tick 11–20 斜率 +1.46 MB/min，与常规 50 条主长稳的 +1.56–1.58 MB/min 同量级；
  不再以约 16 MB/min 上涨（见第七节）。

### 4. 缓存与生命周期收紧

- 行高缓存按查询身份（任务/结果口径/时间范围）清空；列表变空也清空；
  再设 10,000 条硬上限 + 最旧淘汰，长会话不会无限留 key。
- 只观察当前渲染出来的行；行卸载时 `unobserve + delete`；切换回非虚拟/组件卸载
  时 `disconnect` 并清 map；滚动更新用 rAF 合并。
- 跨标签页改 `jitter.logsOutcome` 时同时把 DOM `scrollTop` 归零，避免窗口与滚动位置脱节。

### 5. 回归测试与基准脚本

- `web/tests/virtual-list.test.ts`：前缀和、顶部/中间/底部、overscan、空列表、
  5000 行窗口有界、下边界恰好落行边界时保守多渲染一行。
- `web/tests/logs-virtual-list.test.ts`：5000 条筛选时只挂少量 `.log-item`，
  store 仍保留全部 5000 条；小列表仍按原 DOM 结构全量渲染。
- `log-outcome-filter.test.ts` 增加「筛选轮询只拉最新一页并合并」用例。
- 全套：38 个测试文件 / **282 项**通过；typecheck、production build 通过。
- `scripts/frontend-memory-bench.mjs` / `frontend-memory-soak.mjs`：可复现基准与长稳；
  默认拒绝 3000 生产端口、拦截会写数据的非 GET 请求、记录 git commit 与浏览器版本。
- Playwright 功能验证：滚动扫描、滚到底、加载更早（50→300）、合并开关切换、
  展开 753 条大组、错误行可变高度、虚拟列表里打开详情、移动端（收起看板后）；
  渲染节点/监听器在滚动期间保持有界。

## 六、前后对比与 100x 的诚实边界

### A. 场景对比（同一脚本、同一数据；`baseline-scenarios.json` / `fixed-scenarios.json`）

| 场景 | 指标 | v2.1.48 | 修复版 | 倍数 |
| --- | --- | ---: | ---: | ---: |
| 加载约 3170 条成功 | JS heap | 481.77 MB | 28.89 MB | 16.7x |
| | DOM nodes | 150,645 | 5,461 | 27.6x |
| | listeners | 6,934 | 616 | 11.3x |
| | renderer private | 814.78 MB | 156.54 MB | 5.2x |
| 大列表滚到底 | JS heap | 480.51 MB | 28.92 MB | 16.6x |
| | DOM nodes | 150,649 | 5,461 | 27.6x |
| | renderer private | 817.40 MB | 157.25 MB | 5.2x |
| **启动即持久化筛选（截图场景）** | JS heap | **428.69 MB** | **21.27 MB** | **20.2x** |
| | DOM nodes | 148,266 | 3,131 | 47.4x |
| | listeners | 6,809 | 492 | 13.8x |
| | renderer private | 746.97 MB | 155.97 MB | 4.8x |
| 常规 50 条（对照） | JS heap | 24.00 MB | 24.04 MB | 1.0x |
| 重置回 50 条 | JS heap | 34.91 MB | 32.81 MB | 1.0x |

**增量内存（相对同一版本常规 50 条页面的 heap 增量）：**

- 启动即持久化筛选（截图场景）：旧版 **+404.7 MB**；修复版 **−2.8 MB**
  （21.27 MB 甚至低于常规 50 条的 24.04 MB）→ 大列表增量**归零**，达到 >100x。
- 浏览 20 条详情后再筛选（最坏测试路径）：旧版 **+457.8 MB**；
  修复版 **+4.9 MB** → **约 94x**（未到 100x，但已消除 99%）。
- 滚到底：+456.5 MB → +4.9 MB（约 94x）。

**因此：**

- **总 JS heap** 降低 **16.6–20.2x**；**DOM** 降低 **27.6–47.4x**；
  **listeners** 降低 **11.3–13.8x**；**renderer private** 降低 **4.8–5.2x**。
- **大列表带来的增量 heap** 在截图场景归零、在最坏路径降低约 93x。
- **总内存 100x（693 → 7 MB）不可达**，原因见下。

### B. 物理下限与逐项预算

同机同浏览器 `about:blank`（`baseline-scenarios.json` 的 `floor.blank`）：

| 项目 | JS heap | renderer private | 说明 |
| --- | ---: | ---: | --- |
| `about:blank` 空页 | 0.55 MB | **83.51 MB** | 空渲染器也要 80+ MB private；整棵 Chrome 进程树 private 约 203 MB、working set 约 424 MB |
| Jitter 常规 50 条页面 | 23.95–24.00 MB | 146.36–149.81 MB | Vue + antdv-next + 应用代码 + 50 行 DOM |
| Jitter 修复后 3170 条列表 | 21.27–28.92 MB | 155.97–157.25 MB | 只挂 13 行；数据仍在 store |

- 空页 renderer private 已 **83.5 MB**，远大于 7 MB；仅靠删除前端代码不可能到 7 MB。
- Jitter 应用壳的 JS heap 基线本身约 24 MB（Vue、antdv-next、路由/组件、i18n、
  Pinia 状态等），7 MB 也装不下当前组件库与功能；要压到 7 MB 必须换技术栈/砍功能，
  违反「功能不变」。
- 即使只算「应用可归因」的绝对内存（总量减去空页），修复后常规页仍约
  24 MB heap / ~65 MB renderer private；相对 693 MB 的基线也不是 100x。
- 实际最大可消除项就是「3170 行同时挂载」带来的增量；这部分已经在截图场景归零，
  在最坏路径降约 94x；再加上轮询增量后，大列表常驻的 native 增长也被压住。
  这是本次在不改功能前提下的真实上限。

## 七、60 分钟长稳

两条 60 分钟长稳脚本（`frontend-memory-soak.mjs`）都先：
选大任务 → 关合并 → 筛选成功挂出约 3170 条 → 采样 → 重置回默认 50 条 →
运行 60 轮（实际约 62.5 分钟，因为每 10 轮互动会多花几秒）。
每轮采样前 GC；每 10 轮做：切后台再切回、开关设置、开关一条日志详情。

| 阶段 | v2.1.48 基线 | 修复版 |
| --- | ---: | ---: |
| 刚挂出 3170 条（heap / nodes / listeners / renderer private） | 431.35 MB / 148,182 / 6,818 / 777.52 MB | 24.20 MB / 3,147 / 507 / 164.64 MB |
| 重置回 50 条 | 27.70 MB / 4,861 / 580 / 181.33 MB | 26.26 MB / 4,809 / 581 / 162.67 MB |
| 第一次互动后（tick 10） | 31.47 MB / 5,638 / 788 / 199.14 MB | 30.23 MB / 5,586 / 789 / 194.57 MB |
| 60 轮结束（final，约 62.5 分钟） | 33.37 MB / 5,639 / 788 / 278.19 MB | 31.61 MB / 5,586 / 789 / 269.88 MB |
| tick 20–60 的 heap 斜率 | +0.016 MB/min | +0.004 MB/min |
| tick 20–60 的 nodes / listeners 斜率 | +0.07 / +0.02 个/min（基本持平） | −0.03 / −0.01 个/min（基本持平） |

解读：

- `logItems` 在 soak 里从 50 变成 52，是因为隔离副本在早期产生过 2 条记录；
  baseline 与修复版同步出现，不是泄漏。
- 第一次互动时 nodes 4.9k→5.6k、listeners 580→789，是打开设置弹窗与详情抽屉后
  Ant 组件/隐藏面板挂到 DOM 的固定成本；之后 tick 20/30/40/50/60 互动**没有**
  继续增加，说明没有 DOM/listener 泄漏。
- GC 后 JS heap 在 10 轮后基本持平：60 轮斜率 baseline +0.016 MB/min（约 0.6 MB/40 分钟）、
  修复版 +0.004 MB/min（约 0.14 MB/40 分钟），相对 3170 条峰值可视为 ≈0。
- renderer private 的 native 漂移约 1.6 MB/min（baseline / 修复版同趋势，合计 60 分钟
  ~+100 MB）；这不是 JS 可达对象增长（heap、DOM、listeners、detached 均稳定），
  而是当前 Chrome 构建在持续轮询/采样的 native 分配行为；修复版常规 50 条页面
  与基线同样存在。要彻底消掉它需要换浏览器/运行时层，不是单次前端重构能证明消除的。
- 旧版在 0.3 分钟就达到 431 MB heap，新版常规轮询在 60 分钟后仍约 31.6 MB heap；
  长稳的主要结论是**没有跨轮泄漏**，大列表峰值与轮询原生增长分别由虚拟列表与
  增量轮询解决。

### 大列表常驻虚拟长稳（最终构建，20 分钟）

`fixed-virtual-soak.jsonl`：保持 3170 条筛选结果一直显示（合并关，虚拟列表
每屏只挂 13 行），每 10 分钟滚动到底/回顶、开关设置、开关详情。

| 阶段 | heap | nodes | listeners | renderer private | 挂载行数 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 刚挂出大列表 | 22.18 MB | 3,134 | 505 | 157.43 MB | 13 |
| tick 10 首次互动后（隐藏设置/抽屉 DOM 加入） | 26.68 MB | 3,829 | 711 | 183.76 MB | 13 |
| tick 15 | 26.90 MB | 3,836 | 713 | 181.41 MB | 13 |
| tick 20 / final | 27.14–28.50 MB | 3,828–3,837 | 711–714 | 192.86–197.97 MB | 13 |

- tick 11–20 斜率：heap **−0.016 MB/min**、nodes −0.16/min、listeners −0.10/min；
  private +1.46 MB/min（与常规 50 条主长稳的 +1.56–1.58 MB/min 同量级，
  属于同一 native/allocator 行为，不是大列表轮询造成的额外增长）。
- 对比未加增量轮询前：同样保持大列表，renderer private 在 9 分钟内从 155 MB 涨到
  312 MB（约 +16 MB/min）；拦截 `/api/tasks/*/logs` 后 2.5 分钟只从 80 到 84 MB。
  修复后 20 分钟只到 198 MB，且增长斜率回到与普通页面一致。
- 结论：虚拟列表 + 增量轮询在长时下也没有跨轮 heap/DOM/listener 累积；
  大列表常驻不再触发 native 内存线性暴涨。

## 八、已知限制 / 有意取舍

1. **行高估算值 48px 比桌面实测约 48.5px 低 0.5px**：未测量区域的总高度会低估约 1%，
   拖动滚动条到未测量区域时可能有轻微位置漂移；可见行一旦渲染就会被实测覆盖，
   滚到底仍能到真实最后一行。不影响数据完整性与内存结论。
2. **虚拟列表只把视口附近的行放进 DOM**：Ctrl+F、屏幕阅读器与 Tab 只能看到当前窗口；
   所有记录仍可通过滚动/筛选访问。这是虚拟化的固有取舍，也是从 150k 节点降到 5k 的前提。
   如果未来要求「全量在 DOM 里 + 可 Ctrl+F」，就需要牺牲内存或做服务端分页/搜索代理。
3. 移动端 390×844、数据看板展开时日志容器本身只有 8px 高，这是 v2.1.48 旧版同样存在的
   布局问题（与本次内存改动无关，未改视觉/布局）；收起看板后日志区正常滚动。
4. 进程 private 内存受 Chrome allocator、GPU、后台进程影响，不同 run 有波动；
   报告同时给出 JS heap / DOM / listeners 与 private，结论以同机前后对比和长稳趋势为准。
5. 60 分钟主长稳在 v2.1.48 基线与「虚拟列表 + shallowRef」第一版构建上采集；
   之后评审追加了「行高缓存上限 + 跨标签 scrollTop 同步」，并把筛选轮询改为增量
   （主长稳重置后是常规 50 条，轮询行为与改动前相同）。最终构建另做了 20 分钟
   大列表常驻长稳（见第七节），专门覆盖增量轮询与虚拟列表的长期生命周期。

## 九、复现

```powershell
# 基线：用一个隔离端口启动 v2.1.48 发布二进制（库为生产快照副本，任务已停用）
$env:PLAYWRIGHT_CORE_PATH = '<...>/playwright-core'
$env:CHROME_PATH = '<...>/chrome.exe'

node scripts/frontend-memory-bench.mjs `
  --url=http://127.0.0.1:3113 --task=公司DeepSeek额度 --label=baseline `
  --out=docs/benchmarks/2026-12-16-frontend-memory/baseline-scenarios.json
node scripts/frontend-memory-soak.mjs `
  --url=http://127.0.0.1:3113 --task=公司DeepSeek额度 --minutes=60 --label=baseline `
  --out=docs/benchmarks/2026-12-16-frontend-memory/baseline-soak.jsonl
```

修复版用 `bun run build` + `vite preview`（4173）+ 代理（5180 → 3113），
命令见 `docs/benchmarks/2026-12-16-frontend-memory/README.md`。
