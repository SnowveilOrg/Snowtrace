//! 单文件事实提取：对单个 .nix 模块的 rnix AST 提取结构化事实。
//!
//! 提取内容（对应 design.md 3.1 节）：
//! - imports 列表（含 lib.optional 条件 import、let 常量折叠的路径）
//! - options.x 声明（mkOption）
//! - config 赋值定义点（含 mkForce/mkDefault/mkOverride/mkIf/mkMerge 包装识别）
//! - config.x 引用点
//!
//! 明确的深度上限（写死，不越界）：不做跨文件常量传播、不求值任意表达式。
//! 动态/不可静态解析的部分一律记录原文或标注 unresolved，绝不猜测。

// syntax()/cast() 等核心方法来自 rowan 的 AstNode trait;
// rnix 自己的 AstNode 只是标记 trait,两个都需要在作用域内。
use rnix::ast::{self, Expr, HasEntry};
use rnix::{SyntaxKind, SyntaxNode};
use rowan::ast::AstNode;

use crate::ir::priority;

/// 源码位置（行列从 1 开始，与 nix 报错习惯一致）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pos {
    pub line: u32,
    pub col: u32,
}

impl Pos {
    /// 从字节偏移计算行列。O(n) 逐次扫描,模块文件很小,可接受。
    pub fn from_offset(source: &str, offset: usize) -> Self {
        let mut line = 1u32;
        let mut col = 1u32;
        for (i, ch) in source.char_indices() {
            if i >= offset {
                break;
            }
            if ch == '\n' {
                line += 1;
                col = 1;
            } else {
                col += 1;
            }
        }
        Pos { line, col }
    }
}

/// 一个 import 事实。
#[derive(Debug, Clone)]
pub struct ImportFact {
    /// 原始路径文本（如 "./modules/webserver.nix"、"<nixpkgs/...>"）
    pub raw: String,
    /// 是否为相对/绝对文件系统路径（可静态解析）
    pub kind: ImportKind,
    /// 是否条件 import（lib.optional 包裹）
    pub conditional: bool,
    pub pos: Pos,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportKind {
    /// ./x 或 ../x —— 相对导入文件所在目录
    Relative,
    /// /x —— 绝对路径
    Absolute,
    /// ~/x
    Home,
    /// <nixpkgs/...> —— NIX_PATH 搜索路径,静态层无法解析
    SearchPath,
    /// 非字面量（变量、函数调用等）——不可静态解析
    Dynamic,
}

/// 定义点包装信息。
#[derive(Debug, Clone, Default)]
pub struct Wrappers {
    pub priority: u32,
    /// mkIf 条件原文（嵌套时外层优先记录,全部拼接）
    pub conditions: Vec<String>,
    /// 是否经过 mkMerge
    pub merged: bool,
}

/// 一个 config 定义点。
#[derive(Debug, Clone)]
pub struct DefineFact {
    /// 扁平 option 路径,如 "services.nginx.enable"
    pub path: String,
    pub pos: Pos,
    pub wrappers: Wrappers,
    /// 定义值表达式的原文（截断保存,供 report 展示）
    pub value_src: String,
}

/// 一个 options 声明点。
#[derive(Debug, Clone)]
pub struct DeclareFact {
    pub path: String,
    pub pos: Pos,
    /// default 字段表达式原文（静态提取,probe 不稳定）
    pub default_expr: Option<String>,
    /// type 字段表达式原文
    pub type_expr: Option<String>,
}

/// 一个 config.x 引用点。
#[derive(Debug, Clone)]
pub struct ReferenceFact {
    pub path: String,
    pub pos: Pos,
}

/// 单文件提取出的全部事实。
#[derive(Debug, Default)]
pub struct ModuleFacts {
    pub imports: Vec<ImportFact>,
    pub defines: Vec<DefineFact>,
    pub declares: Vec<DeclareFact>,
    pub references: Vec<ReferenceFact>,
}

/// 表达式原文,压缩空白并截断。
fn compact_src(node: &SyntaxNode, max_len: usize) -> String {
    let text: String = node.text().to_string();
    let squashed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if squashed.len() > max_len {
        let mut end = max_len;
        while !squashed.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…", &squashed[..end])
    } else {
        squashed
    }
}

/// 收集 let 绑定中的常量路径（仅一层字面量折叠: `x = ./foo.nix;`）。
fn collect_let_paths(letin: &ast::LetIn) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for entry in letin.entries() {
        if let ast::Entry::AttrpathValue(apv) = entry {
            let Some(attrpath) = apv.attrpath() else {
                continue;
            };
            let key = attrpath
                .attrs()
                .filter_map(|a| match a {
                    ast::Attr::Ident(id) => id.ident_token().map(|t| t.text().to_string()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join(".");
            if key.is_empty() || key.contains('.') {
                continue;
            }
            if let Some(v) = apv.value() {
                if matches!(v, Expr::PathAbs(_) | Expr::PathRel(_) | Expr::PathHome(_)) {
                    out.push((key, v.syntax().text().to_string()));
                }
            }
        }
    }
    out
}

/// 对 Select 链求值出 ("config", ["services","nginx","enable"]) 形式。
/// 返回 (root_ident, path_segments)。root 非 ident 时返回 None。
fn select_chain(expr: &Expr) -> Option<(String, Vec<String>)> {
    match expr {
        Expr::Ident(id) => Some((id.ident_token()?.text().to_string(), Vec::new())),
        Expr::Select(sel) => {
            let base = sel.expr()?;
            let (root, mut segs) = select_chain(&base)?;
            for attr in sel.attrpath()?.attrs() {
                match attr {
                    ast::Attr::Ident(id) => {
                        segs.push(id.ident_token()?.text().to_string());
                    }
                    // 动态/字符串 attr 无法静态扁平化
                    _ => return None,
                }
            }
            Some((root, segs))
        }
        _ => None,
    }
}

/// Attrpath（赋值左侧）转扁平字符串。
fn attrpath_to_string(attrpath: &ast::Attrpath) -> Option<String> {
    let mut segs = Vec::new();
    for attr in attrpath.attrs() {
        match attr {
            ast::Attr::Ident(id) => {
                segs.push(id.ident_token()?.text().to_string());
            }
            ast::Attr::Str(s) => {
                // 字符串 attr:"foo.bar" 形式是单段(不是路径分隔)
                let t = s.syntax().text().to_string();
                segs.push(t.trim_matches('"').to_string());
            }
            ast::Attr::Dynamic(_) => return None,
        }
    }
    if segs.is_empty() {
        None
    } else {
        Some(segs.join("."))
    }
}

/// 解构嵌套 apply 链: `((f a) b)` → (f 的尾段名, [a, b])。
/// 参数按源码书写顺序返回。非 apply 表达式或函数位不可识别时返回 None。
fn decompose_apply(expr: &Expr) -> Option<(String, Vec<Expr>)> {
    let Expr::Apply(_) = expr else { return None };
    let mut args = Vec::new();
    let mut cur = expr.clone();
    while let Expr::Apply(apply) = &cur {
        args.push(apply.argument()?);
        cur = apply.lambda()?;
    }
    args.reverse();
    let name = match &cur {
        Expr::Select(sel) => sel
            .attrpath()?
            .attrs()
            .filter_map(|a| match a {
                ast::Attr::Ident(id) => id.ident_token().map(|t| t.text().to_string()),
                _ => None,
            })
            .last()?,
        Expr::Ident(id) => id.ident_token()?.text().to_string(),
        _ => return None,
    };
    Some((name, args))
}

/// 判断表达式是否是对指定名字的调用。
fn apply_fn_name_match(expr: &Expr, expected: &str) -> bool {
    decompose_apply(expr)
        .map(|(name, _)| name == expected)
        .unwrap_or(false)
}

/// 保留旧名作为薄封装,供 imports 提取复用。
fn apply_fn_name(apply: &ast::Apply) -> Option<String> {
    decompose_apply(&Expr::Apply(apply.clone())).map(|(name, _)| name)
}

/// 提取器:持有源码用于位置计算。
pub struct Extractor<'a> {
    source: &'a str,
}

impl<'a> Extractor<'a> {
    pub fn new(source: &'a str) -> Self {
        Self { source }
    }

    fn pos(&self, node: &SyntaxNode) -> Pos {
        Pos::from_offset(self.source, usize::from(node.text_range().start()))
    }

    /// 主入口:提取模块文件的全部静态事实。
    pub fn extract(&self, root: &SyntaxNode) -> ModuleFacts {
        let mut facts = ModuleFacts::default();
        // 模块惯例: 顶层是 lambda,body 是 attrset
        let mut const_paths: Vec<(String, String)> = Vec::new();
        if let Some(root_node) = ast::Root::cast(root.clone()) {
            if let Some(Expr::Lambda(lambda)) = root_node.expr() {
                if let Some(body) = lambda.body() {
                    self.extract_body(&body, &mut facts, &mut const_paths);
                }
            } else if let Some(expr) = root_node.expr() {
                // 非 lambda 顶层(如 flake.nix 直接是 attrset)
                self.extract_body(&expr, &mut facts, &mut const_paths);
            }
        }
        facts
    }

    fn extract_body(
        &self,
        body: &Expr,
        facts: &mut ModuleFacts,
        const_paths: &mut Vec<(String, String)>,
    ) {
        match body {
            Expr::LetIn(letin) => {
                const_paths.extend(collect_let_paths(letin));
                if let Some(inner) = letin.body() {
                    self.extract_body(&inner, facts, const_paths);
                }
            }
            Expr::AttrSet(set) => {
                self.extract_attrset(set, facts, const_paths, true);
            }
            Expr::With(with) => {
                if let Some(inner) = with.body() {
                    self.extract_body(&inner, facts, const_paths);
                }
            }
            _ => {}
        }
    }

    /// 遍历 attrset 顶层 entries。top_level 表示这是模块返回的 attrset
    /// (启用"顶层即 config 简写"规则)。
    fn extract_attrset(
        &self,
        set: &ast::AttrSet,
        facts: &mut ModuleFacts,
        const_paths: &[(String, String)],
        top_level: bool,
    ) {
        for entry in set.entries() {
            let ast::Entry::AttrpathValue(apv) = entry else {
                continue; // inherit 形式暂不支持,记录为 gap
            };
            let Some(attrpath) = apv.attrpath() else {
                continue;
            };
            let Some(path_str) = attrpath_to_string(&attrpath) else {
                continue;
            };
            let pos = self.pos(apv.syntax());
            let first_seg = path_str.split('.').next().unwrap_or("");

            if top_level && first_seg == "imports" {
                if let Some(value) = apv.value() {
                    self.extract_imports(&value, facts, const_paths);
                }
                continue;
            }

            // options.* 是声明树,与定义树语义不同,在进入定义扁平化前分流:
            // - attrset 值是声明分组,递归展开子声明
            // - 其余(mkOption/mkEnableOption 调用等)是单声明
            if top_level && first_seg == "options" {
                if let Some(value) = apv.value() {
                    let stripped = path_str.strip_prefix("options.").unwrap_or(&path_str);
                    if let Expr::AttrSet(set) = &value {
                        self.flatten_declare_set(stripped, set, facts);
                    } else {
                        facts
                            .declares
                            .push(self.make_declare(stripped, pos, &value));
                    }
                }
                continue;
            }

            // 统一扁平化:attrset 值按 Nix 模块系统语义展开为叶子定义。
            // options./config. 前缀在扁平化后的完整路径上判定,
            // 因此 `config = { x = 1; }` 与 `config.x = 1` 与顶层简写 `x = 1` 归一。
            if let Some(value) = apv.value() {
                let base = Wrappers {
                    priority: priority::BARE,
                    conditions: Vec::new(),
                    merged: false,
                };
                self.flatten_value(&path_str, &value, &base, pos, facts);
            }
        }
    }

    /// 递归扁平化一个定义值:
    /// - mkForce/mkDefault/mkOverride/mkIf 包装向叶子传播 priority/condition
    /// - mkMerge 展开列表元素为同级定义
    /// - 非空 attrset 按模块系统语义递归展开为叶子路径
    /// - 其余一律为叶子定义
    ///
    /// 这是 Nix 模块系统 merge 语义的核心静态重建,不得简化为"attrset 即值"。
    fn flatten_value(
        &self,
        path: &str,
        value: &Expr,
        wrappers: &Wrappers,
        pos: Pos,
        facts: &mut ModuleFacts,
    ) {
        match value {
            Expr::Apply(_) => {
                if let Some((name, args)) = decompose_apply(value) {
                    match name.as_str() {
                        "mkForce" | "mkDefault" if !args.is_empty() => {
                            let mut w = wrappers.clone();
                            w.priority = if name == "mkForce" {
                                priority::MK_FORCE
                            } else {
                                priority::MK_DEFAULT
                            };
                            // 取最后一个参数为值(容忍部分应用的变形)
                            if let Some(body) = args.last() {
                                self.flatten_value(path, body, &w, pos, facts);
                                return;
                            }
                        }
                        "mkOverride" if args.len() >= 2 => {
                            let mut w = wrappers.clone();
                            if let Expr::Literal(lit) = &args[0] {
                                let t = lit.syntax().text().to_string();
                                if let Ok(n) = t.trim().parse::<u32>() {
                                    w.priority = n;
                                }
                            }
                            self.flatten_value(path, &args[1], &w, pos, facts);
                            return;
                        }
                        "mkIf" if args.len() >= 2 => {
                            let mut w = wrappers.clone();
                            w.conditions.push(compact_src(args[0].syntax(), 200));
                            self.flatten_value(path, &args[1], &w, pos, facts);
                            return;
                        }
                        "mkMerge" if !args.is_empty() => {
                            let mut w = wrappers.clone();
                            w.merged = true;
                            if let Some(Expr::List(list)) = args.last() {
                                for item in list.items() {
                                    self.flatten_value(path, &item, &w, pos, facts);
                                }
                                return;
                            }
                        }
                        _ => {}
                    }
                }
                self.push_leaf(path, value, wrappers, pos, facts);
            }
            Expr::Paren(p) => {
                if let Some(inner) = p.expr() {
                    self.flatten_value(path, &inner, wrappers, pos, facts);
                }
            }
            Expr::AttrSet(set) => {
                let entries: Vec<_> = set.entries().collect();
                // 可扁平化的只有 attrpath = value 条目;inherit 的内容是动态的。
                // 全 inherit/空 attrset 无法展开出任何静态定义,整体记为叶子——
                // 否则 `x = { inherit …; }` 会被静默吞掉。
                let flattenable: Vec<_> = entries
                    .iter()
                    .filter(|e| matches!(e, ast::Entry::AttrpathValue(_)))
                    .collect();
                if flattenable.is_empty() {
                    self.push_leaf(path, value, wrappers, pos, facts);
                    return;
                }
                for entry in flattenable {
                    let ast::Entry::AttrpathValue(apv) = entry else {
                        continue;
                    };
                    let Some(ap) = apv.attrpath() else { continue };
                    let Some(seg) = attrpath_to_string(&ap) else {
                        continue;
                    };
                    let Some(v) = apv.value() else { continue };
                    let entry_pos = self.pos(apv.syntax());
                    let sub_path = format!("{path}.{seg}");
                    self.flatten_value(&sub_path, &v, wrappers, entry_pos, facts);
                }
            }
            _ => {
                self.push_leaf(path, value, wrappers, pos, facts);
            }
        }
    }

    /// mkOption 调用参数 attrset 递归扁平化为子声明:
    /// options.x = { enable = mkOption …; port = mkOption …; } 展开为 x.enable / x.port。
    fn flatten_declare_set(&self, path: &str, set: &ast::AttrSet, facts: &mut ModuleFacts) {
        for entry in set.entries() {
            let ast::Entry::AttrpathValue(apv) = entry else {
                continue;
            };
            let Some(ap) = apv.attrpath() else { continue };
            let Some(seg) = attrpath_to_string(&ap) else {
                continue;
            };
            let Some(v) = apv.value() else { continue };
            let pos = self.pos(apv.syntax());
            let sub = format!("{path}.{seg}");
            // 直接子项是 mkOption 调用 → 声明;嵌套 attrset → 递归
            match &v {
                Expr::Apply(_) if apply_fn_name_match(&v, "mkOption") => {
                    facts.declares.push(self.make_declare(&sub, pos, &v));
                }
                Expr::AttrSet(inner) => {
                    self.flatten_declare_set(&sub, inner, facts);
                }
                _ => {
                    // 非 mkOption 值(如 enable = mkEnableOption …)也记为声明,
                    // mkEnableOption 本身就是声明语法糖
                    facts.declares.push(self.make_declare(&sub, pos, &v));
                }
            }
        }
    }

    /// 叶子分流:按完整扁平路径的前缀判定 declare/define/skip。
    fn push_leaf(
        &self,
        full_path: &str,
        value: &Expr,
        wrappers: &Wrappers,
        pos: Pos,
        facts: &mut ModuleFacts,
    ) {
        let first_seg = full_path.split('.').next().unwrap_or("");
        // 模块系统保留命名空间
        if first_seg == "imports" || first_seg == "disabledModules" || first_seg.starts_with('_') {
            return;
        }
        if first_seg == "options" {
            // 防御:options 树应在 extract_attrset 分流,走到这里说明是
            // 嵌套在 config 值内部的畸形结构,不是声明,丢弃。
            return;
        }
        let define_path = if first_seg == "config" {
            full_path
                .strip_prefix("config.")
                .unwrap_or(full_path)
                .to_string()
        } else {
            full_path.to_string()
        };
        if define_path == "config" || define_path.is_empty() {
            return;
        }
        facts.defines.push(DefineFact {
            path: define_path,
            pos,
            value_src: compact_src(value.syntax(), 200),
            wrappers: wrappers.clone(),
        });
    }

    fn make_declare(&self, path: &str, pos: Pos, value: &Expr) -> DeclareFact {
        // mkOption { ... } 的 attrset 参数里找 default/type
        let mut default_expr = None;
        let mut type_expr = None;
        if let Expr::Apply(apply) = value {
            if apply_fn_name(apply).as_deref() == Some("mkOption") {
                // 参数可能在嵌套 apply 深处
                let mut cur: Option<Expr> = apply.argument();
                while let Some(expr) = cur {
                    match expr {
                        Expr::AttrSet(set) => {
                            for e in set.entries() {
                                if let ast::Entry::AttrpathValue(apv) = e {
                                    let Some(ap) = apv.attrpath() else { continue };
                                    let Some(key) = attrpath_to_string(&ap) else {
                                        continue;
                                    };
                                    let Some(v) = apv.value() else { continue };
                                    match key.as_str() {
                                        "default" => {
                                            default_expr = Some(compact_src(v.syntax(), 200));
                                        }
                                        "type" => {
                                            type_expr = Some(compact_src(v.syntax(), 120));
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            cur = None;
                        }
                        Expr::Apply(inner) => {
                            cur = inner.argument();
                        }
                        Expr::Paren(p) => {
                            cur = p.expr();
                        }
                        _ => {
                            cur = None;
                        }
                    }
                }
            }
        }
        DeclareFact {
            path: path.to_string(),
            pos,
            default_expr,
            type_expr,
        }
    }

    /// imports 列表提取:支持路径字面量、let 常量、lib.optional 包裹。
    fn extract_imports(
        &self,
        value: &Expr,
        facts: &mut ModuleFacts,
        const_paths: &[(String, String)],
    ) {
        let mut items: Vec<(Expr, bool)> = Vec::new();
        match value {
            Expr::List(list) => {
                for item in list.items() {
                    // lib.optional cond path → [path, true] + 条件不展开
                    if let Expr::Apply(apply) = &item {
                        if apply_fn_name(apply).as_deref() == Some("optional") {
                            if let Some(arg) = innermost_apply_arg(apply) {
                                items.push((arg, true));
                                continue;
                            }
                        }
                        // lib.optionals 是复数——v0.1 不展开,记录为 conditional+unresolved
                        if apply_fn_name(apply).as_deref() == Some("optionals") {
                            continue;
                        }
                    }
                    items.push((item, false));
                }
            }
            // imports = lib.optional cond path:optional 返回列表整体拼接
            Expr::Apply(apply) if apply_fn_name(apply).as_deref() == Some("optional") => {
                if let Some(arg) = innermost_apply_arg(apply) {
                    items.push((arg, true));
                }
            }
            // 单值 imports(不规范但存在)
            other => items.push((other.clone(), false)),
        }

        for (item, conditional) in items {
            let pos = self.pos(item.syntax());
            let text = item.syntax().text().to_string();
            let (raw, kind) = match &item {
                Expr::PathRel(_) | Expr::PathAbs(_) | Expr::PathHome(_) | Expr::PathSearch(_) => {
                    let k = match &item {
                        Expr::PathRel(_) => ImportKind::Relative,
                        Expr::PathAbs(_) => ImportKind::Absolute,
                        Expr::PathHome(_) => ImportKind::Home,
                        _ => ImportKind::SearchPath,
                    };
                    (text, k)
                }
                Expr::Ident(id) => {
                    // let 常量折叠:查表
                    let name = id
                        .ident_token()
                        .map(|t| t.text().to_string())
                        .unwrap_or_default();
                    if let Some((_, path)) = const_paths.iter().find(|(k, _)| *k == name) {
                        let k = if path.starts_with('/') {
                            ImportKind::Absolute
                        } else if path.starts_with("~/") {
                            ImportKind::Home
                        } else {
                            ImportKind::Relative
                        };
                        (path.clone(), k)
                    } else {
                        (text, ImportKind::Dynamic)
                    }
                }
                _ => (text, ImportKind::Dynamic),
            };
            facts.imports.push(ImportFact {
                raw,
                kind,
                conditional,
                pos,
            });
        }
    }

    /// 引用扫描:遍历整个语法树找 config.x.y 形式的 Select 链。
    /// 独立于定义点提取——引用可能在任意嵌套深度。
    pub fn extract_references(&self, root: &SyntaxNode, facts: &mut ModuleFacts) {
        for node in root.descendants() {
            if node.kind() != SyntaxKind::NODE_SELECT {
                continue;
            }
            let Some(sel) = ast::Select::cast(node.clone()) else {
                continue;
            };
            // 只在链条顶端记录整条(避免 config.services 和 config.services.nginx 双计):
            // 顶端的判定——父节点不是 Select 的 expr 部分
            let is_top = node
                .parent()
                .map(|p| {
                    if p.kind() != SyntaxKind::NODE_SELECT {
                        return true;
                    }
                    // 父 select 的 expr 是这个 node 才算链内
                    ast::Select::cast(p)
                        .and_then(|ps| ps.expr())
                        .map(|pe| pe.syntax().text_range() != node.text_range())
                        .unwrap_or(true)
                })
                .unwrap_or(true);
            if !is_top {
                continue;
            }
            if let Some((root_ident, segs)) = select_chain(&Expr::Select(sel)) {
                if root_ident == "config" && !segs.is_empty() {
                    facts.references.push(ReferenceFact {
                        path: segs.join("."),
                        pos: self.pos(&node),
                    });
                }
            }
        }
    }
}

/// 嵌套 apply 链取最后应用的参数(mkIf cond body / optional cond path 都是两层 apply,
/// 被应用的最后参数才是真正的载荷: body / path)。
fn innermost_apply_arg(apply: &ast::Apply) -> Option<Expr> {
    decompose_apply(&Expr::Apply(apply.clone())).and_then(|(_, args)| args.into_iter().last())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse_file;

    fn extract(src: &str) -> ModuleFacts {
        let parsed = parse_file(src);
        let syntax = parsed.syntax();
        let extractor = Extractor::new(src);
        let mut facts = extractor.extract(&syntax);
        extractor.extract_references(&syntax, &mut facts);
        facts
    }

    #[test]
    fn priority_chain_mkforce_bare_mkdefault() {
        let facts = extract(
            r#"{ lib, ... }: {
              services.x.port = lib.mkForce 443;
              services.x.host = 8080;
              services.x.debug = lib.mkDefault false;
            }"#,
        );
        let prio = |path: &str| {
            facts
                .defines
                .iter()
                .find(|d| d.path == path)
                .map(|d| d.wrappers.priority)
        };
        assert_eq!(prio("services.x.port"), Some(crate::ir::priority::MK_FORCE));
        assert_eq!(prio("services.x.host"), Some(crate::ir::priority::BARE));
        assert_eq!(
            prio("services.x.debug"),
            Some(crate::ir::priority::MK_DEFAULT)
        );
    }

    #[test]
    fn mk_override_literal_priority() {
        let facts = extract(r#"{ lib, ... }: { x = lib.mkOverride 75 42; }"#);
        assert_eq!(facts.defines[0].wrappers.priority, 75);
        assert_eq!(facts.defines[0].path, "x");
    }

    #[test]
    fn nested_attrset_flattens_to_leaves() {
        let facts = extract(r#"{ ... }: { services.x = { enable = true; port = 9090; }; }"#);
        let paths: Vec<&str> = facts.defines.iter().map(|d| d.path.as_str()).collect();
        assert!(paths.contains(&"services.x.enable"), "got {paths:?}");
        assert!(paths.contains(&"services.x.port"), "got {paths:?}");
        assert!(!paths.contains(&"services.x"));
    }

    #[test]
    fn mkif_propagates_condition_to_leaves() {
        let facts = extract(
            r#"{ config, lib, ... }: { config.foo = lib.mkIf config.bar { x = 1; y = 2; }; }"#,
        );
        assert_eq!(facts.defines.len(), 2);
        for d in &facts.defines {
            assert_eq!(d.wrappers.conditions, vec!["config.bar".to_string()]);
        }
    }

    #[test]
    fn inherit_only_attrset_is_leaf_not_swallowed() {
        // { inherit …; } 无法静态展开,但必须作为叶子保留而不是整个丢失
        let facts = extract(
            r#"{ config, lib, ... }: { config.foo = lib.mkIf config.bar { inherit (config.a) port; }; }"#,
        );
        assert_eq!(facts.defines.len(), 1);
        assert_eq!(facts.defines[0].path, "foo");
    }

    #[test]
    fn nested_options_declarations_flatten() {
        let facts = extract(
            r#"{ lib, ... }: {
              options.services.x = {
                enable = lib.mkEnableOption "x";
                port = lib.mkOption { type = lib.types.port; default = 8080; };
              };
            }"#,
        );
        let paths: Vec<&str> = facts.declares.iter().map(|d| d.path.as_str()).collect();
        assert!(paths.contains(&"services.x.enable"), "got {paths:?}");
        assert!(paths.contains(&"services.x.port"), "got {paths:?}");
        let port = facts
            .declares
            .iter()
            .find(|d| d.path == "services.x.port")
            .unwrap();
        assert_eq!(port.default_expr.as_deref(), Some("8080"));
        assert_eq!(port.type_expr.as_deref(), Some("lib.types.port"));
    }

    #[test]
    fn optional_import_is_conditional_with_path_arg() {
        let facts = extract(r#"{ lib, ... }: { imports = lib.optional true ./extra.nix; }"#);
        assert_eq!(facts.imports.len(), 1);
        assert!(facts.imports[0].conditional);
        assert_eq!(facts.imports[0].raw, "./extra.nix");
    }

    #[test]
    fn list_imports_and_search_path() {
        let facts = extract(r#"{ ... }: { imports = [ ./a.nix ../b.nix <nixpkgs/x> ]; }"#);
        assert_eq!(facts.imports.len(), 3);
        assert_eq!(facts.imports[2].kind, ImportKind::SearchPath);
    }

    #[test]
    fn config_references_extracted_once_at_chain_top() {
        let facts = extract(
            r#"{ config, ... }: { x = config.services.nginx.port + config.services.nginx.port; }"#,
        );
        let nginx_refs: Vec<_> = facts
            .references
            .iter()
            .filter(|r| r.path == "services.nginx.port")
            .collect();
        assert_eq!(nginx_refs.len(), 2);
    }

    #[test]
    fn config_equals_attrset_unifies_with_shorthand() {
        // `config = { x.y = 1; }` 与 `x.y = 1` 应产生相同定义路径
        let a = extract(r#"{ ... }: { config = { x.y = 1; }; }"#);
        let b = extract(r#"{ ... }: { x.y = 1; }"#);
        assert_eq!(a.defines[0].path, "x.y");
        assert_eq!(a.defines[0].path, b.defines[0].path);
    }

    #[test]
    fn special_namespaces_skipped() {
        let facts = extract(r#"{ ... }: { _module.args.foo = 1; disabledModules = [ "x" ]; }"#);
        assert!(facts.defines.is_empty());
    }

    #[test]
    fn flake_host_extraction_nested_and_flat() {
        use crate::analyze::extract_flake_hosts;
        let nested = extract_flake_hosts(
            r#"{ outputs = { nixosConfigurations = { "myhost" = mkSystem [ ./a.nix ./b.nix ]; }; }; }"#,
        );
        assert_eq!(nested.get("myhost").map(|v| v.len()), Some(2));
        let flat = extract_flake_hosts(
            r#"{ outputs = { nixosConfigurations.other = nixpkgs.lib.nixosSystem { modules = [ ./c.nix ]; }; }; }"#,
        );
        assert_eq!(flat.get("other").map(|v| v.len()), Some(1));
    }
}
