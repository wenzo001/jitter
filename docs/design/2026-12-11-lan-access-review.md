# 复查报告：访问密码 / 内网部署改动（2026-12-11）

复查对象：本次「Linux 服务器常驻 + 自定义端口 + 访问密码」的全部改动
（设计见 `docs/design/2026-12-11-lan-access-and-password-gate.md`）。

结论：**老数据与老备份可以继续用，既有功能没有回归**；复查中发现 9 个问题，
其中 1 个是会导致「锁死或鉴权失效」的真 bug、2 个是泄露面、1 个是安全绕过口子，
**全部已修并补了回归测试**。剩余风险在第五节逐条列出，都是设计上有意接受或环境限制。

---

## 一、兼容性验证

### 1.1 用你真实的旧数据库验证（不是构造的测试库）

`data/app.db`（2026-11-24，改动前生成）复制一份到临时目录，用新二进制打开：

| 检查 | 结果 |
| --- | --- |
| 启动 | 正常，`/api/health` ok |
| 旧任务 | 3 条，可读（`GET /api/tasks` → `tasks` 长度 3，与库表行数一致） |
| 旧执行记录 / 看板 / 模板 | 表结构未动，页面读得到 |
| 新增的两张表 | 自动补齐（`CREATE TABLE IF NOT EXISTS`），无需手动迁移 |
| 默认访问方式 | `mode=disabled`，打开即用，与升级前一致 |

### 1.2 旧备份的往返

在同一个真实旧库上：先做备份 → 开启密码 → 恢复那份「没有密码」的备份：

| 步骤 | 结果 |
| --- | --- |
| `POST /api/backup` | 200，生成 `jitter-20261211-211704.db` |
| `POST /api/auth/enable` | 200，之后无 Cookie 请求返回 401 |
| `POST /api/backup/restore` | 200，附带安全快照 |
| 恢复后模式 | **`disabled`（立刻生效，无需重启）** |
| 恢复后数据 | 任务 3 条，正常 |
| 恢复后访问 | 无 Cookie 直接 200（不会把人锁在登录页） |

这一条正是下面 F1 修复的验证。

### 1.3 反向兼容（新库给旧版程序打开）

没有 bump `SCHEMA_VERSION`：`SCHEMA` 里全是 `IF NOT EXISTS`，旧版程序打开新库会
忽略多出来的两张表、照常启动。这是仓库既有的「可回退」约定，本次刻意维持。

> 未实跑：本机没有旧版本二进制，这一条是靠 schema 构造保证的，不是跑出来的结论。

### 1.4 既有功能回归

`cargo test --workspace` 全绿，共 **19 个测试二进制 / 647 个测试**，其中：

- `jitter-app` 151（原 143 + 新增 8：HTTP 级鉴权、限速、改密、关闭、恢复刷新缓存、隐藏鉴权表）
- `jitter-core` 70（单元）+ 12（新增的 `tests/auth.rs` 数据库级）
- 其余执行器 / 调度 / 备份 / 内容迁移 / 代理隔离等原样通过

---

## 二、修掉的问题

### F1（严重）恢复备份后，密码模式缓存不刷新

- **现象**：`authMode` 有进程内缓存（中间件每个请求都读它）。恢复备份会把整个库换掉，
  但没人让缓存失效。
- **两个方向都是真实事故**：
  - 旧模式 `enabled`、新库没有密码 → 中间件继续要求会话，而新库既没有密码也没有会话：
    **所有人（包括管理员）被挡在登录页且永远登不进去**，只能重启进程；
  - 旧模式 `disabled`、新库有密码 → 中间件继续放行：**鉴权彻底失效，直到有人重启才发现**。
- **修复**：`restart_service_after_restore()`（恢复成功与回滚都会经过它）里
  `invalidate_mode_cache()` + 在阻塞池里预热一次新库的模式。
- **回归测试**：`restoring_a_backup_refreshes_the_access_password_mode_cache`
  （备份 → 开密码 → 恢复 → 断言回到 `disabled` 且库里确实没有哈希）。
  另有实跑验证（1.2 节）。

### F2（性能/架构）鉴权路径上的 SQLite 是同步调用

- **现象**：我在 handler 与中间件里直接调 `jitter_core::auth::*`，它们内部是同步 SQLite。
  本项目只开 **2 个 tokio worker**，且仓库约定所有库操作走 `db::blocking`
  （`spawn_blocking` + 全局串行门）。密码校验（Argon2 约 30–80ms 纯 CPU）在 worker 上跑
  尤其糟：能直接拖慢所有请求。
- **修复**：`jitter-app/src/auth.rs` 里所有库访问收口成一组 `async fn` 包装
  （`check_session` / `verify_password` / `set_password` / `start_session` / `list_sessions` …），
  全部 `db::blocking`；中间件的模式判断改成**纯内存**（启动时预热，改配置时失效）。
- **实测**（200 次串行请求，debug 构建）：

  | 场景 | 平均延迟 |
  | --- | --- |
  | `disabled` · `/api/tasks` | 1.11 ms |
  | `enabled` + 有效 Cookie · `/api/tasks` | 1.06 ms |
  | `enabled` 无 Cookie（401） | 0.54 ms |

  开启密码没有带来可测量的开销。

### F3（泄露）登录失败时把内部错误原样返回

- **现象**：`login` 是**未登录也能访问**的接口，原来 `Err(e) => server_error(&e.0)` 会把
  `DbError` 的原文（可能含数据库绝对路径）返回给任何访问者。
- **修复**：内部错误只进 `tracing::error!`，响应统一成
  `{"error":"服务内部错误，请稍后重试","code":"auth_failed"}`。

### F4（泄露）未登录能读到「密码什么时候改的」

- **现象**：`GET /api/auth/status` 是公开接口，原来无条件返回 `passwordUpdatedAt`。
- **修复**：未通过鉴权时该字段为 `null`；只有已登录（或未开启密码）才返回。
  公开面收敛为 `mode` / `authenticated` / `bindSessionToIp` / `session(null)`。

### F5（泄露，且与需求冲突）数据库浏览器能读密码哈希

- **现象**：「设置 → 数据库」可以直接浏览任意表，包括新加的 `auth_credential.hash`
  与 `auth_sessions.token_hash`。虽然它们不可逆，但需求明确是「数据库里扫不出来」，
  应用自己的界面把它显示出来就自相矛盾了。
- **修复**：`auth_credential` / `auth_sessions` 从表列表里隐藏，`/api/database/rows`
  对这两张表返回 404（大小写与空白都不放过）。会话在「访问密码」页里有脱敏列表
  （只给哈希前 8 位 + IP + 时间），需要踢人时够用。

### F6（安全）已登录的会话可以不经旧密码直接换密码

- **现象**：`POST /api/auth/enable` 既当「开启」又当「改密码」用。已登录时它会直接覆盖
  密码且**不校验旧密码**——一个被盗用的会话就能改掉密码、把真正的使用者锁在外面。
- **修复**：已开启时 `enable` 返回 `409 auth_already_enabled`，并提示「修改请用『修改密码』
  （需要当前密码）」。设置页本来就只在未开启时用它，行为不变。
- **回归测试**：`enabling_again_is_refused_so_a_stolen_session_cannot_replace_the_password`。

### F7（正确性）密码长度按字节算，中文密码被误放行

- **现象**：`password.len()` 是字节数。3 个汉字（9 字节）会被当成「至少 8 位」放行。
- **修复**：下限按 `chars().count()`，上限仍按字节（128 字节是 Argon2 输入的边界）。
- **验证**：7 个汉字（21 字节）现在返回 400；9 个汉字通过。

### F8（内存）登录限速表没有上限

- **现象**：`HashMap<Ip, Attempt>` 只在登录成功或锁过期时清理；长期运行时，
  来自很多不同来源 IP 的失败会缓慢累积。
- **修复**：超过 4096 条时回收「1 小时内没再失败」的条目，仍超限就整体清空
  （限速是尽力而为，不是账本，清空只会让极少数人少锁一次）。

### F9（噪音）SSE 在未登录/会话失效后对 401 无限重连

- **现象**：`EventSource` 自带重连；鉴权开启后每个重连都是一次 401。原来桥在页面加载时
  就启动，等于登录前先白打一轮 401；会话中途失效后也会一直打。
- **修复**：`main.ts` 改为「认证状态第一次问出来之后」再启动桥；登录门打开时
  `runtimeBridge?.stop()`。登录成功后重新建立。
- **顺带**：会话中途失效时（`watch(auth.gateOpen)`）把三个轮询与健康检查一起暂停，
  界面不再对着 401 空转。

---

## 三、复查过、确认没问题的点

| 检查项 | 结论 |
| --- | --- |
| 中间件覆盖范围 | `build_router` 里 auth 层挂在 `merge(runtime_router)` 与 `merge(auth_router)` 之后，运行时路由与认证路由都在覆盖内；顺序是「Host/Origin → 鉴权 → 路由」 |
| 白名单 | 只有 `/`、`/index.html`、`/assets/*`、`/api/health`、`/api/auth/status`、`/api/auth/login`；登录页自身能加载，其它 `/api/**` 全部要会话 |
| CSRF | 既有 Origin 校验 + Cookie `SameSite=Strict`；JSON 接口对跨站表单（`application/x-www-form-urlencoded`）直接 415 |
| 会话存储 | 库里只有 `SHA-256(token)`；明文 token 只存在于 HttpOnly Cookie。实跑时在 `.db` + `-wal` 里搜过：无明文密码、无明文 token |
| 密码存储 | 库里只有 `$argon2id$v=19$m=19456,t=2,p=1$…`；每次随机盐；比较是常数时间 |
| 限速绕过 | 锁定期间连正确密码也返回 429（有测试）；失败原因统一「密码不正确」 |
| 会话过期 / IP 不符 | 分别返回 `session_expired` / `session_ip_mismatch`，界面回登录页，不锁 IP |
| 改密副作用 | 保留当前会话、踢掉其它设备（有测试） |
| 关闭密码 | 要求当前密码 + 界面二次确认；关闭后清空全部会话与密码行 |
| 备份/恢复 | 恢复后模式缓存刷新（F1）；恢复期间写请求被恢复门挡住（既有测试） |
| 前端 401 处理 | 只有 `auth_required` / `session_expired` / `session_ip_mismatch` 触发回登录页；「当前密码不正确」这类 401 不会把已登录的人踢出去 |
| 日志 | 只记来源 IP 与成功/失败，不记密码、不记 token |
| 端口参数 | `--port` 会同时关掉端口自增；非法值启动即失败并打印用法 |
| Host 校验 | 端口必须精确匹配；`0.0.0.0` 时放行具体 IP 或合法 DNS 名；配了 `allowedHosts` 就只认名单 |

---

## 四、复查中额外确认的行为（不是 bug，但值得记住）

1. **开放状态下任何人都能设密码**（然后把你锁在外面，直到服务器上 `auth reset`）。
   这是「默认开放」的必然代价：同一个人本来就能删任务、改任务。设置页在开启前有说明，
   文档里也写了恢复命令。
2. **共享出口 IP 会被一起锁**：限速按来源 IP 计。如果全公司走同一个 NAT 出口，
   有人连错 5 次会让这个出口短暂无法登录（1 分钟起）。内网场景接受；不能接受就调低
   灵敏度或改成「按 IP + 全局滑动窗口」（未做）。
3. **`auth reset` 后运行中的进程仍会按旧模式判断**，需要重启服务。CLI 输出已经明确提示。
4. **恢复带密码的备份**：会话也跟着恢复，当前浏览器 Cookie 不在其中 → 需要重新登录
   （用那份备份里的旧密码）。这是「整库恢复」的正常语义。

---

## 五、剩余风险（未修，附理由）

| 风险 | 影响 | 为什么没修 |
| --- | --- | --- |
| 内网 HTTP 明文传密码 | 同网段可抓包 | 需要 TLS。建议反代终止 TLS（`deploy/README.md` 有配置），或按网段限制来源 |
| 单密码共享 | 无法追责到人 | 需求如此；表结构已为将来加 `user_id` 留好位置 |
| Argon2 的 CPU/内存成本可被利用 | 大量来源 IP 各试 5 次可消耗 CPU | 按 IP 锁定已限流；要彻底解决需要全局配额（会误伤内网同事） |
| `trustProxy` 误用 | 伪造 `X-Forwarded-For` 绕过 IP 绑定 | 只有「只有反代能连本端口」时才该开，文档已写明 |
| Linux 真机未验证 | systemd / 脚本 / Docker 可能有环境问题 | 本机是 Windows（仓库既有约束）；脚本按标准写法，首次部署建议对照 `deploy/README.md` 手工核对 |
| `cargo clippy` 失败 | 无法作为门禁 | 既有代码 `tray.rs:254` 的 `255.0 - 255.0` 触发新版 clippy 的 `eq_op`（拒绝级），与本次改动无关，未擅自修改 |

---

## 六、本次复查的改动清单

```
改  rust/crates/jitter-app/src/auth.rs     全部库访问走 db::blocking；enable 已开启时 409；
                                           登录失败不回显内部错误；限速表回收；status 少泄露
改  rust/crates/jitter-app/src/api.rs      恢复后失效并预热模式缓存；数据库浏览器隐藏鉴权表；
                                           health 鉴权判断改 async
改  rust/crates/jitter-app/src/main.rs     启动预热模式缓存；每日清理走阻塞池；auth reset 提示需重启
改  rust/crates/jitter-core/src/auth.rs    密码下限按字符数
改  web/src/main.ts                        SSE 等认证状态出来后再启动；登录门打开时断开
改  web/src/App.vue                        会话失效时暂停轮询
新增测试                                   2 个（恢复刷新缓存 / 拒绝二次 enable）+ 1 个（老库原地迁移）
                                           + 1 个（隐藏鉴权表）
```

验证：`cargo test --workspace` 647 项全绿；`cargo check --workspace --all-targets` 0 warning；
`bun run typecheck` + `bun run build` 通过；实跑覆盖「默认开放 → 开密码 → 401 → 登录 → 改密 →
旧密码失效 → 恢复旧备份 → 回到开放」全链路。
