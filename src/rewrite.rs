//! Deterministic zero-downtime Expand-Contract SQL migration rewriter.
//! Compiles unsafe single-step DDL into runnable multi-phase Postgres/MySQL plans.

use std::collections::BTreeSet;

use crate::analyze::{AnalyzeOptions, Dialect};
use crate::sql::{
    clean_ident, split_sql_statements, split_top_level_commas, token_upper, RawStatement,
};

#[derive(Debug, Clone, Default)]
pub struct RewriteOptions {
    pub preflight: bool,
}

#[derive(Debug, Clone)]
pub struct RewritePlan {
    pub dialect: Dialect,
    pub statements_rewritten: usize,
    pub sql: String,
    pub notes: Vec<String>,
}

pub fn rewrite_migration(file: &str, input: &str, opts: &AnalyzeOptions) -> RewritePlan {
    rewrite_migration_with_options(file, input, opts, &RewriteOptions::default())
}

pub fn rewrite_migration_with_options(
    file: &str,
    input: &str,
    opts: &AnalyzeOptions,
    rw_opts: &RewriteOptions,
) -> RewritePlan {
    let stmts = split_sql_statements(file, input);
    let mut out = String::new();
    let mut notes = Vec::new();
    let mut rewritten = 0usize;

    out.push_str(&format!(
        "-- zerolock expand-contract plan (dialect={}, pg_version={})\n",
        opts.dialect.as_str(),
        opts.pg_version
    ));

    if rw_opts.preflight {
        let tables = extract_target_tables(&stmts);
        append_preflight_checks(&mut out, opts.dialect, &tables);
        notes.push(format!(
            "Prepended {} pre-flight lock-holder check queries ({} table(s))",
            opts.dialect.as_str(),
            tables.len()
        ));
    }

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

fn extract_target_tables(stmts: &[RawStatement]) -> Vec<String> {
    let mut tables = BTreeSet::new();
    for stmt in stmts {
        let t0 = token_upper(&stmt.tokens, 0);
        let t1 = token_upper(&stmt.tokens, 1);
        let t2 = token_upper(&stmt.tokens, 2);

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
            if let Some(tok) = stmt.tokens.get(idx) {
                let t = clean_ident(tok);
                if !t.is_empty() {
                    tables.insert(t);
                }
            }
        } else if t0 == "CREATE" && (t1 == "INDEX" || (t1 == "UNIQUE" && t2 == "INDEX")) {
            let up: Vec<String> = stmt.tokens.iter().map(|s| s.to_ascii_uppercase()).collect();
            if let Some(on_pos) = up.iter().position(|t| t == "ON") {
                let mut next = on_pos + 1;
                if up.get(next).map(|s| s.as_str()) == Some("ONLY") {
                    next += 1;
                }
                if let Some(tok) = stmt.tokens.get(next) {
                    let t = clean_ident(tok);
                    if !t.is_empty() {
                        tables.insert(t);
                    }
                }
            }
        } else if t0 == "DROP" && t1 == "TABLE" {
            let mut idx = 2usize;
            if token_upper(&stmt.tokens, idx) == "IF"
                && token_upper(&stmt.tokens, idx + 1) == "EXISTS"
            {
                idx += 2;
            }
            if let Some(tok) = stmt.tokens.get(idx) {
                let t = clean_ident(tok);
                if !t.is_empty() {
                    tables.insert(t);
                }
            }
        } else if (t0 == "VACUUM" && t1 == "FULL") || t0 == "CLUSTER" || t0 == "TRUNCATE" {
            let mut idx = if t0 == "VACUUM" { 2 } else { 1 };
            if token_upper(&stmt.tokens, idx) == "TABLE" {
                idx += 1;
            }
            if let Some(tok) = stmt.tokens.get(idx) {
                let t = clean_ident(tok);
                if !t.is_empty() {
                    tables.insert(t);
                }
            }
        }
    }
    tables.into_iter().collect()
}

fn append_preflight_checks(out: &mut String, dialect: Dialect, tables: &[String]) {
    let quoted_list = if tables.is_empty() {
        String::new()
    } else {
        tables
            .iter()
            .map(|t| format!("'{}'", t.replace('\'', "''")))
            .collect::<Vec<_>>()
            .join(", ")
    };

    match dialect {
        Dialect::Postgres => {
            out.push_str("\n-- Phase 0 (Pre-flight): inspect active lock holders and long transactions before acquiring DDL locks\n");
            if quoted_list.is_empty() {
                out.push_str(
                    "SELECT a.pid, a.usename, a.state, now() - a.xact_start AS xact_age, l.mode, c.relname AS table_name, left(a.query, 120) AS query\n\
                     FROM pg_stat_activity a\n\
                     JOIN pg_locks l ON l.pid = a.pid\n\
                     JOIN pg_class c ON c.oid = l.relation\n\
                     WHERE a.pid <> pg_backend_pid()\n\
                       AND a.state <> 'idle'\n\
                     ORDER BY xact_age DESC NULLS LAST;\n\n",
                );
            } else {
                out.push_str(&format!(
                    "SELECT a.pid, a.usename, a.state, now() - a.xact_start AS xact_age, l.mode, c.relname AS table_name, left(a.query, 120) AS query\n\
                     FROM pg_stat_activity a\n\
                     JOIN pg_locks l ON l.pid = a.pid\n\
                     JOIN pg_class c ON c.oid = l.relation\n\
                     WHERE c.relname IN ({})\n\
                       AND a.pid <> pg_backend_pid()\n\
                     ORDER BY xact_age DESC NULLS LAST;\n\n\
                     -- Phase 0b (Pre-flight): check active autovacuum workers on target tables (autovacuum blocks ACCESS EXCLUSIVE)\n\
                     SELECT v.pid, c.relname AS table_name, v.phase, v.heap_blks_scanned, v.heap_blks_total\n\
                     FROM pg_stat_progress_vacuum v\n\
                     JOIN pg_class c ON c.oid = v.relid\n\
                     WHERE c.relname IN ({});\n\n",
                    quoted_list, quoted_list
                ));
            }
        }
        Dialect::Mysql => {
            out.push_str("\n-- Phase 0 (Pre-flight): inspect InnoDB transactions and metadata lock holders\n");
            if quoted_list.is_empty() {
                out.push_str(
                    "SELECT t.trx_id, t.trx_mysql_thread_id, t.trx_started, t.trx_state, left(t.trx_query, 120) AS query\n\
                     FROM information_schema.innodb_trx t\n\
                     ORDER BY t.trx_started ASC;\n\n",
                );
            } else {
                out.push_str(&format!(
                    "SELECT ml.OBJECT_SCHEMA, ml.OBJECT_NAME, ml.LOCK_TYPE, ml.LOCK_STATUS, th.PROCESSLIST_ID, th.PROCESSLIST_TIME, left(th.PROCESSLIST_INFO, 120) AS query\n\
                     FROM performance_schema.metadata_locks ml\n\
                     JOIN performance_schema.threads th ON th.THREAD_ID = ml.OWNER_THREAD_ID\n\
                     WHERE ml.OBJECT_NAME IN ({});\n\n",
                    quoted_list
                ));
            }
        }
        Dialect::Sqlite => {
            out.push_str(
                "\n-- Phase 0 (Pre-flight): ensure busy timeout and check foreign key integrity before rebuild\n\
                 PRAGMA busy_timeout = 5000;\n\
                 PRAGMA foreign_key_check;\n\n",
            );
        }
    }
}
