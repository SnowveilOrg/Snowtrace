# 求值探针实验记录（M0 spike）

本目录保存 M0 探针实验的复现用例与结论。实验样本：`~/athena-nix`（真实多主机 flake，
host: `live-image`，15,661 个叶子 option）。实验日期：2026-12-01。

## 结论汇总

### ✅ 已验证可行

| 假设 | 结果 |
| ---- | ---- |
| `extendModules` 注入 probe 模块 | ✅ 可行，注入的 option 在 options 树可见 |
| 主机枚举 `nix eval .#nixosConfigurations --apply builtins.attrNames` | ✅ 0.4s |
| options walk（枚举全部叶子路径） | ✅ 1.9s / 15,661 叶子，远低于 30s 目标 |
| merge 冲突错误可被 `tryEval` 捕获 | ✅ `tryEval` 边界有效（针对叶子级求值） |
| 分块物化 + 毒叶子隔离 | ✅ 含毒批次 1.7s 完成，毒叶子数据完整提取 |

### ⚠️ 关键设计约束（必须进架构）

1. **`--impure` 是硬性要求**：真实配置常 import `/etc/nixos/hardware-configuration.nix`
   绝对路径，pure eval 直接拒绝。同时 `--apply` 表达式不能引用外部文件，
   probe 表达式必须**完全内联**进命令行。

2. **definitions 内容不可触碰**：`attrs.definitions` / `definitionsWithLocations`
   的元素强制（哪怕只是 `builtins.length` 的列表 spine）会引发
   "expected a set but found null" 错误，且**逃逸 tryEval**——定义值在 merge 后
   保留的 thunk 结构在强制时爆炸。可用字段白名单：
   `files`（字符串列表）/`highestPrio`/`isDefined`/`typeName`/`declPos`。

3. **整体物化必炸，分块物化是唯一正确架构**：单进程 walk 全部叶子时，
   任何一个毒 thunk 都会炸掉整个 JSON 序列化（lazy 假象：不强制就不炸，
   但 `--json` 最终一定强制）。正确流程：

   ```text
   pass 1: walk 枚举叶子路径（便宜、安全，1.9s）
   pass 2: 按 ~500 叶子一批逐批物化（单 eval 进程）
   pass 3: 失败的批自动二分细化到单叶子，毒叶子标记 eval_error
   ```

4. **host 级失败隔离必须**：`athena-nix` 三个 host 中两个引用本机不存在的
   `/etc/nixos/hardware-configuration.nix`——跨机器配置是常态，单 host
   probe 失败不得影响其他 host。

5. **真实配置自带冲突样本**：`live-image` 的 `system.stateVersion` 存在
   同 priority (100) 重复定义（`installation-cd-base.nix` vs `nixos/hosts`），
   nix eval 本身只在**值被强制时**报错——静态层必须能独立发现它。

### 数值结论

- 单 host 全量 probe 预估成本：路径枚举 ~2s + 分块物化 ~10-30s（15k 叶子，
  取决于批大小与 nix eval 启动开销是否可复用求值缓存）
- **大型 host 实测待 M1 后补**：`live-image` 是最小 ISO 配置，桌面级 host
  （5 倍叶子规模）的 walk 开销需要在实现期复测。

## 复现方式

以下命令在任意 flake 配置仓库内执行（host 名替换为实际值）：

```bash
# 1. 主机枚举
nix eval .#nixosConfigurations --apply builtins.attrNames --json

# 2. extendModules 烟测 + 顶层分支计数（inlined probe，注意 --impure）
nix eval --impure .#nixosConfigurations.<host> --json --apply '
hosts: {
  extendWorks = hosts ? extendModules;
  topLevelCount = builtins.length (builtins.attrNames hosts.options);
}'

# 3. 单叶子解剖（观察毒丸 option 的字段行为）
nix eval --impure .#nixosConfigurations.<host> --json --apply '
hosts: let
  try = v: let r = builtins.tryEval (builtins.deepSeq v v);
           in if r.success then r.value else "EVAL_ERROR";
  opt = hosts.options.system.stateVersion;
in {
  files = try (opt.files or []);
  highestPrio = try (opt.highestPrio or null);
  definitionsCount = try (builtins.length (opt.definitions or []));
}'
```

`chunked-probe.py` 保存完整的分块物化参考实现（Python 驱动版，
Rust 实现时翻译为库代码）。

---

## M3 补充实验结论（Rust 移植时发现的新事实）

Python spike 掩盖的三类批失败根因，Rust 移植时暴露（serde 类型校验是照妖镜）：

1. **`declPos` 的 `line`/`file` 可为 `null`**
   `p.line or 0` 只在属性**缺失**时生效,null 值原样通过。
   Python 的 json 无类型校验所以从未暴露;Rust serde 反序列化整批失败,
   导致批级联二分、无辜叶子被误标毒叶子(204 vs 真实 6)。
   **教训:probe JSON 的所有字段都必须按可空处理。**

2. **并行批的 flake fetch 锁竞争**
   6 路并行 `nix eval` 同时 fetch 同一 `git+file://` input 时偶发
   "fetching git input" 整批失败——基础设施问题而非叶子问题。
   **对策:probe 前先用轻量 eval 预热缓存;偶发失败重试一次。**
   毒 thunk 是确定性的,重试无额外损失。

3. **串行递归二分是墙钟瓶颈**
   200 叶批二分到单叶子需 8 轮 × ~4s ≈ 30s,且串行。
   **对策:失败批对半切开后重新投入并行队列(迭代细化),
   与其他批物化并行。**

修正后全量验证(live-image):**15,655/15,661 叶子物化,6 毒叶子与
spike 名单完全一致**(hardware.nvidia.gsp.enable / hardware.nvidia.open /
meta.maintainers / services.dawarich.redis.host /
services.immich.redis.host / services.nagios.cgiConfigFile),
物化 ~81s。

## 交叉验证语义发现（merge 层）

- **同优先级定义不互相覆盖**:`system.stateVersion` 在两个模块同为
  priority 100,probe 的 highestPrio=100,两者都是赢家——
  NixOS merge 语义下同优先级定义对可合并类型合并,对不可合并类型报错。
  winner 语义必须允许多个 true(同优先级时)。
- winner mismatch(静态预测与 probe highestPrio 不一致)是**特性而非
  缺陷**:它精确指出了静态层看不到的外部定义(nixpkgs 侧/inline 模块)。
