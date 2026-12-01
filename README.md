# Snowtrace

Nix Configuration Intelligence —— 理解 Nix 配置实际依赖关系的分析引擎。

Nix 配置的很多问题不是写不出来，而是难以理解最终形成了什么结构：大型 Flake、多主机配置、Module 组合以及复杂依赖。Snowtrace 不是又一个 `nix eval` 的包装器，而是一套配置分析模型。

- **Dependency Graph**：构建配置依赖图——模块、Option、Package、Host
- **Option Provenance**：某个 option 为什么是这个值？追踪定义、override、default 来源，包括被 `mkForce` 压掉的定义
- **Conflict Analysis**：潜在配置冲突分析
- **Module Impact**：修改某个模块会影响哪些主机、Package、配置项
- **Configuration Graph**：将整个系统可视化为可交互的关系图

> 项目处于设计/早期开发阶段。设计方案见 [`docs/design.md`](./docs/design.md)，开发约定见 [`AGENTS.md`](./AGENTS.md)。

## 安装

```bash
nix run github:SnowveilOrg/Snowtrace -- --help
```

## 使用（目标形态）

```bash
snowtrace analyze              # 构建配置依赖模型
snowtrace why services.nginx.enable   # 这个 option 为什么是这个值？
snowtrace graph --host myhost  # 模块依赖图
snowtrace report               # 生成单文件 HTML 交互报告
```

## 与 Snowveil 生态的关系

Snowtrace 核心引擎对任意 NixOS/Home Manager flake 有效，不依赖 Snowveil 框架；分析 Snowveil 布局仓库时额外提供目录语义标注。它同时作为库被 [Snowveil-CLI](https://github.com/SnowveilOrg/Snowveil-CLI) 依赖。

## 开发

```bash
nix develop
cargo test
```

详见 [`AGENTS.md`](./AGENTS.md)。

## 许可证

MIT
