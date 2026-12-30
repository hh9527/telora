//! Syntax-only source formatting. Literal bytes and the non-trivia CST are preserved.
use crate::syntax::telora::{
    CstData, Token,
    cst::{Node, NodeRef, Rule},
};

const INDENT: usize = 4;

/// Format a complete Telora source without resolving imports or evaluating code.
/// Width is a layout target; literals and indivisible expressions may exceed it.
pub fn format(source: &str, width: usize) -> Result<String, String> {
    if width == 0 {
        return Err("format width must be positive".into());
    }
    if source.trim().is_empty() {
        return Ok(String::new());
    }
    let mut database = crate::SourceDatabase::default();
    let id = database.add("<fmt>", source);
    let original = crate::syntax::telora::parse(id, source);
    if let Some(error) = original
        .diagnostics
        .iter()
        .find(|d| d.severity == crate::source::Severity::Error)
    {
        return Err(database.render(error));
    }
    let doc = Formatter {
        source,
        cst: &original.syntax,
    }
    .node(NodeRef::ROOT);
    let mut result = doc.render(width);
    if !result.is_empty() && !result.ends_with('\n') {
        result.push('\n');
    }
    let formatted_id = database.add("<fmt-check>", &result);
    let formatted = crate::syntax::telora::parse(formatted_id, &result);
    // Fail closed: spacing must preserve both syntax shape and exact token/literal bytes.
    if formatted.has_errors()
        || fingerprint(&original.syntax, source) != fingerprint(&formatted.syntax, &result)
    {
        return Err("formatter changed the syntax structure; source was not written".into());
    }
    Ok(result)
}

fn trivia(cst: &CstData, node: NodeRef) -> bool {
    matches!(cst.get(node), Node::Token(tok, _) if tok.is_whitespace())
}

fn is_comment(cst: &CstData, node: NodeRef) -> bool {
    matches!(
        cst.get(node),
        Node::Token(
            Token::Comment | Token::BlockComment | Token::LegacyComment,
            _
        )
    )
}

fn is_line_comment(cst: &CstData, node: NodeRef) -> bool {
    matches!(
        cst.get(node),
        Node::Token(Token::Comment | Token::LegacyComment, _)
    )
}

fn is_block_comment(cst: &CstData, node: NodeRef) -> bool {
    matches!(cst.get(node), Node::Token(Token::BlockComment, _))
}

fn atomic(cst: &CstData, node: NodeRef) -> bool {
    match cst.get(node) {
        Node::Token(..) => true,
        Node::Rule(rule, _) => matches!(
            rule,
            Rule::StringExpr
                | Rule::StringPattern
                | Rule::StringLiteral
                | Rule::ConcatExpression
                | Rule::BytesExpr
        ),
    }
}

fn is_empty_body(cst: &CstData, node: NodeRef) -> bool {
    matches!(cst.get(node), Node::Rule(Rule::Body | Rule::ModuleBody, _))
        && cst.children(node).all(|child| trivia(cst, child))
}

fn children(cst: &CstData, node: NodeRef) -> Vec<NodeRef> {
    cst.children(node)
        .filter(|&child| !trivia(cst, child) && !is_empty_body(cst, child))
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
enum FpItem {
    Open(Rule),
    Close,
    Token(Token, String),
    Atomic(Rule, String),
    Comment(String),
}

fn fingerprint(cst: &CstData, source: &str) -> Vec<FpItem> {
    let mut result = Vec::new();
    let mut stack = vec![(NodeRef::ROOT, false)];
    while let Some((node, end)) = stack.pop() {
        if trivia(cst, node) || is_comment(cst, node) {
            continue;
        }
        if end {
            result.push(FpItem::Close);
            continue;
        }
        match cst.get(node) {
            Node::Token(tok, _) => {
                result.push(FpItem::Token(tok, source[cst.span(node)].into()));
            }
            Node::Rule(rule, _) if atomic(cst, node) => {
                result.push(FpItem::Atomic(rule, source[cst.span(node)].into()));
            }
            Node::Rule(rule, _) => {
                result.push(FpItem::Open(rule));
                stack.push((node, true));
                stack.extend(
                    cst.children(node)
                        .filter(|&child| !trivia(cst, child))
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .map(|child| (child, false)),
                );
            }
        }
    }
    // Comments can attach to a different parent after a line break, but their order
    // and contents must remain exact too.
    let mut stack = vec![NodeRef::ROOT];
    while let Some(node) = stack.pop() {
        if is_comment(cst, node) {
            result.push(FpItem::Comment(source[cst.span(node)].into()));
        } else if !atomic(cst, node) {
            let kids: Vec<_> = cst
                .children(node)
                .filter(|&child| !trivia(cst, child))
                .collect();
            stack.extend(kids.into_iter().rev());
        }
    }
    result
}

struct Formatter<'a> {
    source: &'a str,
    cst: &'a CstData,
}

impl Formatter<'_> {
    fn text(&self, node: NodeRef) -> &str {
        &self.source[self.cst.span(node)]
    }

    fn node(&self, node: NodeRef) -> Doc {
        if trivia(self.cst, node) {
            return Doc::text("");
        }
        if atomic(self.cst, node) {
            return Doc::text(self.text(node));
        }
        let Node::Rule(rule, _) = self.cst.get(node) else {
            return Doc::text(self.text(node));
        };
        let nodes = children(self.cst, node);
        if matches!(rule, Rule::Program | Rule::ModuleBody | Rule::Body) {
            return self.sequence(&nodes, rule, true);
        }
        // Delimiters occur as direct children, so nested pairs cannot be confused.
        let opening = nodes
            .iter()
            .position(|&n| matches!(self.text(n), "{" | "[" | "(" | "\\("));
        if let Some(open) = opening {
            let close_text = match self.text(nodes[open]) {
                "{" => "}",
                "[" => "]",
                _ => ")",
            };
            if let Some(close) = nodes.iter().rposition(|&n| self.text(n) == close_text) {
                if close > open {
                    let mut docs = vec![];
                    if open > 0 {
                        docs.push(self.sequence(&nodes[..open], rule, false));
                        docs.push(self.separator(nodes[open - 1], nodes[open], rule, false));
                    }
                    docs.push(Doc::text(self.text(nodes[open])));
                    if close > open + 1 {
                        let hard = matches!(
                            rule,
                            Rule::Block
                                | Rule::EnumInitializer
                                | Rule::TraitBinding
                                | Rule::ImplBinding
                                | Rule::MatchExpr
                        ) || (rule == Rule::StructInitializer
                            && self.text(nodes[open]) == "{");
                        let boundary = if hard { Doc::hard() } else { Doc::line("") };
                        docs.push(
                            Doc::concat(vec![
                                boundary.clone(),
                                self.sequence(&nodes[open + 1..close], rule, hard),
                            ])
                            .nest(),
                        );
                        docs.push(boundary);
                    }
                    docs.push(Doc::text(close_text));
                    if close + 1 < nodes.len() {
                        docs.push(self.separator(
                            nodes[close],
                            nodes[close + 1],
                            rule,
                            false,
                        ));
                        docs.push(self.sequence(&nodes[close + 1..], rule, false));
                    }
                    return Doc::concat(docs).group();
                }
            }
        }
        self.sequence(&nodes, rule, false)
    }

    fn sequence(&self, nodes: &[NodeRef], parent: Rule, hard: bool) -> Doc {
        let mut docs = vec![];
        for (index, &node) in nodes.iter().enumerate() {
            if index > 0 {
                docs.push(self.separator(nodes[index - 1], node, parent, hard));
            }
            docs.push(self.node(node));
        }
        Doc::concat(docs)
    }

    fn statement_break(&self, left: NodeRef, right: NodeRef) -> Doc {
        let left_end = self.cst.span(left).end;
        let right_start = self.cst.span(right).start;
        let gap = &self.source[left_end..right_start];
        if gap.bytes().filter(|byte| *byte == b'\n').count() >= 2 {
            Doc::concat(vec![Doc::hard(), Doc::hard()])
        } else {
            Doc::hard()
        }
    }

    fn separator(&self, left: NodeRef, right: NodeRef, parent: Rule, hard: bool) -> Doc {
        let a = self.text(left);
        let b = self.text(right);
        if is_line_comment(self.cst, left) {
            return Doc::hard();
        }
        if is_block_comment(self.cst, left) {
            let left_end = self.cst.span(left).end;
            let right_start = self.cst.span(right).start;
            let gap = &self.source[left_end..right_start];
            if gap.contains(['\n', '\r']) {
                return self.statement_break(left, right);
            }
            if gap.is_empty() || matches!(b, "," | ";" | ")" | "]" | "}") {
                return Doc::text("");
            }
            return Doc::text(" ");
        }
        if is_comment(self.cst, right) {
            let left_end = self.cst.span(left).end;
            let right_start = self.cst.span(right).start;
            let gap = &self.source[left_end..right_start];
            return if !gap.contains(['\n', '\r']) {
                if is_block_comment(self.cst, right)
                    && matches!(a, "(" | "[" | "{" | "." | "::")
                {
                    Doc::text("")
                } else {
                    Doc::text(" ")
                }
            } else {
                self.statement_break(left, right)
            };
        }
        if matches!(parent, Rule::ModuleBody | Rule::Body | Rule::Program) {
            return self.statement_break(left, right);
        }
        if matches!(self.cst.get(left), Node::Rule(Rule::Decorator, _)) {
            return Doc::hard();
        }
        if matches!(b, "," | ";" | ":" | "." | "::" | "?" | "@")
            || b.starts_with("::")
            || matches!(a, "." | "::" | "@" | "...")
        {
            return Doc::text("");
        }
        if a == "," {
            return if hard {
                self.statement_break(left, right)
            } else {
                Doc::line(" ")
            };
        }
        if a == ";" {
            return Doc::hard();
        }
        if hard && matches!(parent, Rule::TraitBinding | Rule::ImplBinding) {
            return self.statement_break(left, right);
        }
        if a == ":" {
            return Doc::text(" ");
        }
        if matches!(parent, Rule::UnaryExpr | Rule::TraitBound) && matches!(a, "-" | "!" | "?") {
            return Doc::text("");
        }
        if (b == "!"
            && matches!(
                parent,
                Rule::NamedIntrinsic | Rule::PostfixIntrinsicSuffix
            ))
            || matches!(
                self.cst.get(right),
                Node::Rule(
                    Rule::Arguments
                        | Rule::Parameters
                        | Rule::TypeArguments
                        | Rule::TypeParameters
                        | Rule::SectionArguments,
                    _
                )
            )
            || b == "("
            || b == "\\("
            || (b == "[" && matches!(parent, Rule::IndexExpr | Rule::TypeApplyExpr))
        {
            return Doc::text("");
        }
        Doc::text(" ")
    }
}

#[derive(Clone)]
struct Doc {
    kind: DocKind,
    flat_width: usize,
}
#[derive(Clone)]
enum DocKind {
    Text(String),
    Line(&'static str),
    Hard,
    Concat(Vec<Doc>),
    Nest(Box<Doc>),
    Group(Box<Doc>),
}
impl Doc {
    fn text(text: &str) -> Self {
        Self {
            flat_width: if text.contains(['\r', '\n']) {
                usize::MAX
            } else {
                text.chars().count()
            },
            kind: DocKind::Text(text.into()),
        }
    }
    fn line(flat: &'static str) -> Self {
        Self {
            flat_width: flat.len(),
            kind: DocKind::Line(flat),
        }
    }
    fn hard() -> Self {
        Self {
            flat_width: usize::MAX,
            kind: DocKind::Hard,
        }
    }
    fn concat(docs: Vec<Doc>) -> Self {
        Self {
            flat_width: docs
                .iter()
                .fold(0usize, |n, d| n.saturating_add(d.flat_width)),
            kind: DocKind::Concat(docs),
        }
    }
    fn nest(self) -> Self {
        Self {
            flat_width: self.flat_width,
            kind: DocKind::Nest(Box::new(self)),
        }
    }
    fn group(self) -> Self {
        Self {
            flat_width: self.flat_width,
            kind: DocKind::Group(Box::new(self)),
        }
    }
    fn render(&self, width: usize) -> String {
        let mut output = String::new();
        let mut column = 0;
        let mut pending_indent = 0;
        let mut stack = vec![(0, false, self)];
        while let Some((indent, flat, doc)) = stack.pop() {
            match &doc.kind {
                DocKind::Text(text) => {
                    if !text.is_empty() {
                        if column == 0 {
                            output.extend(std::iter::repeat_n(' ', pending_indent));
                            column = pending_indent;
                        }
                        output.push_str(text);
                        column = if let Some((_, tail)) = text.rsplit_once('\n') {
                            tail.chars().count()
                        } else {
                            column + text.chars().count()
                        };
                    }
                }
                DocKind::Line(text) if flat => {
                    output.push_str(text);
                    column += text.len();
                }
                DocKind::Line(_) | DocKind::Hard => {
                    output.push('\n');
                    column = 0;
                    pending_indent = indent;
                }
                DocKind::Concat(docs) => stack.extend(docs.iter().rev().map(|d| (indent, flat, d))),
                DocKind::Nest(doc) => stack.push((indent + INDENT, flat, doc)),
                DocKind::Group(doc) => stack.push((
                    indent,
                    flat || doc.flat_width <= width.saturating_sub(column.max(pending_indent)),
                    doc,
                )),
            }
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn formatted(input: &str) -> String {
        let output = format(input, 100).unwrap();
        assert_eq!(
            format(&output, 100).unwrap(),
            output,
            "formatting must be idempotent"
        );
        output
    }
    #[test]
    fn declarations_blocks_and_operators() {
        assert_eq!(
            formatted("pub def add=fn(a:Int,b:Int){let c=a+b;c};"),
            "pub def add = fn(a: Int, b: Int) {\n    let c = a + b;\n    c\n};\n"
        );
    }
    #[test]
    fn collections_paths_and_intrinsics() {
        assert_eq!(
            formatted("def v=[1,2,3];def x={a:1,b:-2};def y=std::x(v[0]).ty!(Int);"),
            "def v = [1, 2, 3];\ndef x = {a: 1, b: -2};\ndef y = std::x(v[0]).ty!(Int);\n"
        );
    }
    #[test]
    fn comments_literals_and_blank_lines() {
        let input = "// header\ndef x= r##\"a  b\n # content\"##; // trailing\n\n// second\ndef s=`value: \\{1+2}`;\n";
        let output = formatted(input);
        assert!(output.contains("r##\"a  b\n # content\"##"));
        assert!(output.contains("`value: \\{1+2}`"));
        assert!(output.contains("; // trailing\n"));
    }
    #[test]
    fn block_comments_inline_nested_and_multiline() {
        assert_eq!(
            formatted("def a = foo(1, /* ms */ 30);"),
            "def a = foo(1, /* ms */ 30);\n"
        );
        assert_eq!(
            formatted("def b = foo(1 /* ms */, 2);"),
            "def b = foo(1 /* ms */, 2);\n"
        );
        assert_eq!(
            formatted("def c = d./*< cols >*/is_online;"),
            "def c = d./*< cols >*/is_online;\n"
        );
        assert_eq!(
            formatted("/* outer /* inner */ outer */\ndef x = 1;\n"),
            "/* outer /* inner */ outer */\ndef x = 1;\n"
        );
        assert_eq!(
            formatted("/*\n * block\n */\ndef x = 1;\n"),
            "/*\n * block\n */\ndef x = 1;\n"
        );
        assert_eq!(
            formatted("#!/usr/bin/env telora\ndef x = 1;\n"),
            "#!/usr/bin/env telora\ndef x = 1;\n"
        );
        assert_eq!(
            formatted("# legacy\ndef x = 1;\n"),
            "# legacy\ndef x = 1;\n"
        );
    }
    #[test]
    fn imports_and_decorators() {
        assert_eq!(
            formatted("use std::value::{ Value }; @display_by(\"x\") pub type X=struct{v:Int};"),
            "use std::value::{Value};\n@display_by(\"x\")\npub type X = struct {\n    v: Int\n};\n"
        );
    }
    #[test]
    fn decorated_fields_preserve_existing_blank_lines() {
        assert_eq!(
            formatted(
                "@prop1()\ntype A = struct {\n\n    @prop2()\n    a: Int,\n\n\n    @prop3()\n    @prop4()\n    b: Int,\n};\n\n@prop5()\ntype B = struct(Int);"
            ),
            "@prop1()\ntype A = struct {\n    @prop2()\n    a: Int,\n\n    @prop3()\n    @prop4()\n    b: Int,\n};\n\n@prop5()\ntype B = struct(Int);\n"
        );
        assert_eq!(
            formatted("type A = struct { @prop1() a: Int, @prop2() b: Int, };"),
            "type A = struct {\n    @prop1()\n    a: Int,\n    @prop2()\n    b: Int,\n};\n"
        );
    }
    #[test]
    fn decorated_def_and_inherent_impl_members() {
        let input = "@meta::abi_export pub def add: Fn(Int, Int) -> Int = fn(a, b) { a + b };\nimpl Order { @meta::abi_export pub def is_large: Fn(Self) -> Bool = fn(o) { o.amount > 100 }; };\n";
        let output = formatted(input);
        assert_eq!(
            output,
            "@meta::abi_export\npub def add: Fn(Int, Int) -> Int = fn(a, b) {\n    a + b\n};\nimpl Order {\n    @meta::abi_export\n    pub def is_large: Fn(Self) -> Bool = fn(o) {\n        o.amount > 100\n    };\n};\n"
        );
        assert_eq!(format(&output, 100).unwrap(), output);
    }
    #[test]
    fn newtype_structs_stay_inline() {
        assert_eq!(
            formatted("type A = struct(InnerType);"),
            "type A = struct(InnerType);\n"
        );
        assert_eq!(
            formatted("pub type A = struct(\n    Option(InnerType)\n);"),
            "pub type A = struct(Option(InnerType));\n"
        );
    }
    #[test]
    fn narrow_collections_wrap() {
        let output = format("def x = [1111, 2222, 3333, 4444];", 20).unwrap();
        assert!(output.contains("[\n    1111,\n"), "{output}");
        assert_eq!(format(&output, 20).unwrap(), output);
    }
    #[test]
    fn invalid_or_incomplete_source_is_rejected() {
        for input in ["def x = [;", "let = ;", "def x = \"unterminated"] {
            assert!(format(input, 100).is_err(), "{input}");
        }
    }
    #[test]
    fn empty_source_and_crlf() {
        assert_eq!(formatted(" \r\n\t"), "");
        assert_eq!(
            formatted("def x=1;\r\ndef y=2;\r\n"),
            "def x = 1;\ndef y = 2;\n"
        );
    }
    #[test]
    fn formats_repository_syntax_without_changing_programs() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut pending = vec![
            root.join("modules"),
            root.join("../../tree-sitter-telora/test"),
            root.join("../../tests"),
            root.join("../../examples"),
        ];
        let mut checked = 0;
        while let Some(path) = pending.pop() {
            if !path.exists() {
                continue;
            }
            if path.is_dir() {
                pending.extend(
                    std::fs::read_dir(path)
                        .unwrap()
                        .map(|entry| entry.unwrap().path()),
                );
            } else if path.extension().is_some_and(|ext| ext == "telora") {
                let source = std::fs::read_to_string(&path).unwrap();
                let mut db = crate::SourceDatabase::default();
                let id = db.add("<fixture>", &source);
                if !crate::syntax::telora::parse(id, &source)
                    .diagnostics
                    .is_empty()
                {
                    continue;
                }
                let output = format(&source, 100)
                    .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
                assert_eq!(
                    format(&output, 100).unwrap(),
                    output,
                    "{} is not idempotent",
                    path.display()
                );
                checked += 1;
            }
        }
        assert!(checked > 50, "only checked {checked} sources");
        eprintln!("formatted and checked {checked} repository sources");
    }
}
