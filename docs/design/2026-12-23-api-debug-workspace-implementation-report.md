# 接口调试与请求管理 P0 实施报告（2026-12-23）

需求依据：`docs/design/2026-12-21-api-debug-workspace.md`。发布版本 **3.0.0**（2026-12-23）。
本报告只记录实际执行过的检查；日志与截图位于 `.tmp/`（Git 忽略），脚本位于 `scripts/`。

## 1. 实际交付

### 1.1 主要入口与最短操作步骤

1. 顶栏默认「定时任务」；点「接口调试」进入独立工作区（`nav-tasks` / `nav-workspace`）。
2. 点「导入 cURL」粘贴命令 →「应用解析」→「刷新预览」核对目标 URL / 最终头 / 变量来源 / 步骤（预览不发网络请求）。
3. 在 Query / Headers / Cookies / Auth / Body / 变量 / 高级选项里逐项编辑；JSON 可切源码 / 树形；每行可启停、复制、删除、批量粘贴、查找替换、提取变量；cURL 原文与表格是同一草稿的两个视图，改 cURL 后须「应用解析」才能发送。
4. 点「发送」→ 结果区看状态 / 耗时 / 大小 / 截断 / 响应原文 / 实际请求配置 / 步骤；发送前自动预览，失败定位到字段并阻止发送。
5. 左栏历史可搜索、置顶、回看、恢复（不发送）、按当时值或当前环境重跑（发送新记录）、另存、转任务、清理；接口库可分组、保存 / 另存 / 改名 / 备注 / 移动 / 复制 / 删除。
6. 「转为任务」预填新建任务表单，固定主请求 / 前置 / 通知 / 判定 / 条件，用户填排期并保存；「同步到已有任务」并排差异，默认仅替换主请求，取消零写入，版本冲突提示重新比较。
7. 任务快捷试跑（顶栏、任务卡、任务表单）也进入统一主请求编辑器与结果区，并写入独立调试历史；旧 `test_runs` 仍可回看且标明「旧记录」。

### 1.2 主要改动

- 新核心：`rust/crates/jitter-core/src/request_draft.rs`（版本化草稿、cURL 双向解析、变量三层展开、按字段编码、JSON 类型保留、Header 合并计划、模板/实际 cURL 导出、旧任务转换、预览校验）。
- 数据层：`db.rs` 加法新增 `request_history`、`saved_requests`、`request_collections`、`request_environments`、`request_variables`；`SCHEMA_VERSION` 仍为 1；启动事务内恢复未完成历史为 `interrupted`；列表只读摘要；清理只清理独立历史。
- API：`api.rs` 新增 `/api/requests/{parse,preview,task-draft/:id}`、`/api/request-history*`、`/api/request-collections*`、`/api/saved-requests*`、`/api/request-environments*`、`/api/request-variables`、`/api/tasks/:id/request-history`；`/api/test/run` 新增 `mode:"draft"`（attemptId 幂等、失败留档、留档失败不重发）；旧载荷保持旧行为。
- 执行链：`executor.rs` 新增带响应体上限的辅助，旧接口仍用 `logBodyLimitBytes`；`testbench.rs` 新增 `run_test_bench_resolved`，draft 使用 `debugBodyLimitBytes`（默认 4 MiB）；主 / 前置 / 通知的 options 各自保留。
- 任务：`parse_task_input` 支持 `request_options` / `precheck_options` / `notify_options`；`PUT /api/tasks/:id` 支持 `expected_updated_at` 乐观锁；结构化固定值保存时 `curl_command` 为空。
- 前端：`web/src/types/workspace.ts`、`api/workspace.ts`、`stores/workspace.ts`、`components/workspace/` 19 个组件、`utils/draftBridge.ts`；`App.vue` 一级入口与工作区常驻；`TaskForm.vue` 保留 options、接收解析后固定值、草稿回填；`TestBenchDialog.vue` 统一主请求编辑器 / 结果区 / 调试历史；中英文案与响应式样式。
- 测试与验收脚本：Rust 新增/扩展 `request_draft` 69、`request_workspace` 12、`testbench_draft` 6，app workspace API 11 项；前端新增 9 个测试文件共 109 项；`scripts/workspace-acceptance.mjs`、`scripts/e2e-workspace-browser.mjs`、`scripts/e2e-workspace-advanced.mjs`、`scripts/verify-upgrade-backup.mjs`、`scripts/test-echo-server.py`。

### 1.3 数据表与兼容处理

- 新表均 `CREATE TABLE IF NOT EXISTS` + 索引：`request_history`（`attempt_id` 唯一，含输入 / 变量快照 / 最终配置 / 步骤 / 摘要 / 正文与截断标记）、`saved_requests`（version 乐观锁）、`request_collections`、`request_environments`、`request_variables`（`(scope, COALESCE(environment_id,''), name)` 唯一表达式索引）。
- `tasks` / `logs` / `test_runs` 原结构与旧接口保留；旧任务内容不改写，旧 `test_runs` 仍按任务保留最近 10 条；新调试历史不写 `logs`，不计入指标 / 上次结果 / 下次执行时间；删除任务仍删其旧 logs/test_runs，但不删独立 `request_history`。
- 备份 / 恢复继续使用单文件 SQLite 整库快照，新表随库一起备份 / 恢复；恢复旧备份后启动自动补建新表；恢复新备份完整还原历史、置顶、正文、接口、环境、变量。
- 回退：直接换回旧二进制（实测旧版 v2.1.51 可读升级后的库并忽略新表；新历史 / 置顶 / 正文在旧版读取后仍保留，再由新版打开仍可读）。回退前请保留数据库副本；不要删新表。

## 2. A01–A14 逐项结果

证据简称：**R** = `cargo +1.100.0 test --workspace --jobs 1`；**F** = `bun run test`；**A** = `scripts/workspace-acceptance.mjs`（最终 release 85/85）；**BM** = `scripts/e2e-workspace-browser.mjs`（最终 release 28/28）；**BA** = `scripts/e2e-workspace-advanced.mjs`（最终 release 30/30）；**U** = `scripts/verify-upgrade-backup.mjs`（22/22）。

| 编号 | 结果 | 证据与说明 |
| --- | --- | --- |
| A01 | 通过 | A：样本解析 → POST；Query 4 行（重复 `tag`、`empty`、中文 `q`）；3 显式头 + 2 Cookie；预览目标 `.../users/42?tag=a&tag=b&empty=&q=%E4%B8%AD%E6%96%87`；解析 / 预览 / 导出阶段回显计数 0；点击发送后回显只 1 次且历史留档 1 条。BM：UI 导入 / 预览 / 发送 / 结果一致；手填等价由 Rust `request_draft` 对照用例（`manual_auth_shortcuts...`、`sample_curl...` 等）覆盖。 |
| A02 | 通过 | R `duplicates_empty_plus_percent_chinese_and_headers_are_preserved`、`edited_query_rows_are_encoded_once_and_raw_is_ignored_when_stale`、`same_name_single_value_headers_are_overridden...`、`empty_existing_header...` 及 40+ 条与旧解析器逐项对照；A 禁用第二个 `tag` 后只发 `tag=a`；重复 / 空头 / 冒号值 / 多 Cookie / `+` `%2B` 等通过解析保持；`headerPlan` 显示 sent / merged / overridden / ignored / implicit。BM 实机禁用行后回显只收到 `tag=a&empty=&q=...`，X-Trace `a:b` 与 Cookie 两项保留。 |
| A03 | 通过 | A / BM：改 `profile.name` 后数字 42 / 布尔 true / 数组保持；禁用行不发送；模板 cURL 保留 `{{userId}}` / `{{token}}`，实际 cURL 为展开值，再导入语义一致；options（timeout / proxy / redirect / insecure / proxy-auth）在 Rust 单元用例与预览 / 执行测试中覆盖（`curl_options_parse...`、`manual_options_validation...`、`actual_and_template_curls_roundtrip...`、`testbench_draft`），不可无损表达的 proxy-auth / timeout >24h 等给出 `CURL_EXPORT_*` 警告。 |
| A04 | 通过 | R `unclosed_quote_returns_best_effort_draft_and_error`、`rejected_flags_and_file_references_do_not_read_files`、多 URL / 文件 `@` / 未知参数 / 头部换行 / JSON 类型等；A：未闭合引号解析错误、Header 换行预览拒绝、校验失败发送只留失败历史且回显计数不变；BA：导入非法 cURL 保留弹窗与错误、主编辑器未应用修改时发送按钮禁用且回显 0。未执行 shell / 未读取本地文件 / 未展开环境变量。 |
| A05 | 通过 | A：2xx / 4xx / 5xx / 超时 / 连接失败 / 前置跳过 / 命中失败 / 校验失败 各自独立记录，字段 `sent` / `status` / `outcome` / `error` / `skipped` / `matched` 正确；同一 attemptId 并发两次只发 1 次（另一请求 409 `ATTEMPT_IN_PROGRESS`），完成后再用同 ID 返回 `duplicate:true` 且不重发；F 的 store 用例覆盖发送中防连点 / 旧响应作废；BM 实际发送后只 1 次。BA：试跑弹窗切「前置请求」分段用同一编辑器配置 `/status/500`，真实执行前置、跳过主请求（回显 `/echo` 一次 + `/status/500` 一次，history outcome=skipped、sent=false）。旧 `logs`、`metrics`、任务 `last_run` / `next_run_at` 在调试前后不变（A，BA 快捷试跑日志 0→0）。 |
| A06 | 通过 | A：置顶仅改元数据、可单独查询、置顶优先排序；按当时变量快照重跑用旧值并新增记录、不修改原历史、默认不发送真实通知；新历史快照只含实际使用的变量；清除/无快照场景明确禁用重跑。BM：历史详情、恢复不发送（回显不变）、按当时值重跑新增一条与一次调用；刷新页面历史仍在；重启进程前后 pinned / tasks / saved / envs 保持（手工重启检查：pinned 1→1，原 5 条历史保留，另插入的 pending 行恢复成第 6 条，回显未增加）；通知真实发送开关在加载历史 / 接口 / 任务后复位为 false（store / 组件单测与弹窗实现）。 |
| A07 | 通过 | A：12 条新历史分页 pageSize=5 稳定（total=12），清理预览 11 条 / 排除置顶 1 条，清理后仅置顶保留，正式 logs 不受影响；U：旧版任务 `test_runs` 升级后与旧备份恢复后均可读、详情存在，旧任务内容 / logs 不变。R `unfinished_history_is_marked_interrupted_on_restart_and_never_resent` + 手工插 pending 行重启：outcome=interrupted、error=「程序异常退出，结果未知；不会自动补发」、回显 0→0。 |
| A08 | 通过 | A：保存模板 version=1、另存副本独立、改名 / 备注后 version=2、旧版本 PUT 返回 409 `VERSION_CONFLICT`、移动未分组、删除分组只移动不删接口、删除接口后历史仍可打开并恢复草稿；BA：UI 改备注 / 改名、复制、删除副本（原接口保留）；F workspace-pure 覆盖冲突 / 移动 / 版本 payload，workspace-components / dialogs 覆盖保存与环境引用。 |
| A09 | 通过 | R 60 项中变量优先级 / snapshot / 嵌套 / 循环 / 20 层 / 缺失 / 类型 / Header 换行 / 按字段编码 / JSON 类型等；A：全局 + 环境 + 请求变量优先级、修改环境后回退、缺失 / 循环 / 换行定位与阻止发送、删除被引用环境默认 409 且 force 后 `environmentId=null`；BA：环境弹窗新建环境、保存变量、预览 77→修改 88、切「仅全局变量」旧预览不复用且缺失变量阻止发送（回显未增加）、选回后发送 88、历史快照含环境变量来源；BM/BA 预览与发送实际值一致。 |
| A10 | 通过 | A：创建任务 `curl_command=null`、固定 URL 已展开、调试不改任务、正式执行用固定认证头 / 正文、过期版本返回 `TASK_VERSION_CONFLICT`、同步只改主请求并保留名称 / 排期 / 状态；BM：转为任务预填，保存后任务卡出现，任务 URL / 固定正文 / 头落库；BA：从任务导入预览与任务固定 URL 一致；同步弹窗默认仅主请求、并排差异、取消零写入（URL / updated_at 不变）、确认后只更新主请求且保留名称 / 排期 / 状态 / 日志 / 展示。 |
| A11 | 通过 | A：调试发送前后正式 `logs`、指标、任务 `last_run`、`next_run_at` 不变；正式立即执行仍写 logs 且使用固定值；BA：快捷试跑 logs 0→0；BM 任务正式执行与历史留档成功。通知演练默认预览；只有 `sendNotify=true` 且 `notifyEnabled` 且命中才真实发送，`testbench_draft` 覆盖通知预览 / 真实发送 / 失败分类，`notifyActuallySend` 不落草稿、打开历史后清零。 |
| A12 | 通过 | U **22/22**：旧 v2.1.51 合成旧库（task / log / test_run / 旧备份）→ 新版打开升级补 5 表、旧内容逐字段不变、旧 logs/test_runs 可读；重复启动幂等；旧备份恢复到新版（自动补表、新数据清空、旧任务 / 试跑保留）；新备份恢复（历史 / 置顶 / 接口 / 环境 / 变量 / 正文完整）；旧版二进制可读取升级库，再换回新版新历史 / 置顶 / 正文仍在。完整 SQLite 备份路径包含新表；无外置正文文件，无需额外备份。 |
| A13 | 通过 | F：i18n-compile 中英 46 文件文案逐条编译、主题令牌 / 深色样式用例；BM：1440 桌面、390 窄屏（`scrollWidth=390` 无横向溢出、发送按钮可达）、深色背景、英文界面、无 console/page error / 5xx；BA：恶意 HTML 响应仅作文本展示（`window.__jitterPwned` 未设置、无注入 script）；启用访问密码后未登录只显示登录门、`/api/tasks` 返回 401，输入正确密码后恢复访问，再关闭密码恢复开放；权限沿用现有 `require_session` / `local_boundary_middleware`，新路由未绕过；历史 / 变量 / Token 在具备权限时可查看、复制、回放（A / BM / BA 使用虚构 Token）。 |
| A14 | 通过 | A：200,000 字节响应（超 100KB 正式日志上限）在调试历史完整保存（`truncated=false`，正文长度 200000）；4,500,000 字节超 4 MiB 时明确 `truncated=true` 且保存长度 4,194,304；历史列表摘要不含 body/steps 字段；12 条历史分页；清理仅影响匹配范围与置顶。R 应用层测试用 SQLite 触发器模拟占位 / 收尾留档失败，断言已发请求不自动重发、响应仍保留 `result` 与 `history_saved:false/history_error`；`unfinished_history...` 与手工 pending 行重启验证中断恢复。4 MiB 正文为内存 / 单行 TEXT 存储，未实现分块流式外置存储（见限制）。 |

## 3. 实际执行命令与结果

```powershell
# 前端（最终）
cd web
bun run typecheck          # exit 0
bun run test               # 49 files / 404 tests passed, exit 0
bun run build              # success；仅既有大 chunk 警告

# Rust（最终）
cd rust
cargo +1.100.0 test --workspace --jobs 1   # 786 passed / 0 failed, exit 0
cargo +1.100.0 build --release -p jitter-app --jobs 1  # success

# 隔离验收（最终 release，临时库 .tmp/ci-workspace-e2e/app.db，端口 18092，实例 ci-workspace-e2e）
node scripts/workspace-acceptance.mjs --base=http://127.0.0.1:18092 --echo=http://127.0.0.1:18081   # 85/85
node scripts/e2e-workspace-browser.mjs --base=http://127.0.0.1:18092 --echo=http://127.0.0.1:18081  # 28/28
node scripts/e2e-workspace-advanced.mjs --base=http://127.0.0.1:18092 --echo=http://127.0.0.1:18081 # 30/30

# 旧库升级 / 新旧备份 / 回退（实例 ci-upgrade-e2e，端口 18093）
node scripts/verify-upgrade-backup.mjs     # 22/22
```

环境说明：本机 `stable` 工具链缺少 `cargo` 组件，实际使用 `cargo +1.100.0`。浏览器使用本机 Brave 可执行文件 + `.tmp/browser-tools` 中安装的 `playwright-core`（headless，真实 Chromium 内核交互）；未使用/未操作生产实例。最终二进制：`rust/target/release/jitter.exe`。

## 4. 已知限制与方案差异

1. **任务表单与测试台的前置 / 通知编辑**：工作区与 `TestBenchDialog`（主请求 / 前置 / 通知三个分段）都已共用统一 `RequestEditor`；`TestBenchDialog` 中新建前置 / 通知 URL 需用 cURL 视图（嵌入时没有工作区顶部的 URL / 方法栏），已有任务可无损导入。`TaskForm` 内联的前置 / 通知仍是旧 cURL 文本输入（通过草稿桥接进入后端解析 / 执行），完整参数表编辑可把任务导入接口调试工作区完成，再同步回任务。这是相对阶段 7「三处共用编辑器」的已知 UI 差距。
2. **调试正文存储**：`debugBodyLimitBytes` 默认 4 MiB，超限截断并明确标 `truncated` / 截断标记；未实现流式 / 外置分片，仍在 SQLite 单库内（避免新增库外文件与备份复杂度）。正式 `logBodyLimitBytes` 默认 100 KB，互不影响。
3. **P1/P2 未做**（文档明确后续）：多请求标签页、multipart 与文件上传、请求 / 响应差异对比、Postman 导入导出、从响应提取变量、串联请求、批量接口测试；未放空按钮。
4. **旧记录**：旧 `test_runs` 只有 summary/steps，无新草稿 / 变量 / options；界面标「旧记录」，只读回看，不补全、不自动重放。旧任务结构化配置转草稿时不伪造原始 cURL；限制在 `warnings` 明示。
5. **协议微调**：`GET /api/request-variables` 之外 `PUT`（另有 `POST` 兼容前端）；历史摘要的 `sent/matched/skipped/truncated` 为 JSON 布尔；历史详情 `resolved` 另带 `warnings/errors/variables`；清理预览 `scope.keepDays` 回显生效默认值；`debugBodyLimitBytes` 未加入 `/api/config` 响应（前端不读取）；删除分组只把接口置未分组、不递增接口版本。均不改变用户行为与旧接口兼容。
6. **导出可表达性**：模板 / 实际 cURL 为 Bash 单引号形式；对极少数无法无损表达的组合（非 Basic 代理凭据、超 24h 超时、空名表单行等）只给 `CURL_EXPORT_*` 警告或省略，不阻断预览；已测试业务样本与常规选项再导入一致。Header 顺序在认证快捷项与显式行之间与旧解析器可能有集合等价的顺序差异。
7. **验证范围**：Linux / macOS 运行时、Docker、真实远程接口未测（本机 Windows）；仅本机 127.0.0.1 回显。旧版回退实测的是改动前已存在的 v2.1.51 release 二进制（仓库版本号为 2.1.55，但旧构建产物实际 2.1.51），其表结构同为旧版；未额外获取 v2.1.55 旧二进制。自动化 `/api/config` 未展示 debug 限额。

## 5. 回退方法与测试实例清理

- 回退：停止新实例 → 保留一份完整 `app.db` 及 `backups/` → 换回旧二进制；新增 5 表对旧版不可见，旧版可读写 `tasks/logs/test_runs/settings`（U 已实测旧版回退读取）。不要删除新表；回退后如再次升级，新历史 / 置顶 / 正文仍在。恢复备份前系统自动创建安全快照。
- 测试实例：`ci-workspace-e2e`（端口 18092）与 `ci-upgrade-e2e`（端口 18093）均为独立 `JITTER_INSTANCE` + 独立配置目录 / 互斥体 / 临时 `dbPath`；回显服务只监听 `127.0.0.1:18081`。全部由本轮脚本启动并按 PID 停止；用户生产实例（3000）全程未重启、未升级、未改数据。临时目录 `.tmp/ci-workspace-e2e`、`.tmp/ci-upgrade-e2e` 保留日志与截图证据（Git 忽略），未合入生产 `data/`。

## 6. 独立审查与修复（2026-12-23）

发布前按 `/ponytail-review` 做了三路独立审查（后端 API/DB、前端数据流、草稿解析核心）并用探针 / 临时用例复现；共确认 23 个真实问题，全部修复并补回归，最终重新跑通全量测试、浏览器验收、后端验收与升级恢复：

- **后端（8）**：任务草稿与正式执行 options 取源不一致；清理 / 删除会删掉在途 pending 历史；任务更新响应返回调度写回前的旧 `updated_at`；interrupted attempt 重试被当已完成 duplicate 返回空结果；删除分组移动接口不递增 version；保存接口不校验草稿 environmentId；历史分页 page 溢出；任务 `updated_at` 同毫秒不递增。修复：统一从落库 options 还原；cleanup / delete 排除或拒绝 pending（409 `ATTEMPT_IN_PROGRESS`）；PUT/创建后回读调度器写回结果；interrupted / 结果缺失返回 409 `ATTEMPT_INTERRUPTED`；删分组 version+1；保存事务内校验环境引用（400 `ENVIRONMENT_NOT_FOUND`）；page 限 1..=1,000,000（400 `INVALID_QUERY`）并饱和计算 offset；任务时间戳严格递增。补 core 3 项、API 3 项并更新受影响断言。
- **核心解析（8）**：Windows CMD `^"` / 单行脱字符被 Bash 词法器误剥；number 变量写非法 JSON 仍 ok；变量 fan-out 无输出预算；JSON 模板在非 JSON / 禁用 Content-Type 下再导入丢类型；URL authority 变量端口 / IPv6 被编码坏；`--data-urlencode '=a=b'` 再导入改变正文；旧任务 cURL 分支忽略 `request_options`；`draftBridge` 丢弃 parse errors / 旧任务双花括号未转义（在桥接层修复）。修复：独立 CMD 词法 + MSVC argv 规则；数字规范化并把占位符后的非法 JSON 升级为 error；4 MiB 总展开预算 + `VARIABLE_TOO_LARGE`；JSON 形模板独立识别；authority 保留 `:` `[]`；前导 `=` 模板修正；`legacy_http_draft` 用落库 options 覆盖 cURL 选项。`request_draft` 60→69 项。
- **前端（7）**：发送锁在预览之后（连点双发 / 预览期间切草稿仍发旧请求）；同步任务清空未勾选组 options；历史详情乱序回填；历史另存后仍沿用 snapshot/taskId；TestBench 发送与历史回看共用可变草稿且旧结果覆盖；行内按钮 Enter/Space 冒泡触发打开；TaskForm/桥接的隐藏 options 与 cURL 编辑不同步。修复：发送在任何 await 前锁定并复核快照 / 代际；三组 options 原样保留；详情代际门控与动作断言；另存后退出回放上下文；TestBench 冻结发送快照、历史按钮 running 禁用、parse errors / 中断任务失败关闭；行键盘 target 判断 + keydown.stop；TaskForm 仅在 cURL 未改时保留旧 options、改了即丢弃并从 cURL 重新解析。前端 378→404 项（49 文件）。
- 修复后复验：`bun run typecheck` 0；前端 **49 / 404**；Rust **786**；release 后端验收 **85/85**（更新 A10：`next_run_at` 由调度器按同一排期重新 arm，改为断言排期输入/启停不变）；浏览器 **28/28 + 30/30**；升级/备份/回退 **22/22**。审查临时探针 / `.tmp/review-*` 仅作证据，未进入交付测试。

## 7. 发布结果（2026-12-23）

- 提交：`aa32fe4`（`feat: add API debug workspace and request management`，含 v3.0.0 版本号、文档、测试与审查修复）；annotated tag `v3.0.0`。
- 主分支 CI #51291715349 全绿；Release 流水线 #51291900319 全绿（macOS runner 首次排队超时后重试成功）。
- Release：<https://github.com/wenzo001/jitter/releases/tag/v3.0.0>，非 draft、非 prerelease；5 平台 ZIP + 5 个 `.sha256` 共 10 个资产全部下载核对：sidecar SHA-256 与 ZIP 一致，ZIP 仅含单个可执行文件（Windows `jitter.exe`，其余 `jitter`）。
- 发布包：Windows x64 4,533,504 B（`d1018fc0…`）、macOS arm64 3,974,927 B（`d1ae3837…`）、macOS x64 4,061,836 B（`ee333cde…`）、Linux x64 4,245,408 B（`f95c6b9d…`）、Linux arm64 4,214,719 B（`aabeb425…`）。
- 本地测试实例都已停止；发布后未改动用户生产实例（若用户要升级，按应用内更新 / 下载新包覆盖到原目录即可；旧数据与旧备份兼容）。
