//! rnix 静态解析封装。
//!
//! M2 将在此实现 import 图解析与定义点提取；当前提供基础解析入口
//! 与容错统计（rnix 容错率 spike 的载体）。

use rnix::{Root, SyntaxNode};

/// 单个文件的解析结果。
pub struct ParsedFile {
    pub root: Root,
    /// rnix 容错恢复出的错误数量；rnix 永远尽力产出 AST，
    /// 错误以节点形式保留在树中而非拒绝解析。
    pub error_count: usize,
}

/// 解析单个 nix 源文件。rnix 的容错设计保证不会因语法错误 panic。
pub fn parse_file(source: &str) -> ParsedFile {
    let root = rnix::parse(source);
    ParsedFile {
        error_count: root.errors().len(),
        root,
    }
}

impl ParsedFile {
    pub fn syntax(&self) -> SyntaxNode {
        self.root.syntax()
    }
}
