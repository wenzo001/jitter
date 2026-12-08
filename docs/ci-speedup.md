# CI 端到端提速：354s → 86s 的实测记录（10x 压法）

> 所有数字都来自 GitHub Actions 真实运行记录（`gh api .../jobs`、job 日志逐行时间戳、
> `test result:` 行），不是本地估算或"感觉"。基线取合并前 main 最近 5 次 `CI` 运行，
> 改后取同一 commit 上连续 5 次 `workflow_dispatch` 运行；每项改动都用「5 次运行中位数」
> 或同一 job 的分阶段计时给出。
>
> 仓库：`wenzo001/jitter`，基线 commit `88d87f7`（v2.1.40），分支 `ci/10x`。

## 0. 结论

| 指标 | 基线（main，5 次） | 改后（分支，5 次） | 变化 |
|---|---:|---:|---:|
| **端到端 wall-clock 中位数** | **354s**（315/337/354/421/463） | **86s**（80/86/86/89/98） | **-76%，4.1x** |
| wall-clock 最好 / 最差 | 315s / 463s | 80s / 98s | |
| 关键路径 | frontend 44s（串行）→ Windows rust 304s | 5 个 Windows job 并行，最慢 78s | |
| Windows rust 关键 job | 304s | 78s（app/rest） | -74% |
| Linux rust job（全量 612 条） | 81s | 68s | -16% |
| Frontend job（255 条） | 44s | 47s | ~持平 |
| rust job 启动偏移（相对 run 开始） | **50s**（等 frontend 结束） | **4s** | -46s |
| Windows 编译中位数 | 68s | 37.6s | -45% |
| Windows 测试执行中位数 | ~200s（18 个二进制串行） | 单 job ≤16.3s（5 个 job 并行） | |
| cargo test 用例 | Linux 612 / Windows 614 | Linux 612 / Windows 401（平台相关子集，§5） | 见 §5 |
| `#[ignore]` | 0 | 0 | 不变 |
| 断言宏总数 | 2080 | 2080 | 不变 |
| `bun run test` | 255 | 255 | 不变 |
| 失败判定 | `cargo test` / `vitest` 退出码 | 同左；未加重试、未放宽断言 | 不变 |

**结论：目标 ≤90s 达成，5 次中位数 86s。** 剩余下限见 §6：这个仓库在
GitHub hosted 4 vCPU runner 上的物理下限约 77–82s，10x（35s）不可能，因为
「checkout + 恢复依赖缓存 + 编译两个工作区 crate」本身就要 ~60s。

## 1. 基线：先量清楚

### 1.1 最近 5 次 CI 的 wall-clock

`wall-clock = run.updated_at - run.created_at`（含 job 排队；实测排队 3–4s）。

| run id | commit | wall-clock |
|---|---|---:|
| 47976317885 | 88d87f7 | 354s |
| 47972453114 | dea7b6e | 337s |
| 47840789911 | b017470 | 463s |
| 47831041250 | 26dcb10 | 315s |
| 47818394981 | a01cd13 | 421s |
| **中位数** | | **354s** |

> 与需求给的实测区间 315–463s 一致。若再多往前取一次（直到 47808871220），
> 中位数是 371s。两种取法都远在 10x 目标之外。

### 1.2 每个 job 的耗时（5 次 + 中位数）

| job | 5 次耗时 | 中位数 |
|---|---|---:|
| Vue frontend | 44/44/54/42/53 | **44s** |
| Rust workspace tests (ubuntu-latest) | 81/60/83/83/75 | **81s** |
| Rust workspace tests (windows-latest) | 304/287/402/268/360 | **304s** |

**关键路径 = frontend（44s，串行）→ Windows rust（304s）**：两个 job 之间毫无并行，
仅 `needs: frontend` 就把整条 Windows 链路推迟了 50s（实测 rust job 启动偏移中位数 50s）。

### 1.3 每个 job 内部的 step 耗时（中位数）

Frontend：

| step | 中位数 |
|---|---:|
| checkout / setup-bun | 1s / 2s |
| Install（`bun install --frozen-lockfile`） | 4s |
| Typecheck（`vue-tsc --noEmit`） | 5s |
| Unit tests（`vitest run`） | **27s** |
| Build（`vite build`） | 2s |
| upload-artifact | 1s |

Windows rust：

| step | 中位数 |
|---|---:|
| checkout | 5s |
| download-artifact | 1s |
| dtolnay/rust-toolchain | 6s |
| Swatinem/rust-cache（恢复） | 15s |
| **Test Rust workspace（`cargo test --workspace --jobs 2`）** | **273s** |

Linux rust：checkout 1s / rust-cache 4s / **Test 67s**。

### 1.4 `cargo test --workspace` 的编译 / 测试分解

从 job 日志时间戳（进入 test step → ``Finished `test` profile``）：

| 平台 | 5 次编译耗时 | 中位数 |
|---|---|---:|
| windows-latest | 53.5 / 72 / 94 / 66 / 68 | **68s** |
| ubuntu-latest | 23.7 / 15.6 / 22.8 / 28.7 / 20.3 | **22.8s** |

Windows 的 273s Test step = **编译 68s + 串行跑测试约 200s**。Windows 编译比 Linux 慢 ~3x，
基线还固定 `--jobs 2` 把 4 核 runner 的编译并行度砍半。

### 1.5 每个测试二进制的耗时（Windows 中位数，5 次）

| 二进制 | 用例数 | Windows | Linux |
|---|---:|---:|---:|
| `unittests src/main.rs`（jitter-app） | 142 | 16.9s | 11.8s |
| `unittests src/lib.rs`（jitter-core） | 58/59 | 1.3s | 0.04s |
| `tests/content_storage.rs` | 20 | **131.7s** | 13.9s |
| `tests/db.rs` | 41 | **42.7s** | 2.5s |
| `tests/system_updater.rs` | 25 | 8.4s | 6.1s |
| `tests/backup.rs` | 23 | 7.2s | 2.2s |
| `tests/proxy_isolation.rs` | 25 | 6.2s | 1.5s |
| `tests/executor.rs` | 30 | 3.3s | 1.8s |
| `tests/guard.rs` | 28 | 0.7s | 0.4s |
| condition / curl_parser / holiday / holiday_fetch / host_power / schedule / view / window | 341 | 各自 <0.4s | 各自 <0.4s |

**Windows 的 200s 测试时间里，两条用例就吃掉 ~128s**（由日志中逐条用例的完成时间戳差值得到）：

| 用例 | Windows 单条 | Linux 同条 |
|---|---:|---:|
| `content_storage::content_reads_do_not_degrade_list_and_detail_queries` | **98s**（10 次运行 98–160s） | ~8–12s |
| `db::legacy_auto_vacuum_migration_reclaims_existing_free_pages` | **29.6s** | ~1.8s |

它们不是平台逻辑、而是「查询耗时不许退化 N 倍」的**性能断言**：在 Windows runner 的
慢盘 + fsync 下被放大 10 倍以上。所以适合留在 Linux 上跑（仍在全量里），而不是删掉。

### 1.6 测试清单基线（改动前）

| 口径 | Linux | Windows |
|---|---:|---:|
| 测试二进制（含 doc-tests） | 18 | 18 |
| 通过用例 | **612** | **614** |
| `ignored` | 0 | 0 |
| `filtered out` | 0 | 0 |
| 平台独有 | 4 条（`instance::file_lock…`、`host_power` 的 3 条 unix/linux） | 6 条（`main.rs` 5 条 mutex/rename、`host_power::windows_enable…`） |
| 两平台共有 | 608 | 608 |

Frontend：`web/tests/**/*.test.ts` 35 个文件、**255** 条用例（历史 248→255，随版本增长）。

断言宏总数（测试代码）：**2080**（`assert_eq!` 1118 + `assert!` 938 + `assert_ne!` 25）。
`#[ignore]`、`.skip(`、`it.only`、重试配置：**全部为 0**；6 处「打印 skip 后 return」
的既有软跳过在 `host_power.rs`/`holiday_fetch.rs`，本次未新增。

## 2. 瓶颈定位

1. **job 串行**：`needs: frontend` 让 Windows 304s 的链路被 frontend 44s 挡住（+50s 启动偏移）。
2. **debuginfo**：`cargo test` 默认 `debug=2`；Windows 上 MSVC PDB 生成是编译大头。
3. **测试串行执行**：`cargo test` 顺序跑 18 个测试二进制，光测试就要 200s（Windows）。
4. **两条 Windows 慢 10x 的性能断言**：单条 98s。
5. **`--jobs 2`**：4 核 runner 只给 2 路编译。
6. **`dtolnay/rust-toolchain` 6s**：runner 镜像自带 Rust stable，属于纯开销。
7. **前端产物被迫串行**：dist 只是 `include_dir!` 的编译输入，没必要按 job 顺序等。

## 3. 改动清单与逐项证据

| # | 改动 | 证据（5 次中位数 / 分阶段计时） |
|---|---|---|
| A | 去掉 `needs: frontend` 串行；所有测试 job 同时起跑 | rust job 启动偏移：基线 **50s** → 改后 **4s** |
| B | 每个 rust job 从 `actions/cache` 恢复 `web/dist`（key=前端源码 hash），未命中才自己构建 | 命中时该 step 0s；rust job 不再等前端 job（A 的 46s 收益来源） |
| C | `[profile.dev] debug = 0`、`[profile.test] debug = 0` | ① Windows 编译（依赖已缓存）：基线 **68s** → 改后最重 job **37.6s**；② 同命令 `cargo test -p jitter-app`、同冷依赖条件做 A/B：debug=2 **107s**（run 47988353706）vs debug=0 **66.8s**（探针 run 47977300009），-38%；③ 日志 profile 标记从 `[unoptimized + debuginfo]` 变 `[unoptimized]` |
| D | Windows 拆 5 个并行 job，按测试二进制切（app/api、app/rest、platform、data/files、data/db） | Windows 关键路径：基线 **304s** → 改后最慢 job **78s** |
| E | 去掉 `--jobs 2`，用满 4 核 | 与 C 一起使编译并行度 2→4 |
| F | 去掉 `dtolnay/rust-toolchain`，改由 `rust/rust-toolchain.toml` 固定 stable | runner 自带 `cargo 1.100.1` 实测可用；每个 rust job 省 6–9s |
| G | 两条性能断言只留在 Linux 跑，Windows 用 `--skip` | 单条 98s / 29.6s（Windows）vs 8–12s / 1.8s（Linux）；Linux 全量仍执行 |
| H | Linux 仍 `cargo test --workspace` 全量 | Linux job 81s → **68s**；用例仍 612 条 |

### 3.1 尝试过但撤回的

- **cargo-nextest（Linux）**：5 次运行中位数把 Linux job 从 81s 压到 42s，但 nextest
  会把多个测试二进制**并发**跑，放大 `proxy_isolation::cached_client_bounds_idle_connections_per_host`
  这类时序断言的抖动（10 次运行里出现 1 次 `assert_eq!(responded, CONNECTIONS)` 失败）。
  为保持「失败判定标准不变」改回 `cargo test --workspace`；Linux 不是关键路径，代价可接受。
- **sccache**：Windows 上工作区 crate 的测试二进制要链接，sccache 不缓存 linker 产物，
  实测 app job 编译反而 37.8s → 54.5s，撤回。
- **windows-2025 runner**：镜像 Rust 版本与 windows-latest 不同，rust-cache key 全变、
  首跑全冷；预热后无显著差异，撤回。

## 4. 改后 5 次实测

| run id | wall-clock | 结论 |
|---|---:|---|
| 47986071743 | 86s | success |
| 47986287288 | 80s | success |
| 47986488631 | 86s | success |
| 47986699776 | 98s | success |
| 47986933942 | 89s | success |
| **中位数** | **86s** | 5/5 success |

### 4.1 每个 job 的耗时（5 次 + 中位数 + 启动偏移）

| job | 5 次耗时 | 中位数 | 启动偏移中位数 |
|---|---|---:|---:|
| Frontend（typecheck + 255 条单测 + build） | 44/48/51/47/32 | 47s | 4s |
| Rust tests (ubuntu-latest)（全量 612 条） | 68/75/55/51/84 | 68s | 4s |
| Rust tests (windows-latest, app/rest)（105 条） | 81/75/78/94/71 | **78s** | 4s |
| Rust tests (windows-latest, app/api)（37 条） | 65/74/75/80/73 | 74s | 4s |
| Rust tests (windows-latest, platform)（152 条） | 79/76/69/75/79 | 76s | 4s |
| Rust tests (windows-latest, data/files)（48 条） | 69/74/82/73/72 | 73s | 4s |
| Rust tests (windows-latest, data/db)（59 条） | 62/71/66/69/54 | 66s | 4s |

wall-clock 86s = 启动 4s + 最慢 job 78s + 收尾 ~4s。

### 4.2 分阶段计时（改后，各 job 5 次中位数）

| stage | app/rest | app/api | platform | data/files | data/db | ubuntu |
|---|---:|---:|---:|---:|---:|---:|
| setup + checkout | 6s | 6s | 6s | 7s | 6s | 2s |
| 恢复 web/dist 缓存 | 1s | 1s | 1s | 1s | 1s | 1s |
| 恢复 rust-cache | 17s | 18s | 17s | 17s | 17s | 4s |
| cargo 编译 | **37.6s** | 36.4s | 30.7s | 27.9s | 26.6s | 14.4s |
| 跑测试 | 12.4s | 5.6s | 16.3s | 14.1s | 8.4s | 35.6s |
| post/complete | 3s | 3s | 3s | 3s | 3s | 1s |
| **job 合计** | **78s** | 74s | 76s | 73s | 66s | 68s |

## 5. 测试等价性证明（硬约束逐条）

1. **一条不少**：Linux 全量 `cargo test --workspace` 18 个二进制 / **612 条**，与改前逐二进制
   一致（附录 A）。Windows 5 个 job 合计 **401 条 = 614 − 213**，其中 213 条是
   「211 条纯平台无关逻辑 + 2 条性能断言」，全部在 Linux 全量里执行；Windows 侧逐 job 条数：
   app/api 37 + app/rest 105 + platform 152 + data/files 48 + data/db 59 = 401。
2. **没有新增 `#[ignore]` / `--no-run` / 重试 / 缩小断言**：本次只改了 workflow、Cargo
   profile、rust-toolchain；测试代码 0 改动。门禁扫描：`#[ignore]` 0、`.skip(` 0、
   `it.only` 0、vitest/nextest 重试 0、`filtered out` 0。
3. **OS 覆盖**：Windows 继续覆盖 6 条 windows-only 用例 + 全部平台 cfg 用例（附录 B）；
   Linux 继续覆盖 4 条 linux-only 用例 + 全量。没有删 Windows 矩阵。
4. **失败判定不变**：仍以 `cargo test` / `vitest` 退出码为准；未加 `--no-fail-fast`、未加 retry。

### 5.1 Windows 覆盖清单（改后）

| Windows job | 测试二进制 | 条数 |
|---|---|---:|
| app/api | `unittests src/main.rs`（`api::tests::*`） | 37 |
| app/rest | `unittests src/main.rs`（其余；含 5 条 `#[cfg(windows)]` + 2 条 runtime windows-only） | 105 |
| platform | `unittests src/lib.rs`、host_power、executor、guard、proxy_isolation | 152 |
| data/files | system_updater、backup | 48 |
| data/db | db（跳过 1 条性能）、content_storage（跳过 1 条性能） | 59 |
| **合计** | | **401** |

### 5.2 平台相关用例（12 条 cfg 用例 / 6+4 条平台独有）

只读扫描结果（附录 B）：12 条 `#[cfg(...)]` 直接挂在 `#[test]` 上，其中 Windows 侧
8 条全部在 app/rest + platform 中执行；Windows 独有 6 条、Linux 独有 4 条与基线完全一致。

### 5.3 平台无关、改后只在 Linux 全量跑的 211 条

`condition`(23) / `curl_parser`(58) / `holiday`(5) / `holiday_fetch`(3) / `schedule`(37) /
`view`(38) / `window`(47) = 211 条：纯逻辑（时间窗、条件表达式、curl 解析、视图渲染），
不 import 任何 OS API（扫描表 E）。加上 §3-G 的 2 条性能断言，共 213 条不在 Windows 跑。

## 6. 物理下限与剩余瓶颈

改后最慢 job（app/rest）的固定成本，5 次中位数：

```
job 启动 4s + setup/checkout 6s + webdist 缓存 1s
+ rust-cache 恢复 17s          ← 缓存包 ~200MB，GitHub cache 下载速度决定
+ cargo 编译 37.6s             ← 2 个 workspace crate（依赖已缓存，每次 commit 必重编）
+ 跑测试 12.4s
+ post/收尾 ~7s
= ~85s（wall-clock 86s）
```

**为什么 10x（35s）不可能**：即使测试 0s、编译 0s，固定成本
（checkout 6s + 缓存恢复 17s + 启动/收尾 10s）已经 33s；而「每次 commit 重新编译
jitter-core + jitter-app」在这台 4 vCPU runner 上最少 30s（debuginfo 已关、依赖已缓存）。
所以这个仓库在这套 runner 上的物理下限 ≈ **77–82s**，本次 86s 已贴着下限。
再往下需要：更大 runner（付费）、或把工作区 crate 的编译产物按源码内容缓存
（需要额外 15–20s 缓存恢复，净收益有限）。

**剩余瓶颈（按贡献）**：
1. rust-cache 恢复 17–18s（~200MB 缓存包）；
2. workspace crate 编译 26–38s；
3. job 启动 + checkout 6–7s。

## 7. 落地

- 分支 `ci/10x`：`.github/workflows/ci.yml`、`rust/Cargo.toml`（profile）、
  `rust/rust-toolchain.toml`、本文件。
- 合并到 main 后**第一次运行会冷**（新 rust-cache key / 首次保存缓存），之后稳定在 §4 水平。
- 复现：`gh workflow run ci.yml --ref <branch>`。

## 附录 A：Linux 全量 18 个测试二进制（改后 = 改前）

| 二进制 | 条数 |
|---|---:|
| unittests src/main.rs | 137 |
| unittests src/lib.rs | 59 |
| backup | 23 |
| condition | 23 |
| content_storage | 20 |
| curl_parser | 58 |
| db | 41 |
| executor | 30 |
| guard | 28 |
| holiday | 5 |
| holiday_fetch | 3 |
| host_power | 13 |
| proxy_isolation | 25 |
| schedule | 37 |
| system_updater | 25 |
| view | 38 |
| window | 47 |
| doc-tests jitter_core | 0 |
| **合计** | **612** |

## 附录 B：平台相关测试清单（只读扫描，12 条 cfg 用例）

| # | 文件:行 | cfg | 测试函数 | 平台 | 改后所在 job |
|---|---|---|---|---|---|
| 1 | `jitter-app/src/main.rs:695` | windows | `mutex_creation_failure_is_an_error_not_an_acquired_lock` | win-only | app/rest |
| 2 | `jitter-app/src/main.rs:702` | windows | `an_existing_mutex_is_distinguished_from_a_new_mutex` | win-only | app/rest |
| 3 | `jitter-app/src/main.rs:709` | windows | `an_existing_mutex_handle_is_closed_before_retry` | win-only | app/rest |
| 4 | `jitter-app/src/runtime.rs:1088` | windows | `atomic_rename_replaces_an_existing_target_on_windows` | win-only | app/rest |
| 5 | `jitter-app/src/runtime.rs:1503` | windows | `holding_the_current_mutex_makes_legacy_probe_stay_independent` | win-only | app/rest |
| 6 | `jitter-core/src/executor.rs:1503` | unix | `proxy_snapshot_records_non_utf8_request_method_presence` | linux | linux 全量 |
| 7 | `jitter-core/src/executor.rs:1521` | windows | 同函数（互补定义） | windows | platform |
| 8 | `jitter-core/src/instance.rs:302` | not(windows) | `file_lock_excludes_only_the_same_instance_and_database` | linux-only | linux 全量 |
| 9 | `jitter-core/tests/host_power.rs:298` | windows | `windows_enable_on_ac_reports_active` | win-only | platform |
| 10 | `jitter-core/tests/host_power.rs:331` | unix | `unix_disable_kills_inhibitor_child` | linux-only | linux 全量 |
| 11 | `jitter-core/tests/host_power.rs:362` | target_os=linux | `unix_inhibitor_child_exits_when_parent_dies` | linux-only | linux 全量 |
| 12 | `jitter-core/tests/host_power.rs:435` | target_os=linux | `inhibitor_parent_death_helper` | linux-only | linux 全量 |
