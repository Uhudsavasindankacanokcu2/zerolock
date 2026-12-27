//! Deterministic zero-downtime Expand-Contract SQL migration rewriter.
//! Compiles unsafe single-step DDL into runnable multi-phase Postgres/MySQL plans.

use crate::analyze::{AnalyzeOptions, Dialect};
use crate::sql::{clean_ident, split_sql_statements, split_top_level_commas, token_upper};

#[derive(Debug, Clone)]
pub struct RewritePlan {
    pub dialect: Dialect,
    pub statements_rewritten: usize,
    pub sql: String,
    pub notes: Vec<String>,
}

pub fn rewrite_migration(file: &str, input: &str, opts: &AnalyzeOptions) -> RewritePlan {
    let stmts = split_sql_statements(file, input);
    let mut out = String::new();
    let mut notes = Vec::new();
    let mut rewritten = 0usize;

    out.push_str(&format!(
        "-- zerolock expand-contract plan (dialect={}, pg_version={})\n",
        opts.dialect.as_str(),
        opts.pg_version
    ));

    let has_lock_timeout = stmts.iter().any(|s| {
        token_upper(&s.tokens, 0) == "SET"
            && s.normalized.to_ascii_lowercase().contains("lock_timeout")
    });

    if opts.dialect == Dialect::Postgres && !has_lock_timeout {
        out.push_str("SET lock_timeout = '2s';\nSET statement_timeout = '15s';\n\n");
        notes.push("Added lock_timeout (2s) and statement_timeout (15s) guards".to_string());
    }

    for stmt in &stmts {
        let t0 = token_upper(&stmt.tokens, 0);
        let t1 = token_upper(&stmt.tokens, 1);
        let t2 = token_upper(&stmt.tokens, 2);

        // 1. CREATE [UNIQUE] INDEX -> CREATE [UNIQUE] INDEX CONCURRENTLY (outside tx)
        if opts.dialect == Dialect::Postgres
            && t0 == "CREATE"
            && (t1 == "INDEX" || (t1 == "UNIQUE" && t2 == "INDEX"))
            && !stmt
                .normalized
                .to_ascii_uppercase()
                .contains("CONCURRENTLY")
        {
            rewritten += 1;
            let up = stmt.normalized.to_ascii_uppercase();
            let idx_pos = up.find("INDEX").unwrap_or(0) + 5;
            let safe = format!(
                "{} CONCURRENTLY{}",
                &stmt.normalized[..idx_pos],
                &stmt.normalized[idx_pos..]
            );
            out.push_str("-- Phase: concurrent index build (run outside transaction)\n");
            out.push_str(safe.trim_end_matches(';'));
            out.push_str(";\n\n");
            notes.push(format!(
                "Line {}: converted CREATE INDEX to CONCURRENTLY",
                stmt.line
            ));
            continue;
        }

        // 2. DROP INDEX -> DROP INDEX CONCURRENTLY
        if opts.dialect == Dialect::Postgres
            && t0 == "DROP"
            && t1 == "INDEX"
            && !stmt
                .normalized
                .to_ascii_uppercase()
                .contains("CONCURRENTLY")
        {
            rewritten += 1;
            let up = stmt.normalized.to_ascii_uppercase();
            let idx_pos = up.find("INDEX").unwrap_or(0) + 5;
            let safe = format!(
                "{} CONCURRENTLY{}",
                &stmt.normalized[..idx_pos],
                &stmt.normalized[idx_pos..]
            );
            out.push_str("-- Phase: concurrent index drop (run outside transaction)\n");
            out.push_str(safe.trim_end_matches(';'));
            out.push_str(";\n\n");
            notes.push(format!(
                "Line {}: converted DROP INDEX to CONCURRENTLY",
                stmt.line
            ));
            continue;
        }

        // 3. ALTER TABLE rewrites
        if t0 == "ALTER" && t1 == "TABLE" {
            let mut idx = 2usize;
            if token_upper(&stmt.tokens, idx) == "IF"
                && token_upper(&stmt.tokens, idx + 1) == "EXISTS"
            {
                idx += 2;
            }
            if token_upper(&stmt.tokens, idx) == "ONLY" {
                idx += 1;
            }
            let table = stmt
                .tokens
                .get(idx)
                .map(|s| clean_ident(s))
                .unwrap_or_default();
            let actions = if idx + 1 < stmt.tokens.len() {
                split_top_level_commas(&stmt.tokens[idx + 1..])
            } else {
                Vec::new()
            };

            if opts.dialect == Dialect::Mysql {
                let up = stmt.normalized.to_ascii_uppercase();
                if !up.contains("ALGORITHM=") && !up.contains("LOCK=NONE") {
                    rewritten += 1;
                    let base = stmt.raw.trim().trim_end_matches(';');
                    out.push_str(&format!("{}, ALGORITHM=INPLACE, LOCK=NONE;\n\n", base));
                    notes.push(format!(
                        "Line {}: appended ALGORITHM=INPLACE, LOCK=NONE on '{}'",
                        stmt.line, table
                    ));
                    continue;
                }
            }

            if opts.dialect == Dialect::Postgres && actions.len() == 1 {
                let act = &actions[0];
                let a0 = token_upper(act, 0);
                let a1 = token_upper(act, 1);
                let act_str = act.join(" ");
                let act_up = act_str.to_ascii_uppercase();

                // 3a. ADD CONSTRAINT ... FOREIGN KEY / CHECK -> NOT VALID + VALIDATE CONSTRAINT
                if a0 == "ADD"
                    && (act_up.contains("FOREIGN KEY") || act_up.contains("CHECK"))
                    && !act_up.contains("NOT VALID")
                {
                    rewritten += 1;
                    let cname = if a1 == "CONSTRAINT" {
                        act.get(2)
                            .map(|s| clean_ident(s))
                            .unwrap_or_else(|| format!("{}_chk", table))
                    } else {
                        format!("{}_chk_{}", table, stmt.line)
                    };
                    let add_body = if a1 == "CONSTRAINT" {
                        act_str.trim_end_matches(';').to_string()
                    } else {
                        format!(
                            "ADD CONSTRAINT {} {}",
                            cname,
                            act[1..].join(" ").trim_end_matches(';')
                        )
                    };
                    out.push_str(&format!(
                        "-- Phase 1 (metadata-only): register constraint without scanning existing rows\n\
                         ALTER TABLE {} {} NOT VALID;\n\
                         -- Phase 2 (SHARE UPDATE EXCLUSIVE, zero read/write blocking): validate existing rows\n\
                         ALTER TABLE {} VALIDATE CONSTRAINT {};\n\n",
                        table, add_body, table, cname
                    ));
                    notes.push(format!(
                        "Line {}: split constraint '{}' into NOT VALID + VALIDATE CONSTRAINT",
                        stmt.line, cname
                    ));
                    continue;
                }

                // 3b. ADD CONSTRAINT ... UNIQUE (...) -> CREATE UNIQUE INDEX CONCURRENTLY + USING INDEX
                if a0 == "ADD" && act_up.contains("UNIQUE") && !act_up.contains("USING INDEX") {
                    if let (Some(lp), Some(rp)) = (act_str.find('('), act_str.rfind(')')) {
                        if rp > lp {
                            rewritten += 1;
                            let cols = &act_str[lp + 1..rp];
                            let cname = if a1 == "CONSTRAINT" {
                                act.get(2)
                                    .map(|s| clean_ident(s))
                                    .unwrap_or_else(|| format!("{}_uniq", table))
                            } else {
                                format!("{}_uniq_{}", table, stmt.line)
                            };
                            let idx_name = format!("idx_{}", cname);
                            out.push_str(&format!(
                                "-- Phase 1 (outside transaction): build unique index concurrently\n\
                                 CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS {} ON {} ({});\n\
                                 -- Phase 2 (instant metadata attach): promote index to UNIQUE constraint\n\
                                 ALTER TABLE {} ADD CONSTRAINT {} UNIQUE USING INDEX {};\n\n",
                                idx_name, table, cols, table, cname, idx_name
                            ));
                            notes.push(format!("Line {}: rewrote inline UNIQUE on '{}' to CONCURRENTLY + USING INDEX", stmt.line, table));
                            continue;
                        }
                    }
                }

                // 3c. ALTER [COLUMN] col SET NOT NULL -> CHECK NOT VALID + VALIDATE + SET NOT NULL + DROP CHECK
                if a0 == "ALTER" && act_up.contains("SET NOT NULL") {
                    rewritten += 1;
                    let cidx = if a1 == "COLUMN" { 2 } else { 1 };
                    let col = act.get(cidx).map(|s| clean_ident(s)).unwrap_or_default();
                    let cname = format!("{}_{}_not_null", table, col);
                    out.push_str(&format!(
                        "-- Phase 1 (instant metadata): add NOT NULL check as NOT VALID\n\
                         ALTER TABLE {} ADD CONSTRAINT {} CHECK ({} IS NOT NULL) NOT VALID;\n\
                         -- Phase 2 (non-blocking scan): validate existing rows\n\
                         ALTER TABLE {} VALIDATE CONSTRAINT {};\n\
                         -- Phase 3 (PG 12+ skips full scan): promote to column NOT NULL and drop helper check\n\
                         ALTER TABLE {} ALTER COLUMN {} SET NOT NULL;\n\
                         ALTER TABLE {} DROP CONSTRAINT {};\n\n",
                        table, cname, col, table, cname, table, col, table, cname
                    ));
                    notes.push(format!(
                        "Line {}: rewrote SET NOT NULL on '{}.{}' into 3-phase NOT VALID check",
                        stmt.line, table, col
                    ));
                    continue;
                }

                // 3d. ALTER [COLUMN] col TYPE new_type -> 3-phase expand / batched backfill / contract template
                if a0 == "ALTER"
                    && (act_up.contains(" TYPE ") || act_up.contains(" SET DATA TYPE "))
                {
                    rewritten += 1;
                    let cidx = if a1 == "COLUMN" { 2 } else { 1 };
                    let col = act.get(cidx).map(|s| clean_ident(s)).unwrap_or_default();
                    let type_pos = act
                        .iter()
                        .position(|t| t.eq_ignore_ascii_case("TYPE"))
                        .unwrap_or(cidx + 1);
                    let new_type = act
                        .get(type_pos + 1)
                        .cloned()
                        .unwrap_or_else(|| "BIGINT".to_string());
                    let new_col = format!("{}_v2", col);
                    out.push_str(&format!(
                        "-- Phase 1 (Expand): add nullable destination column (instant metadata-only)\n\
                         ALTER TABLE {} ADD COLUMN IF NOT EXISTS {} {};\n\
                         -- Phase 2 (Dual-write + Batched Backfill): deploy app dual-writes, then backfill in keyset batches\n\
                         -- Example batch loop (run outside migration transaction):\n\
                         --   UPDATE {} SET {} = {} WHERE id > $last_id AND id <= $last_id + 10000 AND {} IS NULL;\n\
                         -- Phase 3 (Contract, next deploy): switch reads to '{}', then drop old '{}' column\n\n",
                        table, new_col, new_type, table, new_col, col, new_col, new_col, col
                    ));
                    notes.push(format!("Line {}: expanded rewriting ALTER COLUMN TYPE on '{}.{}' into 3-phase plan", stmt.line, table, col));
                    continue;
                }
            }
        }

        // Preserve already-safe statements verbatim
        out.push_str(stmt.raw.trim_end_matches(';'));
        out.push_str(";\n\n");
    }

    RewritePlan {
        dialect: opts.dialect,
        statements_rewritten: rewritten,
        sql: out,
        notes,
    }
}
