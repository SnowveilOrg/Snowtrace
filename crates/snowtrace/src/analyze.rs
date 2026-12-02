//! import 图解析、module 集合推导与 GraphIR 组装。
//!
//! 管线:
//! 1. 解析 flake.nix 找 nixosConfigurations.<host> 的 modules 列表
//! 2. 从 modules 种子出发沿 import 图递归展开(传递闭包)
//! 3. 对每个模块文件提取静态事实(imports/defines/declares/references)
//! 4. 合并为 GraphIR:includes/imports/defines/declares/references 边 + winner 静态预测

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use thiserror::Error;

use crate::ir::{priority, Confidence, Edge, EdgeKind, GraphIr, HostNode, ModuleNode, Span};
use crate::module::{Extractor, ImportKind, ModuleFacts, Pos};
use crate::parse::parse_file;

#[derive(Debug, Error)]
pub enum AnalyzeError {
    #[error("failed to read {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// 高层编排:静态分析一个 flake 目录,返回 GraphIR。
///
/// 流程:解析 flake.nix 提取 host 种子模块 → 沿 import 图递归加载
/// → 提取事实 → 组装 IR。flake 不可解析时降级为启发式全扫描。
pub fn analyze_path(root: &Path) -> Result<(GraphIr, Diagnostics), AnalyzeError> {
    analyze_path_with_opts(root, false)
}

/// 完整分析入口。eval = true 时对每个可 probe 的宿主执行三段式 probe 并合并
/// （失败宿主隔离:仅记录诊断,不影响其他宿主与静态结果）。
pub fn analyze_path_with_opts(
    root: &Path,
    eval: bool,
) -> Result<(GraphIr, Diagnostics), AnalyzeError> {
    let root = Analyzer::normalize(&root.canonicalize().unwrap_or_else(|_| root.to_path_buf()));
    let mut analyzer = Analyzer::new(root.clone());

    let flake_path = root.join("flake.nix");
    let mut hosts: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut seed_paths: Vec<PathBuf> = Vec::new();

    if let Ok(source) = fs::read_to_string(&flake_path) {
        let host_items = extract_flake_hosts(&source);
        for (host, items) in host_items {
            let mut seeds = Vec::new();
            for item in items {
                let trimmed = item.trim().to_string();
                // 只处理路径字面量条目;表达式条目记录在 diagnostics
                if is_path_text(&trimmed) {
                    if let Some(target) = analyzer.resolve_import(
                        &flake_path,
                        &unquote(&trimmed),
                        ImportKind::Relative,
                    ) {
                        if target.starts_with(&root) {
                            let rel = target
                                .strip_prefix(&root)
                                .unwrap_or(&target)
                                .display()
                                .to_string();
                            seeds.push(rel);
                            seed_paths.push(target);
                        }
                    } else {
                        analyzer
                            .diagnostics
                            .missing_files
                            .push(format!("{trimmed} (flake host {host})"));
                    }
                } else {
                    analyzer
                        .diagnostics
                        .unresolved_imports
                        .push(("flake.nix".to_string(), trimmed));
                }
            }
            hosts.insert(host, seeds);
        }
    }

    if seed_paths.is_empty() {
        // flake 静态解析失败:启发式扫描全部 .nix 文件
        analyzer.discover_modules();
    } else {
        analyzer.load_seeds(&seed_paths);
    }

    let mut ir = analyzer.build_ir(&hosts);

    if eval {
        run_probe_merge(&root, &mut ir, &hosts, &mut analyzer.diagnostics);
    }

    Ok((ir, analyzer.diagnostics))
}

/// 对 hosts 逐宿主执行 probe 并合并。宿主失败隔离:eval 报错只记诊断,
/// 该宿主保持静态结果,其余宿主不受影响（M0 结论:宿主级失败是常态,
/// 如 runtime/student 缺失 /etc/nixos/hardware-configuration.nix）。
fn run_probe_merge(
    root: &Path,
    ir: &mut GraphIr,
    hosts: &BTreeMap<String, Vec<String>>,
    diagnostics: &mut Diagnostics,
) {
    use crate::probe::probe_host;
    let root_str = root.display().to_string();
    for host in hosts.keys() {
        // 宿主闭包:includes 边集合
        let host_modules: std::collections::BTreeSet<String> = ir
            .edges
            .iter()
            .filter(|e| e.kind == crate::ir::EdgeKind::Includes && e.from == *host)
            .map(|e| e.to.clone())
            .collect();
        match probe_host(&root_str, host) {
            Ok(probe) => {
                let md = crate::merge::merge_probe(ir, host, &probe, &host_modules);
                if !md.winner_mismatches.is_empty() {
                    diagnostics.probe_warnings.push(format!(
                        "{host}: {} winner mismatches (probe vs static)",
                        md.winner_mismatches.len()
                    ));
                }
                diagnostics.probe_stats.push(format!(
                    "{host}: {} leaves, {} poisoned, enum {:.1}s + mat {:.1}s",
                    probe.total_enumerated,
                    probe.poisoned.len(),
                    probe.enumerate_secs,
                    probe.materialize_secs
                ));
                if !probe.poisoned.is_empty() {
                    diagnostics.probe_warnings.push(format!(
                        "{host}: poisoned leaves: {}",
                        probe.poisoned.join(", ")
                    ));
                }
            }
            Err(e) => {
                diagnostics
                    .probe_warnings
                    .push(format!("{host}: probe failed: {e}"));
            }
        }
    }
}

fn is_path_text(text: &str) -> bool {
    // 兼容带引号的路径字符串字面量("/etc/nixos/hardware-configuration.nix")
    let t = text.trim().trim_matches('"');
    t.starts_with("./") || t.starts_with("../") || (t.starts_with('/') && !t.contains(' '))
}

/// 剥掉路径文本的引号(若有)。
fn unquote(text: &str) -> String {
    text.trim().trim_matches('"').to_string()
}

/// 分析运行中的诊断信息(不致命,供 CLI 展示)。
#[derive(Debug, Default)]
pub struct Diagnostics {
    /// 无法静态解析的 import(动态表达式/search path)
    pub unresolved_imports: Vec<(String, String)>,
    /// 引用了不存在的文件
    pub missing_files: Vec<String>,
    /// 解析出语法错误的文件
    pub parse_errors: Vec<(String, usize)>,
    /// probe 阶段的非致命警告(宿主失败/毒叶子/赢家交叉验证不一致)
    pub probe_warnings: Vec<String>,
    /// probe 阶段的统计信息(每宿主一行)
    pub probe_stats: Vec<String>,
}

/// 单个模块文件的完整记录。
struct ModuleRecord {
    /// 仓库相对路径(模块节点 key)
    rel_path: String,
    facts: ModuleFacts,
}

pub struct Analyzer {
    /// flake 根目录(绝对路径)
    root: PathBuf,
    modules: BTreeMap<PathBuf, ModuleRecord>,
    pub diagnostics: Diagnostics,
}

impl Analyzer {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            modules: BTreeMap::new(),
            diagnostics: Diagnostics::default(),
        }
    }

    /// 规范化路径(解析 ./ ../ 与符号链接边界内的 dot 段,不要求文件存在)。
    fn normalize(path: &Path) -> PathBuf {
        let mut out = PathBuf::new();
        for comp in path.components() {
            match comp {
                Component::CurDir => {}
                Component::ParentDir => {
                    out.pop();
                }
                other => out.push(other.as_os_str()),
            }
        }
        out
    }

    /// 解析 import 路径:相对路径基于 importer 所在目录;
    /// 目录解析为 dir/default.nix。
    fn resolve_import(&self, importer: &Path, raw: &str, kind: ImportKind) -> Option<PathBuf> {
        let base = match kind {
            ImportKind::Relative => importer.parent()?.join(raw),
            ImportKind::Absolute => PathBuf::from(raw),
            // Home/SearchPath/Dynamic 静态层无法解析
            _ => return None,
        };
        let norm = Self::normalize(&base);
        if norm.is_dir() {
            let default = norm.join("default.nix");
            if default.is_file() {
                return Some(default);
            }
        }
        if norm.is_file() {
            return Some(norm);
        }
        // 无扩展名尝试 .nix
        if norm.extension().is_none() {
            let with_ext = norm.with_extension("nix");
            if with_ext.is_file() {
                return Some(with_ext);
            }
        }
        None
    }

    /// 加载并提取单个模块文件,沿 import 图递归。
    /// 返回 false 表示文件不可读或不存在。
    fn load_module(&mut self, path: &Path) -> bool {
        let path = Self::normalize(path);
        if self.modules.contains_key(&path) {
            return true;
        }
        let source = match fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => {
                self.diagnostics.missing_files.push(format!(
                    "{}: {e}",
                    path.strip_prefix(&self.root).unwrap_or(&path).display()
                ));
                return false;
            }
        };
        let parsed = parse_file(&source);
        if parsed.error_count() > 0 {
            self.diagnostics.parse_errors.push((
                path.strip_prefix(&self.root)
                    .unwrap_or(&path)
                    .display()
                    .to_string(),
                parsed.error_count(),
            ));
        }
        let extractor = Extractor::new(&source);
        let syntax = parsed.syntax();
        let mut facts = extractor.extract(&syntax);
        extractor.extract_references(&syntax, &mut facts);

        let rel = path
            .strip_prefix(&self.root)
            .unwrap_or(&path)
            .display()
            .to_string();

        // 先收集 import 目标再插入记录(借用纪律)
        let mut targets = Vec::new();
        for imp in &facts.imports {
            match imp.kind {
                ImportKind::Relative | ImportKind::Absolute => {
                    match self.resolve_import(&path, &imp.raw, imp.kind) {
                        Some(target) => {
                            // 只递归仓库内的模块;仓库外(如 nixpkgs store 路径)记录但不出节点
                            if target.starts_with(&self.root) {
                                targets.push(target);
                            }
                        }
                        None => {
                            self.diagnostics
                                .missing_files
                                .push(format!("{} (imported from {rel})", imp.raw));
                        }
                    }
                }
                _ => {
                    self.diagnostics
                        .unresolved_imports
                        .push((rel.clone(), imp.raw.clone()));
                }
            }
        }

        self.modules.insert(
            path.clone(),
            ModuleRecord {
                rel_path: rel,
                facts,
            },
        );

        for target in targets {
            self.load_module(&target);
        }
        true
    }

    /// 从种子模块集合构建全图。seeds 通常是 host 的 modules 列表。
    pub fn load_seeds(&mut self, seeds: &[PathBuf]) {
        for seed in seeds {
            self.load_module(seed);
        }
    }

    /// 启发式模块发现:无 flake 信息时扫描 root 下全部 .nix(flake.nix 除外)。
    /// v0.1 的 fallback 路径,准确性低于 flake 推导。
    pub fn discover_modules(&mut self) {
        let mut files = Vec::new();
        for entry in walkdir::WalkDir::new(&self.root).follow_links(false) {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("nix") {
                continue;
            }
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name == "flake.nix"
                || name == "default.nix" && path.parent() == Some(self.root.as_path())
            {
                // flake.nix 不是模块;根 default.nix 通常是包定义,跳过
            }
            if name == "flake.nix" {
                continue;
            }
            // 跳过隐藏目录与 .git
            if path
                .components()
                .any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
            {
                continue;
            }
            files.push(path.to_path_buf());
        }
        // 按深度排序,浅层先加载(它们更可能 import 深层)
        files.sort_by_key(|p| p.components().count());
        for f in files {
            self.load_module(&f);
        }
    }

    fn span(&self, file: &str, pos: Pos) -> Span {
        Span {
            file: file.to_string(),
            line: pos.line,
            col: pos.col,
        }
    }

    /// 组装 GraphIR。hosts 参数: host 名 → 种子模块 rel paths。
    pub fn build_ir(&self, hosts: &BTreeMap<String, Vec<String>>) -> GraphIr {
        let mut ir = GraphIr::default();

        // host 节点与 includes 边
        for (host, seeds) in hosts {
            ir.nodes.hosts.insert(
                host.clone(),
                HostNode {
                    system: None,
                    source: Some(Confidence::Static),
                },
            );
            // host 的 module 集合 = 种子 + 沿 imports 边的传递闭包
            let closure = self.module_closure(seeds);
            for m in closure {
                ir.edges.push(Edge {
                    kind: EdgeKind::Includes,
                    from: host.clone(),
                    to: m,
                    span: None,
                    priority: None,
                    condition_raw: None,
                    winner: None,
                    confidence: Some(Confidence::Static),
                    conditional: None,
                });
            }
        }

        // 模块节点 + 逐模块边
        for record in self.modules.values() {
            ir.nodes.modules.insert(
                record.rel_path.clone(),
                ModuleNode {
                    kind: Some("config".to_string()),
                    side: Some("nixos".to_string()),
                },
            );

            // imports 边
            let abs = self.root.join(&record.rel_path);
            for imp in &record.facts.imports {
                if let Some(target) = self.resolve_import(&abs, &imp.raw, imp.kind) {
                    if target.starts_with(&self.root) {
                        let rel = target
                            .strip_prefix(&self.root)
                            .unwrap_or(&target)
                            .display()
                            .to_string();
                        ir.edges.push(Edge {
                            kind: EdgeKind::Imports,
                            from: record.rel_path.clone(),
                            to: rel,
                            span: Some(self.span(&record.rel_path, imp.pos)),
                            priority: None,
                            condition_raw: None,
                            winner: None,
                            confidence: Some(Confidence::Static),
                            conditional: Some(imp.conditional),
                        });
                    }
                }
            }

            // declares 边 + option 节点
            for decl in &record.facts.declares {
                let node = ir.nodes.options.entry(decl.path.clone()).or_default();
                node.declared_in.push(self.span(&record.rel_path, decl.pos));
                if node.default_expr.is_none() {
                    node.default_expr = decl.default_expr.clone();
                }
                if node.type_name.is_none() {
                    node.type_name = decl.type_expr.clone();
                }
                node.confidence = Some(Confidence::Static);
                ir.edges.push(Edge {
                    kind: EdgeKind::Declares,
                    from: record.rel_path.clone(),
                    to: decl.path.clone(),
                    span: Some(self.span(&record.rel_path, decl.pos)),
                    priority: None,
                    condition_raw: None,
                    winner: None,
                    confidence: Some(Confidence::Static),
                    conditional: None,
                });
            }

            // references 边
            let mut seen_refs = BTreeSet::new();
            for refr in &record.facts.references {
                if !seen_refs.insert(refr.path.clone()) {
                    continue;
                }
                ir.edges.push(Edge {
                    kind: EdgeKind::References,
                    from: record.rel_path.clone(),
                    to: refr.path.clone(),
                    span: Some(self.span(&record.rel_path, refr.pos)),
                    priority: None,
                    condition_raw: None,
                    winner: None,
                    confidence: Some(Confidence::Static),
                    conditional: None,
                });
            }
        }

        // defines 边:先收集再算 winner(同 priority 并列在静态层全部 winner=false)
        #[allow(clippy::type_complexity)]
        let mut defines: BTreeMap<String, Vec<(String, Pos, u32, Vec<String>, String)>> =
            BTreeMap::new();
        for record in self.modules.values() {
            for def in &record.facts.defines {
                defines.entry(def.path.clone()).or_default().push((
                    record.rel_path.clone(),
                    def.pos,
                    def.wrappers.priority,
                    def.wrappers.conditions.clone(),
                    def.value_src.clone(),
                ));
            }
        }

        for (path, defs) in defines {
            let min_prio = defs.iter().map(|d| d.2).min().unwrap_or(priority::BARE);
            let winners: Vec<usize> = defs
                .iter()
                .enumerate()
                .filter(|(_, d)| d.2 == min_prio)
                .map(|(i, _)| i)
                .collect();
            for (i, (module, pos, prio, conds, _value)) in defs.iter().enumerate() {
                ir.edges.push(Edge {
                    kind: EdgeKind::Defines,
                    from: module.clone(),
                    to: path.clone(),
                    span: Some(self.span(module, *pos)),
                    priority: Some(*prio),
                    condition_raw: conds.first().cloned(),
                    // 静态预测:最低 priority 者是赢家;同优先级并列则都是赢家
                    // (与 NixOS merge 语义一致——同优先级定义不互相覆盖,
                    // 对可合并类型合并,不可合并类型报错。merge 层 probe 同规则)
                    winner: Some(winners.contains(&i)),
                    confidence: Some(Confidence::Static),
                    conditional: None,
                });
                // 确保 option 节点存在(未声明的内部 option 也有定义)
                ir.nodes.options.entry(path.clone()).or_default();
            }
        }

        ir
    }

    /// 沿 imports 关系求传递闭包。seeds 为 rel path。
    fn module_closure(&self, seeds: &[String]) -> BTreeSet<String> {
        let mut out: BTreeSet<String> = seeds.iter().cloned().collect();
        let mut stack: Vec<String> = seeds.to_vec();
        while let Some(cur) = stack.pop() {
            let abs = self.root.join(&cur);
            let Some(record) = self.modules.get(&Analyzer::normalize(&abs)) else {
                continue;
            };
            for imp in &record.facts.imports {
                if let Some(target) = self.resolve_import(&abs, &imp.raw, imp.kind) {
                    if target.starts_with(&self.root) {
                        let rel = target
                            .strip_prefix(&self.root)
                            .unwrap_or(&target)
                            .display()
                            .to_string();
                        if out.insert(rel.clone()) {
                            stack.push(rel);
                        }
                    }
                }
            }
        }
        out
    }
}

/// 从 flake.nix 源码提取 nixosConfigurations.<host> 的 modules 列表条目原文。
///
/// 静态启发式(best-effort):
/// 1. 找 attrpath 以 nixosConfigurations.<host> 开头的赋值
/// 2. 在其值子树内找 `modules = [ ... ]`,提取列表项原文
///
/// flake 结构太多变(nested let、helper 函数生成等),静态层不追求完美覆盖;
/// 找不到时调用方应降级到启发式模块发现或依赖 probe 层。
pub fn extract_flake_hosts(source: &str) -> BTreeMap<String, Vec<String>> {
    use rnix::ast::{self, HasEntry};
    use rowan::ast::AstNode;

    let parsed = parse_file(source);
    let syntax = parsed.syntax();
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();

    // 属性名提取:支持 ident 与 "quoted"
    fn attr_text(attr: &ast::Attr) -> Option<String> {
        match attr {
            ast::Attr::Ident(id) => id.ident_token().map(|t| t.text().to_string()),
            ast::Attr::Str(s) => {
                let raw = s.syntax().text().to_string();
                Some(raw.trim().trim_matches('"').to_string())
            }
            ast::Attr::Dynamic(_) => None,
        }
    }

    for node in syntax.descendants() {
        if node.kind() != rnix::SyntaxKind::NODE_ATTRPATH_VALUE {
            continue;
        }
        let Some(apv) = ast::AttrpathValue::cast(node.clone()) else {
            continue;
        };
        let Some(attrpath) = apv.attrpath() else {
            continue;
        };
        let segs: Vec<String> = attrpath.attrs().filter_map(|a| attr_text(&a)).collect();
        if segs.is_empty() || segs[0] != "nixosConfigurations" {
            continue;
        }
        let Some(value) = apv.value() else { continue };

        // 嵌套 attrset 形: nixosConfigurations = { "host" = …; }
        // 平坦形:     nixosConfigurations.host = …
        if segs.len() == 1 {
            if let rnix::ast::Expr::AttrSet(hosts_set) = &value {
                for hentry in hosts_set.entries() {
                    let ast::Entry::AttrpathValue(hapv) = hentry else {
                        continue;
                    };
                    let Some(hap) = hapv.attrpath() else { continue };
                    let hsegs: Vec<String> = hap.attrs().filter_map(|a| attr_text(&a)).collect();
                    if hsegs.len() != 1 {
                        continue;
                    }
                    let Some(hvalue) = hapv.value() else { continue };
                    let items = extract_host_module_items(&hvalue);
                    if !items.is_empty() {
                        out.entry(hsegs[0].clone()).or_default().extend(items);
                    }
                }
            }
            continue;
        }
        if segs.len() != 2 {
            continue;
        }
        let items = extract_host_module_items(&value);
        if !items.is_empty() {
            out.entry(segs[1].clone()).or_default().extend(items);
        }
    }
    out
}

/// 从 host 值表达式提取模块条目源码(两种模式):
/// A. 标准形 nixosSystem { modules = [ … ]; } ——子树内找 modules attrpath
/// B. helper 调用形 mkSystem [ … ] ——apply 末参为 list(athena-nix 模式)
fn extract_host_module_items(value: &rnix::ast::Expr) -> Vec<String> {
    use rnix::ast::{self};
    use rowan::ast::AstNode;

    fn attr_text(attr: &ast::Attr) -> Option<String> {
        match attr {
            ast::Attr::Ident(id) => id.ident_token().map(|t| t.text().to_string()),
            ast::Attr::Str(s) => {
                let raw = s.syntax().text().to_string();
                Some(raw.trim().trim_matches('"').to_string())
            }
            ast::Attr::Dynamic(_) => None,
        }
    }

    let mut items: Vec<String> = Vec::new();
    for sub in value.syntax().descendants() {
        if sub.kind() != rnix::SyntaxKind::NODE_ATTRPATH_VALUE {
            continue;
        }
        let Some(mapv) = ast::AttrpathValue::cast(sub.clone()) else {
            continue;
        };
        let Some(mp) = mapv.attrpath() else { continue };
        let msegs: Vec<String> = mp.attrs().filter_map(|a| attr_text(&a)).collect();
        if msegs.len() != 1 || msegs[0] != "modules" {
            continue;
        }
        if let Some(rnix::ast::Expr::List(list)) = mapv.value() {
            items.extend(list.items().map(|item| item.syntax().text().to_string()));
        }
    }
    if items.is_empty() {
        if let rnix::ast::Expr::Apply(_) = value {
            if let Some((_, args)) = decompose_apply_for_flake(value) {
                if let Some(rnix::ast::Expr::List(list)) = args.last() {
                    items.extend(list.items().map(|item| item.syntax().text().to_string()));
                }
            }
        }
    }
    items
}

/// flake 侧的 apply 解构副本(与 module.rs 内部实现同构,独立演化:
/// flake 提取只需要参数列表,函数名语义不同)。
fn decompose_apply_for_flake(expr: &rnix::ast::Expr) -> Option<(String, Vec<rnix::ast::Expr>)> {
    use rnix::ast::{self, Expr};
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

/// 单个 option 的 provenance 视图（why 命令的核心数据）。
/// 库级查询逻辑：CLI/HTML 报告只做呈现,不重复实现排序与筛选。
#[derive(Debug)]
pub struct Provenance {
    pub option: String,
    /// 全部定义点,按 priority 升序(数值小者先,赢家在前)。
    pub definitions: Vec<DefinitionView>,
    /// 声明点(mkOption 位置)
    pub declarations: Vec<(String, Option<crate::ir::Span>)>,
    /// 引用此 option 的模块(反向 references 边)
    pub referenced_by: Vec<String>,
    /// option 节点元数据(type/default/confidence)
    pub node: Option<crate::ir::OptionNode>,
}

#[derive(Debug)]
pub struct DefinitionView {
    pub module: String,
    pub priority: Option<u32>,
    pub winner: Option<bool>,
    pub condition: Option<String>,
    pub span: Option<crate::ir::Span>,
    pub confidence: Option<crate::ir::Confidence>,
}

/// 从 IR 提取单个 option 的 provenance。
/// host 过滤暂不支持边级归属(v0.1 无 per-host IR 分离),调用方在宿主级
/// 分析产物上调用即可获得宿主视角。
pub fn provenance(ir: &GraphIr, option: &str) -> Provenance {
    let mut definitions: Vec<DefinitionView> = ir
        .edges
        .iter()
        .filter(|e| e.kind == crate::ir::EdgeKind::Defines && e.to == option)
        .map(|e| DefinitionView {
            module: e.from.clone(),
            priority: e.priority,
            winner: e.winner,
            condition: e.condition_raw.clone(),
            span: e.span.clone(),
            confidence: e.confidence,
        })
        .collect();
    // 赢家在前,其后按 priority 升序,同优先级按模块名稳定排序
    definitions.sort_by(|a, b| {
        let aw = a.winner == Some(true);
        let bw = b.winner == Some(true);
        bw.cmp(&aw)
            .then(a.priority.cmp(&b.priority))
            .then(a.module.cmp(&b.module))
    });

    let declarations: Vec<(String, Option<crate::ir::Span>)> = ir
        .edges
        .iter()
        .filter(|e| e.kind == crate::ir::EdgeKind::Declares && e.to == option)
        .map(|e| (e.from.clone(), e.span.clone()))
        .collect();

    let mut referenced_by: Vec<String> = ir
        .edges
        .iter()
        .filter(|e| e.kind == crate::ir::EdgeKind::References && e.to == option)
        .map(|e| e.from.clone())
        .collect();
    referenced_by.sort();
    referenced_by.dedup();

    Provenance {
        option: option.to_string(),
        definitions,
        declarations,
        referenced_by,
        node: ir.nodes.options.get(option).cloned(),
    }
}
