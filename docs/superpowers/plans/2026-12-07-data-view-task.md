# 数据展示任务（模板化看板）实施方案 v2 · 执行版

> **状态：** 决策已冻结，**未动代码**。本文没有「待定项」；末尾第 12 节列了我单方面做的假设，你否哪条我改哪条。
> **读完这份就能决定「开不开始」。**
> **一句话：** 任务可选「数据展示」模式，用声明式 JSON 模板把响应渲染成任务卡徽标 + 右栏看板；`/v1/quota` 是第一个必须跑通的样例。

---

## 0. 已冻结的决策

| # | 决策 | 结论 |
|---|---|---|
| 1 | 任务定位 | 加 `view_enabled` 开关，不新建任务类型体系；调度/执行/日志/成功判定一律不动 |
| 2 | 列表区分 | **同一列表**，展示任务卡加「展示」标记 + 最多 3 个指标徽标，不分段、加筛选 |
| 3 | 展示位置 | 右栏顶部看板（可折叠）+ 下方原执行记录；任务卡回显关键指标 |
| 4 | 模板能力 | **声明式 JSON**，只描述「取哪个字段 + 怎么格式化 + 摆哪」，不 eval、不渲染 HTML |
| 5 | 数据形状 | JSON 对象 + 数组（字段表 / KPI / 表格） |
| 6 | 模板存放 | **模板 JSON 直接写在任务里**（保存时落库，不依赖模板库）；模板库降级为「可选的片段收藏」，可一键导入到任务 |
| 7 | 内置模板 | 只内置 3 份**通用**模板（自动推断 / 键值列表 / 数据表格）；「璇玑额度」这类具体接口模板**不内置**，由用户自己填（表单有「插入示例」） |
| 8 | 历史 | 要：`compare: prev_success`（▲▼ 变化）+ `trend` 迷你折线（默认 10 点） |
| 9 | 免确认 | **只对展示任务**的「立即查询」免二次确认；普通任务保持确认 |
| 10 | 编辑器 | 分两步：P3 做「选内置 + 字段表单 + 粘贴 JSON」；P4 做「点 JSON 填路径 + 块排序」 |
| 11 | 截断判定 | 不改写入路径；解析失败且正文接近 `logBodyLimitBytes` 时提示「可能被截断」 |
| 12 | 刷新策略 | 页面不可见 → **零请求**（定时器整个停掉；后台的数据新鲜度由任务调度器按计划刷新，前端不参与）；切回前台 / 窗口聚焦 → **静默刷新一次**；可见且任务选中 → 按间隔轮询，默认 **10 秒**，可配 10/30/60/300；手动刷新 / 立即查询后 → 静默刷新一次 |
| 13 | 额度样例 | 内置模板「璇玑额度」必须完整表达 `/v1/quota`（三模型 × 5h/周/月 + 窗口状态 + 重置时间 + 趋势） |

---

## 1. 范围

**做：** 模板存储与 CRUD、路径解析与格式化、五种渲染块、看板 API、任务字段、任务卡徽标、右栏看板、立即查询、模板选择/编辑/预览、自动推断、4 个内置模板。

**不做：** 本地代理、token 计量、滚动窗口、多任务看板墙、超阈值 webhook 告警、图表导出、自定义 HTML/JS 模板、非 JSON（正则/XML）提取。

---

## 2. 数据模型（完整 SQL）

```sql
-- 追加到 db.rs 的 SCHEMA 常量（CREATE ... IF NOT EXISTS 幂等）
CREATE TABLE IF NOT EXISTS view_templates (
  id          TEXT PRIMARY KEY,
  name        TEXT NOT NULL,
  description TEXT,
  builtin     INTEGER NOT NULL DEFAULT 0,   -- 1 = 内置只读，改它要「另存为」
  template    TEXT NOT NULL,                -- 模板 JSON 全文
  created_at  INTEGER NOT NULL,
  updated_at  INTEGER NOT NULL
);
```

`migrate()` 里追加 4 个列（旧库自动补齐，旧任务行为不变）：

```rust
ensure_column(conn, "tasks", "view_enabled", "INTEGER NOT NULL DEFAULT 0")?;
ensure_column(conn, "tasks", "view_template_id", "TEXT")?;
ensure_column(conn, "tasks", "view_template", "TEXT")?;      // 引用时的快照
ensure_column(conn, "tasks", "view_card_fields", "TEXT")?;   // JSON 数组，如 ["flash","pro"]
```

- `SCHEMA_VERSION` 保持 `1`（纯加法，旧版程序能继续打开新库：它只按列名读，不认识新列）。
- 备份：`VACUUM INTO` 整库，自动带上新表；恢复旧备份时 `init_db` 会重建空表，`REQUIRED_SCHEMA` 不需要改（它只是恢复的最低要求）。
- 只读数据库浏览：`visible_table_names` 是动态枚举 `sqlite_master`，**新表自动出现，不用改白名单**。
- 内置模板：`init_db` 里 `seed_builtin_view_templates()` 用 `INSERT OR IGNORE` 按固定 id 写入 4 条（`builtin_auto` / `builtin_fields` / `builtin_table` / `builtin_quota`），不覆盖用户改动。

---

## 3. 模板规格（冻结）

### 3.1 顶层字段

| 字段 | 必填 | 说明 |
|---|---|---|
| `version` | 是 | 必须为 `1`；其它值拒绝 |
| `name` | 否 | 模板显示名（模板库里另有 name，两者同步） |
| `source.from` | 否 | `latest_success`（默认）/ `latest_any` |
| `card.title` | 否 | 卡片前缀 |
| `card.items[]` | 否 | `{label, path, format?, unit?}`；最多 8 个，任务里再挑 1–3 个显示 |
| `models` | 否 | 数组，如 `["deepseek-flash","deepseek-v4-pro"]`。声明后，所有遍历 `models` 数组的块**只渲染这些模型**；不声明 = 全部。这就是「我只关心某几个模型」的唯一开关 |
| `blocks[]` | 是 | 1–8 个块，顺序即渲染顺序 |

### 3.2 路径语法

| 写法 | 语义 | 实现规则 |
|---|---|---|
| `$.a.b` / `a.b` | 逐层取字段 | 首段 `$` 可省；段以 `.` / `[` / 结尾分隔 |
| `$.list[0]` | 下标 | `[` 后是纯整数 |
| `$.list[*]` | 整个数组 | 只能出现在需要数组的位置（`table.path`） |
| `$.list[key=value]` | 数组内等值取第一项 | `value` 读到 `]` 为止，**不按 `.` 切**（`glm-5.3-flash` 不会断）；数字/布尔按字面量比较，否则按字符串 |
| 列内相对路径 | 相对表格行 | 例如 `windows.5h.reset_at` |

**边界（必须写成测试）：** 段名允许数字开头（`windows.5h`）；缺字段返回 `Missing` 而不是报错；数组越界同 Missing；`$.` 取根。

### 3.3 格式

| format | 输入 | 输出 | 备注 |
|---|---|---|---|
| `text` | 任意 | 字符串 | 默认；对象/数组 → 紧凑 JSON |
| `number` | 数字/数字字符串 | `1,234.50` | `precision`(默认0) / `unit` / `prefix` / `suffix`；字符串先剥千分位再解析 |
| `token` | 数字 | 默认英文 `3.62M`；加 `"tokenUnit": "zh"` 后为中文 `362万` / `3.12亿` | `tokenUnit`：`zh`=自动（按量级用 亿/千万/万/千）、`ge`/`个`=原始整数、`qian`/`千`、`wan`/`万`、`qianwan`/`千万`、`yi`/`亿`=固定单位；不写沿用 K/M/B |
| `percent` | 数字 | `1.81%` | `scale: "ratio"`(默认, 0.0181→1.81%) / `"percent"`(1.81→1.81%)；两位小数 |
| `used_of_limit` | `{used,limit}` 对象 | **详情**：`percentText: "1.81%"` 单独成字段（前端粗体主色）+ 值 `3.62M / 200M`；**卡片**：只输出百分比。也吃 `tokenUnit`（`zh` → `362万 / 2亿`） | `limit<=0` → `不限`；缺失 used → `—` |
| `datetime` | Unix 秒/毫秒/ISO8601 | `12-08 10:30` | `input` 可指定 `unix_s`/`unix_ms`/`iso`，默认按量级猜；用 `chrono::Local` |
| `duration` | 毫秒 | `1 小时 2 分` | |
| `bytes` | 数字 | `1.2 MB` | |
| `bool` | bool | `是/否` | `trueLabel`/`falseLabel` 可覆盖 |
| `enum` | 任意 | 映射标签 | `enum: {"ok": {"label":"正常","tone":"ok"}}`；未命中显示原值 |
| `window` | `{name,start,end,reset_at}` 或 null | `B 15:30–19:30（12-08 10:30 重新计数）` / `窗口外，不计数` | `end` 原样用接口给的 `"19:30"` |
| `json` | 任意 | 折叠原始 JSON | 只读 `<pre>` |

**色调阈值**（任意字段可用）：`"tones": [{"gte": 80, "tone": "warn"}, {"gte": 100, "tone": "danger"}]`，按"百分比"或该字段的数值判定。

**百分比实现细节（必须照做，否则会出现 0.10 / 0.11 之争）：** 先把 `used/limit*100` 算成一个 f64，再对这个**百分数** `format!("{:.2}")`，不要先 round 再 format（两次舍入会漂）。例：`5254912/5000000000*100 = 0.10509824` → `"0.11"`；`3623988/200000000*100 = 1.811994` → `"1.81"`。序列化里同时给 `percent: f64`（机器用）和 `text: String`（展示用），前端只用 `text`。

**`models` 过滤的容错：** 若过滤后一个模型都不剩（公司改了模型名），**自动退化为不过滤**并在 `warnings` 里写「模板里的模型 xxx 未在响应中找到」，不能给用户一张空表。

**副行（`subPath` / `subFormat` / `subPrefix`）**：任意字段/列可再挂一行小字，例如每个窗口列自己的重置时间：`{ "path": "windows.5h", "format": "used_of_limit", "subPath": "windows.5h.reset_at", "subFormat": "datetime", "subPrefix": "重置 " }` → 主值 + 下方 `重置 明天 10:30`。目前只在表格列与键值表里渲染。

**对比**：`"compare": "prev_success"` → 追加 `▲ +12.4%` / `▼ -3.1%`；`used_of_limit` 比的是**百分比**，其它比原始数值；上一次失败/不存在 → 不显示。百分比被拆成独立字段时，箭头挂在百分比上（`39.62% ▲ +0.09%`），数值行保持干净。

### 3.4 块类型

| type | 字段 | 行为 |
|---|---|---|
| `kpi` | `title?`, `fields[]`（1–4 个，同卡片 item 结构） | 大号数字 + 标签 + 可选变化 |
| `fields` | `title?`, `fields[]` 或 `auto:true` | `auto` = 取对象前 8 个标量字段（跳过嵌套对象/数组） |
| `table` | `title?`, `path`(数组), `columns[]` 或 `autoColumns:true`, `maxRows`(默认20, 上限100), `emptyText?` | 行 = 数组元素；列内 `path` 相对行；`autoColumns` 按第一行对象的标量键取前 6 列 |
| `status` | `label?`, `path`, `format`, `enum?`/`tones?` | 单个大徽标 |
| `trend` | `title?`, `path`(标量), `limit`(默认10, 上限60), `format?` | 读最近 N 次成功响应同路径，SVG 折线；<2 点显示「统计中 (1/2)」 |
| `text` | `content` 或 `path` | 静态/动态说明文字 |

### 3.5 模板示例（用户自填，不再内置）

程序只内置 **3 份通用模板**（自动推断 / 键值列表 / 数据表格），作为「从模板库导入」的起点；
模板 JSON 最终都直接写在任务里（保存时随任务落库，不依赖模板库）。
「璇玑额度」这类具体接口的模板**不内置**，点任务表单里的「插入示例」，内容就是下面这份。

**怎么填（5 句话）**

1. `version` 固定写 `1`；`blocks` 决定显示什么，一个块一种样式。
2. 常用块：`table` 显示列表、`fields` 显示键值、`kpi` 显示大数字、`trend` 显示折线、`status` 单个徽标。
3. `path` 是取值路径：`$.a.b`、`$.list[0]`、`$.list[字段=值]`；例：`$.models[model=deepseek-flash].windows.5h`。
4. `format` 决定格式：`text` / `number` / `token` / `percent` / `used_of_limit` / `datetime` / `window`。
5. 想在值下面加一行小字就用 `subPath`；只想看某几个模型就写 `models`。

**示例：璇玑额度（含 deepseek-flash / v4-pro / glm-5.3-flash 三个模型）**

```json
{
  "version": 1,
  "name": "璇玑额度",
  "models": ["deepseek-flash", "deepseek-v4-pro", "glm-5.3-flash"],
  "card": {
    "items": [
      { "label": "flash", "path": "$.models[model=deepseek-flash].windows.5h", "format": "used_of_limit" },
      { "label": "pro", "path": "$.models[model=deepseek-v4-pro].windows.5h", "format": "used_of_limit" },
      { "label": "glm", "path": "$.models[model=glm-5.3-flash].windows.5h", "format": "used_of_limit" }
    ]
  },
  "blocks": [
    { "type": "status", "label": "当前窗口", "path": "$.current_window", "format": "window" },
    {
      "type": "table",
      "title": "额度",
      "path": "$.models",
      "maxRows": 10,
      "columns": [
        { "label": "模型", "path": "model" },
        { "label": "5 小时", "path": "windows.5h", "format": "used_of_limit", "compare": "prev_success",
          "tones": [{ "gte": 80, "tone": "warn" }, { "gte": 100, "tone": "danger" }],
          "subPath": "windows.5h.reset_at", "subFormat": "datetime", "subPrefix": "重置 " },
        { "label": "本周", "path": "windows.week", "format": "used_of_limit",
          "tones": [{ "gte": 80, "tone": "warn" }, { "gte": 100, "tone": "danger" }],
          "subPath": "windows.week.reset_at", "subFormat": "datetime", "subPrefix": "重置 " },
        { "label": "本月", "path": "windows.month", "format": "used_of_limit",
          "tones": [{ "gte": 80, "tone": "warn" }, { "gte": 100, "tone": "danger" }],
          "subPath": "windows.month.reset_at", "subFormat": "datetime", "subPrefix": "重置 " }
      ]
    },
    { "type": "trend", "title": "flash 的 5h 用量", "format": "token", "limit": 10,
      "path": "$.models[model=deepseek-flash].windows.5h.used" }
  ]
}
```

> 想只看一个模型：把 `models` 和 `card.items` 里多余的删掉即可；只想看某个块：删掉别的块。
### 3.6 校验与告警分级

- **拒绝保存**（400，带中文定位）：JSON 语法错、`version != 1`、`blocks` 不是数组或为空、`type` 不在白名单、`path` 不是字符串、`columns` 不是数组、`card.items` 超 8 个、`trend.limit` 不在 2–60。
- **忽略并 warning**：未知字段（向前兼容）、未知 format（按 `text` 渲染）、空 `label`。
- **渲染期静默降级（不提示用户）**：路径缺失 → 该格 `—`；表格没行/不是数组、趋势点不足 2 个、卡片/键值/指标取不到 → 对应块/徽标直接不显示。只有「响应体不是 JSON / 正文不可用 / 疑似截断」这类整体性错误才保留提示。
- **模板永不报错（三层兜底）**：后端 `guard_view`（catch_unwind）→ 前端 `normalizeTaskView` + 组件防御 → 脏数据回归测试。模板只是旁路渲染，任何情况下都不允许影响任务执行与其它页面。

---

## 4. 后端改动（文件级）

### 4.1 新增 `rust/crates/jitter-core/src/view.rs`（+ `lib.rs` 加 `pub mod view;`）

```rust
pub struct ViewTemplate { pub version: i64, pub name: Option<String>, pub auto: bool,
                          pub source: Source, pub card: Option<Card>, pub blocks: Vec<Block> }
pub struct TemplateIssue { pub path: String, pub message: String, pub level: Level }

pub fn parse_template(raw: &str) -> Result<(ViewTemplate, Vec<TemplateIssue>), Vec<TemplateIssue>>;
pub fn needs_history(tpl: &ViewTemplate) -> bool;          // 有 compare 或 trend 才去读历史

pub struct Sample { pub log_id: i64, pub executed_at: i64, pub status: Option<i64>,
                    pub duration_ms: Option<i64>, pub body: Option<String>, pub body_error: Option<String> }

pub struct ResolveInput<'a> {
    pub sample: &'a Sample,
    pub previous: Option<&'a Sample>,        // 上一次成功
    pub trend: Vec<(i64, f64)>,              // 已按时间正序
    pub body_limit_bytes: usize,
    pub truncated_hint: bool,
}

pub fn resolve(tpl: &ViewTemplate, input: &ResolveInput) -> ResolvedView;   // 纯函数
pub fn resolve_card_only(tpl: &ViewTemplate, sample: &Sample, limit: usize) -> Vec<ResolvedItem>;

#[derive(Serialize)] pub struct ResolvedView { pub card: Vec<ResolvedItem>,
    pub blocks: Vec<ResolvedBlock>, pub warnings: Vec<String>, pub stale: bool }
#[derive(Serialize)] pub struct ResolvedItem { pub label: String, pub text: String,
    pub percent: Option<f64>, pub tone: Option<String>, pub full: Option<String> }
#[derive(Serialize)] pub struct ResolvedBlock { pub kind: String, pub title: Option<String>, pub body: Json }
```

要点：
- 路径解析器手写（约 120 行），不引依赖。
- 自动推断（`auto: true` / `autoColumns: true`）也在这里实现，输入就是 `serde_json::Value`。
- 所有格式化结果直接产出**字符串**，前端不做任何格式化（保证 web/rust 一致、可单测）。
- `stale`：`sample` 不是最新一次成功（比如最近一次执行失败）→ true，前端提示「上次成功 12:03:44」。

### 4.2 `jitter-core/src/db.rs`（只加函数 + 4 列 + 1 表）

```rust
pub struct ViewSampleRow { pub log_id: i64, pub executed_at: i64, pub status: Option<i64>,
                           pub duration_ms: Option<i64>, pub body: Option<String>, pub body_error: Option<String> }
/// kind='task' AND matched=1 AND error IS NULL，按 executed_at DESC，最多 limit 条；正文走 load_log_content
pub fn success_log_samples(task_id: &str, limit: i64) -> Result<Vec<ViewSampleRow>>;
pub fn log_body_sample(log_id: i64) -> Result<Option<ViewSampleRow>>;   // 编辑器预览指定日志用

pub fn list_view_templates() -> Result<Vec<ViewTemplateRow>>;
pub fn get_view_template(id: &str) -> Result<Option<ViewTemplateRow>>;
pub fn upsert_view_template(row: &ViewTemplateRow) -> Result<()>;
pub fn delete_view_template(id: &str) -> Result<bool>;
pub fn count_tasks_using_template(id: &str) -> Result<i64>;
pub fn seed_builtin_view_templates() -> Result<usize>;
pub fn list_task_names_using_template(id: &str) -> Result<Vec<String>>;
```

**正文读取必须走内容寻址**：`load_log_content(conn, log_id)`（现有私有函数）；`content_state != 1`（迁移未回填）或解析失败 → 记为 `body_error`，并让上层**向上回退最多 3 条**更早的成功日志。绝不 `SELECT response_body` 直查（阶段 8/9 迁移后该列可能为 NULL）。

### 4.3 `jitter-core/src/db.rs` 任务侧

- `TaskRow` 加 4 个字段；`map_task`、`create_task` 的 INSERT（50 → 54 个占位符）、`update_task_config` 的 UPDATE 同步加。
- `NewTaskInput` 加 `view_enabled: bool`、`view_template_id: Option<String>`、`view_template: Option<String>`、`view_card_fields: Option<Vec<String>>`。
- `task_columns` 不管这 4 项（它们不是 guard 逻辑），直接在 INSERT/UPDATE 里取值。

### 4.4 `jitter-app/src/api.rs`

```rust
async fn get_task_view(Path(id), Query(params)) -> Response;       // GET  /api/tasks/:id/view[?fresh=1]
async fn preview_task_view(Path(id), AxumJson(body)) -> Response;  // POST /api/tasks/:id/view/preview
async fn list_view_templates_route() -> Response;                  // GET  /api/view/templates
async fn create_view_template(AxumJson(body)) -> Response;         // POST /api/view/templates
async fn update_view_template(Path(id), AxumJson(body)) -> Response; // PUT /api/view/templates/:id
async fn delete_view_template_route(Path(id)) -> Response;         // DELETE /api/view/templates/:id
async fn duplicate_view_template(Path(id)) -> Response;            // POST /api/view/templates/:id/duplicate
async fn infer_view_template(AxumJson(body)) -> Response;          // POST /api/view/infer {logId}
```

- `parse_task_input` 增加 4 个字段解析：`view_enabled`(bool)、`view_template_id`(string)、`view_card_fields`(string 数组，≤3)。`view_template` 快照**由服务端**在保存时按 `view_template_id` 查出并写入，客户端不能直接传快照。
- `task_view()` 增加 `view_card` / `view_card_error`：`view_enabled=1` 时用 `resolve_card_only` 算徽标。**性能护栏**：只对 `list_tasks` 返回的前 20 个展示任务算；进程内 5 秒缓存（key = `task_id + last_log_id + template_updated_at`）；解析失败返回空数组 + 错误串，不拖垮列表。
- 看板结果缓存：`(task_id, last_success_log_id, template_hash)` → 5 秒，`fresh=1` 绕过。
- 删除模板返回 `{ "deleted": true, "affectedTasks": ["任务A","任务B"] }`；`builtin=1` 的模板 `DELETE`/`PUT` 返回 400（只能 duplicate）。

### 4.5 明确不动的文件

`executor.rs`、`scheduler.rs`、`main.rs`、`backup.rs`、`probe.rs`、`content_migration.rs`、`condition.rs`、`curl_parser.rs`、`web/src/components/dialogs/SettingsDialog.vue`。

---

## 5. API 契约

### `GET /api/tasks/:id/view?fresh=1`

```json
{
  "enabled": true,
  "template": { "id": "builtin_quota", "name": "璇玑额度", "builtin": true },
  "sample": { "logId": 8123, "executedAt": 1733554800000, "status": 200, "ok": true },
  "card": [ { "label": "flash", "text": "1.81%", "percent": 1.81, "tone": null, "full": "3.62M / 200M (1.81%)" } ],
  "blocks": [ { "kind": "table", "title": "各模型额度", "body": { "columns": ["模型","5 小时"], "rows": [["deepseek-flash","3.62M / 200M (1.81%)"]] } } ],
  "warnings": ["第 3 行第 2 列：路径不存在"],
  "stale": false
}
```

- `enabled: false` 时其余字段为 `null`/空数组，HTTP 200。
- 没有成功日志：`sample: null`、`blocks: []`、`warnings: ["还没有成功记录"]`。

### `POST /api/tasks/:id/view/preview`

请求 `{ "templateId": "builtin_quota" }` 或 `{ "template": "…JSON…" }`，可选 `"logId": 8123`（默认最近成功）。响应同上看板体（`enabled` 恒为 true，不落库）。

### 模板 CRUD

`GET /api/view/templates` → `{ "templates": [ {"id","name","description","builtin","updatedAt","taskCount","issue": null} ] }`
`POST/PUT` 请求 `{ "name", "description?", "template": "…JSON…" }`；服务端先 `parse_template`，有 error 级问题直接 400 并返回 `{"error":…, "issues":[{path,message}]}`；成功返回模板行。
`POST /api/view/templates/:id/duplicate` → 复制成 `builtin=0`、名字加「- 副本」。

### `POST /api/view/infer`

请求 `{ "logId": 8123 }` → `{ "template": "…推断出的 JSON…", "warnings": [] }`（对象 → fields(auto)，数组 → table(autoColumns)）。

---

## 6. 前端改动

| 文件 | 改动 |
|---|---|
| `web/src/types/view.ts` | `ResolvedItem` / `ResolvedBlock` / `TaskView` / `ViewTemplateRow` / `TemplateIssue`，与第 5 节逐字段对齐 |
| `web/src/types/task.ts` | `Task` 加 `view_enabled` / `view_template_id` / `view_template` / `view_card_fields`；加 `view_card?: ResolvedItem[]`、`view_card_error?: string \| null` |
| `web/src/api/view.ts` | 8 个接口封装，走现有 `client.ts`（错误码映射沿用） |
| `web/src/stores/view.ts` | `current(taskId)` / `loading` / `refreshing` / `error` / `load(taskId, opts?: {fresh?: boolean; silent?: boolean})` / `clear()`；**silent 时不动 `loading`**，只用 `refreshing` 标记；保留 last-good 数据 + `lastError` 用于「刷新失败」小字 |
| `web/src/components/view/DataViewPanel.vue` | 右栏容器：标题 + Key 名 + 更新时间 + 刷新 + 立即查询 + 折叠（localStorage 记忆）+ warning 条 + not-configured 空态 + 刷新间隔选择（10/30/60/300 秒）+「管理模板」入口 |
| `web/src/components/view/ViewCard.vue` | 任务卡上的看板摘要，两种密度：**单模型** = 5h/周/月 3 行（带条 + % + 已用/上限）；**多模型** = 每模型 1 行（`flash 5h 1.81% · 周 0.53% · 月 0.11%`）；≥80% 时追加「剩 40M」、≥100% 标红 |
| `web/src/components/view/ViewBlock.vue` | 按 `kind` 分发 |
| `web/src/components/view/ViewKpi.vue`、`ViewFields.vue`、`ViewTable.vue`、`ViewStatus.vue`、`ViewTrend.vue`、`ViewSpark.vue` | 各块渲染；`ViewSpark` 纯 SVG 折线（~80 行），不引图表库 |
| `web/src/components/view/ViewBadge.vue` | 任务卡徽标：`label` + `text` + tone 颜色 + `▲▼`；超宽 `title` 显示 `full` |
| `web/src/components/view/TemplatePicker.vue` | 第 5 段里的模板选择 + 预览 + 「新建/管理模板」入口 |
| `web/src/components/view/TemplateEditor.vue` | P3：名称 + 模板 JSON 文本框（行号/格式化/校验回显）+ 右侧实时预览（300ms 防抖调 preview）+ 字段表单（P3.5）；P4 再加 JSON 点选 |
| `web/src/components/view/TemplateManager.vue` | 模板库列表：名称/内置标记/被几个任务引用/编辑/另存为/删除（列受影响任务） |
| `web/src/components/task/TaskForm.vue` | 顶部「任务类型」二选一（普通/数据展示）；第 6 段「数据展示」（开启后展开：模板选择、卡片指标勾选、预览、立即预览按钮）；提交时带 4 个新字段 |
| `web/src/components/task/TaskCard.vue` | 「展示」标记 + `ViewBadge` ×≤3；菜单项文案按类型切换「立即执行 / 立即查询」 |
| `web/src/components/logs/LogsPanel.vue` | 上方插入 `<DataViewPanel>`（仅选中任务且 `view_enabled=1`） |
| `web/src/App.vue` | `doRun` 对 `view_enabled=1` 跳过确认框；执行完调 `view.load(taskId, true)`；轮询（见下） |
| `web/src/locales/zh-CN.ts` / `en-US.ts` | 新增 `view.*`、`taskForm.viewSection.*`（**不得出现裸 `|`**） |
| `web/tests/view-*.test.ts` | 见第 7 节 |

**刷新策略（定稿：只针对「开启数据展示」的任务；右边选的间隔 = 真的执行一次查询）**

| 场景 | 行为 |
|---|---|
| 打开页面 / 选中该任务 | **立即执行一次查询**（发请求），再显示结果 |
| 页面可见 + 选中该任务 | 按右侧间隔（10/30/60/300 秒）**反复执行查询**，跑完刷新看板 |
| 页面可见 + 未选中 | 界面不轮询；数据由**任务自己的计划**刷新（比如每 4 小时），任务列表每 4 秒刷新卡片徽标 |
| 页面不可见 / 整个页面关掉 | 界面**零请求**（定时器暂停）；任务本身仍按计划执行，回来后立即补查一次 |

自动执行是「静默」的：不弹二次确认、不写全局状态行、不清空旧数据；失败保留上一次成功值，下一轮再试。

```ts
const { pause: pauseView, resume: resumeView } = useIntervalFn(
  () => view.load(selectedId.value, { silent: true }),   // 轮询也算静默
  () => viewRefreshMs.value,                             // localStorage "jitter.view.refreshMs"，默认 10000
  { immediate: false },
)

// 1) visibility=hidden  → pauseView()，且不发任何请求（后台零开销）
// 2) visibility=visible → 静默刷新一次（5 秒内已刷过则跳过，避免和 focus 重复）后 resumeView()
// 3) window focus       → 同上，与 2) 共用 5 秒去重
// 4) 未选中任务 / 未开启展示 / 看板折叠 / 正在跑「立即查询」 → pauseView()
```

**四类触发，一个语义：**

| 触发 | 行为 | 是否显示 loading |
|---|---|---|
| 可见时轮询（10/30/60/300 秒） | 静默刷新 | 否 |
| 切回标签 / 窗口重新聚焦 | 静默刷新一次（5 秒去重） | 否 |
| 点「立即查询」执行完 | 静默刷新一次 | 否（按钮自己有个小转圈） |
| 点「刷新」按钮 | 强制刷新（`fresh=1` 绕服务端缓存） | 是（按钮转圈） |

**"静默"的硬性约定（写进测试）：**

1. **不显示骨架屏 / 不显示加载条**，旧数据一直留在屏幕上，数字直接替换。
2. **不改变布局**：数字位数变化用等宽数字（`font-variant-numeric: tabular-nums`），避免抖动。
3. **刷新失败不弹错、不变红**：只在面板右上角把「16:19:55 更新」改成「16:19:55 · 刷新失败」小字，下一次成功自动恢复。
4. **不打断用户**：模板编辑器/弹窗打开期间不轮询（避免把用户正在看的数据刷掉）。

**后台为什么零请求而不是 4–5 小时轮询一次：**

- 页面不可见时浏览器本来就会节流甚至冻结定时器，定时器不可靠；与其赌它，不如彻底停掉。
- 数据不会因此变旧：**任务调度器在 Rust 进程里跑，和浏览器开不开无关**。把额度任务设成「每 4 小时执行一次」，后台照样每 4 小时拿一次新数据，只是界面不显示而已。
- 切回页面时那一次静默刷新，就能把最新一次执行结果读出来（通常毫秒级）。

- 可选间隔：10 / 30 / 60 / 300 秒（面板右上角小下拉，存 localStorage，不进数据库）。

**交互细节**
- 立即查询：按钮 loading，成功后 logs 与 view 同时刷新；失败保留旧读数 + 顶部红条 + 「上次成功 12:03:44」。
- 卡片徽标最多 3 个（按模板 `card.items` 顺序，任务里勾选覆盖）；数值宽度限制 + `title` 全文。
- 看板折叠状态按任务记 localStorage，默认展开。
- 模板编辑器改动 300ms 防抖预览，不保存也能看效果；保存失败展示 `issues` 的 `path` 定位。

---

## 7. 测试清单

### core（`cargo test -p jitter-core`）

`tests/view.rs`：

1. 模板解析：合法/`version` 错/`blocks` 空/`type` 未知/`path` 非字符串 → 错误定位含 `blocks[1].columns[0].path`。
2. 路径：`$.a.b`、`a.b`、`[0]`、`[*]`、`[key=value]`（值含点 `glm-5.3-flash`）、`windows.5h`（数字开头 key）、越界/缺失 → Missing。
3. 格式：`used_of_limit`（正常 / `limit:0` / 缺 used）、`token`（中英）、`percent`（ratio/percent）、`datetime`（unix_s / unix_ms / ISO Z → 本地）、`duration`、`bytes`、`bool`、`enum`、`window`（有窗口 / null）。
4. **额度真实 fixture**：用第 3.5 节的 `/v1/quota` 原始 JSON → 断言 3 行、`1.81%`、`0.53%`、`0.11%`、`limit:0` 显示「不限」、5h 重置=`12-08 10:30`、周=`12-14 08:00`、月=`2027-01-01 08:00`。
5. 对比：有上次 → `▲`；无上次 → 无；上次值 0 → 显示 `新增` 而不是 `∞`。
6. 趋势：1 点 → warnings「统计中 (1/2)」；3 点 → 折线坐标在 0..1。
7. 容错：body 非 JSON、body 为 `null`、body 超长（≥ limit×0.95）→ 各自 warning。
8. 自动推断：对象 → fields(auto) 前 8 个标量；数组 → table(autoColumns) 前 6 列。

`tests/db.rs` 追加：4 个新列的读写往返；旧任务默认 `view_enabled=0`；`success_log_samples` 只取 `matched=1 && error IS NULL` 且按时间倒序；`content_state != 1` 时 `body_error` 有值不 panic；模板 CRUD + `count_tasks_using_template`。

### app（`cargo check --workspace --all-targets` + `api.rs` 内联测试）

- `parse_task_input` 接受/拒绝新字段（`view_card_fields` 超 3 个 → 400）。
- `GET /api/tasks/:id/view`：未开启 → `enabled:false`；无成功日志 → `sample:null` + warning。
- 模板 PUT 内置 → 400；DELETE 被引用 → 返回 `affectedTasks`。
- `task_view` 对 20 个以上展示任务有截断、不超时（用 21 个任务 + 5 秒缓存的近似断言）。

### web（`bun run typecheck && bun run test`）

`web/tests/view-card.test.ts`：3 个徽标渲染、超 3 个截断、tone 颜色、`full` 进 title。
`web/tests/view-panel.test.ts`：warning 条、stale 提示、折叠状态记忆、空态。
`web/tests/view-poll.test.ts`：fake timers —— 可见时按 10s 触发；`hidden` 后**一次都不发**；恢复可见只发 1 次；`focus` 紧跟 `visibilitychange` 时 5 秒去重只发 1 次；静默刷新期间 `loading` 恒为 false、旧数据不被清空；刷新失败只置 `lastError` 不清数据。
`web/tests/view-run.test.ts`：展示任务点「立即查询」**不弹 ConfirmDialog**；普通任务弹。
`web/tests/view-i18n.test.ts`：新 key 中英都存在（现有 `i18n-compile` 会覆盖语法）。

### 必跑命令

```
cd web && bun run typecheck && bun run test && bun run build
cd rust && set CARGO_PROFILE_DEV_DEBUG=0 && cargo test -p jitter-core --jobs 1
cd rust && cargo check --workspace --all-targets --jobs 1
cd rust && cargo build --release -p jitter-app --jobs 1
powershell -File scripts/dev-instance.ps1   # 隔离实例实测
```

---

## 8. 施工顺序（每步都可独立验证）

| 步 | 内容 | 通过标准 |
|---|---|---|
| S1 | `view.rs` 类型 + 路径 + 格式 + 六种块 + 单测（先写测试） | `cargo test -p jitter-core` 绿；额度 fixture 全过 |
| S2 | `db.rs`：表、4 列、样本查询、模板 CRUD、seed | db 测试绿；旧库打开无报错 |
| S3 | `api.rs`：8 个路由 + `task_view` 徽标 + 任务字段解析 + 缓存 | `curl` 出真实看板 JSON；`/api/tasks` 里带 `view_card` |
| S4 | 前端 types/api/store + 看板 6 个组件 + 右栏接入 + 轮询 | 浏览器：额度任务能看到矩阵与百分比 |
| S5 | 任务表单（类型 + 第 6 段）+ 卡片徽标 + 立即查询免确认 | 新建一个展示任务走通；点立即查询无弹窗 |
| S6 | 模板编辑器（P3 版）+ 模板管理器 + 自动推断 | 改模板 → 两个引用任务同时变；删模板 → 快照兜底 |
| S7 | 容错打磨 + 文案 + 文档 + 版本 2.1.34 | 第 10 节 12 条全过 |

每步结束都要：`cargo check` + 相关测试 + 前端 build（不然 `include_dir!` 嵌的是旧 dist）。

---

## 9. 预演：施工中最可能卡住的点（附预案）

| # | 坑 | 预案 |
|---|---|---|
| 1 | Windows 编译 `os error 1455` | `CARGO_PROFILE_DEV_DEBUG=0` + `--jobs 1`（HANDOVER 4.4） |
| 2 | 前端改了但界面没变 | `web/dist` 是编译期嵌入的：先 `bun run build` 再 `cargo build`（HANDOVER 约定 2） |
| 3 | i18n 文案带裸 `|` → 运行期才炸 | 文案不写 `|`；每次改文案跑 `bun run test`（i18n-compile） |
| 4 | 响应正文读成空 | 必须走 `load_log_content`；`content_state != 1` 时回退更早日志，不直查 `response_body` |
| 5 | `matched=1` 但 `error` 非空 | 样本查询固定 `kind='task' AND matched=1 AND error IS NULL` |
| 6 | 路径 `windows.5h` 解析失败 | 段名不限制首字符；加专门测试 |
| 7 | `[model=glm-5.3-flash]` 被 `.` 切断 | 方括号内按 `]` 截断，不按 `.` 切；加测试 |
| 8 | 额度接口 `limit: 0` 被画成 0% | `used_of_limit` 内建判断，`limit<=0` 显示「不限」 |
| 9 | `datetime` 时区错 8 小时 | 统一 `chrono::Local`；`reset_at` 是带 `Z` 的 RFC3339；断言 `12-14 08:00` |
| 10 | 列表变慢（每 4 秒 × N 个展示任务） | 徽标 5 秒缓存 + 只算前 20 个展示任务 + 只解析 card |
| 11 | 趋势把 DB 打满 | 只在模板声明了 `trend`/`compare` 时读历史；`limit ≤ 60`；看板 10 秒轮询且仅可见时 |
| 12 | `useIntervalFn` 设 `immediate:false` 定时器不启动 | 照抄 App.vue 现有三处写法（pause/resume + 可见性 watch 里 resume） |
| 13 | Vue 模板空格被折叠，`1.81 %` 显示成 `1.81%` 挤在一起 | 数值/单位用 CSS `gap` 或 `margin`，不靠空格 |
| 14 | 内置模板被用户改了想还原 | 内置 `builtin=1` 只读；改它走「另存为」；提供「恢复内置模板」按钮（重新 seed 该 id） |
| 15 | 旧任务被误判成展示任务 | 默认 `view_enabled=0`；只有显式开启才渲染徽标/看板 |
| 16 | 发版时 Windows 图标嵌入失败 | 需要 `RC_PATH=...rc.exe`（见 `.workbuddy/memory/MEMORY.md`） |
| 17 | 误动生产实例 | 只用 `scripts/dev-instance.ps1`；不替用户升级 `D:\下载\jitter\jitter.exe` |

---

## 10. 验收（12 条，全过才算做完）

| # | 验收项 | 判据 |
|---|---|---|
| 1 | 新建时能区分 | 表单顶部「普通 / 数据展示」；选展示才出现第 6 段；保存后卡片有「展示」标记 |
| 2 | 额度请求完整解析 | 真实 `/v1/quota` 任务 + 内置「璇玑额度」：卡片出现 flash 1.81% / pro 0% / glm 0% |
| 3 | 详情矩阵 | 三行 × 5h/本周/本月；`3.62M / 200M (1.81%)`、`5.25M / 1B (0.53%)`、`5.25M / 5B (0.11%)` |
| 4 | 时间换算 | 5h 重置 `12-08 10:30`；周 `12-14 08:00`；月 `2027-01-01 08:00` |
| 5 | `limit: 0` | 显示「不限」，不画 0% |
| 6 | 窗口外 | `current_window: null` → 「窗口外，不计数」 |
| 7 | 立即查询 | 展示任务点「立即查询」不弹确认；普通任务仍弹确认 |
| 8 | 刷新策略 | 切走标签页后网络面板**零请求**；切回只发 1 次（`focus` 不重复）；可见时按所选间隔（10/30/60/300）轮询；**静默刷新期间不出现骨架屏、旧数据不清空**；刷新失败只显示小字不改红 |
| 9 | 对比与趋势 | 连续两次查询后出现 `▲/▼`；趋势块 2 点后出折线 |
| 10 | 模板复用 | 改模板单位 → 两个引用任务同时变；删模板 → 任务用快照并提示 |
| 11 | 容错 | 断网/401/非 JSON/路径写错 → 各自提示，看板保留旧值不白屏 |
| 12 | 旧任务不受影响 | 未开启展示的任务，界面与现在逐像素一致（人工比对） |

---

## 11. 完成定义 / 回滚 / 发版

**DoD**：12 条验收全过 + 三套测试全绿 + `cargo check --workspace` 无 warning 新增 + 文档更新（README 功能列表、HANDOVER 新增一节、`.workbuddy/memory/2026-12-07.md`）+ 版本号 2.1.34（`rust/Cargo.toml` workspace、`web/package.json`、README 首部）。

**回滚**：代码单提交回退即可；数据库改动是纯加法（1 表 4 列 + 4 条内置模板），旧版程序打开新库无影响，**不需要数据回滚**。删掉 `view_templates` 表也只会丢模板（任务里的快照还在）。

**发版**：按 MEMORY.md 流程（测试 → `chore(release): prepare v2.1.34` → 推 main 等 CI → annotated tag → Release → 核对资产）。**生产实例的替换由你自己操作**，我只做隔离实例验证。

---

## 12. 我单方面做的假设（可否）

1. 「展示任务」只是任务的一个开关，不新建表、不改调度。
2. 任务卡徽标最多 3 个，超出在详情看。
3. 模板里 `card.items` 是**候选**，任务里勾选决定实际显示；任务没勾 → 取前 2 个。
4. 模板 JSON 的 `name` 与库里 `name` 同步；以库里为准。
5. 只内置 3 份通用模板（自动推断 / 键值列表 / 数据表格）；璇玑额度不内置。任务内联 JSON，表单提供「插入示例」。
6. 示例模板里写死三个模型名（`deepseek-flash` / `deepseek-v4-pro` / `glm-5.3-flash`）；只是示例，用户可自行改。
7. 基准取「最近一次**判定成功**（matched=1）」的响应，失败时看板显示上一次成功 + stale。
8. 趋势默认 10 点、上限 60；`compare` 只跟"上一次成功"比。
9. 模板路径只支持点号/下标/`[key=value]`，不支持过滤表达式与函数。
10. 格式化全在 Rust 做，前端只渲染字符串。
11. 看板刷新间隔 10/30/60/300 四档，存 localStorage，不进数据库。
12. 页面不可见时**完全不发请求**（定时器整个停掉）；切回前台/窗口聚焦各补一次静默刷新（5 秒去重）；后台数据新鲜度完全交给任务调度周期（例如把额度任务设成每 4 小时跑一次），前端不做任何后台轮询。
13. 免确认只对展示任务；普通任务保留现有二次确认。
14. 「立即查询」= 现有 `POST /api/tasks/:id/run`，不加新语义（会写执行记录）。
15. 删除模板后任务用快照渲染，并提示「模板已删除」。
16. 响应体截断只做启发式提示，不改写入路径。
17. 不做任务列表分段/筛选，只加标记与徽标。
18. 不做多任务看板墙。
19. 模板编辑器 P3 只做「JSON 文本 + 实时预览 + 简单字段表单」，点选与块排序放 P4。
20. 版本号定为 2.1.34。
21. 数字统一 `M / B` 缩写（`3.62M / 200M`），完整值 `3,623,988 / 200,000,000` 放悬停 + 详情里的「显示完整数字」开关；不提供「万/亿」写法。
22. 任务卡三档全显示；单模型用 3 行带条，多模型用每模型 1 行 3 个 chip；卡片默认不显示"剩余"，只在 ≥80% 时追加「剩 XX」。
23. 详情只渲染模板里的表格，**不做模型 Tab 切换**：看哪几个模型由模板的 `models` 字段决定（实现时的简化，比多一层交互更直接）。
24. 百分比一律"先算百分数再 `{:.2}`"，序列化同时给 `percent: f64` 与 `text: String`，前端只用 `text`。

---

## 附录 A：预渲染基准（2026-12-07 真实数据，验收按这个对齐）

数据来自公司网关 `GET /v1/quota` 实际返回；`now = 2026-12-07 16:19:55（周一，北京时间）`。

### A.1 任务卡（列表内，单模型 / 多模型）

```
┌ 额度查询                        展示 · 16:19:55 更新 ┐
│ 5 小时  ███░░░░░░░░░░░   1.81%    3.62M / 200M       │
│ 本周    ▏░░░░░░░░░░░░░   0.53%    5.25M / 1B         │
│ 本月    ░░░░░░░░░░░░░░   0.11%    5.25M / 5B         │
│ 窗口 B 15:30–19:30 · 5h 重置 明天 10:30              │
│ 上次执行 成功 · HTTP 200 · 128 ms                     │
└─────────────────────────────────────────────────────┘

┌ 额度查询                        展示 · 16:19:55 更新 ┐
│ flash   5h ███░ 1.81%   周 ▏░ 0.53%   月 ░░ 0.11%    │
│ pro     5h ░░░░ 0.00%   周 ░░ 0.00%   月 ░░ 0.00%    │
│ 5h 重置 明天 10:30 · 窗口 B 15:30–19:30              │
└─────────────────────────────────────────────────────┘
```

### A.2 右栏详情

```
额度查询 · 璇玑额度        16:19:55 更新 · 每 10 分钟  [刷新] [立即查询]
Key 伏dd · 北京时间 · 当前窗口 B（15:30–19:30，已过 49 分）
──────────────────────────────────────────────────────────────────────
模型  [ deepseek-flash ✓ ]   [ deepseek-v4-pro ]   [ glm-5.3-flash ]

── deepseek-flash ───────────────────────────────────────────────────
5 小时   ███░░░░░░░░░░░░░   1.81%    3.62M / 200M      剩 196.38M
         下次计数 明天 10:30（还有 18 小时 10 分）
本周     ▏░░░░░░░░░░░░░░░   0.53%    5.25M / 1B        剩 994.75M
         重置 12-14 08:00（周一 08:00 起算）
本月     ░░░░░░░░░░░░░░░░   0.11%    5.25M / 5B        剩 4.99B
         重置 2027-01-01 08:00

5h 用量趋势（最近 10 次）
  3.62M ┤                                    ●
        │                              ╭─────╯
  0     └──────────────────────────────╯
        12-07 08:00            12-07 16:19
```

「全部模型」视图：

```
模型              5 小时                本周                  本月
deepseek-flash    1.81%  3.62M/200M    0.53%  5.25M/1B      0.11%  5.25M/5B
deepseek-v4-pro   0.00%  0/50M         0.00%  0/250M        0.00%  0/1B
glm-5.3-flash     0.00%  0/200M        0.00%  0/1B          0.00%  0/5B
重置              明天 10:30           12-14 08:00          2027-01-01 08:00
```

边界态：

```
# 窗口外（每天 19:30–次日 10:30）
5 小时   ──  当前不在计数窗口（19:30–次日 10:30），5h 用量不累计
             下次 12-08 10:30 开始计数

# 超限（>100%）
5 小时   ████████████████  112.40%   224.8M / 200M   ⚠ 已超 24.8M   [红]
```

### A.3 格式化对照（验收数字必须逐字相等）

| 项 | 接口原始值 | 渲染结果 |
|---|---|---|
| 5h 百分比 | `3623988 / 200000000` | `1.81%` |
| 周百分比 | `5254912 / 1000000000` | `0.53%` |
| 月百分比 | `5254912 / 5000000000` | `0.11%` |
| 已用/上限 | `3623988 / 200000000` | `3.62M / 200M`（悬停 `3,623,988 / 200,000,000`） |
| 剩余 | `196376012` | `196.38M` |
| 5h 重置 | `2026-12-08T02:30:00Z` | `明天 10:30` |
| 周重置 | `2026-12-14T00:00:00Z` | `12-14 08:00` |
| 月重置 | `2027-01-01T00:00:00Z` | `2027-01-01 08:00` |
| 窗口 | `start 07:30Z` + `end "19:30"` | `B 15:30–19:30` |
| 不限 | `limit: 0` | `不限` |

### A.4 时区三铁律（写进单测）

1. `start` / `reset_at` 是带 `Z` 的 UTC → **必须**转 `chrono::Local`：`07:30Z → 15:30`。
2. `current_window.end` 是**已格式化的北京时间字符串** `"19:30"` → **绝对不能再转**（再转变 11:30，这是最容易犯的错）。
3. 周/月重置是 UTC 零点 → 北京时间恒为 `08:00`（不是 00:00），这是公司口径，不是 bug。

### A.5 单号验收用的模板（含 `models` 过滤）

```json
{
  "version": 1,
  "name": "璇玑额度",
  "models": ["deepseek-flash", "deepseek-v4-pro"],
  "card": {
    "items": [
      { "label": "flash", "path": "$.models[model=deepseek-flash].windows.5h", "format": "used_of_limit" },
      { "label": "pro",   "path": "$.models[model=deepseek-v4-pro].windows.5h",  "format": "used_of_limit" }
    ]
  },
  "blocks": [
    { "type": "status", "label": "当前窗口", "path": "$.current_window", "format": "window" },
    { "type": "table", "title": "额度", "path": "$.models", "maxRows": 10,
      "columns": [
        { "label": "模型",   "path": "model" },
        { "label": "5 小时", "path": "windows.5h",    "format": "used_of_limit", "compare": "prev_success",
          "tones": [{"gte":80,"tone":"warn"},{"gte":100,"tone":"danger"}],
          "subPath": "windows.5h.reset_at", "subFormat": "datetime", "subPrefix": "重置 " },
        { "label": "本周",   "path": "windows.week",  "format": "used_of_limit",
          "tones": [{"gte":80,"tone":"warn"},{"gte":100,"tone":"danger"}],
          "subPath": "windows.week.reset_at", "subFormat": "datetime", "subPrefix": "重置 " },
        { "label": "本月",   "path": "windows.month", "format": "used_of_limit",
          "tones": [{"gte":80,"tone":"warn"},{"gte":100,"tone":"danger"}],
          "subPath": "windows.month.reset_at", "subFormat": "datetime", "subPrefix": "重置 " }
      ] },
    { "type": "trend", "title": "flash 的 5h 用量", "format": "token", "limit": 10,
      "path": "$.models[model=deepseek-flash].windows.5h.used" }
  ]
}
```

> 想只看一个模型：把 `models` 改成 `["deepseek-flash"]`，卡片 `items` 只留 flash 那条；想三个都看：删掉 `models` 字段即可。
