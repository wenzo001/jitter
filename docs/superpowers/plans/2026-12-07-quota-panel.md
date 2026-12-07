# Jitter 额度监控面板 实施计划（v2：不做代理）

> **状态：** ⚠️ **已合并（2026-12-07）**：额度面板不再是独立模块，改由通用「数据展示任务 + 模板」实现，`/v1/quota` 是它的第一号验收样例。见 `2026-12-07-data-view-task.md`。本文保留作为额度接口字段与口径的参考。
> **v1 → v2 变更：** 原计划（本地 HTTP 代理 + 自记 token + 滚动窗口）**已取消**。实测公司网关 `GET /v1/quota` 可用，直接读权威读数，不再自己数 token。v1 文档见 `2026-12-07-quota-proxy.md`（留档，本轮不实施）。
> **目标：** 在 Jitter 里加一张首屏可见的「额度监控」卡片 + 详情弹窗：轮询公司网关的 `/v1/quota`，按模型展示 5h / 本周 / 本月的已用、上限、剩余、百分比、重置时刻。
> **不做什么：** 不做本地代理、不做请求级明细、不估算 token、不写公司余额、不做多用户同步。

---

## 一、为什么可以砍掉代理

2026-12-07 实测公司网关返回（真实数据）：

```json
{ "api_key": "伏dd", "timezone": "Asia/Shanghai",
  "now": "2026-12-07T16:19:55+08:00",
  "current_window": { "name":"B", "start":"2026-12-07T07:30:00Z", "end":"19:30", "reset_at":"2026-12-08T02:30:00Z" },
  "models": [
    { "model":"deepseek-flash", "source":"group:deepseek-flash",
      "windows": {
        "5h":    { "used":3623988, "limit":200000000,  "reset_at":"2026-12-08T02:30:00Z", "active":true },
        "week":  { "used":5254912, "limit":1000000000, "reset_at":"2026-12-14T00:00:00Z", "active":true },
        "month": { "used":5254912, "limit":5000000000, "reset_at":"2027-01-01T00:00:00Z", "active":true } } } ] }
```

关键结论：

1. **上限是权威的**，按模型各不相同（`deepseek-flash` 5h=200M / 周=1B / 月=5B；`deepseek-v4-pro` 是 50M / 250M / 1B）。原需求里写的 200M、1B **就是 flash 这行的 5h 与 week**，不是账号总池。
2. **口径是固定窗口**：5h 分 A（10:30–15:30）/ B（15:30–19:30）两个北京时间段，段外不计数；周按 **UTC 周一 00:00**（= 北京周一 08:00）；月按 UTC 月首（= 北京 1 号 08:00）。
3. **`5h.reset_at` 不是窗口结束**：B 窗口 19:30 结束，但 `reset_at` 是次日 10:30，即「下次开始计数」的时刻。
4. 口径是 `api_key.name` + `model`：这把 key 在**任何机器**上的用量都算在内。

所以「看真实额度百分比」这个核心诉求，一次 HTTP 查询就够，自建代理只对"请求级明细/趋势"有增量价值——按你的选择，本轮不做。

---

## 二、形态（已定）

| 项 | 结论 |
|---|---|
| 入口 | 左栏任务列表**上方常驻一张「额度监控」卡片**，进页面第一眼可见；点开详情弹窗 |
| 数据源 | 后端代查 `GET {baseUrl}/v1/quota`（浏览器直连会被 CORS + 内网限制挡住，必须服务端代查） |
| 刷新 | 默认 10 秒；页面隐藏时暂停、回到前台立刻补一次；卡片上有手动刷新按钮；打开弹窗时再刷一次 |
| 鉴权 | 下游 API Key（就是平时调 chat 的那把），**存本机、不进数据库、不进备份、不进 probe 输出** |
| 上限 | **全部以接口返回为准**，不在本地配 200M/1B（接口不可用时没有读数，不做本地兜底） |
| 窗口展示 | 5h / 本周 / 本月三列都显示（接口给了就显示，比原需求的"5h + 7天"多一个月度） |

---

## 三、数据契约（后端归一化后的形状）

`GET /api/quota` → 200：

```json
{
  "ok": true,
  "fetchedAt": 1733554800000,
  "apiKeyName": "伏dd",
  "timezone": "Asia/Shanghai",
  "now": "2026-12-07T16:19:55+08:00",
  "currentWindow": { "name": "B", "startAt": 1733556600000, "endLabel": "19:30", "resetAt": 1733620200000 },
  "models": [
    { "model": "deepseek-flash", "source": "group:deepseek-flash",
      "windows": [
        { "key": "5h",    "used": 3623988, "limit": 200000000,  "remaining": 196376012, "percent": 1.81,  "resetAt": 1733620200000, "active": true },
        { "key": "week",  "used": 5254912, "limit": 1000000000, "remaining": 994745088, "percent": 0.53,  "resetAt": 1734134400000, "active": true },
        { "key": "month", "used": 5254912, "limit": 5000000000, "remaining": 4994745088,"percent": 0.11,  "resetAt": 1735689600000, "active": true }
      ] }
  ],
  "error": null
}
```

- 时间一律转成 **Unix 毫秒**（前端自己按浏览器本地时区格式化，仓库里已有这个习惯）。`endLabel` 保留接口原样的 `"19:30"`（接口只给了这个字符串）。
- `percent`：`limit > 0` 时 `round(used/limit*100, 2)`；`limit == 0` 时 `percent = null`，UI 显示「不限」。
- `remaining = max(0, limit - used)`。
- 失败时 `ok:false` + `error`，HTTP 仍返回 200（前端要能显示"为什么没数"）：

```json
{ "ok": false, "fetchedAt": 1733554800000, "error": {
    "kind": "unauthorized|forbidden|not_found|rate_limited|network|timeout|bad_response|not_configured",
    "status": 401, "message": "API Key 无效或已禁用" } }
```

| kind | 触发 | 界面文案方向 |
|---|---|---|
| `not_configured` | 没填 Base URL 或 Key | 「未配置 · 点此设置」 |
| `unauthorized` | 401 | 「API Key 无效或已禁用」 |
| `forbidden` | 403 | 「当前不在该 Key 允许的使用时间」 |
| `not_found` | 404 | 「网关版本不支持 /v1/quota」 |
| `rate_limited` | 429 | 「配额已超限」+ 接口给的 reset |
| `timeout` / `network` | 连不上 / 超时 | 「公司网关无响应」+ 重试按钮 |
| `bad_response` | 非 JSON / 字段缺失 | 「返回格式异常」+ 原始状态码 |

其它接口：

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/api/quota/settings` | 返回 `{ baseUrl, hasKey, keyTail, refreshMs, configured }`（**绝不返回明文 key**） |
| POST | `/api/quota/settings` | 局部更新：`baseUrl` / `apiKey`（空串=清除）/ `refreshMs`；保存后立刻查一次并返回新的 `/api/quota` 结果 |
| POST | `/api/quota/test | 用当前配置打一次上游，只返回诊断结果（不落任何缓存），给「测试连接」按钮用 |

---

## 四、后端改动

### 4.1 密钥放哪（重点）

**不放 `settings` 表。** 原因（已核实）：

- `backup.rs` 用 `VACUUM INTO` 整库备份，`settings` 里的 key 会进备份文件，而备份可以经 `/api/backup/download` 导出——用户把备份发给别人就等于交出公司 key。
- `probe.rs` 的 `read_settings` 会把 `settings` 全表打进 `jitter probe` 输出，而这个输出经常被贴进交接文档/issue。

**做法**：key 单独存一个文件，路径按实例隔离：

```
%APPDATA%\Jitter\quota.key              # 生产实例
%APPDATA%\Jitter\Jitter-dev\quota.key   # 开发实例（复用 instance.rs 的目录规则）
```

- 内容就一行 key（去掉首尾空白）；空文件/不存在 = 未配置。
- 写入用「写临时文件 + rename」原子替换，Windows 上顺手给文件加隐藏属性（尽力而为）。
- 非敏感配置照常进 `settings` 表：`quotaBaseUrl`、`quotaRefreshMs`。
- 任何日志、错误消息、API 响应都**不回显 key**；`/api/quota/settings` 只回 `hasKey` 和 `keyTail`（后 4 位）。

### 4.2 `jitter-core/src/quota.rs`（新增，纯逻辑）

```rust
pub struct QuotaSnapshot { api_key_name, timezone, now_ms, current_window: Option<CurrentWindow>,
                           models: Vec<ModelQuota>, }

pub struct ModelQuota { model: String, source: String, windows: Vec<WindowQuota> }
pub struct WindowQuota { key: &'static str, used: i64, limit: i64, remaining: i64,
                         percent: Option<f64>, reset_at_ms: i64, active: bool }

/// 解析上游 JSON；字段缺失/类型不对返回 Err（不要 panic、不要部分填入）。
pub fn parse_snapshot(v: &serde_json::Value, fetched_at_ms: i64) -> Result<QuotaSnapshot, QuotaParseError>;
/// 按接口给的顺序稳定排序：5h / week / month；模型按「5h 用得多」优先，便于卡片直接取第一条当头条。
pub fn sort_for_display(models: &mut Vec<ModelQuota>);
pub fn percent(used: i64, limit: i64) -> Option<f64>;   // 两位小数，limit<=0 → None
```

测试直接拿第三节那**份真实响应**当 fixture（`rust/crates/jitter-core/tests/quota.rs`，字符串常量或 `tests/fixtures/quota-response.json`），断言：3 个模型、`1.81 / 0.53 / 0.11`、`remaining` 三个数、`current_window` 换算成毫秒、`models: []` 空数组、`current_window: null`（窗口外）、`limit: 0`（不限）、`active:false`（5h 不生效）。

### 4.3 上游查询与设置（`jitter-app/src/api.rs` 新增）

- 用 `reqwest` 建一个专用 client：`connect_timeout 5s`、`timeout 8s`，跟随现有 `skipTlsVerify` 设置，读 `quotaBaseUrl`，`Authorization: Bearer <key>`。
- **2 秒内存级结果缓存**：卡片和弹窗可能同时刷新，避免一秒打两次公司网关；带 `?fresh=1` 可跳过缓存（手动刷新/保存后）。
- 上游 4xx/5xx 不抛错，按第一节的 `kind` 归一化成 `ok:false`。
- 校验：`baseUrl` 必须 `http(s)://`；`refreshMs` 1000–600000。校验失败 400（走现有 `bad_request`）。
- 路由挂在现有 `build_router()` 上，自然受 `local_boundary_middleware` 保护（只允许本机页面访问）。

### 4.4 不需要动的东西

- 不加表、不动 `SCHEMA_VERSION`、不动 `db.rs` 的 schema。
- 不动 `executor.rs` / `scheduler.rs` / `main.rs`（没有第二监听器，没有后台常驻任务；只有一次 HTTP 查询，跟着 API 请求走）。
- 不动 `backup.rs` / `probe.rs`（key 不在库里，天然安全）。

> 可选的 P4（评审可砍）：每 10 分钟把快照采样进一张 `quota_samples` 小表（保留 7 天），用来画趋势和算「按当前速率还有多久触顶」。只有这一项需要加表和清理任务。

---

## 五、前端改动

| 文件 | 动作 |
|---|---|
| `web/src/types/quota.ts` | `QuotaStatus` / `ModelQuota` / `WindowQuota` / `QuotaError` |
| `web/src/api/quota.ts` | `getQuota()` / `getQuotaSettings()` / `saveQuotaSettings()` / `testQuota()` |
| `web/src/stores/quota.ts` | `status` / `loading` / `error` / `load(force?)`；跟 `stores/app.ts` 同构 |
| `web/src/components/quota/QuotaCard.vue` | 左栏常驻卡片（见下） |
| `web/src/components/quota/QuotaDialog.vue` | 详情弹窗：概览矩阵 / 设置 / 帮助 |
| `web/src/components/quota/QuotaBar.vue` | 细进度条 + 百分比（卡片和弹窗共用） |
| `web/src/App.vue` | `TaskList` 之上插卡片；`useIntervalFn` 按 `refreshMs` 轮询；`useDocumentVisibility` 隐藏时暂停（照抄现有三个定时器写法） |
| `web/src/locales/zh-CN.ts`、`en-US.ts` | `quota.*` 文案（**不许裸 `|`**，`i18n-compile` 用例会拦） |
| `web/tests/quota.test.ts` | 百分比/剩余/`limit:0`、错误态渲染、卡片头条选择、轮询暂停 |

**卡片（首屏）**

```
┌ 额度监控            ● 当前窗口 B 15:30–19:30    [刷新] [设置] ┐
│ deepseek-flash     5h  1.81%  ▏░░░░░░░  3.62M / 200M          │
│                    周  0.53%  ▏░░░░░░░  5.25M / 1B            │
│ deepseek-v4-pro    5h  0.00%  ░░░░░░░░  0 / 50M               │
│                    周  0.00%  ░░░░░░░░  0 / 250M              │
│ glm-5.3-flash      5h  0.00%  ░░░░░░░░  0 / 200M              │
│ 16:19:55 更新 · 本机只看读数，代理/他人用量以公司为准           │
└───────────────────────────────────────────────────────────────┘
```

- 模型多于 3 个时卡片内滚动；每行只显示 **5h + 周**（最重要的两列），月度在弹窗里看。
- 颜色：`< 80%` 主色，`80–100%` 橙，`≥ 100%` 红 + 「已超限」。
- 未配置：卡片仍然显示，正文是「未配置公司网关 · 点此设置」。
- 出错：卡片顶部一条红/黄提示 + 重试；**保留上一次成功的读数并标注「数据可能已过期」**（比清空好）。
- 底部小字：`api_key` 名 + 更新时间。

**弹窗「概览」**：完整矩阵（模型 × 5h/本周/本月），每个格子带进度条、已用/上限、百分比、剩余、`重置 12-08 10:30`、来源 `group:xxx`；顶部显示当前窗口名与起止；窗口外时把 5h 列灰掉并标「窗口外不计数」。

**弹窗「设置」**：Base URL、API Key（密码框，回显只显示尾 4 位，留空不改、点「清除」删文件）、刷新间隔、「测试连接」按钮（显示 401/404/超时等诊断）、一行说明「Key 存在本机配置文件，不进数据库、不进备份」。

---

## 六、验收

| # | 验收项 | 怎么验 |
|---|---|---|
| 1 | 首屏能看到额度 | 隔离实例打开页面，左栏上方有卡片，数字与当时 `curl /v1/quota` 一致 |
| 2 | 百分比/剩余正确 | `1.81% / 0.53% / 0.11%`，剩余 `196,376,012 / 994,745,088 / 4,994,745,088` |
| 3 | 时间显示正确 | 周重置显示 **12-14 08:00**（UTC 周一换算成北京），月重置 **2027-01-01 08:00**，5h 重置 **12-08 10:30** |
| 4 | 窗口外状态 | 19:30 之后（或 mock 返回 `current_window:null` + `5h.active:false`）→ 5h 列灰显 + 「窗口外不计数」 |
| 5 | 多模型 | 三个模型都在，`deepseek-v4-pro` 的上限是 50M/250M/1B |
| 6 | 错误态 | 填错 key → 「API Key 无效或已禁用」；填错地址 → 网络错误；删掉 key → 未配置 |
| 7 | 刷新 | 10 秒自动刷新；切到后台暂停、切回来立即补一次；手动刷新带 `fresh=1` 真的绕过缓存 |
| 8 | 配置持久化 | 重启实例后 Base URL / 刷新间隔 / key 都还在，卡片直接出数 |
| 9 | key 不泄露 | `GET /api/quota/settings` 只有尾号；`jitter probe` 输出里搜不到 key；备份出来的 `app.db` 里搜不到 key |
| 10 | 不拖慢主服务 | 公司网关不通时，Jitter 其它页面照常，只是卡片报错 |

必须跑（照 `HANDOVER.md` 第五节）：`cd web && bun run typecheck && bun run test && bun run build`；`cd rust && cargo test -p jitter-core --jobs 1`；`cargo check --workspace --all-targets --jobs 1`；`powershell -File scripts/dev-instance.ps1` 后浏览器实测。

---

## 七、分阶段

| 阶段 | 内容 | 完成判据 |
|---|---|---|
| P1 | `quota.rs`：解析、百分比、排序 + 真实 fixture 单测 | `cargo test -p jitter-core` 绿 |
| P2 | key 文件读写 + settings 读写 + 上游查询 + 4 个 API（含错误归一化、2s 缓存） | 单测 + 假上游集成测试；`curl /api/quota` 出真实数据 |
| P3 | 前端 types/api/store/卡片/弹窗/文案/轮询 | `typecheck + test` 绿；浏览器首屏可见 |
| P4（可选） | 采样表 + 趋势小图 + 触顶时间估算 | 评审再定 |
| P5 | 全套验收 + README/HANDOVER/`.workbuddy/memory` + 版本 2.1.34 | 文档齐、验收 10 条全过 |

---

## 八、风险与提醒

1. **这是"读数"，不是"余额"**：接口给的是 token 配额窗口，不是钱；公司后台真实总消耗可能另有口径。
2. **口径不是滚动窗口**：5h 是固定 A/B 段、周月按 UTC 切。界面上要写清「当前窗口 B 15:30–19:30」，别让用户以为是"最近 5 小时"。
3. **依赖公司网关版本**：`/v1/quota` 是较新功能，老版本 404 → 面板显示「网关版本不支持」，不要反复重试刷屏。
4. **key 是公司凭证**：存本机文件、不进库不进备份；界面上要有一句提醒，别让用户以为它跟任务数据一样可以随便备份分享。
5. **轮询频率**：10 秒一次很轻，但别做成 1 秒；`refreshMs` 下限 1000 只是防误填。
6. **不替用户动生产实例**：验证走 `scripts/dev-instance.ps1`，升级由用户自己操作。
