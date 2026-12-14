# 设计：Linux 服务器常驻 + 自定义端口 + 首次访问设密码（30 天免输）

- 状态：待评审
- 日期：2026-12-11
- 目标读者：Jitter 维护者（含 AI agent）
- 结论：可行。核心工作量在「访问密码」，其余（Linux 运行、改端口）**现有代码已具备 80%**，
  但有 3 个「直接照现在的样子上服务器会踩」的坑必须先修（第 2 节）。

---

## 1. 需求 → 设计映射

| 你的需求 | 现状 | 要做的事 |
| --- | --- | --- |
| 打包的程序在 Linux 服务器上跑 | 已有 Linux x64/arm64 构建产物与三阶段 Dockerfile；`HOST=0.0.0.0` 已在 Dockerfile 里 | 补 systemd 部署件 + 冒烟验证（本机从未在 Linux 实跑过） |
| 内网直接访问 | 已有浏览器边界中间件（Host/Origin 校验），但**只放行纯 IP，不放行内网域名** | 修 Host 校验（2.1） |
| 启动时自定义端口 | `PORT` 环境变量、`jitter.config.json` 的 `port` 都支持 | 加 `--port` 命令行参数；服务器档关掉端口自增（2.2） |
| 想用密码保护时，有人能设密码 / 改密码 | 无 | 设置页新增「访问密码」一节（第 3 节）；**首访不弹任何东西** |
| 密码存数据库、加密、扫不出来 | 无 | 存 **Argon2id 哈希**（不可逆），不是可解密的「加密」 |
| 忘了只能重置数据库 | 无 | 提供 `jitter auth reset` 子命令（只清密码，不毁任务）+ 保留删库路径 |
| 30 天有效、同浏览器同 IP 免输 | 无 | 会话表 + 30 天滑动 Cookie + IP 绑定 |
| 不设密码则「跟现在一模一样」 | 当前即开放 | 默认 `disabled`，行为与现在逐字节一致 |

---

## 2. 上线前必须先修的三个坑

### 2.1 Host 校验会拦掉内网域名（阻断级）

`api.rs:3385 host_is_allowed` 在绑定 `0.0.0.0` 时的分支是：

```rust
if matches!(bound.as_str(), "0.0.0.0" | "::") {
    return host.parse::<std::net::IpAddr>()
        .is_ok_and(|ip| !ip.is_unspecified());   // ← 域名解析失败，直接 403
}
```

后果：`http://10.1.2.3:8080` 能开，`http://jitter.corp.local:8080` 一律
`403 Host 与本机监听地址不匹配`。公司内网用域名（或 hosts 别名）是常态。

**改法**：绑定通配地址时，除「非未指定的 IP」外，再接受「合法主机名」，并加一个
显式白名单优先判定：

- 新增配置 `allowedHosts: string[]`（默认空）：非空时**只**放行名单内主机名 + 回环地址。
- 名单为空且绑定 `0.0.0.0`/`::` 时：放行任意 IP + 任意符合 DNS 标签规则的主机名。
- 端口必须仍然精确匹配（保持现状），防 DNS rebinding 的强度不降。

同时补测试：现有 `browser_boundary_middleware_enforces_host_and_origin_on_the_wire`
（`api.rs:5309`）里加域名 Host 的正/负用例。

### 2.2 `autoIncrementPort` 默认开着，服务器上端口会「自己跑」

`main.rs:604-617`：端口被占且 `auto_increment_port=true` 时，最多顺延 100 个端口继续启动。
服务器上这意味着：**没人会发现端口错了**，运维按 8080 配的防火墙、反代、监控全部对不上。

**改法**：服务器档显式 `autoIncrementPort: false`，让端口冲突**启动即失败**（当前已有
`无法监听 {host}:{port}` 的报错路径）。文档里写清楚：桌面版保持 true，服务器档必须 false。

### 2.3 内网 ≠ 可信：这些接口现在是裸奔的

`build_router`（`api.rs:3488`）所有路由都没有鉴权。绑定 `0.0.0.0` 后，同网段任何人可以：

| 路由 | 后果 |
| --- | --- |
| `POST /api/quit` | 直接关掉服务 |
| `POST /api/backup/restore` | 用别人的库覆盖你的库 |
| `GET /api/database/rows` | 浏览库表内容 |
| `GET /api/system/logs/:name` | 读运行日志（含请求 URL/头） |
| `PUT/DELETE /api/tasks/:id` | 改/删任务，任务里存着 curl 里的 token |

第 3 节的中间件一把解决。**注意**：`runtime_router()`（`runtime.rs:644`）是在
`build_router` 里 `.merge()` 进来的，鉴权层加在 `.merge()` 之后即可覆盖它，不要漏。

---

## 3. 访问密码设计

### 3.1 两态模型（已按「首访不打扰」定稿）

**不做首访向导。** 程序打开就和今天完全一样，谁也不知道有密码这回事；
想开启的人自己进「设置 → 访问密码」设一个。用 `settings` 表一个键 `authMode` 表达状态：

| authMode | 含义 | 中间件行为 | 界面 |
| --- | --- | --- | --- |
| `disabled`（默认，缺省即此值） | 没开密码 | 全部放行 | 与今天一致，设置页里可随时开启 |
| `enabled` | 已设密码 | 未登录一律 401 | 登录页；设置页里可改密码 / 关闭密码 |

一致性约束：`enabled` 时 `auth_credential` 表必须有且只有一行，否则视为数据损坏，
回落成 `disabled` 并写运行日志（不给「删掉哈希行就绕过」的静默后门）。
老库升级上来没有这个键 → 读不到就是 `disabled`，零行为变化。

> 上一版设计里的 `unset` 态和一次性向导已废弃：它会在所有已安装的桌面版上弹窗，
> 与「不打扰」冲突。密码从「首访仪式」降级为「设置项」，实现也更简单
> （少一个公开的 `setup` 接口和一套向导 UI）。

### 3.2 数据表

加进 `db.rs` 的 `SCHEMA` 常量（`db.rs:45`）：

```sql
-- 访问密码：单行表（CHECK id=1）。只存 Argon2id 的 PHC 串，不可逆。
CREATE TABLE IF NOT EXISTS auth_credential (
  id         INTEGER PRIMARY KEY CHECK (id = 1),
  hash       TEXT    NOT NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);

-- 登录会话：只存 token 的 SHA-256。库被拷走也换不回可用 Cookie。
CREATE TABLE IF NOT EXISTS auth_sessions (
  token_hash   TEXT PRIMARY KEY,
  created_at   INTEGER NOT NULL,
  last_seen_at INTEGER NOT NULL,
  expires_at   INTEGER NOT NULL,
  ip           TEXT,
  user_agent   TEXT
);
CREATE INDEX IF NOT EXISTS idx_auth_sessions_expires ON auth_sessions(expires_at);
```

**不要 bump `SCHEMA_VERSION`（`db.rs:18`，当前 = 1）。** 理由：`SCHEMA` 每次打开库都会
`execute_batch`（全是 `IF NOT EXISTS`），新表对旧库是纯加法；一 bump 版本号，
旧版程序打开新库会直接拒绝启动（`db.rs:1094`），破坏这个项目现有的「可回退」约定。

DB 里的样子（「扫不出来」的实现）：

```
auth_credential.hash = $argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHQ$aBcD...   ← 不可逆
auth_sessions.token_hash = 9f2c...（sha256 hex）                            ← 换不回 token
```

### 3.3 密码哈希

- 算法：**Argon2id**，参数 `m=19456 KiB, t=2, p=1`（OWASP 2024 推荐档），输出 PHC 字符串。
- 依赖二选一：
  - **推荐**：`argon2 = "0.5"`（纯 Rust，不引 C，带 `password-hash`、`base64ct`、`blake2`）。
  - 零新依赖备选：`ring::pbkdf2`（PBKDF2-HMAC-SHA256，600k 迭代）。`ring` 已是 rustls 的
    生产依赖（`Cargo.lock` 里 rustls → ring），加一条直接依赖不增加编译负担。
    但 Argon2id 抗 GPU 更好，**没有特殊理由就走推荐路线**。
- 哈希格式带算法前缀，将来换算法可以「验证时识别、登录成功后重算并覆盖」。
- 密码本身：**永不写日志、永不回显、永不进审计文案**；长度 8–128 字节（按字节算，Argon2 有输入上限），
  拒绝全空白；不做复杂度硬性要求，但拒绝常见弱口令小表（约 20 条，`12345678`/`password` 之类）。
- 校验用 `password_hash::PasswordVerifier`（内部常数时间比较），不要自己 `==` 比字符串。

### 3.4 会话与 Cookie

| 项 | 值 |
| --- | --- |
| token | `ring::rand::SystemRandom` 取 32 字节 → base64url（43 字符） |
| 库内存储 | `sha256(token)` 的 hex，**明文 token 只在 Cookie 里** |
| Cookie 名 | `jitter_session` |
| 属性 | `HttpOnly; SameSite=Strict; Path=/; Max-Age=2592000`（30 天） |
| `Secure` | 默认不加（内网 HTTP）；配置 `cookieSecure: true` 或反代 TLS 时加 |
| 有效期 | **滑动 30 天**：每次通过鉴权的请求，若 `now - last_seen_at > 24h` 才续期（DB 写 + 重发 Cookie），避免每个请求都写库 |
| IP 绑定 | 建会话时记录 `ConnectInfo` 的真实对端 IP；之后每次请求比对，不一致 → 401 `session_ip_mismatch`（回登录页，不锁 IP） |
| 上限 | 每 IP 最多保留 20 个会话；到期/超限的旧会话按 `expires_at` 清理（启动时清一次 + 每天清一次） |

> 关于「同一个浏览器同一个 IP 就不用再输」：Cookie 绑定浏览器，IP 绑定来源机器，
> 两者同时满足才免输。**代价**：目标机器换 IP（DHCP 续租换了段、换 WiFi、走了不同出口 NAT）
> 会被要求重输一次密码。公司内网工位 IP 基本固定，可接受；配置里留
> `bindSessionToIp: true|false`（默认 true），出问题能一键关掉。

### 3.5 中间件

新增 `rust/crates/jitter-app/src/auth.rs`，一个 `from_fn` 中间件，挂在
`build_router` 的 `.merge(runtime_router())` **之后**、`local_boundary_middleware` 之前：

```rust
// 顺序：local_boundary（最外层，最便宜）→ auth → 路由
.layer(middleware::from_fn(auth::require_session))
.layer(middleware::from_fn(local_boundary_middleware))
```

放行白名单（其余 `/api/**` 一律要求有效会话）：

| 路径 | 理由 |
| --- | --- |
| `GET /`、`/assets/*` | 登录页本身也要能加载；里面只有 JS/CSS，不含数据 |
| `GET /api/health` | 监控/探活要用；**未登录时只回 `{ok, version, now, uptimeMs, dbOk}`**，`dbPath`/`logDir`/`lastError` 移到登录后 |
| `/api/auth/status`、`/api/auth/setup`、`/api/auth/skip`、`/api/auth/login` | 认证入口 |
| `/api/runtime/*`（仅回环对端） | 第二实例交接（`handoff_to_existing_instance`）跑在本机回环上，Cookie 不在；这些接口只做「唤起页面」这类无数据动作 |

401 响应体（前端据此进登录页，不弹错误 toast）：

```json
{ "error": "需要登录", "code": "auth_required", "hint": "请在本页输入访问密码" }
```

中间件里**不做**密码校验（那是 `POST /api/auth/login` 的活），只做「Cookie → token →
sha256 → 查会话 → 过期/IP 校验 → 续期」，命中走 `next.run`。

> 注意：`ConnectInfo` 需要 `main.rs:636` 改成
> `axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())`。
> 中间件签名用 `Option<ConnectInfo<SocketAddr>>`，这样现有测试里裸
> `axum::serve(listener, router)` 不会因为缺 ConnectInfo 直接 500，只在拿不到 IP 时
> 退化成「不做 IP 绑定并记一条 warn」。

### 3.6 接口契约

| 方法 | 路径 | 鉴权 | 说明 |
| --- | --- | --- | --- |
| GET | `/api/auth/status` | 公开 | `{ mode, authenticated, bindSessionToIp, session: { expiresAt, ip } \| null, passwordUpdatedAt }`（**不含 hash**） |
| POST | `/api/auth/enable` | `disabled` 时放行（那时本来就谁都能用），`enabled` 时要求登录 | `{ password }` → 开启密码保护 + 直接登录（返 Set-Cookie）；`enabled` 时再用它 = 直接改密码（不校验旧密码，因为已登录） |
| POST | `/api/auth/login` | 公开 | `{ password }` → Set-Cookie；失败 401 `bad_password`（带 `remainingAttempts`）；被限速 429 `too_many_attempts`（带 `retryAfterMs`） |
| POST | `/api/auth/logout` | 需登录 | 删当前会话 + 清 Cookie |
| GET | `/api/auth/sessions` | 需登录 | 列出在线会话（ip / lastSeen / 是否当前），公司里排查「谁还连着」用（P1） |
| DELETE | `/api/auth/sessions/:id` | 需登录 | 踢掉某个会话（P1） |
| POST | `/api/auth/password` | 需登录 | `{ currentPassword, newPassword }`；改完**保留当前会话、踢掉其它会话** |
| POST | `/api/auth/disable` | 需登录 | `{ currentPassword }` → 回 `disabled`（恢复开放访问），界面二次确认 |

`enable`/`password` 的**并发安全**：必须在事务里
`INSERT INTO auth_credential (id, ...) VALUES (1, ...) ON CONFLICT(id) DO UPDATE SET hash=...`，
并与 `authMode=enabled` 同事务写入，避免「开了模式但没哈希」导致所有人被锁在外面。

### 3.7 防爆破

进程内（重启即清空，够用）：

```
每 IP 记 (连续失败次数, 锁到什么时候)
  1–4 次失败：正常回 401，带 remainingAttempts
  5 次失败：锁 60s；10 次：锁 300s；20 次：锁 900s（之后每次失败都锁 900s）
  成功登录：清零
```

Argon2 本身约 30–60ms 一次的代价已经是天然节流。**不做**全局锁（内网同事手滑 5 次不该
连锁到别人），只按 IP。`login` 接口的失败原因统一为「密码不正确」，不区分「没设密码」
「状态不对」，避免探测。

### 3.8 前端

| 文件 | 改动 |
| --- | --- |
| `web/src/api/auth.ts`（新） | status / enable / login / logout / changePassword / disable / sessions |
| `web/src/stores/auth.ts`（新） | `mode`、`authenticated`、`gateOpen`、`load()`、`onUnauthorized()` |
| `web/src/components/auth/LoginGate.vue`（新） | 只有登录页一套界面（**没有向导**）。整页渲染，不带主界面 |
| `web/src/App.vue` | `onMounted` 里先 `await auth.load()`；`gateOpen` → 只渲染 `LoginGate`，**不发起任何数据请求**（避免 401 洪水），登录成功后 `@authenticated` 再 `bootstrap()` |
| `web/src/api/client.ts` | 401 且 `code ∈ {auth_required, session_expired, session_ip_mismatch}` → 通过 `setUnauthorizedHandler` 切回登录页；「当前密码不正确」这类 401 不切 |
| `web/src/main.ts` | SSE 桥改为「登录门关闭后再启动」（EventSource 会对着 401 无限重连） |
| `web/src/components/dialogs/SettingsDialog.vue` | 新增「访问密码」tab：开启 / 修改 / 关闭、已登录设备列表与踢下线、退出登录 |
| `web/src/locales/{zh-CN,en-US}.ts` | 新增 `auth.*` 与 `settings.auth*` 文案 |

界面原则（沿用项目现有风格，antdv-next）：

- 设置页那一节自己解释清楚：「开启后访问本页需要密码；同一浏览器同一 IP 30 天内免输；
  忘记密码只能在服务器上重置」。没开密码时只显示一行说明 + 三个输入框 + 「开启密码保护」。
- 关闭密码要二次确认，文案写明「关闭后任何能访问本机端口的人都能看到全部任务与日志」。
- 登录页：密码框 + 登录按钮 + 一句话说明；失败 5 次后按钮进入倒计时（取后端 `retryAfterMs`）。

### 3.9 忘记密码怎么办（恢复路径）

按优先级：

1. **`jitter auth reset`**（新增 CLI 子命令，在 `main()` 里和 `probe` 一样最开头分流，
   不占端口、不抢互斥体）：删 `auth_credential` 行 + 清空 `auth_sessions` + 把 `authMode`
   置回 `unset`。**任务、日志、看板数据全保留**，下次打开网页重新走一遍向导。
   > 在服务器上，能执行这个命令等于已经有 shell（root/服务账号），所以它不降低安全性。
   > 它比「删库」温和得多，建议作为标准恢复手段。
2. `jitter auth reset --db /path/to/app.db`：给不方便设环境变量的场景用。
3. 真删库：`rm data/app.db data/app.db-wal data/app.db-shm`（你说的那条路，保留为最后手段）。

另外两个**隐式**恢复口，文档里要说清（避免运维踩坑）：

- 用备份恢复（`/api/backup/restore`）会把库整体换掉 → 密码一起回到备份那一刻的状态。
- 容器里 `docker compose down -v` 会连卷一起删。

---

## 4. 端口与部署设计

### 4.1 端口决定的优先级（改 `main.rs`）

目标：`PORT` 环境变量现在就有（`main.rs:31`），配置文件 `port` 也有（`config.rs:90`）。
补一个命令行参数，顺序为：

```
--port <u16>  >  PORT 环境变量  >  jitter.config.json 的 port  >  默认 3000
```

`main()` 里在 `probe` 分流之后解析一次；非法值（0、65536、非数字）直接
`fatal_exit` 并说明用法，不静默回落——服务器上「我明明写了 --port 8080」比「跑在 3000」重要。

同理加 `--host <ip>`：默认仍 `127.0.0.1`（桌面版不意外暴露），服务器档用 `0.0.0.0`。

### 4.2 服务器配置档

新增 `deploy/jitter.config.server.json`：

```json
{
  "port": 8080,
  "host": "0.0.0.0",
  "autoIncrementPort": false,
  "dbPath": "/var/lib/jitter/app.db",
  "requestTimeoutMs": 30000,
  "pollIntervalMs": 4000
}
```

（`autoIncrementPort: false` 就是 2.2 的结论；端口写死，冲突就失败。）

新增两个可选项（默认值保持今天的行为，不影响桌面版）：

| 配置键 | 默认 | 作用 |
| --- | --- | --- |
| `allowedHosts` | `[]` | 反向代理/域名访问时的 Host 白名单（2.1） |
| `bindSessionToIp` | `true` | 会话是否绑定来源 IP（3.4 的开关） |
| `cookieSecure` | `false` | 反代 TLS 时为 Cookie 加 `Secure` |
| `trustProxy` | `false` | 从 `X-Forwarded-For` 取客户端 IP（开了反代才需要，见 4.4） |

### 4.3 systemd（推荐，比 Docker 更贴合「公司服务器 + 自定义端口」）

`deploy/jitter.service`：

```ini
[Unit]
Description=Jitter 定时请求服务
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=jitter
Group=jitter
WorkingDirectory=/opt/jitter
ExecStart=/opt/jitter/jitter --port 8080 --host 0.0.0.0
Environment=JITTER_DB_PATH=/var/lib/jitter/app.db
Restart=always
RestartSec=3
StateDirectory=jitter
# 只读根文件系统之外只放开数据目录
ReadWritePaths=/var/lib/jitter
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true

[Install]
WantedBy=multi-user.target
```

要点：

- **不需要** `--host` 也能通过 `HOST` 环境变量给，但 systemd 里写进 `ExecStart` 最直观，
  也符合「启动时自定义端口」的字面需求。
- 端口 < 1024（比如想跑 80）需要 `AmbientCapabilities=CAP_NET_BIND_SERVICE`，
  否则改用反代。文档里直接建议 8080/8081 这类高位端口。
- 单实例锁在 Unix 上走 `flock`（`instance.rs:131`），`Restart=always` 反复重启也不会出现
  两个调度器抢同一批任务。
- 托盘在 Linux 是空实现（`tray.rs`），无桌面依赖，纯服务形态可跑。
- **自动更新**：`/api/update/apply` 在 Linux 上会替换自身二进制并重启进程（`updater.rs:841`）。
  容器里更新会丢、systemd 里更新会临时断服。建议 P1 加 `enableSelfUpdate: false` 配置，
  服务器档关掉界面上的「检查更新」，升级走「换二进制 + `systemctl restart`」。

### 4.4 Docker（已有基础，改两处）

`docker-compose.yml` 现在把端口绑在 `127.0.0.1:3000`，内网访问不到，改成可配：

```yaml
ports:
  - "${JITTER_PORT:-8080}:3000"
environment:
  HOST: 0.0.0.0
  PORT: "3000"
```

（容器内固定 3000，映射出去用 `JITTER_PORT` 控制——**对外端口自定义**在 compose 层做最省事，
避免容器内端口和映射端口两处都要改。）

其他两处小改：运行阶段加非 root 用户（`useradd -r -u 10001 jitter`），
`jitter-data` 卷 `chown` 给该用户；`.dockerignore` 里确认 `data/` 与 `rust/target/` 已被排除。

### 4.5 反代（可选，只在要 TLS 或统一入口时上）

如果公司在前面放 nginx：

```nginx
location / {
  proxy_pass http://127.0.0.1:8080;
  proxy_set_header Host $http_host;          # ← 必须带端口！见下
  proxy_set_header X-Forwarded-For $remote_addr;
  proxy_set_header X-Forwarded-Proto $scheme;
}
```

两个**必须**注意的点（否则一定 403 / IP 绑定全错）：

1. `Host` 必须原样透传（含端口）。`local_boundary_middleware` 要求
   `Host` 的端口 == 实际监听端口（`api.rs:3389`）；nginx 默认传 `$host`（无端口）
   会被当成 80 端口，直接 403。
2. 反代后对端 IP 恒为 `127.0.0.1`，IP 绑定退化成「全都一样」。必须开
   `trustProxy: true` 才会读 `X-Forwarded-For`。
   **注意**：只有在内网、且只有反代能连到 Jitter 端口时才开（否则任何人都能伪造该头）。

TLS 就用反代做终止（`cookieSecure: true`），Jitter 本身不引入 TLS 代码。

---

## 5. 兼容性与降级

| 场景 | 保证 |
| --- | --- |
| 老库直接升级 | 新增两张表（`IF NOT EXISTS`）、`authMode` 缺省即 `disabled`；任务/日志/看板零影响 |
| 新版库回退到旧版程序 | **不 bump `SCHEMA_VERSION`**，旧版看到多余的表会忽略，正常启动（维持现有可回退约定） |
| 没开密码（默认） | `authMode=disabled`，中间件直通、不发 Cookie，行为与今天逐字节一致 |
| API 兼容 | 只增不改；`/api/health` 的敏感字段挪到登录后（前端本来就不用它们） |
| 桌面版（Windows） | 默认 `disabled`，**行为零变化**：不弹窗、不提示，密码藏在设置页里 |
| 备份/恢复 | 备份含 auth 表 → 恢复会带回旧密码状态（文档明示） |

---

## 6. 安全边界与剩余风险（说清楚，别过度承诺）

| 风险 | 现状/设计中的处理 |
| --- | --- |
| **HTTP 明文传输密码** | 内网可被同网段抓包。缓解：建议反代 TLS；至少把访问限定在办公网段（防火墙按源地址放行）。这是本方案最大的残留风险 |
| 内网不是安全边界 | 密码拦截只挡「随手点开」，不挡「已拿到内网 + 会抓包/爆破」的人 |
| 单密码共享，无法追到人 | 需求如此。将来要「谁改了任务」再做多用户（P2），表结构已按「以后加 `user_id`」预留 |
| 会话被拷走 | 存 sha256 + HttpOnly + SameSite=Strict + IP 绑定，拷 Cookie 到别的机器不能用 |
| 暴力破解 | Argon2id 成本 + 按 IP 指数退避；不防「分布式慢速猜」，内网场景可接受 |
| 忘记密码 | `jitter auth reset`（需 shell）；删库兜底 |
| CSRF | 已有 Origin 校验（`api.rs:3476`）+ Cookie `SameSite=Strict`，双保险 |
| 端口被内网他人先占 | 服务器档关端口自增，启动即报错 |

---

## 7. 分期实施与验收

### P0 · 能用（约 1 天，含测试）

1. `jitter-core/src/auth.rs`：Argon2id 哈希/校验、会话 CRUD、`authMode` 读写。
2. `db.rs`：SCHEMA 加两张表；`get_setting/set_setting` 已有，直接复用。
3. `jitter-app/src/auth.rs`：Cookie 解析/下发、`require_session` 中间件、登录/启用/改密/关闭/登出/会话列表。
4. `api.rs`：`build_router` 挂中间件；`health` 分登录前后字段。
5. `main.rs`：`--port`/`--host`、`into_make_service_with_connect_info`、启动时清过期会话。
6. 前端：`LoginGate.vue` + `stores/auth.ts` + `App.vue` 门控 + `client.ts` 401 处理 + 设置页「访问密码」。
7. 2.1 / 2.2 的坑一起修（Host 放行域名、服务器配置档）。

验收：

- `cargo test --workspace`、`cargo clippy --workspace --all-targets`（项目要求 0 warning）。
- 新增测试：哈希校验、会话过期、IP 不匹配、限速（5 次锁）、改密踢掉其它设备、
  白名单放行/拦截（复用 `api.rs` 里裸 TCP 的线级测试写法）。
- 手工：`--port 18080` 起服务 → `curl http://<内网IP>:18080/api/tasks` 得 401 →
  设密码 → 再请求得 200 → 换一个「IP/Cookie」得 401 → 改系统时间越过 30 天得 401。

### P1 · 好用

- 改密码、关闭密码（回 open）、会话列表与踢人、设置页「访问密码」一节。
- `jitter auth reset` 子命令。
- `deploy/`（systemd unit、server 配置档、`scripts/install-linux.sh`、防火墙/反代说明）。
- `enableSelfUpdate: false` 配置，服务器档隐藏更新入口。
- 登录审计写运行日志（`tracing::info!(ip, ua, ok)`，**永不写密码**）。

### P2 · 硬化

- `trustProxy` + 反代 TLS 文档化；`cookieSecure` 自动判定。
- 限速状态落库（重启不清零）。
- 多用户/角色（真正需要「谁改的」时）。

---

## 8. 已确认的 4 个决策（2026-12-11）

| # | 决策 | 结论 | 影响 |
| --- | --- | --- | --- |
| 1 | 首访是否弹向导 | **不弹**；密码从「设置 → 访问密码」开启/修改 | 桌面版升级后行为零变化；取消 `unset` 态与向导 |
| 2 | 30 天是「滑动」还是「固定」 | **滑动**（每次用就续期，连续使用永不过期） | 固定 30 天则每 30 天无条件输一次，与需求描述冲突 |
| 3 | 会话是否绑定 IP | **绑定**（`bindSessionToIp` 默认 true，可配置关） | 换 IP 需重输；NAT/反代场景可一键关掉 |
| 4 | 哈希实现 | **`argon2` crate（Argon2id，m=19456,t=2,p=1，PHC 串）** | 一次校验约 30–80ms；参数随串走，将来可升级 |

---

## 9. 改动文件清单（已实施）

```
新增  rust/crates/jitter-core/src/auth.rs        Argon2id、会话校验/续期、模式缓存
新增  rust/crates/jitter-core/tests/auth.rs      11 个数据库级用例
新增  rust/crates/jitter-app/src/auth.rs         Cookie、中间件、登录/启用/改密/关闭/会话、限速 + 6 个 HTTP 级用例
改    rust/crates/jitter-core/src/db.rs          SCHEMA 加 auth_credential / auth_sessions 及会话 SQL
改    rust/crates/jitter-core/src/config.rs      allowedHosts / bindSessionToIp / cookieSecure / trustProxy
改    rust/crates/jitter-core/src/lib.rs         pub mod auth
改    rust/crates/jitter-app/src/api.rs          挂 auth 路由与中间件、health 分字段、Host 放行内网域名
改    rust/crates/jitter-app/src/main.rs         --port/--host、ConnectInfo、auth reset 子命令、每日清会话
改    rust/crates/jitter-core/Cargo.toml         argon2 = "0.5"、ring = "0.17"（SHA-256）
新增  web/src/api/auth.ts
新增  web/src/stores/auth.ts
新增  web/src/components/auth/LoginGate.vue
改    web/src/App.vue / api/client.ts / runtime.ts / main.ts / locales/{zh-CN,en-US}.ts
改    web/src/components/dialogs/SettingsDialog.vue   新增「访问密码」tab
新增  deploy/jitter.service、deploy/jitter.config.server.json、deploy/install-linux.sh、deploy/README.md
改    docker-compose.yml（端口可配、不再绑 127.0.0.1）、Dockerfile（非 root）
```

## 10. 实施记录（2026-12-11）

已按本设计完成实现，与原稿的差异只有一处（决策 1 改掉了向导）：

- **没有首访向导**：默认 `disabled`，升级后桌面版行为零变化；密码在「设置 → 访问密码」里开启。
- 接口相应调整为 `POST /api/auth/enable`（开启或已登录时改密）、`POST /api/auth/disable`（关闭），
  没有 `setup` / `skip`。
- 哈希用 `argon2` crate 的 `Argon2::default()`；会话 token 的 SHA-256 用 `ring`（本来就在依赖图里）。

验证结果：

| 项 | 结果 |
| --- | --- |
| `cargo test --workspace` | 全绿：jitter-app 148（含新增 6 个 HTTP 级）、jitter-core 70 + 各集成测试（含新增 11 个） |
| `cargo check --workspace --all-targets` | 0 warning |
| `bun run typecheck` / `bun run build` | 通过 |
| 实跑冒烟（debug 二进制，`--port 18099`） | 默认开放 200 → 开启密码后 401 `auth_required` → 登录带 Cookie 后 200 → 库文件里只有 `argon2id` 哈希与 64 位十六进制会话哈希、无明文密码 → `jitter auth reset` 后回到开放 |
| `cargo clippy --workspace --all-targets` | **未通过**，但原因是既有代码 `tray.rs:254` 的 `255.0 - 255.0`（新版 clippy 的 `eq_op` 拒绝级 lint），与本次改动无关，未擅自修改 |

> 2026-12-11 复查：发现并修复了 9 个问题（含「恢复备份后密码模式缓存不刷新」这个会
> 导致锁死或鉴权失效的真 bug、鉴权路径未走 `db::blocking` 的性能问题、以及 3 处泄露面）。
> 详见 `docs/design/2026-12-11-lan-access-review.md`。上面的测试数字是复查后的。

尚未验证的部分（按风险排序）：

1. **Linux 真机**：本机是 Windows，systemd / `install-linux.sh` / Docker 均未实跑（仓库既有约束）。
2. **反向代理 + TLS**：`trustProxy` / `cookieSecure` / `allowedHosts` 只做了单元测试级的 Host 校验验证。
3. **浏览器实机**：登录页与设置页只过了 typecheck + build，没有真实点击过（可另行用 Playwright 走一遍）。
