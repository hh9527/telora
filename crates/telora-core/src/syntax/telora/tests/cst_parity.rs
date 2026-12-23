//! Full-repository differential parity test: pure-Rust `telora-cst` vs `tree-sitter`.
use super::*;
use std::path::{Path, PathBuf};

/// Tree-sitter's LR(1) parser eagerly shifts bare `use` before `}` as a `use_binding`
/// and reports a spurious syntax error even though these tests expect `type mismatch`.
/// `telora-cst` handles contextual `use` cleanly without erroring.
const KNOWN_TS_CONTEXTUAL_USE_QUIRKS: &[&str] = &[
    "tests/language/src/check/diag-callable-repeat-alias/testee.telora",
    "tests/language/src/check/diag-callable-repeat-order/testee.telora",
    "tests/language/src/check/diag-callable-repeat-reverse/testee.telora",
];

#[derive(Debug, PartialEq, Eq)]
struct FlatItem {
    is_rule: bool,
    kind: String,
    start: usize,
    end: usize,
    depth: usize,
}

fn collect_ts(cst: &CstData) -> Vec<FlatItem> {
    let mut out = Vec::new();
    let mut stack = vec![(NodeRef::ROOT, 0usize)];
    while let Some((nr, depth)) = stack.pop() {
        match cst.get(nr) {
            Node::Token(tok, _) => {
                if !matches!(tok, Token::Whitespace | Token::Comment) {
                    let s = cst.span(nr);
                    out.push(FlatItem {
                        is_rule: false,
                        kind: format!("{tok:?}"),
                        start: s.start,
                        end: s.end,
                        depth,
                    });
                }
            }
            Node::Rule(rule, _) => {
                let s = cst.span(nr);
                out.push(FlatItem {
                    is_rule: true,
                    kind: format!("{rule:?}"),
                    start: s.start,
                    end: s.end,
                    depth,
                });
                let kids: Vec<NodeRef> = cst.children(nr).collect();
                for k in kids.into_iter().rev() {
                    stack.push((k, depth + 1));
                }
            }
        }
    }
    out
}

fn collect_rust(cst: &telora_cst::CstData) -> Vec<FlatItem> {
    let mut out = Vec::new();
    let mut stack = vec![(telora_cst::NodeRef::ROOT, 0usize)];
    while let Some((nr, depth)) = stack.pop() {
        match cst.get(nr) {
            telora_cst::Node::Token(tok, _) => {
                if !matches!(tok, telora_cst::Token::Whitespace | telora_cst::Token::Comment) {
                    let s = cst.span(nr);
                    out.push(FlatItem {
                        is_rule: false,
                        kind: format!("{tok:?}"),
                        start: s.start,
                        end: s.end,
                        depth,
                    });
                }
            }
            telora_cst::Node::Rule(rule, _) => {
                let s = cst.span(nr);
                out.push(FlatItem {
                    is_rule: true,
                    kind: format!("{rule:?}"),
                    start: s.start,
                    end: s.end,
                    depth,
                });
                let kids: Vec<telora_cst::NodeRef> = cst.children(nr).collect();
                for k in kids.into_iter().rev() {
                    stack.push((k, depth + 1));
                }
            }
        }
    }
    out
}

fn reconstruct_rust(cst: &telora_cst::CstData, source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    for i in 0..cst.node_count() {
        let nr = telora_cst::NodeRef(i);
        if let telora_cst::Node::Token(..) = cst.get(nr) {
            out.push_str(&source[cst.span(nr)]);
        }
    }
    out
}

fn collect_telora_files(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_telora_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "telora") {
            out.push(path);
        }
    }
}

#[test]
fn cst_parity_across_entire_repository() {
    let core_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let roots = [
        core_dir.join("modules"),
        core_dir.join("../../tests/language/src"),
        core_dir.join("../../examples"),
        core_dir.join("../../tests/fixtures"),
    ];
    let mut files = Vec::new();
    for root in &roots {
        collect_telora_files(root, &mut files);
    }
    assert!(!files.is_empty(), "no .telora files found");

    let mut sources = crate::source::SourceDatabase::default();
    let mut valid_count = 0usize;
    let mut invalid_count = 0usize;
    let mut mismatches = Vec::new();

    for path in &files {
        let text = std::fs::read_to_string(path).unwrap();
        let rel = path
            .strip_prefix(core_dir.join("../.."))
            .unwrap_or(path)
            .display()
            .to_string();
        let sid = sources.add(rel.as_str(), &text);
        let ts = super::super::parse(sid, &text);
        let rs = telora_cst::parse(&text);

        // Lossless invariant on EVERY file (valid and invalid).
        let recon = reconstruct_rust(&rs.syntax, &text);
        if recon != text {
            mismatches.push(format!("{rel}: non-lossless reconstruction (len {} vs {})", recon.len(), text.len()));
            continue;
        }

        if ts.diagnostics.is_empty() {
            valid_count += 1;
            if !rs.errors.is_empty() {
                mismatches.push(format!("{rel}: telora-cst errors on valid file: {:?}", rs.errors));
                continue;
            }
            let ts_items = collect_ts(&ts.syntax);
            let rs_items = collect_rust(&rs.syntax);
            if ts_items != rs_items {
                let first_diff = ts_items
                    .iter()
                    .zip(rs_items.iter())
                    .position(|(a, b)| a != b)
                    .unwrap_or_else(|| ts_items.len().min(rs_items.len()));
                let t = ts_items.get(first_diff);
                let r = rs_items.get(first_diff);
                mismatches.push(format!(
                    "{rel}: diff at #{first_diff} (ts len={} vs rs len={}):\n  ts={t:?}\n  rs={r:?}",
                    ts_items.len(),
                    rs_items.len()
                ));
            }
        } else {
            invalid_count += 1;
            if KNOWN_TS_CONTEXTUAL_USE_QUIRKS.contains(&rel.as_str()) {
                if !rs.errors.is_empty() {
                    mismatches.push(format!(
                        "{rel}: expected telora-cst to accept contextual `use`, got {:?}",
                        rs.errors
                    ));
                }
                continue;
            }
            // For invalid files, verify telora-cst doesn't silently pass syntax errors
            // (ignore semantic-only ast::validate diagnostics that live on valid CSTs).
            let ts_has_syntax_err = ts.diagnostics.iter().any(|d| {
                !d.message.starts_with("missing ")
            });
            if ts_has_syntax_err && rs.errors.is_empty() {
                mismatches.push(format!(
                    "{rel}: ts reported syntax error {:?} but telora-cst reported none",
                    ts.diagnostics[0].message
                ));
            }
        }
    }

    eprintln!(
        "cst_parity: checked {} files ({valid_count} valid, {invalid_count} invalid), {} mismatches",
        files.len(),
        mismatches.len()
    );
    if !mismatches.is_empty() {
        let preview = mismatches
            .iter()
            .take(30)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        panic!(
            "cst_parity found {} mismatches (showing first 30):\n{preview}",
            mismatches.len()
        );
    }
}

fn count_ts_nodes(cst: &CstData) -> usize {
    let mut count = 0usize;
    let mut stack = vec![NodeRef::ROOT];
    while let Some(nr) = stack.pop() {
        count += 1;
        if let Node::Rule(..) = cst.get(nr) {
            stack.extend(cst.children(nr));
        }
    }
    count
}

fn bench_workload(name: &str, items: &[(crate::source::SourceId, String)], warmup: usize, rounds: usize) {
    use std::hint::black_box;
    use std::time::Instant;

    let total_bytes: usize = items.iter().map(|(_, text)| text.len()).sum();
    let total_mb = total_bytes as f64 / (1024.0 * 1024.0);

    // Pre-parse TS CSTs to measure ast::validate independently and compare node counts.
    let mut ts_csts = Vec::with_capacity(items.len());
    let mut ts_nodes = 0usize;
    let mut rs_nodes = 0usize;
    for (sid, text) in items {
        let ts = super::super::parse(*sid, text);
        ts_nodes += count_ts_nodes(&ts.syntax);
        ts_csts.push((*sid, ts.syntax));
        let rs = telora_cst::parse(text);
        rs_nodes += rs.syntax.node_count();
    }

    for _ in 0..warmup {
        for (sid, text) in items {
            black_box(super::super::parse(*sid, text));
            black_box(telora_cst::lexer::lex(text));
            black_box(telora_cst::parse(text));
        }
        for (sid, cst) in &ts_csts {
            black_box(super::super::ast::validate(*sid, cst));
        }
    }

    let t0 = Instant::now();
    for _ in 0..rounds {
        for (sid, text) in items {
            black_box(super::super::parse(*sid, text));
        }
    }
    let ts_full = t0.elapsed() / rounds as u32;

    let t0 = Instant::now();
    for _ in 0..rounds {
        for (sid, cst) in &ts_csts {
            black_box(super::super::ast::validate(*sid, cst));
        }
    }
    let ast_val = t0.elapsed() / rounds as u32;
    let ts_cst_only = ts_full.saturating_sub(ast_val);

    let t0 = Instant::now();
    for _ in 0..rounds {
        for (_, text) in items {
            black_box(telora_cst::lexer::lex(text));
        }
    }
    let rs_lex = t0.elapsed() / rounds as u32;

    let t0 = Instant::now();
    for _ in 0..rounds {
        for (_, text) in items {
            black_box(telora_cst::parse(text));
        }
    }
    let rs_parse = t0.elapsed() / rounds as u32;

    let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0;
    let mbs = |d: std::time::Duration| total_mb / d.as_secs_f64().max(1e-12);
    let speedup_cst = ts_cst_only.as_secs_f64() / rs_parse.as_secs_f64().max(1e-12);
    let speedup_full = ts_full.as_secs_f64() / rs_parse.as_secs_f64().max(1e-12);

    eprintln!(
        "[{name}] files={} bytes={total_bytes} ({total_mb:.2} MiB) rounds={rounds} nodes(ts={ts_nodes}, rs={rs_nodes})\n  \
         ts_full     = {:7.3} ms ({:6.1} MB/s)\n  \
         ast_validate= {:7.3} ms\n  \
         ts_cst_only = {:7.3} ms ({:6.1} MB/s)\n  \
         rs_lex      = {:7.3} ms ({:6.1} MB/s)\n  \
         rs_parse    = {:7.3} ms ({:6.1} MB/s)\n  \
         speedup vs ts_cst_only = {speedup_cst:.2}x | vs ts_full = {speedup_full:.2}x",
        items.len(),
        ms(ts_full),
        mbs(ts_full),
        ms(ast_val),
        ms(ts_cst_only),
        mbs(ts_cst_only),
        ms(rs_lex),
        mbs(rs_lex),
        ms(rs_parse),
        mbs(rs_parse),
    );
}

#[test]
#[ignore]
fn cst_bench_vs_tree_sitter() {
    let core_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let roots = [
        core_dir.join("modules"),
        core_dir.join("../../tests/language/src"),
        core_dir.join("../../examples"),
        core_dir.join("../../tests/fixtures"),
    ];
    let mut files = Vec::new();
    for root in &roots {
        collect_telora_files(root, &mut files);
    }

    let mut sources = crate::source::SourceDatabase::default();
    let mut corpus = Vec::with_capacity(files.len());
    for path in &files {
        let text = std::fs::read_to_string(path).unwrap();
        let rel = path
            .strip_prefix(core_dir.join("../.."))
            .unwrap_or(path)
            .display()
            .to_string();
        let sid = sources.add(rel.as_str(), &text);
        corpus.push((sid, text));
    }

    eprintln!(
        "node size: telora-core Node={}B, telora-cst Node={}B",
        std::mem::size_of::<Node>(),
        std::mem::size_of::<telora_cst::Node>(),
    );

    bench_workload("repo-corpus", &corpus, 2, 50);

    let snippet = "\
type Item(T) = struct { id: Int, name: String, payload: T };
type Status = enum { Idle, Running(Int), Done(String) };
pub def process = fn(item: Item(Status)) -> String {
    let tag = match item.payload {
        Status::Idle => \"idle\",
        Status::Running(n) => `run-\\{n}`,
        Status::Done(msg) => msg,
    };
    `\\{item.id}:\\{item.name}=\\{tag}`
};
";
    let large_src = snippet.repeat(1000);
    let large_sid = sources.add("bench-large.telora", &large_src);
    bench_workload("large-module", &[(large_sid, large_src)], 1, 10);

    let mut chain = String::from("pub def x = 1");
    for _ in 1..2000 {
        chain.push_str(" + 1");
    }
    chain.push(';');
    let chain_sid = sources.add("bench-chain.telora", &chain);
    bench_workload("chain-2k", &[(chain_sid, chain)], 1, 10);

    let mut nested = String::from("pub def x = ");
    for _ in 0..2000 {
        nested.push('(');
    }
    nested.push('0');
    for _ in 0..2000 {
        nested.push(')');
    }
    nested.push(';');
    let nested_sid = sources.add("bench-nested.telora", &nested);
    bench_workload("nested-2k", &[(nested_sid, nested)], 1, 10);
}
