# Jitter · AI 知识库索引

> 本文件是给 AI 读的导航页，不是给人看的产品文档。
> 同步目标：weshare「个人项目 / Jitter」，由 `.weshare.yml` 控制，`post-commit` hook 在每次提交后自动同步。

## 这个库是什么

Jitter 是一个常驻本机的定时 HTTP 请求工具：粘 curl → 定时间 → 到点自动发 → 判定成功 → 可选再发一条通知 curl。
仓库只有一条代码线：**Rust 后端**（axum + tokio + rusqlite）+ **Vue 3 前端**（`web/`），
前端产物通过 `include_dir!` 嵌进二进制，发布为单文件程序。早期 Bun/TypeScript 后端已删除，不要找回。

## 文件清单与阅读顺序

| 文件 | 用途 | 什么时候读 |
| --- | --- | --- |
| `AI-INDEX.md` | 本页：全局导航 + 关键事实速查 | 每次接手项目先读这个 |
| `README.md` | 面向用户的使用说明、安装、快速开始 | 需要用户视角的功能描述 / 版本信息 |
| `HANDOVER.md` | 面向维护者的交接说明（约 85KB） | 改代码、构建、发布、排障时读；含架构、构建命令、已知坑 |
| `.workbuddy/memory/*.md` | 开发日志（按日期） | 想知道「某功能当初为什么这么改」「最近的改动脉络」时读，倒序看 |

## 关键事实速查

- 当前版本：见 `README.md` 首部「当前版本」与 `HANDOVER.md` 头部（两者可能差一个提交，以 README 为准）。
- 发布：走 `v*` 标签；标签打在哪一版 README 就写哪一版。
- 源码事实优先级：状态/文案看 `src/enums/biz` 类文件（本项目在 Rust 侧定义），接口看 `web/src/api/**`，业务规则看 Rust `jitter-core`。文档与代码冲突时以代码为准。
- 本仓库**没有后端服务和数据库表** —— 数据全在用户本机 SQLite；HANDOVER 里涉及表结构的内容是反推，不是外部服务事实。

## 同步约定（给接手的 agent）

- 配置在仓库根 `.weshare.yml`：`mode: source`（本地覆盖远端）、`delete: false`（不删远端）、
  `include` 精确限定为 `AI-INDEX.md` / `README.md` / `HANDOVER.md` / `.workbuddy/memory/*.md`。
  **不要**图省事改成 `**/*.md`，那会把 `docs/`、账号表等一起推上远端。
- 自动同步已挂到 `.githooks/post-commit`：`core.hooksPath` 指向 `.githooks`。
  每次 `git commit` 成功都会触发一次 `weshare sync`（幂等，无变化不写入）。
- 手动同步：`weshare sync --json`；先预演用 `weshare sync --dry-run --json`。
- weshare 不在默认 PATH，在 fnm 的 `v24.4.1/installation` 下；hook 会自动探测，手工调用需自行加 PATH。
- 冲突（远端也改过）：默认报冲突，不要擅自 `--force`，先问人。
- 删除远端文件：需要显式 `delete: true` + `--allow-delete --confirm-delete`，必须人确认。
