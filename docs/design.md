# Snowtrace 设计方案

> Nix Configuration Intelligence —— 理解 Nix 配置实际依赖关系的分析引擎。

## 1. 定位与目标

Nix 配置的很多痛点不是写不出来，而是**难以理解最终形成了什么结构**：大型 flake、多主机、模块组合、复杂 option 合并。Snowtrace 不是又一个 `nix eval` 包装器，而是一套**配置分析模型**：

- **Dependency Graph**：模块、Option、Package、Host 的依赖图
- **Option Provenance**：某个 option 为什么是这个值——追踪定义、override、default 来源
- **Conflict Analysis**：潜在配置冲突分析（v0.2）
- **Module Impact**：修改某模块影响哪些主机/配置项（v0.3）
- **Configuration Graph**：可交互关系图可视化（v0.4）

### 分层定位（已决策）

```text
┌─────────────────────────────────────────────┐
│  消费者层                                     │
│  snowtrace CLI · HTML 报告 · Snowveil-CLI     │
├─────────────────────────────────────────────┤
│  增强层（可选）                                │
│  Snowveil 目录语义：role/host/user 归属标注    │
├─────────────────────────────────────────────┤
│  核心引擎（通用，不依赖 Snowveil）              │
│  静态分析层 + 求值探针层 → GraphIR             │
└─────────────────────────────────────────────┘
```

核心引擎对**任意 NixOS/HM flake** 有效；分析 Snowveil 仓库时增强层额外标注目录语义。库优先架构：`snowtrace` crate 是库，CLI 只是其前端之一；Snowveil-CLI 依赖该库，`graph`/`why` 等命令变为薄封装，消灭重复造轮子。

## 2. 核心技术事实（探针实验已验证）

通过 `lib.evalModules` 最小实验验证（见 `tests/probe/` 的复现用例）：

| 事实 | 影响 |
| ---- | ---- |
| `options.<x>.definitionsWithLocations` 存在，含真实文件路径 | 赢家 provenance 可由求值层免费获得 ✅ |
| **被 `mkOverride`/`mkForce` 压掉的定义在 merge 后消失**，只剩赢家 | 败者重建必须靠静态层——这是 Snowtrace 相对 `nixos-option` 的核心差异化 ✅ |
| option 暴露 `highestPrio`（`mkForce` = 50） | 可感知 priority 竞争的存在 |
| 每条定义仅暴露 `{file, value}`，无 priority 字段 | 完整 override 链的 priority 必须静态解析 `mkOverride N` 字面量重建 |

**结论：混合架构是必需的，而非可选。**

## 3. 混合分析架构

### 3.1 静态分析层（主干）

基于 **rnix**（rowan-based、容错、保留 trivia）解析，中档深度：

- **逐文件提取**：imports 列表、options 声明（`options.x.y = mkOption`）、config 赋值（`config.x.y = ...` 及顶层简写）、`config.x` 引用、`mkOverride`/`mkForce`/`mkIf` 包装识别
- **import 图解析**：递归解析静态路径 import；`lib.optional cond path` 记录为条件边不展开；`let` 绑定的常量路径做常量折叠
- **定义点提取**：每个 `config` 赋值记录文件、行列、priority（`mkOverride N` 字面量 / `mkForce` = 50 / 默认 100 / `mkDefault` = 1000）、`mkIf` 条件**原文表达式字符串**（v0.1 不求值，v0.2 符号化）
- 模块参数透传：识别 `{ config, lib, pkgs, ... }:` 形参中实际使用的参数

明确不做：跨文件一般性常量传播、任意表达式求值（那是 partial evaluator，v0.x 不碰）。

### 3.2 求值探针层（增强）

- **主机枚举**：`nix eval <flake>#nixosConfigurations --apply builtins.attrNames --json`（对 `homeConfigurations` 同理）
- **probe 注入**：对 `nixosConfigurations.<host>` 使用 `extendModules` 注入 probe 模块（已验证可行），walk options 树，只抽取**叶子元数据**（白名单字段：`files`/`highestPrio`/`isDefined`/`typeName`/`declPos`）
  - **不抽取值本身**（值由静态层推导或按需惰性 eval 补）
  - **`definitions` 系列字段禁止触碰**——spike 证实其元素强制会引发逃逸 tryEval 的错误
  - `default` 提取在 spike 中证实不稳定，v0.1 由静态层从源码提取 default 表达式
- **实现方式**：`nix eval --impure --json --apply '<expr>'`（impure 是硬约束），expression 完全内联；三段式分块架构见 spike 结论
- **降级**：probe 失败（eval 错误、无网络、cross 架构）自动降级为纯静态模式，IR 中对应字段 `confidence` 降级标注；单 host probe 失败不影响其他 host

**Spike 结论（M0 已完成，2026-12-01，样本 athena-nix/live-image，15,661 叶子）**：

1. ✅ probe 开销：叶子路径枚举 1.9s；全量物化 ~54s（6 并发分块）——超出 30s 目标但可接受，优化空间明确（批大小/并发调优）
2. ✅ throw 规避策略已定型为**三段式架构**（单进程全量物化根本性不可行，毒 thunk 逃逸 tryEval）：
   - pass 1：单 eval 进程枚举叶子路径（便宜、安全）
   - pass 2：按 ~200 叶子/批并发物化，每批独立 `nix eval` 进程（进程是唯一能隔离毒 thunk 的边界）
   - pass 3：失败批二分细化到单叶子，毒叶子标记 `eval_error` 不扩散
3. ⏳ rnix 容错率抽测待 M1 脚手架后执行（需要 Rust 工具链）

**已验证的硬性约束**（详见 `tests/probe/README.md`）：

- probe 必须 `--impure`（真实配置 import 绝对路径是常态），probe 表达式必须完全内联
- `definitions`/`definitionsWithLocations` 的元素**不可触碰**——强制即引发不可捕获错误（nixpkgs 常见毒 option：`hardware.nvidia.*`/`meta.maintainers`/`*.redis.host`）
- 可用字段白名单：`files`/`highestPrio`/`isDefined`/`typeName`/`declPos`
- host 级失败隔离必须（跨机器配置引用本机不存在的文件是常态）
- 参考实现与复现用例：`tests/probe/chunked-probe.py`

### 3.3 GraphIR —— 核心数据契约

版本化中间表示，库的统一输出，CLI/HTML/sv-cli 共同消费。**schema v1 即冻结，只允许向后兼容演进**。

```jsonc
{
  "schema_version": 1,
  "flake": { "path": "...", "inputs_resolved": true },
  "nodes": {
    "options": {
      "services.nginx.enable": {
        "declared_in": [{ "module": "...", "file": "...", "line": 12 }],
        "type": "boolean",
        "default": { "value": false, "confidence": "evaluated" }
      }
    },
    "modules": {
      "hosts/myhost/default.nix": { "kind": "config", "side": "nixos" }
    },
    "hosts": {
      "myhost": { "system": "x86_64-linux", "source": "eval" }
    }
    // "packages": {} —— v1 schema 预留，v0.1 不填充
  },
  "edges": [
    {
      "kind": "defines",            // module 给 option 赋值
      "from": "modules/nginx.nix",
      "to": "services.nginx.enable",
      "file": "modules/nginx.nix", "line": 8, "col": 3,
      "priority": 100,               // mkOverride N 重建；mkForce=50, 默认=100, mkDefault=1000
      "condition_raw": "cfg.enable", // mkIf 条件原文，v0.1 不求值
      "winner": true,                // 求值层确认的赢家；败者=false
      "confidence": "evaluated"      // "evaluated" | "static"
    },
    { "kind": "declares",   "from": "...", "to": "<option>" },
    { "kind": "imports",    "from": "...", "to": "<module>", "conditional": false },
    { "kind": "references", "from": "...", "to": "<option>" },  // config.x 读取
    { "kind": "includes",   "from": "<host>", "to": "<module>" }
  ]
}
```

设计要点：

- option 用**扁平路径 key**，嵌套结构由消费端重建
- 位置信息精确到 **file:line:col**（rnix 给字符偏移，行列自算）——provenance 的命根子
- 每条 provenance 记录带 `confidence` 字段：`evaluated`（probe 确认）/ `static`（纯静态推断）
- `winner` 字段是核心卖点：求值层标赢家，静态层补全败者，合并后呈现完整 override 链

## 4. 功能路线图

### v0.1 —— Option Provenance + 基础 Dependency Graph（灵魂功能）

CLI 命令（草案）：

```text
snowtrace analyze [path]          # 构建 GraphIR（--no-eval 强制纯静态）
snowtrace why <option> [--host H] # 完整 provenance：default、所有定义点、
                                  # override 链、谁赢了、谁被压死、条件
snowtrace graph [--host H]        # 模块/主机依赖图（--json / --dot）
snowtrace report                  # 生成单文件 HTML 报告（v0.1 可为简化版）
```

`why` 的输出形态（核心价值示例）：

```text
services.nginx.enable = true

  default: false
    declared at modules/nginx.nix:12

  definitions (按 priority 排序):
  ✓ true          priority 50  (mkForce)   hosts/myhost/default.nix:8    ← 生效
  ✗ true          priority 100             modules/nginx.nix:20          ← 被 mkForce 覆盖
  ✗ false         priority 1000 (mkDefault) modules/defaults.nix:5       ← 被覆盖

  condition: config.services.web.enable (原文, 未求值)
```

### v0.2 —— Conflict Analysis

范围（边界已画死）：

- **死定义检测**：被更高 priority 完全压死、无任何条件路径生效的定义（nix eval 静默不报，静默坑）
- **简化条件冲突**：两个定义被 `mkIf` 条件保护，做**字面/简化符号比较**（相同条件、明显互补条件），不做 SAT 求解
- 同 priority 不同值的求值期致命冲突：仅做呈现增强（eval 本身已报错，增量价值在定位与解释）
- **明确排除**：语义互斥（nginx/caddy 抢 80 端口之类需要领域知识的）——文档写死不做

前置依赖：`mkIf` 条件符号化（静态层深档能力）。

### v0.3 —— Module Impact

`module X 变更 → 影响哪些 host/option/package`：依赖图反向遍历 + references 边。

### v0.4 —— Configuration Graph 可视化

单文件自包含 HTML 报告，前端库嵌入（cytoscape.js 或 d3 级联力导图，发布前选型 spike），规模控制靠按 host/side 过滤 + 模块聚合。不引入常驻 server。

## 5. 工程规划

### 里程碑

| 里程碑 | 内容 |
| ------ | ---- |
| M0 | 技术 spike：probe 开销实测 / throw 规避 / rnix 容错抽测（阻塞所有后续）✅ |
| M1 | 仓库脚手架：flake.nix、Cargo workspace（lib+bin）、CI 全绿 ✅ |
| M2 | 静态分析层：rnix 解析 + import 图 + 定义点提取 ✅ |
| M3 | 求值探针层 + IR 合并 + confidence 标注 ✅（新增三个 spike 未暴露事实，见 `tests/probe/README.md`） |
| M4 | CLI：`analyze` / `why` / `graph` + 单文件 HTML 报告 ✅ → **v0.1 发布** |
| M5+ | 按路线图迭代；sv-cli 接入在 v0.1 稳定后启动 |

### v0.1 实测数据（athena-nix live-image）

- probe: 15,661 叶子枚举 1.9s，物化 ~81s（6 并发/批 200），毒叶子 6 个与 spike 名单一致
- 静态层: 66 模块闭包 / 199 options / 270 defines / 127 includes 边
- 合并后: 224 边升级 evaluated，138 个 nixpkgs 声明位置补充入 IR
- winner 语义修正：同优先级并列皆为赢家（merge 语义），v0.2 再做条件互斥冲突分析

### 仓库结构（目标形态）

```text
.
├── flake.nix                 # package + devShell + checks
├── Cargo.toml                # workspace
├── crates/
│   ├── snowtrace/            # 核心库：IR、静态分析、probe、合并
│   └── snowtrace-cli/        # CLI 前端（clap）
├── docs/                     # VitePress 文档 + design.md
├── locales/                  # en.yml / zh-CN.yml
├── tests/
│   ├── fixtures/             # 各类 Nix 配置样本（含 Snowveil 布局）
│   └── probe/                # 探针实验复现用例
└── .github/workflows/        # ci / release-please / update-flake-lock
```

### 缓存策略

输入指纹（flake.lock hash + 源文件 mtime/hash）→ GraphIR 缓存于 `~/.cache/snowtrace/`；probe 结果单独缓存（probe 最贵）。`analyze` 默认增量，`--refresh` 强制全量。

## 6. 发布与自动化

- **release-please**（`release-type: rust`）：conventional commits 驱动，自动维护 CHANGELOG.md 与 Cargo 版本，发 PR 合并后打 tag。家族首个引入自动化发布链的项目（Snowveil/Snowveil-CLI 均为手工 changelog）。
- 二进制分发：v0.1 仅 `nix run`；cargo-dist/cargo-binstall 后期再议。

### 三类依赖的更新者

dependabot 的包生态列表**不支持 Nix**（flake.lock 是哈希快照，必须走 `nix flake update` 的求值/获取逻辑，不是文本解析能处理的），因此依赖治理由三个角色分工：

| 依赖类型 | 更新者 | 风险等级 |
| -------- | ------ | -------- |
| Cargo crates（库依赖） | dependabot | 低——单库升级 |
| GitHub Actions（SHA 钉死） | dependabot | 低 |
| `flake.lock`（nixpkgs 等全部 inputs） | update-flake-lock workflow（周一） | **高——动的是整个开发环境** |

flake.lock 一次滚动同时更新：rustc/cargo 工具链本体（可能引入新 clippy lint 导致 CI 转红、MSRV 漂移）、statix/nixfmt/deadnix、文档 nodejs、cargo 依赖的 native 构建环境（openssl 等）。推论：

1. **CI 的所有 Rust 命令必须走 `nix develop --command`**，保证 CI 与 devShell 使用同一份 flake.lock 钉死的工具链，禁止用系统 Rust——否则「本地能过 CI 挂」会成为日常。
2. **M1 脚手架决策项**：考虑用 `fenix`/`rust-overlay` 将 rust 工具链作为独立 flake input 锚定稳定版，与 nixpkgs 滚动解耦，避免编译器版本随 nixpkgs 漂移。
3. update-flake-lock 的 PR 必须 CI 全绿才合入，不允许绕过。

## 7. 明确不做的

- 不做配置生成器/脚手架（那是 Snowveil/Snowveil-CLI 的领域）
- 不做语义互斥的领域知识库（v0.2 边界）
- 不做 Nix partial evaluator（静态层中档深度封顶，超出部分一律标注"未求值"）
- v0.x 不做常驻 LSP server（但 IR 设计不排斥未来包装为 LSP）
