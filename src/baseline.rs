//! Baseline schema auto-loaders for Prisma (`schema.prisma`), Drizzle Kit (`*_snapshot.json`),
//! and Alembic (`versions/*.py`) migration histories.
//!
//! Converts declarative ORM schemas into canonical `CREATE TABLE` DDL fed directly into
//! zerolock's stateful `Catalog` before auditing new migrations.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::json::{parse_json, JsonVal};

/// Parse a Prisma `schema.prisma` file into canonical `CREATE TABLE` SQL statements.
pub fn parse_prisma_schema(content: &str) -> String {
    // First pass: collect all model names so relation fields can be skipped cleanly.
    let mut model_names: BTreeSet<String> = BTreeSet::new();
    for raw_line in content.lines() {
        let line = strip_prisma_comment(raw_line).trim();
        if let Some(rest) = line.strip_prefix("model ") {
            if let Some(name) = rest.split_whitespace().next() {
                model_names.insert(name.trim_end_matches('{').to_string());
            }
        }
    }

    let mut out = String::new();
    let mut in_model = false;
    let mut current_model = String::new();
    let mut mapped_table: Option<String> = None;
    let mut cols: Vec<String> = Vec::new();

    for raw_line in content.lines() {
        let line = strip_prisma_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if !in_model {
            if let Some(rest) = line.strip_prefix("model ") {
                if let Some(name) = rest.split_whitespace().next() {
                    current_model = name.trim_end_matches('{').to_string();
                    mapped_table = None;
                    cols.clear();
                    if line.contains('{') {
                        in_model = true;
                    }
                }
            }
            continue;
        }

        if line.starts_with('}') {
            let table_name = mapped_table
                .take()
                .unwrap_or_else(|| current_model.to_ascii_lowercase());
            if !table_name.is_empty() && !cols.is_empty() {
                out.push_str(&format!(
                    "CREATE TABLE {} (\n  {}\n);\n",
                    table_name,
                    cols.join(",\n  ")
                ));
            }
            in_model = false;
            current_model.clear();
            cols.clear();
            continue;
        }

        if line.starts_with("@@map(") {
            if let Some(tbl) = extract_quoted_arg(line, "@@map(") {
                mapped_table = Some(tbl);
            }
            continue;
        }
        if line.starts_with("@@") {
            continue;
        }

        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 2 {
            continue;
        }
        let raw_col = parts[0];
        let raw_ty = parts[1];
        if raw_ty.ends_with("[]") {
            continue;
        }
        let nullable = raw_ty.ends_with('?');
        let base_ty = raw_ty.trim_end_matches('?');
        if model_names.contains(base_ty) {
            continue;
        }

        let col_name = extract_quoted_arg(line, "@map(").unwrap_or_else(|| raw_col.to_string());
        let sql_ty = map_prisma_type(base_ty, line);
        let null_sql = if nullable { "" } else { " NOT NULL" };
        cols.push(format!("{} {}{}", col_name, sql_ty, null_sql));
    }

    out
}

fn strip_prisma_comment(line: &str) -> &str {
    if let Some(idx) = line.find("//") {
        &line[..idx]
    } else {
        line
    }
}

fn extract_quoted_arg(line: &str, prefix: &str) -> Option<String> {
    let start = line.find(prefix)? + prefix.len();
    let rest = &line[start..];
    let q1 = rest.find('"')?;
    let after = &rest[q1 + 1..];
    let q2 = after.find('"')?;
    Some(after[..q2].to_string())
}

fn map_prisma_type(base: &str, full_line: &str) -> String {
    let lower = full_line.to_ascii_lowercase();
    if let Some(pos) = lower.find("@db.varchar(") {
        let rest = &full_line[pos + "@db.varchar(".len()..];
        if let Some(end) = rest.find(')') {
            let n = rest[..end].trim();
            if n.chars().all(|c| c.is_ascii_digit()) && !n.is_empty() {
                return format!("VARCHAR({})", n);
            }
        }
    }
    if let Some(pos) = lower.find("@db.char(") {
        let rest = &full_line[pos + "@db.char(".len()..];
        if let Some(end) = rest.find(')') {
            let n = rest[..end].trim();
            if n.chars().all(|c| c.is_ascii_digit()) && !n.is_empty() {
                return format!("CHAR({})", n);
            }
        }
    }
    if lower.contains("@db.uuid") {
        return "UUID".to_string();
    }
    if lower.contains("@db.timestamptz") {
        return "TIMESTAMPTZ".to_string();
    }
    if lower.contains("@db.smallint") {
        return "SMALLINT".to_string();
    }
    match base {
        "Int" => "INTEGER".to_string(),
        "BigInt" => "BIGINT".to_string(),
        "String" => "TEXT".to_string(),
        "Boolean" => "BOOLEAN".to_string(),
        "DateTime" => "TIMESTAMP".to_string(),
        "Float" => "DOUBLE PRECISION".to_string(),
        "Decimal" => "NUMERIC".to_string(),
        "Json" => "JSONB".to_string(),
        "Bytes" => "BYTEA".to_string(),
        _ => "TEXT".to_string(),
    }
}

/// Parse a Drizzle Kit `meta/*_snapshot.json` file into canonical `CREATE TABLE` SQL statements.
pub fn parse_drizzle_snapshot(content: &str) -> Result<String, String> {
    let root = parse_json(content)?;
    let Some(JsonVal::Obj(tables)) = root.get("tables") else {
        return Err("drizzle snapshot missing top-level 'tables' object".to_string());
    };

    let mut out = String::new();
    for (key, tbl_val) in tables {
        let Some(JsonVal::Obj(tbl_obj)) = Some(tbl_val) else {
            continue;
        };
        let tbl_name = tbl_obj
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or_else(|| key.rsplit('.').next().unwrap_or(key));
        let Some(JsonVal::Obj(cols_obj)) = tbl_obj.get("columns") else {
            continue;
        };

        let mut cols = Vec::new();
        for (col_key, col_val) in cols_obj {
            let col_name = col_val
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or(col_key);
            let col_type = col_val
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("text");
            let not_null = col_val
                .get("notNull")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
                || col_val
                    .get("primaryKey")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
            let null_sql = if not_null { " NOT NULL" } else { "" };
            cols.push(format!(
                "{} {}{}",
                col_name,
                col_type.to_ascii_uppercase(),
                null_sql
            ));
        }

        if !tbl_name.is_empty() && !cols.is_empty() {
            out.push_str(&format!(
                "CREATE TABLE {} (\n  {}\n);\n",
                tbl_name,
                cols.join(",\n  ")
            ));
        }
    }
    Ok(out)
}

/// Parse Alembic Python revision files (`op.create_table(...)` and `op.execute("...")`)
/// into canonical SQL statements for baseline catalog replay.
pub fn parse_alembic_python(content: &str) -> String {
    let mut out = String::new();
    // Only extract inside upgrade() if downgrade() is also present so we never replay rollback ops.
    let scope = match content.find("def downgrade") {
        Some(idx) => &content[..idx],
        None => content,
    };

    // 1. Extract op.create_table('table_name', sa.Column(...), ...)
    let mut search_from = 0usize;
    while let Some(rel) = scope[search_from..].find("op.create_table(") {
        let start = search_from + rel + "op.create_table(".len();
        if let Some(end) = find_matching_paren(scope, start) {
            let body = &scope[start..end];
            if let Some(sql) = convert_alembic_create_table(body) {
                out.push_str(&sql);
            }
            search_from = end + 1;
        } else {
            break;
        }
    }

    // 2. Extract literal op.execute("...") / op.execute('...')
    let mut exec_from = 0usize;
    while let Some(rel) = scope[exec_from..].find("op.execute(") {
        let start = exec_from + rel + "op.execute(".len();
        if let Some(end) = find_matching_paren(scope, start) {
            let arg = scope[start..end].trim();
            if let Some(sql) = unquote_python_literal(arg) {
                let trimmed = sql.trim();
                if !trimmed.is_empty() {
                    out.push_str(trimmed.trim_end_matches(';'));
                    out.push_str(";\n");
                }
            }
            exec_from = end + 1;
        } else {
            break;
        }
    }

    out
}

fn find_matching_paren(src: &str, open_after: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    let mut depth = 1usize;
    let mut i = open_after;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' => quote = Some(b),
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn unquote_python_literal(s: &str) -> Option<String> {
    let t = s.trim();
    for delim in ["\"\"\"", "'''", "\"", "'"] {
        if t.len() >= delim.len() * 2 && t.starts_with(delim) && t.ends_with(delim) {
            return Some(t[delim.len()..t.len() - delim.len()].to_string());
        }
    }
    None
}

fn convert_alembic_create_table(body: &str) -> Option<String> {
    let first_comma = body.find(',')?;
    let tbl = unquote_python_literal(&body[..first_comma])?;
    let mut cols = Vec::new();

    let mut pos = first_comma + 1;
    while let Some(rel) = body[pos..].find("Column(") {
        let col_start = pos + rel + "Column(".len();
        let Some(col_end) = find_matching_paren(body, col_start) else {
            break;
        };
        let col_body = &body[col_start..col_end];
        let args = split_top_level_args(col_body);
        if args.len() >= 2 {
            if let Some(col_name) = unquote_python_literal(&args[0]) {
                let sql_ty = map_sqlalchemy_type(&args[1]);
                let nullable_false = args[2..].iter().any(|a| {
                    let compact: String = a.chars().filter(|c| !c.is_whitespace()).collect();
                    compact.eq_ignore_ascii_case("nullable=False")
                        || compact.eq_ignore_ascii_case("primary_key=True")
                });
                let null_sql = if nullable_false { " NOT NULL" } else { "" };
                cols.push(format!("{} {}{}", col_name, sql_ty, null_sql));
            }
        }
        pos = col_end + 1;
    }

    if tbl.is_empty() || cols.is_empty() {
        return None;
    }
    Some(format!(
        "CREATE TABLE {} (\n  {}\n);\n",
        tbl,
        cols.join(",\n  ")
    ))
}

fn split_top_level_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    let mut quote: Option<u8> = None;
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' => quote = Some(b),
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                out.push(s[start..i].trim().to_string());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let tail = s[start..].trim();
    if !tail.is_empty() {
        out.push(tail.to_string());
    }
    out
}

fn map_sqlalchemy_type(expr: &str) -> String {
    let t = expr.trim();
    let low = t.to_ascii_lowercase();
    if low.contains("string(") || low.contains("varchar(") {
        if let Some(lp) = t.find('(') {
            if let Some(rp) = t[lp + 1..].find(')') {
                let inner = t[lp + 1..lp + 1 + rp].trim();
                let digits = inner.strip_prefix("length=").unwrap_or(inner).trim();
                if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
                    return format!("VARCHAR({})", digits);
                }
            }
        }
        return "TEXT".to_string();
    }
    if low.contains("bigint") {
        return "BIGINT".to_string();
    }
    if low.contains("smallint") {
        return "SMALLINT".to_string();
    }
    if low.contains("integer") || low.contains("int(") {
        return "INTEGER".to_string();
    }
    if low.contains("boolean") {
        return "BOOLEAN".to_string();
    }
    if low.contains("datetime") || low.contains("timestamp") {
        return "TIMESTAMP".to_string();
    }
    if low.contains("numeric") || low.contains("decimal") {
        return "NUMERIC".to_string();
    }
    if low.contains("jsonb") {
        return "JSONB".to_string();
    }
    if low.contains("uuid") {
        return "UUID".to_string();
    }
    "TEXT".to_string()
}

/// Load a single baseline schema file (`.sql`, `.prisma`, Drizzle `.json`, or Alembic `.py`).
pub fn load_baseline_file(path: &Path) -> Result<Option<(String, String)>, String> {
    let body = fs::read_to_string(path).map_err(|e| format!("read {}: {}", path.display(), e))?;
    let label = path.to_string_lossy().into_owned();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    match ext.as_str() {
        "sql" => Ok(Some((label, body))),
        "prisma" => {
            let sql = parse_prisma_schema(&body);
            if sql.is_empty() {
                Ok(None)
            } else {
                Ok(Some((label, sql)))
            }
        }
        "json" => {
            if body.contains("\"tables\"") {
                if let Ok(sql) = parse_drizzle_snapshot(&body) {
                    if !sql.is_empty() {
                        return Ok(Some((label, sql)));
                    }
                }
            }
            Ok(None)
        }
        "py" => {
            if body.contains("op.create_table(") || body.contains("op.execute(") {
                let sql = parse_alembic_python(&body);
                if !sql.is_empty() {
                    return Ok(Some((label, sql)));
                }
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

/// Collect baseline schema and migration history files from a directory or explicit file list.
/// Auto-discovers `.sql`, `schema.prisma`, Drizzle `*_snapshot.json`, and Alembic `.py` files.
pub fn collect_baseline_inputs(paths: &[String]) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    for raw in paths {
        let p = Path::new(raw);
        if p.is_dir() {
            let mut found = Vec::new();
            walk_baseline_dir(p, &mut found)?;
            found.sort();
            for fp in found {
                if let Some(entry) = load_baseline_file(&fp)? {
                    out.push(entry);
                }
            }
        } else if let Some(entry) = load_baseline_file(p)? {
            out.push(entry);
        } else {
            return Err(format!(
                "unsupported or empty baseline schema file: {}",
                raw
            ));
        }
    }
    Ok(out)
}

fn walk_baseline_dir(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("read_dir {}: {}", dir.display(), e))?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !matches!(
                name,
                ".git" | "node_modules" | "target" | "vendor" | "__pycache__" | ".venv"
            ) {
                walk_baseline_dir(&p, out)?;
            }
        } else {
            let ext = p
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let fname = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let is_supported = ext == "sql"
                || ext == "prisma"
                || ext == "py"
                || (ext == "json" && fname.contains("snapshot"));
            if is_supported {
                out.push(p);
            }
        }
    }
    Ok(())
}
