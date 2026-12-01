#!/usr/bin/env python3
"""分块物化 probe 参考实现（M0 spike 验证版本）。

架构（Rust 实现时按此翻译为库代码）：
  pass 1: 单次 eval walk options 树，只枚举叶子路径（便宜、安全）
  pass 2: 按批物化叶子元数据，单 eval 进程内每叶子独立 tryEval 边界
  pass 3: 失败的批二分细化到单叶子，毒叶子标记 eval_error 不扩散

注意：--impure 是硬性要求（真实配置常 import 绝对路径），
probe 表达式必须完全内联（pure eval 禁止 --apply 引用外部文件）。
"""

import json
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor

INTERNAL_KEYS = [
    "_type", "loc", "files", "value", "default", "isDefined", "highestPrio",
    "type", "options", "declarations", "declarationPositions", "definitions",
    "definitionsWithLocations", "valueMeta", "__toString",
]

# pass 1：枚举叶子路径。整体不物化任何 option 元数据，因此不会因毒 thunk 崩溃。
ENUM_EXPR = r'''
hosts:
let
  internalKeys = [ "__INTERNAL__" ];
  walk = prefix: attrs:
    let keysR = builtins.tryEval (builtins.deepSeq (builtins.attrNames attrs) (builtins.attrNames attrs));
    in if !keysR.success then [ prefix ]
    else
      if (builtins.tryEval (attrs._type or null)).value or null == "option" then [ prefix ]
      else builtins.concatLists (builtins.map
        (k: let cR = builtins.tryEval attrs.${k}; in
          if !cR.success then [ (prefix + "." + k) ]
          else if builtins.isAttrs cR.value then walk (if prefix == "" then k else prefix + "." + k) cR.value
          else [])
        (builtins.filter (k: !builtins.elem k internalKeys) keysR.value));
in walk "" hosts.options
'''.replace('"__INTERNAL__"', " ".join(f'"{k}"' for k in INTERNAL_KEYS))

# pass 2：按路径列表逐叶子物化。每叶子独立 tryEval 边界：
# 毒叶子字段为 null 而不是炸掉整批。
CHUNK_EXPR = r'''
hosts:
let
  tryVal = v: let r = builtins.tryEval (builtins.deepSeq v v); in if r.success then r.value else null;
  nav = path:
    let
      parts = builtins.filter builtins.isString (builtins.split "\\." path);
      step = acc: k: if acc == null then null
                     else if !(builtins.isAttrs acc) then null
                     else (builtins.tryEval acc.${k}).value or null;
    in builtins.foldl' step hosts.options parts;
  extract = path:
    let opt = nav path;
    in {
      name = path;
      value =
        if opt == null then { missing = true; }
        else {
          files = tryVal (opt.files or []);
          highestPrio = tryVal (opt.highestPrio or null);
          isDefined = tryVal (opt.isDefined or false);
          typeName = tryVal ((opt.type or {}).name or null);
          defsCount = tryVal (builtins.length (opt.definitions or []));
          declPos = tryVal (map (p: if p == null then null else { file = p.file or "?"; line = p.line or 0; }) (opt.declarationPositions or []));
        };
    };
in builtins.listToAttrs (map extract __LEAVES__)
'''


def nix_eval(flake_ref, expr, timeout=280):
    result = subprocess.run(
        ["nix", "eval", "--impure", flake_ref, "--json", "--apply", expr],
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    if result.returncode != 0 or not result.stdout.strip():
        return None, result.stderr
    return json.loads(result.stdout), None


def enumerate_leaves(flake_ref):
    data, err = nix_eval(flake_ref, ENUM_EXPR)
    if data is None:
        raise RuntimeError(f"leaf enumeration failed: {(err or '')[-300:]}")
    return data


def materialize_chunk(flake_ref, paths):
    leaves = "[ " + " ".join(json.dumps(p) for p in paths) + " ]"
    expr = CHUNK_EXPR.replace("__LEAVES__", leaves)
    return nix_eval(flake_ref, expr)


def materialize_all(flake_ref, paths, batch_size=200):
    """pass 2+3：批量物化，失败批二分细化到单叶子。"""
    out = {}
    poisoned = []

    def recurse(batch):
        data, err = materialize_chunk(flake_ref, batch)
        if data is not None:
            out.update(data)
            return
        if len(batch) == 1:
            poisoned.append(batch[0])
            out[batch[0]] = {"eval_error": True}
            return
        mid = len(batch) // 2
        recurse(batch[:mid])
        recurse(batch[mid:])

    batches = [paths[i : i + batch_size] for i in range(0, len(paths), batch_size)]
    with ThreadPoolExecutor(max_workers=6) as pool:
        list(pool.map(recurse, batches))
    return out, poisoned


def main():
    host = sys.argv[1] if len(sys.argv) > 1 else "live-image"
    flake_ref = f".#nixosConfigurations.{host}"

    t0 = time.time()
    paths = enumerate_leaves(flake_ref)
    t1 = time.time()
    print(f"pass 1: {len(paths)} leaves enumerated in {t1 - t0:.1f}s")

    data, poisoned = materialize_all(flake_ref, paths)
    t2 = time.time()
    print(f"pass 2+3: {len(data)} leaves materialized in {t2 - t1:.1f}s, {len(poisoned)} poisoned")
    if poisoned:
        print("poisoned leaves:", poisoned[:10])

    out_path = f"probe-{host}.json"
    with open(out_path, "w") as f:
        json.dump(data, f, indent=1)
    print(f"written: {out_path}")


if __name__ == "__main__":
    main()
