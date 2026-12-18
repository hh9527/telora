//! Source Map v3 generation (Base64 + VLQ) for `telora-js`.
use serde_json::json;
use std::collections::BTreeMap;
use telora_core::{
    mir::Mir,
    source::{Location, SourceId, TextRange},
};

#[derive(Clone, Debug)]
pub struct EmittedLine {
    pub text: String,
    pub loc: Option<Location>,
}

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(B64_TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            B64_TABLE[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64_TABLE[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn encode_vlq(value: i64, out: &mut String) {
    let mut vlq: u64 = if value < 0 {
        ((-value as u64) << 1) | 1
    } else {
        (value as u64) << 1
    };
    loop {
        let mut digit = (vlq & 0x1f) as usize;
        vlq >>= 5;
        if vlq > 0 {
            digit |= 0x20;
        }
        out.push(B64_TABLE[digit] as char);
        if vlq == 0 {
            break;
        }
    }
}

pub fn build_source_map(
    mir: &Mir,
    lines: &[EmittedLine],
    generated_file: Option<&str>,
    root_source_id: Option<SourceId>,
    root_source_name: Option<&str>,
) -> String {
    let mut source_indices: BTreeMap<SourceId, usize> = BTreeMap::new();
    let mut sources: Vec<String> = Vec::new();
    let mut sources_content: Vec<String> = Vec::new();

    for line in lines {
        let Some(loc) = line.loc else {
            continue;
        };
        if source_indices.contains_key(&loc.source) {
            continue;
        }
        let file = mir.sources.get(loc.source);
        let idx = sources.len();
        source_indices.insert(loc.source, idx);
        let display_name = if Some(loc.source) == root_source_id {
            root_source_name.unwrap_or(file.name.as_ref())
        } else {
            file.name.as_ref()
        };
        sources.push(display_name.to_owned());
        let len = file.text().byte_len() as u32;
        let full_text = file
            .text()
            .slice(TextRange { start: 0, end: len })
            .map(|c| c.into_owned())
            .unwrap_or_default();
        sources_content.push(full_text);
    }

    let mut mappings = String::new();
    let mut prev_src: i64 = 0;
    let mut prev_orig_line: i64 = 0;
    let mut prev_orig_col: i64 = 0;

    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            mappings.push(';');
        }
        let Some(loc) = line.loc else {
            continue;
        };
        let Some(&src_idx_usize) = source_indices.get(&loc.source) else {
            continue;
        };
        let file = mir.sources.get(loc.source);
        let pos = file.position(loc.start);
        let src_idx = src_idx_usize as i64;
        let orig_line = pos.line.saturating_sub(1) as i64;
        let orig_col = pos.column.saturating_sub(1) as i64;

        // Generated column is always 0 (one mapping segment per emitted line).
        encode_vlq(0, &mut mappings);
        encode_vlq(src_idx - prev_src, &mut mappings);
        encode_vlq(orig_line - prev_orig_line, &mut mappings);
        encode_vlq(orig_col - prev_orig_col, &mut mappings);

        prev_src = src_idx;
        prev_orig_line = orig_line;
        prev_orig_col = orig_col;
    }

    let mut map = serde_json::Map::new();
    map.insert("version".into(), json!(3));
    if let Some(file) = generated_file {
        map.insert("file".into(), json!(file));
    }
    map.insert("sources".into(), json!(sources));
    map.insert("sourcesContent".into(), json!(sources_content));
    map.insert("names".into(), json!([]));
    map.insert("mappings".into(), json!(mappings));
    serde_json::Value::Object(map).to_string()
}

#[cfg(test)]
mod tests {
    use super::encode_vlq;

    fn vlq_str(n: i64) -> String {
        let mut s = String::new();
        encode_vlq(n, &mut s);
        s
    }

    #[test]
    fn encodes_standard_base64_vlq() {
        assert_eq!(vlq_str(0), "A");
        assert_eq!(vlq_str(1), "C");
        assert_eq!(vlq_str(-1), "D");
        assert_eq!(vlq_str(16), "gB");
        assert_eq!(vlq_str(-16), "hB");
        assert_eq!(vlq_str(1000), "w+B");
    }
}
