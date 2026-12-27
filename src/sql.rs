//! Clean-room multi-dialect SQL DDL lexer and statement splitter/parser.
//! Handles line/block comments, Postgres dollar-quoted blocks ($tag$...$tag$), quoted
//! identifiers/strings, migration down-section guards (goose/dbmate), and inline ignore pragmas.

use std::collections::BTreeSet;

#[derive(Debug, Clone)]
pub struct RawStatement {
    pub file: String,
    pub line: usize,
    pub raw: String,
    pub normalized: String,
    pub tokens: Vec<String>,
    pub ignores: BTreeSet<String>,
}

/// Split a SQL migration file into executable UP statements with exact starting line numbers.
pub fn split_sql_statements(file: &str, input: &str) -> Vec<RawStatement> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut pos = 0usize;
    let mut line = 1usize;

    let mut stmts = Vec::new();
    let mut cur_raw = String::new();
    let mut cur_norm = String::new();
    let mut stmt_start_line = 0usize;
    let mut pending_ignores: BTreeSet<String> = BTreeSet::new();
    let mut in_down_section = false;

    let flush = |cur_raw: &mut String,
                 cur_norm: &mut String,
                 stmt_start_line: &mut usize,
                 pending_ignores: &mut BTreeSet<String>,
                 stmts: &mut Vec<RawStatement>| {
        let trimmed = cur_raw.trim();
        let norm_trimmed = cur_norm.split_whitespace().collect::<Vec<_>>().join(" ");
        if !norm_trimmed.is_empty() {
            let tokens = tokenize_normalized(&norm_trimmed);
            if !tokens.is_empty() {
                stmts.push(RawStatement {
                    file: file.to_string(),
                    line: if *stmt_start_line > 0 {
                        *stmt_start_line
                    } else {
                        1
                    },
                    raw: trimmed.to_string(),
                    normalized: norm_trimmed,
                    tokens,
                    ignores: std::mem::take(pending_ignores),
                });
            }
        }
        cur_raw.clear();
        cur_norm.clear();
        *stmt_start_line = 0;
    };

    while pos < len {
        let b = bytes[pos];

        // Line comment: -- ...
        if b == b'-' && pos + 1 < len && bytes[pos + 1] == b'-' {
            let start = pos;
            while pos < len && bytes[pos] != b'\n' {
                pos += 1;
            }
            let comment = String::from_utf8_lossy(&bytes[start..pos]);
            let low = comment.to_ascii_lowercase();
            if low.contains("+goose down") || low.contains("migrate:down") {
                flush(
                    &mut cur_raw,
                    &mut cur_norm,
                    &mut stmt_start_line,
                    &mut pending_ignores,
                    &mut stmts,
                );
                in_down_section = true;
            } else if low.contains("+goose up") || low.contains("migrate:up") {
                in_down_section = false;
            }
            extract_ignore_rules(&comment, &mut pending_ignores);
            continue;
        }

        // Block comment: /* ... */ (supports nesting)
        if b == b'/' && pos + 1 < len && bytes[pos + 1] == b'*' {
            let start = pos;
            pos += 2;
            let mut depth = 1usize;
            while pos < len && depth > 0 {
                if bytes[pos] == b'\n' {
                    line += 1;
                }
                if pos + 1 < len && bytes[pos] == b'/' && bytes[pos + 1] == b'*' {
                    depth += 1;
                    pos += 2;
                } else if pos + 1 < len && bytes[pos] == b'*' && bytes[pos + 1] == b'/' {
                    depth -= 1;
                    pos += 2;
                } else {
                    pos += 1;
                }
            }
            let comment = String::from_utf8_lossy(&bytes[start..pos]);
            extract_ignore_rules(&comment, &mut pending_ignores);
            continue;
        }

        if in_down_section {
            if b == b'\n' {
                line += 1;
            }
            pos += 1;
            continue;
        }

        // Single-quoted string literal: '...' (with '' escape)
        if b == b'\'' {
            if stmt_start_line == 0 {
                stmt_start_line = line;
            }
            let start = pos;
            pos += 1;
            while pos < len {
                if bytes[pos] == b'\n' {
                    line += 1;
                }
                if bytes[pos] == b'\'' {
                    pos += 1;
                    if pos < len && bytes[pos] == b'\'' {
                        pos += 1;
                        continue;
                    }
                    break;
                }
                pos += 1;
            }
            let lit = String::from_utf8_lossy(&bytes[start..pos]);
            cur_raw.push_str(&lit);
            cur_norm.push_str(&lit);
            continue;
        }

        // Double-quoted or backtick-quoted identifier
        if b == b'"' || b == b'`' {
            if stmt_start_line == 0 {
                stmt_start_line = line;
            }
            let quote = b;
            let start = pos;
            pos += 1;
            while pos < len {
                if bytes[pos] == b'\n' {
                    line += 1;
                }
                if bytes[pos] == quote {
                    pos += 1;
                    if pos < len && bytes[pos] == quote {
                        pos += 1;
                        continue;
                    }
                    break;
                }
                pos += 1;
            }
            let ident = String::from_utf8_lossy(&bytes[start..pos]);
            cur_raw.push_str(&ident);
            cur_norm.push_str(&ident);
            continue;
        }

        // Postgres dollar-quoted block: $tag$ ... $tag$
        if b == b'$' {
            if let Some(tag_end) = find_dollar_tag_end(bytes, pos) {
                if stmt_start_line == 0 {
                    stmt_start_line = line;
                }
                let tag = &bytes[pos..=tag_end];
                let start = pos;
                pos = tag_end + 1;
                while pos < len {
                    if bytes[pos] == b'\n' {
                        line += 1;
                    }
                    if bytes[pos..].starts_with(tag) {
                        pos += tag.len();
                        break;
                    }
                    pos += 1;
                }
                let block = String::from_utf8_lossy(&bytes[start..pos]);
                cur_raw.push_str(&block);
                cur_norm.push_str(" $$BLOCK$$ ");
                continue;
            }
        }

        if b == b';' {
            cur_raw.push(';');
            flush(
                &mut cur_raw,
                &mut cur_norm,
                &mut stmt_start_line,
                &mut pending_ignores,
                &mut stmts,
            );
            pos += 1;
            continue;
        }

        if b == b'\n' {
            line += 1;
            if stmt_start_line > 0 {
                cur_raw.push('\n');
                cur_norm.push(' ');
            }
            pos += 1;
            continue;
        }

        let ch = input[pos..].chars().next().unwrap_or(' ');
        if !ch.is_whitespace() && stmt_start_line == 0 {
            stmt_start_line = line;
        }
        if stmt_start_line > 0 {
            cur_raw.push(ch);
            cur_norm.push(ch);
        }
        pos += ch.len_utf8();
    }

    flush(
        &mut cur_raw,
        &mut cur_norm,
        &mut stmt_start_line,
        &mut pending_ignores,
        &mut stmts,
    );
    stmts
}

fn find_dollar_tag_end(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'$') {
        return None;
    }
    let mut i = start + 1;
    while i < bytes.len() && i - start <= 32 {
        let b = bytes[i];
        if b == b'$' {
            return Some(i);
        }
        if !(b.is_ascii_alphanumeric() || b == b'_') {
            return None;
        }
        i += 1;
    }
    None
}

fn extract_ignore_rules(comment: &str, out: &mut BTreeSet<String>) {
    let low = comment.to_ascii_lowercase();
    if let Some(pos) = low.find("zerolock:ignore") {
        let rest = &comment[pos + "zerolock:ignore".len()..];
        let mut added = false;
        for tok in rest.split(|c: char| c.is_whitespace() || c == ',' || c == '*' || c == '/') {
            let clean = tok.trim().to_ascii_uppercase();
            if clean.starts_with("ZL-") {
                out.insert(clean);
                added = true;
            }
        }
        if !added {
            out.insert("ALL".to_string());
        }
    }
}

pub fn tokenize_normalized(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '\'' || c == '"' || c == '`' {
            let q = c;
            let mut tok = String::new();
            tok.push(q);
            i += 1;
            while i < chars.len() {
                let ch = chars[i];
                tok.push(ch);
                i += 1;
                if ch == q {
                    if i < chars.len() && chars[i] == q {
                        tok.push(chars[i]);
                        i += 1;
                        continue;
                    }
                    break;
                }
            }
            out.push(tok);
            continue;
        }
        if matches!(c, '(' | ')' | ',' | '=' | ';') {
            out.push(c.to_string());
            i += 1;
            continue;
        }
        let mut tok = String::new();
        while i < chars.len()
            && !chars[i].is_whitespace()
            && !matches!(chars[i], '(' | ')' | ',' | '=' | ';' | '\'' | '"' | '`')
        {
            tok.push(chars[i]);
            i += 1;
        }
        if !tok.is_empty() {
            out.push(tok);
        }
    }
    out
}

pub fn clean_ident(tok: &str) -> String {
    let stripped = tok
        .trim()
        .trim_matches(|c| c == '"' || c == '`' || c == ';');
    // Strip schema prefix like public.orders -> orders
    let base = stripped.rsplit('.').next().unwrap_or(stripped);
    base.trim_matches(|c| c == '"' || c == '`')
        .to_ascii_lowercase()
}

/// Split comma-separated clauses at parenthesis depth 0.
pub fn split_top_level_commas(tokens: &[String]) -> Vec<Vec<String>> {
    let mut parts = Vec::new();
    let mut cur = Vec::new();
    let mut depth = 0usize;
    for t in tokens {
        match t.as_str() {
            "(" => {
                depth += 1;
                cur.push(t.clone());
            }
            ")" => {
                depth = depth.saturating_sub(1);
                cur.push(t.clone());
            }
            "," if depth == 0 => {
                if !cur.is_empty() {
                    parts.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(t.clone()),
        }
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    parts
}

pub fn token_upper(tokens: &[String], idx: usize) -> String {
    tokens
        .get(idx)
        .map(|s| s.to_ascii_uppercase())
        .unwrap_or_default()
}
