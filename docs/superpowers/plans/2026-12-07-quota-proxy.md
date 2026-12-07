# Jitter 额度监控（本地 DeepSeek 代理 + 滚动窗口用量）实施计划 · v1 已废弃

> **状态：** ⚠️ **已废弃（2026-12-07）**。实测公司网关 `GET /v1/quota` 可用，改为直接读权威读数、不再自建代理，见 `2026-12-07-quota-panel.md`。本文仅留档备查，不要按它实施。
> **目标：** 在 Jitter 内新增「本地 API 中转 + Token 用量统计」模块：外部软件把 base URL 指向本地代理，代理原样透传到公司网关、旁路解析 `usage`、写入本机 SQLite，界面首屏用滚动窗口显示 5 小时 / 7 天的已用、剩余、百分比。
> **不做什么：** 不查公司后台真实余额；不保证统计公司账号下其他人的用量；不改公司 API 协议；不做多用户云同步。

---

## 一、已经拍板的决策（本轮问答结论）

| # | 决策点 | 结论 |
|---|---|---|
| 1 | 调用方 | **只有外部软件**（IDE / 聊天客户端 / 自己的程序）。Jitter 只跑代理 + 展示，**不给执行器加旁路记账**。 |
| 2 | 代理形态 | **独立端口**，只监听 `127.0.0.1`，默认 **3210**，可配；客户端 base URL 形如 `http://127.0.0.1:3210/v1`。 |
| 3 | 上游协议 | **OpenAI 兼容为主**（`/v1/chat/completions` 等）。路径整体透传，非 chat 路径（embeddings / models）照常工作，只是没有 usage 就不计数。 |
| 4 | 流式 usage | **允许注入** `stream_options.include_usage=true`（璇玑 `streamCopy` 的做法），**默认开、可在设置里关**。除此之外不改请求体。 |
| 5 | 面板位置 | 相当于「一张新的任务卡」：**左栏任务列表上方常驻一张额度卡**，进页面第一眼就能看到百分比；点开是详情弹窗（记录 / 设置 / 测试数据）。不写进 `tasks` 表，因为它不可调度。 |
| 6 | 上游 `/v1/quota` | **不做**。见第七节的发现记录，只作为文档备注。 |

---

## 二、从璇玑源码里核实到的实现逻辑（照抄的部分）

来源：`icefairy/xuanji` 的 `internal/proxy/*`、`internal/quota/*`（Go）。

1. **usage 优先，估算兜底**：上游返回 `usage` 就一律以上游为准；没返回才本地估算（DeepSeek 分词器 → tiktoken → 字符估算 `chinese/1.5 + other/4`）。
   → 本计划**只做第一层**：解析不到 usage 就记告警、不加用量（需求 6.2 就是这么定的），不引入分词器（Rust 侧要额外几 MB 词表，收益不值）。
2. **流式必须注入 `stream_options.include_usage`**：璇玑对**所有**流式请求强制注入 `include_usage=true`，并保留客户端原有的其它 `stream_options` 字段；否则上游（DeepSeek 系）最后一个 chunk 根本不带 usage。
3. **流式解析要点**（`TestStreamCopy_*` 用例就是契约）：
   - 逐行扫 `data:` 前缀，跳过空行 / `[DONE]` / 非 JSON；
   - 中间 chunk 可能是 `"usage":null`，**不能挡住后面真实的 usage**（取「最后一个非空 usage」）；
   - 透传内容必须完整（`hi` 与 `[DONE]` 都要在），统计不能缓冲破坏流；
   - 上游完全不带 usage 时保持 0，不误报。
4. **计收录入口径**：`request_log` 记 `prompt_tokens` / `completion_tokens`，总量按需求取 `total_tokens`。
5. **口径差异（重要，写进 UI 提示）**：璇玑的 5h 是**固定双窗口**（北京时间 A 10:30–15:30 / B 15:30–19:30，窗口外不计数），周是**自然周（UTC 周一 00:00）**，月是自然月；我们按需求做的是**滚动窗口**。数字不可直接对比，UI 上标注「本地滚动口径」。
6. **璇玑其实有 `GET /v1/quota`**（`internal/quota/status.go`）：返回每个模型的 5h/week/month 的 `used`/`limit`/`reset_at`/`active`，还有 `quota.html`。若公司部署的是带该接口的版本，理论上能拿到账号级真实用量——**但按你的决定本轮不接**，只在文档里留一句待确认。

---

## 三、总体架构

```
外部软件 (IDE / 客户端)
   │  HTTP  OpenAI 协议，带原始 Authorization / x-api-key
   ▼
127.0.0.1:3210  ── axum 独立监听器（proxy.rs，无 UI 的 Host/Origin 中间件）
   │  1. 读请求体（普通情况下原样；流式按需注入 include_usage）
   │  2. reqwest 转发到 {baseUrl}{path}?{query}
   ▼
公司网关（xuanji / DeepSeek API）
   │  3. 响应头、状态码、字节原样回传
   │     普通响应：缓冲后整包转发 + 解析 usage
   │     流式响应：Body::from_stream 逐块透传 + 尾部行扫描 usage
   ▼
用量记录 mpsc ──► 后台记账任务（批量 INSERT，db::blocking）
   ▼
Jitter 主库 app.db 表 token_usage
   ▼
GET /api/quota（主服务 3111）──► 左栏「额度监控」卡片 + 详情弹窗
```

**为什么不复用主端口 `/proxy`（已否定）**：主路由的 `local_boundary_middleware` 会校验 Host 必须是本机监听地址、Origin 必须匹配本机页面，API 客户端全会 403；而且要放行就得给它开洞，风险更大。

**为什么要单独的记账任务**：流式响应结束的回调在 `Stream` 实现里，不能 `.await` 数据库（SQLite 连接是 `Mutex<Option<Db>>` + `BLOCKING_GATE`）。用 `mpsc::UnboundedSender<UsageRecord>` 发给后台任务，任务里 `db::blocking` 批量写，既不阻塞流、也天然串行安全。

---

## 四、数据模型（沿用主库，只加表）

`rust/crates/jitter-core/src/db.rs` 的 `SCHEMA` 常量追加（`CREATE TABLE IF NOT EXISTS` 是幂等的，`SCHEMA_VERSION` 保持 1，纯加法，旧版能打开新库）：

```sql
CREATE TABLE IF NOT EXISTS token_usage (
  id                INTEGER PRIMARY KEY AUTOINCREMENT,
  timestamp         INTEGER NOT NULL,       -- Unix 毫秒，**响应完成时刻**
  total_tokens      INTEGER NOT NULL,       -- 解析到的总量；解析不到记 0
  prompt_tokens     INTEGER,
  completion_tokens INTEGER,
  model             TEXT,                   -- 取请求体 model，取不到为 NULL
  endpoint          TEXT,                   -- /v1/chat/completions
  status            INTEGER,                -- 上游 HTTP 状态码
  success           INTEGER NOT NULL DEFAULT 1,
  streaming         INTEGER NOT NULL DEFAULT 0,
  request_id        TEXT,                   -- 上游响应 id / 响应头 request-id
  source            TEXT NOT NULL DEFAULT 'proxy',  -- proxy | seed
  note              TEXT                    -- 失败原因 / "未解析到 usage"
);
CREATE INDEX IF NOT EXISTS idx_token_usage_timestamp ON token_usage(timestamp);
```

- **「本地存储路径」不新增配置项**：就是 Jitter 的 `dbPath`（`Jitter.config.json` → `data/app.db`）。理由：备份/恢复（`VACUUM INTO`）、只读浏览、`jitter probe` 全部自动覆盖新表；另开一个文件反而要重写这四套机制。
- 保留策略：`prune_token_usage(cutoff_ms, PRUNE_BATCH_ROWS)`，默认 30 天，挂在 `scheduler.rs` 现有的「保留清理（分批）」tick 里（1142 行那段）。

设置项走 `settings` 表（camelCase，与现有 `logRetentionDays` / `skipTlsVerify` 一致）：

| key | 默认 | 说明 |
|---|---|---|
| `quotaProxyEnabled` | `0` | 代理开关；关闭时监听器不启动 |
| `quotaBaseUrl` | 空 | 公司网关 Base URL，如 `https://gw.example.com`（可含 `/v1`） |
| `quotaProxyPort` | `3210` | 本地监听端口 |
| `quotaLimit5h` | `200000000` | 5 小时上限（0 = 不限） |
| `quotaLimit7d` | `1000000000` | 7 天上限（0 = 不限） |
| `quotaRefreshMs` | `10000` | 界面刷新间隔（1000–600000） |
| `quotaRetentionDays` | `30` | 记录保留天数 |
| `quotaIncludeUsage` | `1` | 流式是否注入 `include_usage` |
| `quotaApiKeyOverride` | 空 | 空 = **透传客户端原始 key**（推荐，key 不落库）；填了才覆盖 |
| `quotaStripPathPrefix` | `1` | base 含 `/v1` 且请求路径也以 `/v1` 开头时去重，避免 `/v1/v1/...` |

---

## 五、后端改动清单

### 5.1 `jitter-core/src/quota.rs`（新增，纯逻辑，可单测）

```rust
pub const WINDOW_5H_MS: i64 = 5 * 60 * 60 * 1000;
pub const WINDOW_7D_MS: i64 = 7 * 24 * 60 * 60 * 1000;

pub struct QuotaLimits { pub five_h: i64, pub seven_d: i64 }
pub struct WindowStat { pub key: &'static str, pub window_ms: i64, pub limit: i64,
                        pub used: i64, pub remaining: i64, pub percent: f64 }

pub fn window_stat(key, window_ms, used, limit) -> WindowStat;   // percent 两位小数，remaining = max(0, limit-used)
pub fn windows(now_ms, limits) -> [WindowStat; 2];               // 依次查库求和（见 5.2）
pub fn get_usage(window_ms, now_ms) -> Result<i64, DbError>;     // timestamp >= now-window 的 SUM

// usage 提取（协议无关，优先总量）
pub struct UsageTokens { prompt: Option<i64>, completion: Option<i64>, total: i64 }
pub fn extract_usage_from_json(v: &serde_json::Value) -> Option<UsageTokens>;
//   顺序：usage.total_tokens → usage.input_tokens+usage.output_tokens
//        → usage.prompt_tokens+usage.completion_tokens → 都无则 None
pub fn should_inject_include_usage(body: &[u8]) -> bool;         // JSON 且 "stream":true 且未打开
pub fn inject_include_usage(body: &[u8]) -> Option<Vec<u8>>;     // 保留其它字段，只置 include_usage=true

pub struct SseUsageScanner { /* 行缓冲 + last_usage */ }
impl SseUsageScanner {
    pub fn feed(&mut self, chunk: &[u8]);        // 增量喂字节，跨 chunk 半行安全
    pub fn finish(&mut self) -> Option<UsageTokens>;
    pub fn saw_data_lines(&self) -> bool;
}
```

细节：
- `percent` = `(used as f64 / limit as f64 * 100.0)` 四舍五入到 2 位（`(x*100.0).round()/100.0`）；`limit == 0` 时 percent 记 `0.0` 并在 UI 显示「不限」。
- SSE 扫描器**只读不写**，输入是原始字节，输出是最后一个非空 usage；遇到 `: comment`、`event:`、`id:` 行忽略。
- 注入只在请求体是合法 JSON 对象、`stream == true` 时发生；`stream_options` 已存在则合并，不存在则新建。

### 5.2 `jitter-core/src/db.rs`（加函数，不改旧函数）

```rust
pub struct TokenUsageInput { timestamp, total_tokens, prompt_tokens, completion_tokens,
                             model, endpoint, status, success, streaming, request_id, source, note }
pub fn insert_token_usage(&TokenUsageInput) -> Result<i64>;
pub fn sum_token_usage_since(since_ms: i64) -> Result<i64>;
pub fn list_token_usage(limit: i64) -> Result<Vec<TokenUsageRow>>;
pub fn last_token_usage() -> Result<Option<TokenUsageRow>>;
pub fn count_token_usage_since(since_ms, only_unparsed: bool) -> Result<i64>;
pub fn prune_token_usage(cutoff_ms: i64) -> Result<i64>;   // 分批，PRUNE_BATCH_ROWS
pub fn delete_all_token_usage() -> Result<i64>;
pub fn usage_trend(since_ms, bucket_ms) -> Result<Vec<(i64, i64)>>;  // 可选阶段
```

### 5.3 `jitter-app/src/proxy.rs`（新增，代理本体）

```rust
pub struct ProxySettings { enabled, port, base_url, include_usage, key_override, strip_v1, insecure }
pub struct ProxyHandle { /* cancel token, local_addr, join handle */ }

pub async fn start(settings: ProxySettings) -> Result<ProxyHandle, String>;
pub async fn stop(handle: ProxyHandle);
pub fn state() -> ProxyState;          // {running, port, url, last_error}
```

转发实现要点（每一条都是踩坑点，写进代码注释）：

1. **监听**：`TcpListener::bind(("127.0.0.1", port))`，axum `Router::new().fallback(any_handler)`（任意方法 + 任意路径），**不挂** `local_boundary_middleware`。
2. **上游 URL**：`{base}{path}`；base 去掉尾部 `/`；`strip_v1` 时若 base 以 `/v1` 结尾且 path 以 `/v1/` 开头，则去掉一个 `/v1`。query string 原样带上。
3. **请求头**：去掉 hop-by-hop（`connection`、`keep-alive`、`transfer-encoding`、`upgrade`、`te`、`trailer`、`proxy-*`、`host`），`content-length` 由 reqwest 重算；`authorization` / `x-api-key` 原样透传（除非配置了 override）。
4. **`accept-encoding` 归一化为 `identity`**：reqwest 客户端开 `no_gzip()`，若上游压缩我们就解析不到 usage，也不该改字节解压后再拼回去。响应字节因此始终未压缩、可原样透传。
5. **超时**：客户端只设 `connect_timeout`（如 15s），**不设整体 timeout**（整体超时会掐断长流）。
6. **普通响应**（非 `text/event-stream`）：读完整个 body（上限 32MB，超限则不再解析 usage、只透传），`extract_usage_from_json`；2xx 且拿到 usage → 记一条 success=1；2xx 无 usage → 记 success=1、tokens=0、`note='未解析到 usage'` + `tracing::warn!`；非 2xx → 记 success=0、tokens 为空，**不计入额度**。
7. **流式响应**（`content-type` 含 `text/event-stream`，或请求体 `stream == true`）：`Body::from_stream(CountingStream)`，每个 chunk **先转发再解析**；流正常结束 → 用扫描结果记一条；流被上游中断或客户端断连 → 记 success=0、`note='流中断'`、不计 token（在 `Drop` 里补记，避免漏记）。
8. **转发失败**（连不上 / DNS / 超时）：返回 `502` + OpenAI 风格错误体 `{"error":{"message":...,"type":"proxy_error"}}`，记 success=0，不记 token。
9. **端口占用**：`start()` 返回 `Err("端口 3210 已被占用，请更换端口")`，`ProxyState.last_error` 保留给界面；**不 panic、不影响 Jitter 主服务**。
10. **进程退出**：`ProxyHandle` 在 `main.rs` 的 shutdown 段取消并等待，和 `scheduler::stop()` 同级。

### 5.4 `jitter-app/src/api.rs`（新增 4 个路由）

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/api/quota` | 一次拿全：代理状态 + 配置 + 两个窗口 + 最近一条 + 24h 统计 |
| GET | `/api/quota/records?limit=50` | 最近记录（只读） |
| POST | `/api/quota/settings` | 局部更新配置并**热应用**（端口/开关变了就重启监听器） |
| POST | `/api/quota/test/seed` | 注入测试记录：`{count, tokens, ageMinutes, model}` |
| POST | `/api/quota/test/clear` | 清空用量记录（确认后） |

`GET /api/quota` 响应（字段即契约，前端 `types/quota.ts` 一一对应）：

```json
{
  "now": 1733554800000,
  "proxy": { "enabled": true, "running": true, "port": 3210,
             "url": "http://127.0.0.1:3210/v1", "error": null },
  "config": { "baseUrl": "https://gw.example.com", "port": 3210, "enabled": true,
              "limit5h": 200000000, "limit7d": 1000000000, "refreshMs": 10000,
              "retentionDays": 30, "includeUsage": true, "hasKeyOverride": false },
  "windows": [
    { "key": "5h", "windowMs": 18000000, "limit": 200000000,
      "used": 84360000, "remaining": 115640000, "percent": 42.18 },
    { "key": "7d", "windowMs": 604800000, "limit": 1000000000,
      "used": 80200000, "remaining": 919800000, "percent": 8.02 }
  ],
  "last": { "at": 1733553600000, "totalTokens": 3214, "model": "deepseek-v4-flash", "success": true },
  "stats": { "requests24h": 42, "unparsed24h": 1, "failed24h": 2, "records": 128 }
}
```

校验：端口 1024–65535 且不等于 Jitter 主端口；上限 ≥ 0；`refreshMs` 1000–600000；`retentionDays` 1–365；`baseUrl` 必须 `http(s)://`。校验失败返回 400（走现有 `bad_request`）。

### 5.5 `main.rs`

- `run()` 里在 `api::build_router()` 之后、`axum::serve` 之前：读设置 → `proxy::start(...)`（失败只记日志 + 状态里带 error，**不阻断启动**）。
- shutdown 段加 `proxy::stop().await`。

---

## 六、前端改动清单

| 文件 | 动作 |
|---|---|
| `web/src/types/quota.ts` | 新增：`QuotaStatus` / `QuotaWindow` / `QuotaRecord` / `QuotaConfig` |
| `web/src/api/quota.ts` | 新增：`getQuota()` / `getQuotaRecords()` / `saveQuotaSettings()` / `seedQuota()` / `clearQuota()`（走 `client.ts` 的既有封装与错误码） |
| `web/src/stores/quota.ts` | 新增：`status` / `loading` / `error` / `load()` / `poll` 暂停恢复（跟 `stores/app.ts` 同构） |
| `web/src/components/quota/QuotaCard.vue` | 新增：左栏常驻卡片 |
| `web/src/components/quota/QuotaDialog.vue` | 新增：详情弹窗（Tabs：概览 / 最近记录 / 设置 / 测试数据） |
| `web/src/utils/format.ts` | 加 `formatTokens()`（¥万/亿，英文 K/M/B）与 `formatPercent()`（固定两位小数） |
| `web/src/App.vue` | 左栏 `TaskList` 之上插 `<QuotaCard>`；`useIntervalFn` 按 `config.refreshMs` 轮询；`useDocumentVisibility` 隐藏时暂停（照抄现有三处定时器写法） |
| `web/src/locales/zh-CN.ts`、`en-US.ts` | 新增 `quota.*` 文案（**不许出现裸 `|`**，`i18n-compile` 用例会拦） |
| `web/tests/quota.test.ts` | 新增：百分比/剩余/两位小数、超限配色、卡片渲染、store 轮询 |

**卡片长什么样**（首屏可见，视觉与任务卡同构）：

```
┌ 额度监控    ● 运行中 127.0.0.1:3210        [刷新] [配置] ┐
│ 5 小时   42.18%   ██████░░░░░░░░            │
│          已用 84.36M / 200.00M · 剩余 115.64M │
│ 7 天      8.02%   █░░░░░░░░░░░░░            │
│          已用 80.20M / 1.00B · 剩余 919.80M   │
│ 最近一次 12:03:44 · 3,214 tokens · deepseek-v4-flash │
│ 本机统计，不等于公司账号全部剩余            │
└──────────────────────────────────────────┘
```

- 代理未启用时：卡片仍在，显示「代理未启动 · 点此配置」，不隐藏（否则首屏就看不到这个功能）。
- 进度条：`< 80%` 主色，`80–100%` 橙色，`≥ 100%` 红色 + 「本地统计已超限」。
- 点卡片任意处 → `QuotaDialog`；弹窗里「设置」Tab 改完保存即时生效（不用重启 Jitter）。
- 详情弹窗「测试数据」Tab：`注入 N 条 / 每条 X tokens / 发生在 Y 分钟前` + 「清空记录」，用于验收滚动窗口（不用改系统时间）。

---

## 七、验收对照（需求第 9 节逐条落点）

| 需求验收项 | 怎么验 |
|---|---|
| 一次已知 token 的请求后两个窗口都增加 | 起隔离实例 + 假上游（固定返回 `usage.total_tokens=1234`），发一次，`GET /api/quota` 两个窗口都 +1234 |
| 连续多次累计正确 | 同上，发 3 次断言 3702 |
| 时间前进 5h01m 后旧记录不再计入 | **单测注入 now**（`window_stat` 边界：`now-5h-1ms` 不计、`now-5h+1ms` 计）；界面用「注入 301 分钟前的记录」复现 |
| 时间前进 7d01m 后不再计入 | 同上，7 天边界 |
| 流式逐块返回且结束后用量被记 | 集成测试比对：客户端收到的字节 == 假上游发出的字节（逐 chunk）；结束后表里新增一条 |
| 重启后历史仍能算 | 重启实例后 `GET /api/quota` 数字不变（数据在 SQLite） |
| 百分比/剩余两位小数 | `quota.rs` 单测 + `web/tests/quota.test.ts` |
| 公司返回错误不增加用量 | 假上游返回 500/401，断言表里 `success=0, total_tokens=0`，窗口不变 |
| 端口被占用提示 | 先占住 3210 再启用 → `proxy.error` 有中文提示，主服务正常 |
| 流式中断不计入 | 假上游发一半断开 → 记 `success=0`，窗口不变 |

**必须跑的测试**（照 `HANDOVER.md` 第五节的规矩）：

```bash
cd web && bun run typecheck && bun run test && bun run build
cd rust && cargo test -p jitter-core --jobs 1
cd rust && cargo check --workspace --all-targets --jobs 1
cd rust && cargo build --release -p jitter-app --jobs 1
powershell -File scripts/dev-instance.ps1     # 隔离实例，端口 3111 / .tmp/dev/app.db
```

---

## 八、分阶段落地顺序（建议每个阶段可独立验收）

| 阶段 | 内容 | 产出 |
|---|---|---|
| P1 | `db.rs` 表 + CRUD + prune；`quota.rs` 计算与 usage 提取 | 全部单测通过，`cargo test -p jitter-core` 绿 |
| P2 | `proxy.rs` 转发（普通 + 流式 + 错误 + 注入 + 生命周期） | 集成测试：字节透传、用量落库、非 2xx 不计数、端口占用报错 |
| P3 | `api.rs` 四个路由 + 参数校验 + `main.rs` 启停接线 | `/api/quota` 手工 curl 正确；关停不悬挂 |
| P4 | 前端 types/api/store/card/dialog/locales/format | `bun run typecheck && test` 绿；浏览器实测首屏可见 |
| P5 | 验收对照全跑 + 文档 + 版本号 2.1.34 | README / HANDOVER / `.workbuddy/memory/2026-12-07.md` 更新 |

不写进 P1–P5 的可选项（评审时可砍）：趋势简图（`usage_trend` + 弹窗小柱图）、按模型分组统计、多代理/多上游。

---

## 九、风险与边界（会写进 UI 文案和文档）

1. **只代表本机**：多人共享公司账号时，本地数字 ≠ 公司总剩余；卡片底部固定小字提示，不承诺真实余额。
2. **口径差异**：本地是滚动窗口；璇玑是固定 5h 双窗口 + 自然周/月。两边数字对不上是正常的。
3. **系统时间**：滚动窗口以本机系统时间为准，改时间会让窗口跳变（需求已要求注明）。
4. **流式拿不到 usage**：关掉 `include_usage` 注入、或上游不认这个字段时，流式请求会退化成「只记请求、不记 token」。卡片在详情里显示「未解析 usage N 条」。
5. **压缩**：为解析 usage，转发时 `accept-encoding` 归一化为 `identity`；响应字节仍原样透传，只是不再压缩（本机回环，代价可忽略）。
6. **2 个工作线程**：现有 runtime 是 `worker_threads(2)`。流式透传是 await 等待，不占 CPU；DB 走 `spawn_blocking`。若将来并发量大再评估，不在这轮改。
7. **key 安全**：默认**不存 key**（纯透传）；只有用户主动填 `quotaApiKeyOverride` 才会明文进 `settings` 表，弹窗里要明确提示这一点。
8. **不替用户动生产实例**：验证一律用 `scripts/dev-instance.ps1`；升级由用户自己操作（HANDOVER 约定 14）。

---

## 十、待确认 / 后续可选（不阻塞本轮）

1. 公司网关 Base URL 到底是不是「含 `/v1`」的形态（决定 `strip_v1` 默认值；当前默认按「去重」处理，两种写法都能通）。
2. 公司部署的璇玑版本是否带 `GET /v1/quota`。若带，可作为「参考读数」开关加在详情弹窗里（本轮明确不做）。
3. 是否需要按不同 API Key 分开统计（当前是单一口径汇总）。
4. 是否要把代理地址做成可一键复制的「base URL 片段」，方便贴进 IDE 配置（P4 里顺手加一个复制按钮即可）。
