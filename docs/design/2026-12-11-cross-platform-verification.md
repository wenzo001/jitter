# 跨端验证报告（2026-12-11）

验证对象：访问密码 + 内网部署 + 服务管理（start/stop/restart/status）三批改动。
目标：确认「各个端都能正常工作，并且稳定可靠」。

**一句话结论**：Windows 上做了完整运行验证（650 项测试 + 真实数据 + 压测/重启压测）；
Linux 与 macOS 做了**全工作区、含测试代码的编译验证**（三个目标全绿）；
**Linux/macOS 的运行时行为没有实测**（本机没有可用的 Linux 运行时：无 Docker，WSL
缺 C 工具链且 sudo 需要密码）。文末给了在服务器上 2 分钟能跑完的核对清单。

---

## 一、验证矩阵

| 平台 | 编译（含测试代码） | 单元/集成测试 | 运行时实测 | 说明 |
| --- | --- | --- | --- | --- |
| Windows x64 | ✅ `cargo check --workspace --all-targets`，0 warning | ✅ **650 项全绿**（19 个测试二进制） | ✅ 见第三节 | 真实运行、真实数据、压测与重启压测 |
| Linux x64 | ✅ `cargo check --target x86_64-unknown-linux-gnu --workspace --all-targets` | ⚠️ 未在本机跑（CI 会在 ubuntu-latest 跑全量） | ❌ 未实测 | `cfg(unix)` 分支（setsid / SIGTERM / libc::kill / 文件权限）全部参与编译 |
| macOS arm64 | ✅ `--target aarch64-apple-darwin` | ⚠️ 同上 | ❌ 未实测 | 同上 |
| macOS x64 | ✅ `--target x86_64-apple-darwin` | ⚠️ 同上 | ❌ 未实测 | 同上 |
| 前端（浏览器） | ✅ `vue-tsc --noEmit` + `vite build` | ✅ **265 项全绿**（35 个测试文件） | ⚠️ 未在真实浏览器点过 | 新增「登录门打开时不发业务请求」用例 |

编译验证的做法：用桩 C 编译器（`CC/AR` 指向一个直接返回成功的脚本）跳过 ring / SQLite
的本地编译，只做 Rust 类型检查——能证明**代码在每个目标上都能编译**，但不能证明链接与运行。

---

## 二、Windows 上实际跑出来的结果

### 2.1 反复重启（10 次，带 3 个任务）

```
1/10 ok pid 12856 -> 44644
...
10/10 ok pid 23272 -> 21636
重启失败=0
重启后任务数=3  dbOk=True
同实例进程数=1（没有堆积）
workingSet 24.1MB -> 24.2MB   handles 204 -> 232（空闲后回落到 202）
日志 ERROR=0
```

### 2.2 连续负载下的重启（边打请求边重启 3 次）

```
restart 1/2/3 exit=0，每次端口不变、pid 变化
负载期间 638 次请求成功 / 0 次失败
重启后 health ok dbOk=True 版本 2.1.44，任务数=3
日志 ERROR=0 PANIC=0
```

### 2.3 并发与内存

```
200 个 /api/tasks（20 并发 × 10 轮，带会话 Cookie）：0.39s，全部 200
负载后 workingSet 26.5MB / handles 226 → 空闲 4 秒后 25.6MB / 202（说明增长来自连接，不是泄漏）
```

### 2.4 认证链路

```
开启密码后 30 次登录：全部 200，debug 构建平均 407ms/次（release 会显著更快，Argon2 未优化）
会话条数封顶 20/IP，当前会话标记唯一
错密码 4 次：remaining 依次 4→3→2→1（第 5 次按设计开始锁定，未触发）
日志里明文密码出现次数=0；ERROR=0；WARN 只有「访问密码校验失败（来源 IP）」
```

### 2.5 备份 / 恢复（含密码态）

```
有密码时备份 → 恢复该备份：mode 仍为 enabled
  · 无 Cookie 读任务 = 401
  · 用备份里的密码登录 = 200
恢复「没有密码」的旧备份（真实 data/app.db 副本）：mode 回到 disabled，数据完整，无需重启
```

### 2.6 服务管理命令

```
status（未运行）→ exit 3
start --port 18092 --host 127.0.0.1 → 后台起并打印 pid/端口/库/日志
status → 运行中，pid/端口/版本/已运行/数据库/「访问密码：未开启|已开启」
restart → 0.7s，pid 变化、端口不变
stop → exit 0，确认进程退出；再 stop → 「没有正在运行的 Jitter」exit 0
status（密码态）→ 正确显示「已开启（浏览器首次访问需输入密码）」
```

### 2.7 前端

```
bun run typecheck 通过
bun run build 通过
bun run test → 35 个文件 / 265 项全绿（含新增：登录门打开时 listTasks 一次都不发、只渲染 LoginGate）
```

---

## 三、观察到的一次偶发失败（已定位为抖动，不是功能缺陷）

在一轮 `cargo test --workspace` 里出现过 1 个测试二进制失败（5 条 panic），
那一轮机器同时在跑交叉编译检查。随后用 `--no-fail-fast` 连续跑 **2 轮**，加上前后各 1 轮：

```
run 1: 19 个二进制 / 650 项通过 / 0 失败
run 2: 19 个二进制 / 650 项通过 / 0 失败
```

判定为**时序敏感用例在机器高负载下的抖动**（仓库 HANDOVER 里本来就记录过一条同类
「空闲连接回收」时序断言 flake）。本次改动没有触碰那些区域（电源、代理隔离、调度时序）。
如果在意，可以把这几类用例改成用虚拟时钟（`tokio::time::pause()`）而不是真实等待。

---

## 四、没有验证的部分（如实列出）

| 项 | 为什么没验证 | 影响与缓解 |
| --- | --- | --- |
| Linux 运行时（start/stop/restart、SIGTERM、systemd） | 本机无 Docker；WSL Ubuntu 缺 gcc/make 且 sudo 需要密码，装不了工具链 | 代码通过 Linux 目标编译；`setsid`/`SIGTERM`/`libc::kill` 都是标准做法。**上线前请按第五节清单跑一遍** |
| macOS 运行时 | 无 macOS 机器 | 与 Linux 同属 unix 分支，编译通过；托盘在 macOS 一直是空实现（既有约束） |
| 真实浏览器交互（登录页、设置页重启按钮） | 没有可用的浏览器自动化（未装 playwright/chromium） | 这些页面的每个请求都在 HTTP 层验证过；建议你手动点一遍 |
| Docker / systemd 单元文件的真实加载 | 无 Docker，本机是 Windows | 单元文件是标准写法；`systemd-analyze verify` 可在服务器上先校验 |
| release 构建的登录耗时 | 只测了 debug 构建 | debug 下 Argon2 未优化（407ms）；release 预计 40–80ms |

---

## 五、在 Linux 服务器上 2 分钟核对清单

```bash
# 0) 准备
sudo ./deploy/install-linux.sh jitter-linux-x64.zip 8080

# 1) 服务起来了
jitter status                                   # 或在 systemd 下：systemctl status jitter
curl -s http://127.0.0.1:8080/api/health        # {"ok":true,...}

# 2) 内网访问（把 IP 换成这台机器）
curl -s -o /dev/null -w '%{http_code}\n' http://<内网IP>:8080/        # 200

# 3) 访问密码
curl -s -X POST -H 'Content-Type: application/json' \
  -d '{"password":"test-1234"}' http://127.0.0.1:8080/api/auth/enable   # {"ok":true,"mode":"enabled"}
curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:8080/api/tasks   # 401
curl -s -c /tmp/c.txt -X POST -H 'Content-Type: application/json' \
  -d '{"password":"test-1234"}' http://127.0.0.1:8080/api/auth/login        # 200
curl -s -b /tmp/c.txt -o /dev/null -w '%{http_code}\n' http://127.0.0.1:8080/api/tasks  # 200

# 4) 命令行管理（systemd 下改用 systemctl restart/stop）
jitter status && jitter restart && jitter status
jitter stop && jitter status                    # 最后一条应打印「未运行」且 exit 3

# 5) 优雅关停（SIGTERM）
systemctl start jitter && kill -TERM $(jitter status | awk '/PID/{print $2}')
journalctl -u jitter -n 5 | grep -i 'SIGTERM'    # 应看到「收到 SIGTERM，正在停止 Jitter...」

# 6) 旧备份兼容
# 在页面上传一份改动前的备份 → 恢复 → 任务/日志都在，密码状态回到备份那一刻

# 7) 忘记密码的恢复
sudo -u jitter /opt/jitter/jitter auth reset --db /var/lib/jitter/app.db
systemctl restart jitter                         # 运行中的进程会缓存模式，必须重启
```

---

## 六、结论

- **能确认的**：Windows 上功能完整、可重复、无泄漏无堆积；Linux/macOS 代码能编译、
  cfg 分支没有类型错误；前端构建与 265 项测试通过；认证与备份恢复链路在真实数据上跑通。
- **不能确认的**：Linux/macOS 的**运行时**行为（进程管理、SIGTERM、systemd 协作）。
  这些代码路径都在 unix 分支里，且都用了标准 API，但「没跑过」就是没跑过。
- 建议：上线前按第五节清单在服务器上跑一遍；如果第 4、5 步有异常，把输出发我。

---

## 附：本轮为了验证而做的环境改动

- 给 rustup 加了 3 个目标（`x86_64-unknown-linux-gnu`、`aarch64-apple-darwin`、
  `x86_64-apple-darwin`，约 1.5GB，为交叉编译检查用）。不需要的话可以删：
  `rustup target remove x86_64-unknown-linux-gnu` 等。
- 交叉检查用的桩 C 编译器放在 `.tmp/fakecc`（已验证后清理）。
- 所有临时实例都已停止，只剩你原有的正式实例（3000 端口）。
