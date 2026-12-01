# AGENTS.md

面向 AI 编码代理（及贡献者）的开发约定。此仓库是 **Snowtrace** 的本体——Nix Configuration Intelligence，一个理解 Nix 配置实际依赖关系的分析引擎。完整设计方案见 [`docs/design.md`](./docs/design.md)，实现决策以其为准。

## 项目概述

Snowtrace 通过「静态分析（rnix AST）+ 求值探针（nix eval 注入）」的混合架构构建配置依赖模型，回答"某个 option 为什么是这个值"这类现有工具无法回答的问题。核心差异化：重建被 `mkOverride`/`mkForce` 压掉的**败者定义**（NixOS 模块系统在 merge 后只保留赢家，`definitionsWithLocations` 无法提供——已通过探针实验验证，见 `tests/probe/`）。

**库优先架构**：`snowtrace` crate 是库，CLI 只是其前端之一；Snowveil-CLI 将依赖该库。任何功能必须先进入库的公共 API，再被 CLI 消费，不允许 CLI 私藏逻辑。

### 分层定位

- **核心引擎（通用）**：对任意 NixOS/HM flake 有效，不依赖 Snowveil
- **增强层（可选）**：分析 Snowveil 布局仓库时标注 role/host/user 目录语义
- **消费者**：`snowtrace` CLI、单文件 HTML 报告、Snowveil-CLI

## 仓库结构

```text
.
├── flake.nix                 # package + devShell + checks
├── Cargo.toml                # workspace
├── crates/
│   ├── snowtrace/            # 核心库：IR、静态分析、probe、合并
│   └── snowtrace-cli/        # CLI 前端（clap）
├── docs/                     # VitePress 文档 + design.md（设计方案单一事实源）
├── locales/                  # en.yml / zh-CN.yml（CLI 输出 i18n）
├── tests/
│   ├── fixtures/             # 各类 Nix 配置样本（含 Snowveil 布局）
│   └── probe/                # 求值探针实验复现用例
└── .github/workflows/        # ci / release-please / update-flake-lock
```

## 命令约定

| 用途 | 命令 |
| ---- | ---- |
| 格式化（Nix） | `nixfmt` |
| 静态检查（Nix） | `statix check` |
| 死代码清理（Nix） | `deadnix -l -L -_` |
| 格式化（Rust） | `cargo fmt` |
| 静态检查（Rust） | `cargo clippy -- -D warnings` |
| 测试 | `cargo test` |
| 仓库自检 | `nix flake check` |
| 进入开发环境 | `nix develop` |

提交前依次运行：`nixfmt` → `deadnix` → `statix check` → `cargo fmt` → `cargo clippy` → `cargo test` → `nix flake check`。

## 编码约定

- **语言**：代码注释使用**中文（简体）**；用户交互字符串（错误消息、日志、CLI 输出等）使用**英文**，与提交信息保持一致。CLI 输出走 `locales/` i18n（`en.yml` / `zh-CN.yml`），不允许在代码里硬编码面向用户的句子。
- **注释**：默认**不添加**注释，除非逻辑非显而易见。但 Nix 模块系统语义相关的 hack（如 probe 注入、priority 重建规则）**必须**注释，因为这不显而易见。
- **工具链**：依赖通过 Nix 管理，不引入 npm/pip 等外部安装步骤；Rust 工具链与 crates 依赖经 devShell 提供，开发依赖放 `devShell`。
- **Rust 格式**：`rustfmt` 默认风格；`clippy` 警告即错误。
- **Nix 格式**：`nixfmt` 风格，避免无谓的嵌套 `with`。
- **错误处理**：库 crate 用 `thiserror` 定义错误类型，CLI 用 `anyhow` 兜底；probe 失败不得 panic——必须降级为纯静态并标注 `confidence`。

## 文档与风格规范

- TypeScript 风格：<https://docs.worldexecute.me/development/ts-style/>
- Markdown 风格：<https://docs.worldexecute.me/development/markdown/>
- 站点文档放 `docs/`，用 VitePress + npm 管理（devShell 已提供 `nodejs`）：`cd docs && npm run docs:dev`（预览）/ `docs:build`（构建）。
- 设计方案变更必须先改 `docs/design.md` 再改代码；design.md 是单一事实源。

## 核心契约（不允许破坏性变更）

以下是对外公共接口，改动必须在 `docs/design.md` 同步并升 schema/API 版本：

### GraphIR schema（当前 v1）

库的统一输出格式，CLI/HTML 报告/Snowveil-CLI 共同消费：

- `schema_version` 字段必选；schema 演进只允许向后兼容（新增可选字段），破坏性变更必须升版本
- option 节点用扁平路径 key（`"services.nginx.enable"`），不做嵌套
- 边类型固定五种：`defines` / `declares` / `imports` / `references` / `includes`
- 位置信息精确到 `file:line:col`
- 每条 provenance 记录带 `confidence`：`"evaluated"` | `"static"`
- `defines` 边带 `priority`（`mkForce`=50，默认=100，`mkDefault`=1000，`mkOverride N`=N）与 `winner` 布尔值
- `packages` 节点类型已预留，填充前不得移除

### priority 重建规则（静态层语义）

| 包装 | priority |
| ---- | -------- |
| `lib.mkForce` | 50 |
| `lib.mkOverride N` | N |
| 无包装（裸赋值） | 100 |
| `lib.mkDefault` | 1000 |

数值越小越优先，与 NixOS 模块系统 `lib.mkOverride` 语义一致，不得自行发明。

### 公共 API

`crates/snowtrace/src/lib.rs` 的导出项即公共 API，遵循 semver。新增公共函数必须在 crate 级文档中说明。

## 分析边界（写死，不得越界实现）

- **不做** Nix partial evaluator：静态层深度封顶于「import 图 + 模块集合推导 + 常量路径折叠」；`mkIf` 条件只记录原文表达式字符串（v0.1）/做简化符号比较（v0.2），不做 SAT 求解
- **不做**语义互斥知识库（如 nginx/caddy 抢端口这类需要领域知识的冲突）
- **probe 不导出 option 的值**，只导元数据（`loc`/`files`/`default`/`highestPrio`/`isDefined`）；值由静态层推导或按需惰性 eval
- 不可序列化值（derivation/function）用 `builtins.typeOf` 占位，不得强行序列化

## 测试约定

- `tests/fixtures/` 按场景组织：每个 fixture 是一个最小可求值的 flake 或模块集合，覆盖：基础 override 链、`mkIf` 条件、动态 import、Snowveil 布局、eval 失败降级
- probe 相关测试允许跳过（无 nix 环境时），但静态层测试必须全平台可跑
- `tests/probe/` 保存探针实验复现用例（`lib.evalModules` 最小实验），修改 probe 逻辑前先跑通复现用例

## 发布与自动化

- 提交信息遵循 **Conventional Commits**（release-please 依赖其生成 changelog 与版本号）
- 版本发布全自动：release-please 开 release PR → 合并后打 tag → 更新 `CHANGELOG.md` 与 Cargo 版本。**不允许手工编辑 CHANGELOG.md**
- dependabot 每周检查 cargo 与 github-actions 依赖；flake.lock 由 update-flake-lock workflow 每周自动开 PR
- 破坏性变更提交用 `feat!:` / `fix!:` 或 footer `BREAKING CHANGE:`，会触发 major 版本

## 许可证

MIT
