//! Stateful SQL migration schema & lock-queue physics simulator for PostgreSQL, MySQL, and SQLite.

use std::collections::{BTreeMap, BTreeSet};

use crate::sql::{
    clean_ident, split_sql_statements, split_top_level_commas, token_upper, RawStatement,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Postgres,
    Mysql,
    Sqlite,
}

impl Dialect {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "postgres" | "postgresql" | "pg" => Some(Dialect::Postgres),
            "mysql" | "mariadb" | "innodb" => Some(Dialect::Mysql),
            "sqlite" | "sqlite3" => Some(Dialect::Sqlite),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Dialect::Postgres => "postgres",
            Dialect::Mysql => "mysql",
            Dialect::Sqlite => "sqlite",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Low,
    Medium,
    High,
    Critical,
}

impl Severity {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "low" => Some(Severity::Low),
            "medium" | "med" => Some(Severity::Medium),
            "high" => Some(Severity::High),
            "critical" | "crit" => Some(Severity::Critical),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Severity::Low => "low",
            Severity::Medium => "medium",
            Severity::High => "high",
            Severity::Critical => "critical",
        }
    }

    pub fn sarif_level(&self) -> &'static str {
        match self {
            Severity::Critical | Severity::High => "error",
            Severity::Medium => "warning",
            Severity::Low => "note",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ColumnState {
    pub name: String,
    pub data_type: String,
    pub varchar_len: Option<usize>,
    pub nullable: bool,
    pub validated_not_null_check: bool,
}

#[derive(Debug, Clone)]
pub struct TableState {
    pub name: String,
    pub columns: BTreeMap<String, ColumnState>,
    pub created_in_current_file: bool,
    pub created_in_current_tx: bool,
    pub unique_indexes: BTreeSet<String>,
    pub unvalidated_constraints: BTreeMap<String, String>, // constraint -> target col if NOT NULL check
}

impl TableState {
    fn new(name: &str, current_file: bool, current_tx: bool) -> Self {
        Self {
            name: name.to_string(),
            columns: BTreeMap::new(),
            created_in_current_file: current_file,
            created_in_current_tx: current_tx,
            unique_indexes: BTreeSet::new(),
            unvalidated_constraints: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Catalog {
    pub tables: BTreeMap<String, TableState>,
}

impl Catalog {
    pub fn mark_history_boundary(&mut self) {
        for t in self.tables.values_mut() {
            t.created_in_current_file = false;
            t.created_in_current_tx = false;
        }
    }

    fn is_brand_new_table(&self, table: &str) -> bool {
        self.tables
            .get(table)
            .map(|t| t.created_in_current_file || t.created_in_current_tx)
            .unwrap_or(false)
    }
}

#[derive(Debug, Clone)]
pub struct StatementLock {
    pub file: String,
    pub line: usize,
    pub table: String,
    pub operation: String,
    pub lock_mode: String,
    pub blocks_reads: bool,
    pub blocks_writes: bool,
    pub rewrites_table: bool,
    pub in_transaction: bool,
    pub has_lock_timeout: bool,
    pub sql_preview: String,
}

#[derive(Debug, Clone)]
pub struct Finding {
    pub rule_id: String,
    pub severity: Severity,
    pub file: String,
    pub line: usize,
    pub table: String,
    pub lock_mode: String,
    pub blocks_reads: bool,
    pub blocks_writes: bool,
    pub rewrites_table: bool,
    pub title: String,
    pub detail: String,
    pub remediation: String,
}

#[derive(Debug, Clone)]
pub struct AuditReport {
    pub dialect: Dialect,
    pub pg_version: u32,
    pub files_scanned: usize,
    pub statements_analyzed: usize,
    pub tables_tracked: usize,
    pub locks: Vec<StatementLock>,
    pub findings: Vec<Finding>,
}

impl AuditReport {
    pub fn exceeds(&self, min: Severity) -> bool {
        self.findings.iter().any(|f| f.severity >= min)
    }

    pub fn count_by_severity(&self) -> (usize, usize, usize, usize) {
        let (mut c, mut h, mut m, mut l) = (0, 0, 0, 0);
        for f in &self.findings {
            match f.severity {
                Severity::Critical => c += 1,
                Severity::High => h += 1,
                Severity::Medium => m += 1,
                Severity::Low => l += 1,
            }
        }
        (c, h, m, l)
    }
}

#[derive(Debug, Clone)]
pub struct AnalyzeOptions {
    pub dialect: Dialect,
    pub pg_version: u32,
}

impl Default for AnalyzeOptions {
    fn default() -> Self {
        Self {
            dialect: Dialect::Postgres,
            pg_version: 17,
        }
    }
}

/// Replay prior schema history files (without reporting findings on historical files)
/// to populate the live Catalog before auditing target migrations.
pub fn replay_history(catalog: &mut Catalog, files: &[(String, String)], opts: &AnalyzeOptions) {
    for (name, content) in files {
        let _ = analyze_file_into(catalog, name, content, opts, false);
        catalog.mark_history_boundary();
    }
}

pub fn analyze_migrations(
    history_files: &[(String, String)],
    target_files: &[(String, String)],
    opts: &AnalyzeOptions,
) -> AuditReport {
    let mut catalog = Catalog::default();
    replay_history(&mut catalog, history_files, opts);

    let mut all_locks = Vec::new();
    let mut all_findings = Vec::new();
    let mut total_stmts = 0usize;

    for (name, content) in target_files {
        let (stmts, locks, findings) = analyze_file_into(&mut catalog, name, content, opts, true);
        total_stmts += stmts;
        all_locks.extend(locks);
        all_findings.extend(findings);
        catalog.mark_history_boundary();
    }

    AuditReport {
        dialect: opts.dialect,
        pg_version: opts.pg_version,
        files_scanned: target_files.len(),
        statements_analyzed: total_stmts,
        tables_tracked: catalog.tables.len(),
        locks: all_locks,
        findings: all_findings,
    }
}

fn analyze_file_into(
    catalog: &mut Catalog,
    file: &str,
    content: &str,
    opts: &AnalyzeOptions,
    emit_findings: bool,
) -> (usize, Vec<StatementLock>, Vec<Finding>) {
    let stmts = split_sql_statements(file, content);
    let mut locks = Vec::new();
    let mut findings = Vec::new();

    let mut in_tx = false;
    let mut has_lock_timeout = false;
    let mut sqlite_fk_off = false;
    let mut sqlite_busy_timeout = false;
    let mut tx_heavy_tables: BTreeSet<String> = BTreeSet::new();
    let mut tx_had_dml = false;

    for stmt in &stmts {
        let t0 = token_upper(&stmt.tokens, 0);
        let t1 = token_upper(&stmt.tokens, 1);
        let t2 = token_upper(&stmt.tokens, 2);

        // Transaction control
        if t0 == "BEGIN" || (t0 == "START" && t1 == "TRANSACTION") {
            in_tx = true;
            tx_heavy_tables.clear();
            tx_had_dml = false;
            continue;
        }
        if t0 == "COMMIT" || t0 == "END" || t0 == "ROLLBACK" {
            in_tx = false;
            tx_heavy_tables.clear();
            tx_had_dml = false;
            for tb in catalog.tables.values_mut() {
                tb.created_in_current_tx = false;
            }
            continue;
        }

        // Session / PRAGMA settings
        if t0 == "SET" {
            let low = stmt.normalized.to_ascii_lowercase();
            if low.contains("lock_timeout") && !low.contains("'0'") && !low.contains("= 0") {
                has_lock_timeout = true;
            }
            continue;
        }
        if t0 == "PRAGMA" {
            let low = stmt.normalized.to_ascii_lowercase();
            if low.contains("foreign_keys") && (low.contains("off") || low.contains("0")) {
                sqlite_fk_off = true;
            }
            if low.contains("busy_timeout") {
                sqlite_busy_timeout = true;
            }
            continue;
        }

        // CREATE TABLE
        if t0 == "CREATE"
            && (t1 == "TABLE"
                || ((t1 == "TEMP" || t1 == "TEMPORARY" || t1 == "UNLOGGED") && t2 == "TABLE"))
        {
            handle_create_table(catalog, stmt, in_tx, &mut locks);
            continue;
        }

        // CREATE [UNIQUE] INDEX [CONCURRENTLY]
        if t0 == "CREATE" && (t1 == "INDEX" || (t1 == "UNIQUE" && t2 == "INDEX")) {
            handle_create_index(
                catalog,
                stmt,
                opts,
                in_tx,
                has_lock_timeout,
                emit_findings,
                &mut locks,
                &mut findings,
            );
            continue;
        }

        // DROP INDEX [CONCURRENTLY]
        if t0 == "DROP" && t1 == "INDEX" {
            handle_drop_index(
                stmt,
                opts,
                in_tx,
                has_lock_timeout,
                emit_findings,
                &mut locks,
                &mut findings,
            );
            continue;
        }

        // ALTER TABLE
        if t0 == "ALTER" && t1 == "TABLE" {
            handle_alter_table(
                catalog,
                stmt,
                opts,
                in_tx,
                has_lock_timeout,
                emit_findings,
                &mut tx_heavy_tables,
                tx_had_dml,
                &mut locks,
                &mut findings,
            );
            continue;
        }

        // ALTER TYPE ... ADD VALUE
        if t0 == "ALTER" && t1 == "TYPE" && opts.dialect == Dialect::Postgres {
            let up = stmt.normalized.to_ascii_uppercase();
            if up.contains("ADD VALUE") && in_tx && opts.pg_version < 12 && emit_findings {
                push_finding(
                    &mut findings,
                    stmt,
                    Finding {
                        rule_id: "ZL-PG-003".to_string(),
                        severity: Severity::Critical,
                        file: stmt.file.clone(),
                        line: stmt.line,
                        table: clean_ident(stmt.tokens.get(2).map(|s| s.as_str()).unwrap_or("")),
                        lock_mode: "EXCLUSIVE".to_string(),
                        blocks_reads: false,
                        blocks_writes: true,
                        rewrites_table: false,
                        title: "ALTER TYPE ... ADD VALUE cannot run inside a transaction block before PostgreSQL 12".to_string(),
                        detail: "PostgreSQL < 12 rejects enum value additions inside explicit BEGIN..COMMIT blocks.".to_string(),
                        remediation: "Run ALTER TYPE ... ADD VALUE outside an explicit transaction or target PostgreSQL 12+.".to_string(),
                    },
                );
            }
            continue;
        }

        // VACUUM FULL / CLUSTER / TRUNCATE
        if (t0 == "VACUUM" && t1 == "FULL") || t0 == "CLUSTER" || t0 == "TRUNCATE" {
            let table = extract_simple_target_table(stmt);
            let is_new = !table.is_empty() && catalog.is_brand_new_table(&table);
            locks.push(StatementLock {
                file: stmt.file.clone(),
                line: stmt.line,
                table: table.clone(),
                operation: if t0 == "VACUUM" {
                    "VACUUM FULL".to_string()
                } else {
                    t0.clone()
                },
                lock_mode: "ACCESS EXCLUSIVE".to_string(),
                blocks_reads: true,
                blocks_writes: true,
                rewrites_table: t0 != "TRUNCATE",
                in_transaction: in_tx,
                has_lock_timeout,
                sql_preview: truncate_sql(&stmt.normalized, 96),
            });
            if emit_findings && !is_new && opts.dialect == Dialect::Postgres {
                push_finding(
                    &mut findings,
                    stmt,
                    Finding {
                        rule_id: "ZL-PG-013".to_string(),
                        severity: Severity::Critical,
                        file: stmt.file.clone(),
                        line: stmt.line,
                        table,
                        lock_mode: "ACCESS EXCLUSIVE".to_string(),
                        blocks_reads: true,
                        blocks_writes: true,
                        rewrites_table: t0 != "TRUNCATE",
                        title: format!("{} acquires ACCESS EXCLUSIVE lock on existing table", t0),
                        detail: "Blocks all concurrent reads and writes for the entire duration of the rewrite or truncation.".to_string(),
                        remediation: "Use pg_repack or incremental batched cleanup instead of VACUUM FULL / CLUSTER / TRUNCATE in production migrations.".to_string(),
                    },
                );
            }
            continue;
        }

        // DROP TABLE (SQLite 12-step guard + Postgres drop lock)
        if t0 == "DROP" && t1 == "TABLE" {
            let mut idx = 2usize;
            if token_upper(&stmt.tokens, idx) == "IF"
                && token_upper(&stmt.tokens, idx + 1) == "EXISTS"
            {
                idx += 2;
            }
            let table = stmt
                .tokens
                .get(idx)
                .map(|s| clean_ident(s))
                .unwrap_or_default();
            let is_new = !table.is_empty() && catalog.is_brand_new_table(&table);
            catalog.tables.remove(&table);
            locks.push(StatementLock {
                file: stmt.file.clone(),
                line: stmt.line,
                table: table.clone(),
                operation: "DROP TABLE".to_string(),
                lock_mode: if opts.dialect == Dialect::Sqlite {
                    "EXCLUSIVE".to_string()
                } else {
                    "ACCESS EXCLUSIVE".to_string()
                },
                blocks_reads: true,
                blocks_writes: true,
                rewrites_table: false,
                in_transaction: in_tx,
                has_lock_timeout,
                sql_preview: truncate_sql(&stmt.normalized, 96),
            });
            if emit_findings
                && !is_new
                && opts.dialect == Dialect::Sqlite
                && (!sqlite_fk_off || !sqlite_busy_timeout)
            {
                push_finding(
                    &mut findings,
                    stmt,
                    Finding {
                        rule_id: "ZL-SQ-001".to_string(),
                        severity: Severity::High,
                        file: stmt.file.clone(),
                        line: stmt.line,
                        table,
                        lock_mode: "EXCLUSIVE".to_string(),
                        blocks_reads: true,
                        blocks_writes: true,
                        rewrites_table: false,
                        title: "SQLite DROP TABLE rebuild without PRAGMA busy_timeout and foreign_keys guard".to_string(),
                        detail: "Dropping a referenced table in SQLite without PRAGMA foreign_keys = OFF and PRAGMA busy_timeout risks SQLITE_BUSY lock failures or broken FK references.".to_string(),
                        remediation: "Set PRAGMA busy_timeout = 5000; and PRAGMA foreign_keys = OFF; around transactional 12-step table rebuilds, then run PRAGMA foreign_key_check;.".to_string(),
                    },
                );
            }
            continue;
        }

        // Unbounded UPDATE / DELETE backfill inside migration
        if t0 == "UPDATE" || t0 == "DELETE" {
            tx_had_dml = true;
            let table = if t0 == "UPDATE" {
                stmt.tokens
                    .get(1)
                    .map(|s| clean_ident(s))
                    .unwrap_or_default()
            } else {
                let idx = if t1 == "FROM" { 2 } else { 1 };
                stmt.tokens
                    .get(idx)
                    .map(|s| clean_ident(s))
                    .unwrap_or_default()
            };
            let is_new = !table.is_empty() && catalog.is_brand_new_table(&table);
            let up_tokens: Vec<String> =
                stmt.tokens.iter().map(|s| s.to_ascii_uppercase()).collect();
            let has_where = up_tokens.iter().any(|t| t == "WHERE");
            let has_limit = up_tokens.iter().any(|t| t == "LIMIT" || t == "CTID");
            if emit_findings && !is_new && !has_where && !has_limit {
                push_finding(
                    &mut findings,
                    stmt,
                    Finding {
                        rule_id: "ZL-ALL-001".to_string(),
                        severity: Severity::High,
                        file: stmt.file.clone(),
                        line: stmt.line,
                        table: table.clone(),
                        lock_mode: "ROW EXCLUSIVE".to_string(),
                        blocks_reads: false,
                        blocks_writes: true,
                        rewrites_table: false,
                        title: format!("Unbounded {} on '{}' without WHERE or batching inside migration", t0, table),
                        detail: "Updating or deleting every row in a single migration statement holds row locks across the entire table and causes severe MVCC/WAL bloat.".to_string(),
                        remediation: "Move backfills to an asynchronous keyset-batched job (e.g. 5,000-10,000 rows per batch by primary key).".to_string(),
                    },
                );
            }
            if emit_findings
                && in_tx
                && !tx_heavy_tables.is_empty()
                && opts.dialect == Dialect::Postgres
            {
                push_finding(
                    &mut findings,
                    stmt,
                    Finding {
                        rule_id: "ZL-PG-011".to_string(),
                        severity: Severity::High,
                        file: stmt.file.clone(),
                        line: stmt.line,
                        table,
                        lock_mode: "ACCESS EXCLUSIVE".to_string(),
                        blocks_reads: true,
                        blocks_writes: true,
                        rewrites_table: false,
                        title: "Bulk DML runs in the same transaction after an ACCESS EXCLUSIVE DDL lock".to_string(),
                        detail: "Locks acquired by earlier ALTER TABLE statements remain held until COMMIT while this DML executes.".to_string(),
                        remediation: "Split schema DDL and data backfills into separate transactions/migrations.".to_string(),
                    },
                );
            }
        }
    }

    (stmts.len(), locks, findings)
}

fn handle_create_table(
    catalog: &mut Catalog,
    stmt: &RawStatement,
    in_tx: bool,
    locks: &mut Vec<StatementLock>,
) {
    let mut idx = 1usize;
    while idx < stmt.tokens.len() {
        let u = token_upper(&stmt.tokens, idx);
        if matches!(u.as_str(), "TEMP" | "TEMPORARY" | "UNLOGGED" | "TABLE") {
            idx += 1;
            continue;
        }
        break;
    }
    if token_upper(&stmt.tokens, idx) == "IF"
        && token_upper(&stmt.tokens, idx + 1) == "NOT"
        && token_upper(&stmt.tokens, idx + 2) == "EXISTS"
    {
        idx += 3;
    }
    let table = stmt
        .tokens
        .get(idx)
        .map(|s| clean_ident(s))
        .unwrap_or_default();
    if table.is_empty() {
        return;
    }

    let mut ts = TableState::new(&table, true, in_tx);
    // Parse column definitions inside the first (...) block
    if let Some(open) = stmt.tokens.iter().position(|t| t == "(") {
        let mut depth = 0usize;
        let mut close = stmt.tokens.len();
        for (i, tok) in stmt.tokens.iter().enumerate().skip(open) {
            if tok == "(" {
                depth += 1;
            } else if tok == ")" {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    close = i;
                    break;
                }
            }
        }
        if close > open + 1 {
            let body = &stmt.tokens[open + 1..close];
            for col_clause in split_top_level_commas(body) {
                if col_clause.len() < 2 {
                    continue;
                }
                let first_u = token_upper(&col_clause, 0);
                if matches!(
                    first_u.as_str(),
                    "CONSTRAINT" | "PRIMARY" | "UNIQUE" | "FOREIGN" | "CHECK" | "INDEX" | "KEY"
                ) {
                    continue;
                }
                let col_name = clean_ident(&col_clause[0]);
                let (dtype, vlen) = parse_type_spec(&col_clause[1..]);
                let joined_u = col_clause
                    .iter()
                    .map(|s| s.to_ascii_uppercase())
                    .collect::<Vec<_>>()
                    .join(" ");
                let nullable = !joined_u.contains("NOT NULL") && !joined_u.contains("PRIMARY KEY");
                ts.columns.insert(
                    col_name.clone(),
                    ColumnState {
                        name: col_name,
                        data_type: dtype,
                        varchar_len: vlen,
                        nullable,
                        validated_not_null_check: !nullable,
                    },
                );
            }
        }
    }
    catalog.tables.insert(table.clone(), ts);
    locks.push(StatementLock {
        file: stmt.file.clone(),
        line: stmt.line,
        table,
        operation: "CREATE TABLE".to_string(),
        lock_mode: "ACCESS SHARE".to_string(),
        blocks_reads: false,
        blocks_writes: false,
        rewrites_table: false,
        in_transaction: in_tx,
        has_lock_timeout: true,
        sql_preview: truncate_sql(&stmt.normalized, 96),
    });
}

#[allow(clippy::too_many_arguments)]
fn handle_create_index(
    catalog: &mut Catalog,
    stmt: &RawStatement,
    opts: &AnalyzeOptions,
    in_tx: bool,
    has_lock_timeout: bool,
    emit_findings: bool,
    locks: &mut Vec<StatementLock>,
    findings: &mut Vec<Finding>,
) {
    let up_tokens: Vec<String> = stmt.tokens.iter().map(|s| s.to_ascii_uppercase()).collect();
    let is_unique = up_tokens.get(1).map(|s| s.as_str()) == Some("UNIQUE");
    let is_concurrent = up_tokens.iter().any(|t| t == "CONCURRENTLY");

    // Extract index name and ON <table>
    let on_pos = up_tokens.iter().position(|t| t == "ON");
    let table = on_pos
        .and_then(|p| {
            let mut next = p + 1;
            if up_tokens.get(next).map(|s| s.as_str()) == Some("ONLY") {
                next += 1;
            }
            stmt.tokens.get(next).map(|s| clean_ident(s))
        })
        .unwrap_or_default();

    let idx_name = on_pos
        .and_then(|p| {
            if p >= 1 {
                Some(clean_ident(&stmt.tokens[p - 1]))
            } else {
                None
            }
        })
        .unwrap_or_default();

    if is_unique && !table.is_empty() && !idx_name.is_empty() {
        catalog
            .tables
            .entry(table.clone())
            .or_insert_with(|| TableState::new(&table, false, false))
            .unique_indexes
            .insert(idx_name);
    }

    let is_new = !table.is_empty() && catalog.is_brand_new_table(&table);
    let (lock_mode, blocks_writes) = match opts.dialect {
        Dialect::Postgres => {
            if is_concurrent {
                ("SHARE UPDATE EXCLUSIVE", false)
            } else {
                ("SHARE", true)
            }
        }
        Dialect::Mysql => {
            let up = stmt.normalized.to_ascii_uppercase();
            if up.contains("LOCK=NONE") || up.contains("LOCK = NONE") {
                ("INPLACE / LOCK=NONE", false)
            } else {
                ("INPLACE / LOCK=SHARED", true)
            }
        }
        Dialect::Sqlite => ("EXCLUSIVE", true),
    };

    locks.push(StatementLock {
        file: stmt.file.clone(),
        line: stmt.line,
        table: table.clone(),
        operation: if is_concurrent {
            "CREATE INDEX CONCURRENTLY".to_string()
        } else {
            "CREATE INDEX".to_string()
        },
        lock_mode: lock_mode.to_string(),
        blocks_reads: opts.dialect == Dialect::Sqlite,
        blocks_writes,
        rewrites_table: false,
        in_transaction: in_tx,
        has_lock_timeout,
        sql_preview: truncate_sql(&stmt.normalized, 96),
    });

    if !emit_findings || opts.dialect != Dialect::Postgres {
        return;
    }

    if is_concurrent && in_tx {
        push_finding(
            findings,
            stmt,
            Finding {
                rule_id: "ZL-PG-003".to_string(),
                severity: Severity::Critical,
                file: stmt.file.clone(),
                line: stmt.line,
                table: table.clone(),
                lock_mode: "SHARE UPDATE EXCLUSIVE".to_string(),
                blocks_reads: false,
                blocks_writes: false,
                rewrites_table: false,
                title: "CREATE INDEX CONCURRENTLY cannot execute inside a transaction block"
                    .to_string(),
                detail: "PostgreSQL immediately aborts CREATE INDEX CONCURRENTLY when wrapped in BEGIN..COMMIT.".to_string(),
                remediation: "Move CREATE INDEX CONCURRENTLY outside any explicit transaction block (or disable transactional wrapping in your migration runner).".to_string(),
            },
        );
    }

    if !is_concurrent && !is_new {
        push_finding(
            findings,
            stmt,
            Finding {
                rule_id: "ZL-PG-001".to_string(),
                severity: Severity::Critical,
                file: stmt.file.clone(),
                line: stmt.line,
                table: table.clone(),
                lock_mode: "SHARE".to_string(),
                blocks_reads: false,
                blocks_writes: true,
                rewrites_table: false,
                title: format!(
                    "CREATE INDEX on existing table '{}' without CONCURRENTLY blocks all writes",
                    table
                ),
                detail: "Standard CREATE INDEX holds a SHARE lock for the entire index build, stalling all INSERT, UPDATE, and DELETE queries.".to_string(),
                remediation: "Use CREATE INDEX CONCURRENTLY outside a transaction block.".to_string(),
            },
        );
        if !has_lock_timeout {
            push_lock_timeout_finding(findings, stmt, &table, "SHARE");
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_drop_index(
    stmt: &RawStatement,
    opts: &AnalyzeOptions,
    in_tx: bool,
    has_lock_timeout: bool,
    emit_findings: bool,
    locks: &mut Vec<StatementLock>,
    findings: &mut Vec<Finding>,
) {
    let up_tokens: Vec<String> = stmt.tokens.iter().map(|s| s.to_ascii_uppercase()).collect();
    let is_concurrent = up_tokens.iter().any(|t| t == "CONCURRENTLY");
    let target = stmt
        .tokens
        .last()
        .map(|s| clean_ident(s))
        .unwrap_or_default();

    locks.push(StatementLock {
        file: stmt.file.clone(),
        line: stmt.line,
        table: target.clone(),
        operation: if is_concurrent {
            "DROP INDEX CONCURRENTLY".to_string()
        } else {
            "DROP INDEX".to_string()
        },
        lock_mode: if is_concurrent {
            "SHARE UPDATE EXCLUSIVE".to_string()
        } else {
            "ACCESS EXCLUSIVE".to_string()
        },
        blocks_reads: !is_concurrent,
        blocks_writes: !is_concurrent,
        rewrites_table: false,
        in_transaction: in_tx,
        has_lock_timeout,
        sql_preview: truncate_sql(&stmt.normalized, 96),
    });

    if !emit_findings || opts.dialect != Dialect::Postgres {
        return;
    }
    if is_concurrent && in_tx {
        push_finding(
            findings,
            stmt,
            Finding {
                rule_id: "ZL-PG-003".to_string(),
                severity: Severity::Critical,
                file: stmt.file.clone(),
                line: stmt.line,
                table: target.clone(),
                lock_mode: "SHARE UPDATE EXCLUSIVE".to_string(),
                blocks_reads: false,
                blocks_writes: false,
                rewrites_table: false,
                title: "DROP INDEX CONCURRENTLY cannot execute inside a transaction block"
                    .to_string(),
                detail: "PostgreSQL aborts DROP INDEX CONCURRENTLY inside BEGIN..COMMIT."
                    .to_string(),
                remediation: "Run DROP INDEX CONCURRENTLY outside a transaction block.".to_string(),
            },
        );
    } else if !is_concurrent {
        push_finding(
            findings,
            stmt,
            Finding {
                rule_id: "ZL-PG-002".to_string(),
                severity: Severity::Critical,
                file: stmt.file.clone(),
                line: stmt.line,
                table: target.clone(),
                lock_mode: "ACCESS EXCLUSIVE".to_string(),
                blocks_reads: true,
                blocks_writes: true,
                rewrites_table: false,
                title: format!(
                    "DROP INDEX '{}' without CONCURRENTLY acquires ACCESS EXCLUSIVE lock",
                    target
                ),
                detail: "Dropping an index non-concurrently blocks all SELECT, INSERT, UPDATE, and DELETE statements on its parent table.".to_string(),
                remediation: "Use DROP INDEX CONCURRENTLY IF EXISTS outside a transaction block.".to_string(),
            },
        );
        if !has_lock_timeout {
            push_lock_timeout_finding(findings, stmt, &target, "ACCESS EXCLUSIVE");
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_alter_table(
    catalog: &mut Catalog,
    stmt: &RawStatement,
    opts: &AnalyzeOptions,
    in_tx: bool,
    has_lock_timeout: bool,
    emit_findings: bool,
    tx_heavy_tables: &mut BTreeSet<String>,
    tx_had_dml: bool,
    locks: &mut Vec<StatementLock>,
    findings: &mut Vec<Finding>,
) {
    let mut idx = 2usize;
    if token_upper(&stmt.tokens, idx) == "IF" && token_upper(&stmt.tokens, idx + 1) == "EXISTS" {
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
    if table.is_empty() {
        return;
    }
    let is_new = catalog.is_brand_new_table(&table);
    let actions_tokens = if idx + 1 < stmt.tokens.len() {
        &stmt.tokens[idx + 1..]
    } else {
        &[]
    };
    let actions = split_top_level_commas(actions_tokens);

    // MySQL InnoDB DDL physics
    if opts.dialect == Dialect::Mysql {
        handle_mysql_alter(
            catalog,
            stmt,
            &table,
            is_new,
            &actions,
            in_tx,
            emit_findings,
            locks,
            findings,
        );
        return;
    }

    let mut worst_lock = "ACCESS EXCLUSIVE";
    let mut blocks_reads = true;
    let mut blocks_writes = true;
    let mut rewrites_table = false;
    let mut only_validate = !actions.is_empty();
    let mut emitted_lock_timeout = false;

    for act in &actions {
        let a0 = token_upper(act, 0);
        let a1 = token_upper(act, 1);
        let up_act = act
            .iter()
            .map(|s| s.to_ascii_uppercase())
            .collect::<Vec<_>>()
            .join(" ");

        if a0 == "VALIDATE" && a1 == "CONSTRAINT" {
            let cname = act.get(2).map(|s| clean_ident(s)).unwrap_or_default();
            if let Some(tb) = catalog.tables.get_mut(&table) {
                if let Some(target_col) = tb.unvalidated_constraints.remove(&cname) {
                    if let Some(col) = tb.columns.get_mut(&target_col) {
                        col.validated_not_null_check = true;
                    }
                }
            }
            continue;
        }
        only_validate = false;

        // ADD [COLUMN]
        if a0 == "ADD"
            && (a1 == "COLUMN"
                || (a1 != "CONSTRAINT"
                    && a1 != "PRIMARY"
                    && a1 != "UNIQUE"
                    && a1 != "FOREIGN"
                    && a1 != "CHECK"))
        {
            let mut cidx = if a1 == "COLUMN" { 2 } else { 1 };
            if token_upper(act, cidx) == "IF"
                && token_upper(act, cidx + 1) == "NOT"
                && token_upper(act, cidx + 2) == "EXISTS"
            {
                cidx += 3;
            }
            let col_name = act.get(cidx).map(|s| clean_ident(s)).unwrap_or_default();
            let rest = if cidx + 1 < act.len() {
                &act[cidx + 1..]
            } else {
                &[]
            };
            let (dtype, vlen) = parse_type_spec(rest);
            let nullable = !up_act.contains("NOT NULL");

            let has_default = up_act.contains("DEFAULT");
            let volatile_default = is_volatile_default(&up_act);

            if emit_findings && !is_new && opts.dialect == Dialect::Postgres {
                if has_default && (opts.pg_version < 11 || volatile_default) {
                    rewrites_table = true;
                    push_finding(
                        findings,
                        stmt,
                        Finding {
                            rule_id: "ZL-PG-004".to_string(),
                            severity: Severity::Critical,
                            file: stmt.file.clone(),
                            line: stmt.line,
                            table: table.clone(),
                            lock_mode: "ACCESS EXCLUSIVE".to_string(),
                            blocks_reads: true,
                            blocks_writes: true,
                            rewrites_table: true,
                            title: format!(
                                "ADD COLUMN '{}' with {} DEFAULT triggers full table rewrite on '{}'",
                                col_name,
                                if volatile_default { "volatile" } else { "pre-PG11" },
                                table
                            ),
                            detail: "Volatile defaults (random(), gen_random_uuid(), clock_timestamp(), now()) rewrite every heap page under ACCESS EXCLUSIVE even on PostgreSQL 17.".to_string(),
                            remediation: "Add the column nullable without a volatile DEFAULT, set the DEFAULT in a second ALTER TABLE, then backfill in batches.".to_string(),
                        },
                    );
                }
                if up_act.contains("UNIQUE") {
                    push_finding(
                        findings,
                        stmt,
                        Finding {
                            rule_id: "ZL-PG-009".to_string(),
                            severity: Severity::Critical,
                            file: stmt.file.clone(),
                            line: stmt.line,
                            table: table.clone(),
                            lock_mode: "ACCESS EXCLUSIVE".to_string(),
                            blocks_reads: true,
                            blocks_writes: true,
                            rewrites_table: false,
                            title: format!("Inline UNIQUE on ADD COLUMN '{}' builds index under ACCESS EXCLUSIVE", col_name),
                            detail: "An inline UNIQUE constraint builds the backing B-tree while holding ACCESS EXCLUSIVE on the table.".to_string(),
                            remediation: "Add the column first, build a CREATE UNIQUE INDEX CONCURRENTLY, then attach via ADD CONSTRAINT ... UNIQUE USING INDEX.".to_string(),
                        },
                    );
                }
                if up_act.contains("REFERENCES") {
                    push_finding(
                        findings,
                        stmt,
                        Finding {
                            rule_id: "ZL-PG-007".to_string(),
                            severity: Severity::High,
                            file: stmt.file.clone(),
                            line: stmt.line,
                            table: table.clone(),
                            lock_mode: "SHARE ROW EXCLUSIVE".to_string(),
                            blocks_reads: false,
                            blocks_writes: true,
                            rewrites_table: false,
                            title: format!("Inline FOREIGN KEY REFERENCES on ADD COLUMN '{}' validates under write lock", col_name),
                            detail: "Adding an inline foreign key locks both tables and runs a full validation scan.".to_string(),
                            remediation: "Add the column, then ADD CONSTRAINT ... FOREIGN KEY (...) REFERENCES ... NOT VALID, followed by VALIDATE CONSTRAINT.".to_string(),
                        },
                    );
                }
                if dtype == "varchar" && vlen.is_some() {
                    push_finding(
                        findings,
                        stmt,
                        Finding {
                            rule_id: "ZL-PG-014".to_string(),
                            severity: Severity::Low,
                            file: stmt.file.clone(),
                            line: stmt.line,
                            table: table.clone(),
                            lock_mode: "ACCESS EXCLUSIVE".to_string(),
                            blocks_reads: true,
                            blocks_writes: true,
                            rewrites_table: false,
                            title: format!("Prefer TEXT + CHECK NOT VALID over VARCHAR({}) on '{}'", vlen.unwrap_or(0), col_name),
                            detail: "Changing a VARCHAR(n) bound later requires ACCESS EXCLUSIVE; TEXT with a NOT VALID check constraint can be updated with zero table rewrites.".to_string(),
                            remediation: "Use TEXT plus ADD CONSTRAINT ... CHECK (char_length(col) <= N) NOT VALID.".to_string(),
                        },
                    );
                }
            }

            if !col_name.is_empty() {
                catalog
                    .tables
                    .entry(table.clone())
                    .or_insert_with(|| TableState::new(&table, false, false))
                    .columns
                    .insert(
                        col_name.clone(),
                        ColumnState {
                            name: col_name,
                            data_type: dtype,
                            varchar_len: vlen,
                            nullable,
                            validated_not_null_check: !nullable,
                        },
                    );
            }
            continue;
        }

        // ADD [CONSTRAINT name] FOREIGN KEY / CHECK / UNIQUE / PRIMARY KEY
        if a0 == "ADD" {
            let (cname, body_start) = if a1 == "CONSTRAINT" {
                (
                    act.get(2).map(|s| clean_ident(s)).unwrap_or_default(),
                    3usize,
                )
            } else {
                (String::new(), 1usize)
            };
            let rest_u = act[body_start.min(act.len())..]
                .iter()
                .map(|s| s.to_ascii_uppercase())
                .collect::<Vec<_>>()
                .join(" ");
            let not_valid = rest_u.contains("NOT VALID");
            let using_index = rest_u.contains("USING INDEX");

            if rest_u.starts_with("FOREIGN KEY") {
                worst_lock = "SHARE ROW EXCLUSIVE";
                blocks_reads = false;
                if emit_findings && !is_new && !not_valid && opts.dialect == Dialect::Postgres {
                    push_finding(
                        findings,
                        stmt,
                        Finding {
                            rule_id: "ZL-PG-007".to_string(),
                            severity: Severity::High,
                            file: stmt.file.clone(),
                            line: stmt.line,
                            table: table.clone(),
                            lock_mode: "SHARE ROW EXCLUSIVE".to_string(),
                            blocks_reads: false,
                            blocks_writes: true,
                            rewrites_table: false,
                            title: format!("ADD FOREIGN KEY on '{}' without NOT VALID blocks writes on both tables", table),
                            detail: "Validating a foreign key inline acquires SHARE ROW EXCLUSIVE on both child and referenced tables while scanning every row.".to_string(),
                            remediation: "Add the constraint with NOT VALID, then run ALTER TABLE ... VALIDATE CONSTRAINT in a separate step (SHARE UPDATE EXCLUSIVE).".to_string(),
                        },
                    );
                }
            } else if rest_u.starts_with("CHECK") {
                if not_valid && !cname.is_empty() {
                    if let Some(nn_col) = extract_is_not_null_col(&act[body_start.min(act.len())..])
                    {
                        catalog
                            .tables
                            .entry(table.clone())
                            .or_insert_with(|| TableState::new(&table, false, false))
                            .unvalidated_constraints
                            .insert(cname, nn_col);
                    }
                }
                if emit_findings && !is_new && !not_valid && opts.dialect == Dialect::Postgres {
                    push_finding(
                        findings,
                        stmt,
                        Finding {
                            rule_id: "ZL-PG-008".to_string(),
                            severity: Severity::High,
                            file: stmt.file.clone(),
                            line: stmt.line,
                            table: table.clone(),
                            lock_mode: "ACCESS EXCLUSIVE".to_string(),
                            blocks_reads: true,
                            blocks_writes: true,
                            rewrites_table: false,
                            title: format!("ADD CHECK constraint on '{}' without NOT VALID scans table under ACCESS EXCLUSIVE", table),
                            detail: "PostgreSQL scans the entire table to verify a CHECK constraint while blocking all reads and writes.".to_string(),
                            remediation: "Add CHECK (...) NOT VALID first, then run VALIDATE CONSTRAINT separately.".to_string(),
                        },
                    );
                }
            } else if (rest_u.starts_with("UNIQUE") || rest_u.starts_with("PRIMARY KEY"))
                && emit_findings
                && !is_new
                && !using_index
                && opts.dialect == Dialect::Postgres
            {
                push_finding(
                    findings,
                    stmt,
                    Finding {
                        rule_id: "ZL-PG-009".to_string(),
                        severity: Severity::Critical,
                        file: stmt.file.clone(),
                        line: stmt.line,
                        table: table.clone(),
                        lock_mode: "ACCESS EXCLUSIVE".to_string(),
                        blocks_reads: true,
                        blocks_writes: true,
                        rewrites_table: false,
                        title: format!("ADD {} constraint on '{}' without USING INDEX builds index under ACCESS EXCLUSIVE", if rest_u.starts_with("PRIMARY") { "PRIMARY KEY" } else { "UNIQUE" }, table),
                        detail: "Inline UNIQUE / PRIMARY KEY constraints lock out all readers and writers for the full duration of B-tree index creation.".to_string(),
                        remediation: "Build CREATE UNIQUE INDEX CONCURRENTLY first, then run ALTER TABLE ... ADD CONSTRAINT ... UNIQUE USING INDEX <idx>.".to_string(),
                    },
                );
            }
            continue;
        }

        // ALTER [COLUMN] col SET NOT NULL | TYPE ...
        if a0 == "ALTER" {
            let cidx = if a1 == "COLUMN" { 2 } else { 1 };
            let col_name = act.get(cidx).map(|s| clean_ident(s)).unwrap_or_default();
            let rest = &act[(cidx + 1).min(act.len())..];
            let rest_u = rest
                .iter()
                .map(|s| s.to_ascii_uppercase())
                .collect::<Vec<_>>()
                .join(" ");

            if rest_u.contains("SET NOT NULL") {
                let already_safe = catalog
                    .tables
                    .get(&table)
                    .and_then(|t| t.columns.get(&col_name))
                    .map(|c| !c.nullable || (opts.pg_version >= 12 && c.validated_not_null_check))
                    .unwrap_or(false);
                if emit_findings && !is_new && !already_safe && opts.dialect == Dialect::Postgres {
                    push_finding(
                        findings,
                        stmt,
                        Finding {
                            rule_id: "ZL-PG-005".to_string(),
                            severity: Severity::High,
                            file: stmt.file.clone(),
                            line: stmt.line,
                            table: table.clone(),
                            lock_mode: "ACCESS EXCLUSIVE".to_string(),
                            blocks_reads: true,
                            blocks_writes: true,
                            rewrites_table: false,
                            title: format!("SET NOT NULL on '{}.{}' performs full table scan under ACCESS EXCLUSIVE", table, col_name),
                            detail: "Without a previously validated CHECK (col IS NOT NULL) constraint (PG 12+), PostgreSQL scans every row while blocking all reads and writes.".to_string(),
                            remediation: format!("Phase 1: ADD CONSTRAINT {}_{}_nn CHECK ({} IS NOT NULL) NOT VALID; Phase 2: VALIDATE CONSTRAINT; Phase 3: SET NOT NULL + DROP CONSTRAINT.", table, col_name, col_name),
                        },
                    );
                }
                if let Some(tb) = catalog.tables.get_mut(&table) {
                    if let Some(col) = tb.columns.get_mut(&col_name) {
                        col.nullable = false;
                    }
                }
            } else if rest_u.starts_with("TYPE ") || rest_u.starts_with("SET DATA TYPE ") {
                let type_start = if rest_u.starts_with("SET DATA TYPE ") {
                    3
                } else {
                    1
                };
                let (new_type, new_len) = parse_type_spec(&rest[type_start.min(rest.len())..]);
                let has_using = rest_u.contains(" USING ");
                let prev_col = catalog
                    .tables
                    .get(&table)
                    .and_then(|t| t.columns.get(&col_name))
                    .cloned();

                let safe_widening = if has_using {
                    false
                } else if let Some(ref pc) = prev_col {
                    is_safe_pg_type_widening(&pc.data_type, pc.varchar_len, &new_type, new_len)
                } else {
                    false
                };

                if emit_findings && !is_new && !safe_widening && opts.dialect == Dialect::Postgres {
                    rewrites_table = true;
                    push_finding(
                        findings,
                        stmt,
                        Finding {
                            rule_id: "ZL-PG-006".to_string(),
                            severity: Severity::Critical,
                            file: stmt.file.clone(),
                            line: stmt.line,
                            table: table.clone(),
                            lock_mode: "ACCESS EXCLUSIVE".to_string(),
                            blocks_reads: true,
                            blocks_writes: true,
                            rewrites_table: true,
                            title: format!("ALTER COLUMN '{}.{}' TYPE {} triggers full table rewrite under ACCESS EXCLUSIVE", table, col_name, new_type),
                            detail: "Changing column storage representation rewrites the entire heap and rebuilds every index while blocking all traffic.".to_string(),
                            remediation: "Use 3-phase expand-contract: add a new column, dual-write & backfill in batches, swap reads, then drop the old column.".to_string(),
                        },
                    );
                }
                if let Some(tb) = catalog.tables.get_mut(&table) {
                    if let Some(col) = tb.columns.get_mut(&col_name) {
                        col.data_type = new_type;
                        col.varchar_len = new_len;
                    }
                }
            }
            continue;
        }

        // RENAME TABLE / RENAME COLUMN / DROP COLUMN
        if (a0 == "RENAME" && (a1 == "TO" || a1 == "COLUMN"))
            || (a0 == "DROP" && (a1 == "COLUMN" || a1 != "CONSTRAINT"))
        {
            let op_label = if a0 == "RENAME" {
                format!("RENAME {}", a1)
            } else {
                "DROP COLUMN".to_string()
            };
            if emit_findings && !is_new && opts.dialect == Dialect::Postgres {
                push_finding(
                    findings,
                    stmt,
                    Finding {
                        rule_id: "ZL-PG-012".to_string(),
                        severity: Severity::High,
                        file: stmt.file.clone(),
                        line: stmt.line,
                        table: table.clone(),
                        lock_mode: "ACCESS EXCLUSIVE".to_string(),
                        blocks_reads: true,
                        blocks_writes: true,
                        rewrites_table: false,
                        title: format!("{} on '{}' breaks running application instances during rolling deploys", op_label, table),
                        detail: "Old application pods querying the previous table or column name will immediately fail with SQL errors during deployment overlap.".to_string(),
                        remediation: "Stop reading/writing the column in application code first (deploy #1), then drop/rename in a subsequent migration (deploy #2).".to_string(),
                    },
                );
            }
        }
    }

    if only_validate {
        worst_lock = "SHARE UPDATE EXCLUSIVE";
        blocks_reads = false;
        blocks_writes = false;
    }

    locks.push(StatementLock {
        file: stmt.file.clone(),
        line: stmt.line,
        table: table.clone(),
        operation: if only_validate {
            "VALIDATE CONSTRAINT".to_string()
        } else {
            "ALTER TABLE".to_string()
        },
        lock_mode: worst_lock.to_string(),
        blocks_reads,
        blocks_writes,
        rewrites_table,
        in_transaction: in_tx,
        has_lock_timeout,
        sql_preview: truncate_sql(&stmt.normalized, 96),
    });

    if emit_findings && !is_new && !only_validate && opts.dialect == Dialect::Postgres {
        if !has_lock_timeout && !emitted_lock_timeout {
            push_lock_timeout_finding(findings, stmt, &table, worst_lock);
            emitted_lock_timeout = true;
            let _ = emitted_lock_timeout;
        }
        if in_tx {
            if tx_had_dml || (!tx_heavy_tables.is_empty() && !tx_heavy_tables.contains(&table)) {
                push_finding(
                    findings,
                    stmt,
                    Finding {
                        rule_id: "ZL-PG-011".to_string(),
                        severity: Severity::High,
                        file: stmt.file.clone(),
                        line: stmt.line,
                        table: table.clone(),
                        lock_mode: worst_lock.to_string(),
                        blocks_reads,
                        blocks_writes,
                        rewrites_table,
                        title: format!("Lock compounding inside one transaction across multiple tables/DML ('{}')", table),
                        detail: "Acquiring ACCESS EXCLUSIVE locks on multiple tables in a single transaction multiplies deadlock and lock-queue blast radius.".to_string(),
                        remediation: "Commit after each table's DDL statement or place each table alteration in its own migration.".to_string(),
                    },
                );
            }
            tx_heavy_tables.insert(table);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_mysql_alter(
    _catalog: &mut Catalog,
    stmt: &RawStatement,
    table: &str,
    is_new: bool,
    actions: &[Vec<String>],
    in_tx: bool,
    emit_findings: bool,
    locks: &mut Vec<StatementLock>,
    findings: &mut Vec<Finding>,
) {
    let up = stmt.normalized.to_ascii_uppercase();
    let explicit_copy = up.contains("ALGORITHM=COPY") || up.contains("ALGORITHM = COPY");
    let explicit_instant = up.contains("ALGORITHM=INSTANT") || up.contains("ALGORITHM = INSTANT");
    let explicit_lock_none = up.contains("LOCK=NONE") || up.contains("LOCK = NONE");
    let has_modify_or_change = actions
        .iter()
        .any(|a| matches!(token_upper(a, 0).as_str(), "MODIFY" | "CHANGE"));

    let (lock_mode, blocks_writes, rewrites) = if explicit_copy {
        ("COPY / LOCK=SHARED", true, true)
    } else if explicit_instant || explicit_lock_none {
        ("INSTANT / LOCK=NONE", false, false)
    } else if has_modify_or_change {
        ("COPY / LOCK=SHARED", true, true)
    } else {
        ("INPLACE / UNSPECIFIED", true, false)
    };

    locks.push(StatementLock {
        file: stmt.file.clone(),
        line: stmt.line,
        table: table.to_string(),
        operation: "ALTER TABLE (MySQL)".to_string(),
        lock_mode: lock_mode.to_string(),
        blocks_reads: false,
        blocks_writes,
        rewrites_table: rewrites,
        in_transaction: in_tx,
        has_lock_timeout: true,
        sql_preview: truncate_sql(&stmt.normalized, 96),
    });

    if !emit_findings || is_new {
        return;
    }
    if explicit_copy {
        push_finding(
            findings,
            stmt,
            Finding {
                rule_id: "ZL-MY-001".to_string(),
                severity: Severity::Critical,
                file: stmt.file.clone(),
                line: stmt.line,
                table: table.to_string(),
                lock_mode: "COPY / LOCK=SHARED".to_string(),
                blocks_reads: false,
                blocks_writes: true,
                rewrites_table: true,
                title: format!("MySQL ALTER TABLE '{}' forces ALGORITHM=COPY full table rebuild", table),
                detail: "ALGORITHM=COPY copies every row into a temporary table while blocking all concurrent writes.".to_string(),
                remediation: "Use ALGORITHM=INSTANT or ALGORITHM=INPLACE, LOCK=NONE (or gh-ost / pt-online-schema-change for rewriting alterations).".to_string(),
            },
        );
    } else if has_modify_or_change && !explicit_lock_none {
        push_finding(
            findings,
            stmt,
            Finding {
                rule_id: "ZL-MY-002".to_string(),
                severity: Severity::High,
                file: stmt.file.clone(),
                line: stmt.line,
                table: table.to_string(),
                lock_mode: "COPY / LOCK=SHARED".to_string(),
                blocks_reads: false,
                blocks_writes: true,
                rewrites_table: true,
                title: format!("MySQL MODIFY/CHANGE COLUMN on '{}' without LOCK=NONE risks table copy", table),
                detail: "Changing column type or nullability in InnoDB can silently fall back to ALGORITHM=COPY unless LOCK=NONE is enforced.".to_string(),
                remediation: "Append ALGORITHM=INPLACE, LOCK=NONE to fail fast if InnoDB requires a table copy, or use expand-contract.".to_string(),
            },
        );
    } else if !explicit_instant && !explicit_lock_none {
        push_finding(
            findings,
            stmt,
            Finding {
                rule_id: "ZL-MY-001".to_string(),
                severity: Severity::Medium,
                file: stmt.file.clone(),
                line: stmt.line,
                table: table.to_string(),
                lock_mode: "INPLACE / UNSPECIFIED".to_string(),
                blocks_reads: false,
                blocks_writes: true,
                rewrites_table: false,
                title: format!("MySQL ALTER TABLE '{}' omits ALGORITHM=INSTANT/INPLACE and LOCK=NONE guard", table),
                detail: "Without explicit ALGORITHM/LOCK clauses, InnoDB may silently escalate to a blocking table copy.".to_string(),
                remediation: "Explicitly append ', ALGORITHM=INSTANT' or ', ALGORITHM=INPLACE, LOCK=NONE'.".to_string(),
            },
        );
    }
}

fn push_lock_timeout_finding(
    findings: &mut Vec<Finding>,
    stmt: &RawStatement,
    table: &str,
    lock_mode: &str,
) {
    push_finding(
        findings,
        stmt,
        Finding {
            rule_id: "ZL-PG-010".to_string(),
            severity: Severity::Medium,
            file: stmt.file.clone(),
            line: stmt.line,
            table: table.to_string(),
            lock_mode: lock_mode.to_string(),
            blocks_reads: lock_mode == "ACCESS EXCLUSIVE",
            blocks_writes: true,
            rewrites_table: false,
            title: format!("{} lock on '{}' acquired without SET lock_timeout", lock_mode, table),
            detail: "If a long-running SELECT holds ACCESS SHARE on the table, waiting indefinitely for a DDL lock queues every subsequent read and write behind it.".to_string(),
            remediation: "Prepend SET LOCAL lock_timeout = '2s'; (or SET lock_timeout = '2s';) with retry logic so migrations fail fast instead of causing a lock-queue outage.".to_string(),
        },
    );
}

fn push_finding(findings: &mut Vec<Finding>, stmt: &RawStatement, f: Finding) {
    if stmt.ignores.contains("ALL") || stmt.ignores.contains(&f.rule_id) {
        return;
    }
    findings.push(f);
}

fn parse_type_spec(tokens: &[String]) -> (String, Option<usize>) {
    if tokens.is_empty() {
        return ("unknown".to_string(), None);
    }
    let t0 = tokens[0].to_ascii_lowercase();
    let t1 = tokens
        .get(1)
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let (base, scan_from) = if t0 == "character" && t1 == "varying" {
        ("varchar".to_string(), 2)
    } else if t0 == "double" && t1 == "precision" {
        ("float8".to_string(), 2)
    } else if t0 == "varchar" || t0 == "character" || t0 == "char" {
        ("varchar".to_string(), 1)
    } else if t0 == "integer" || t0 == "int4" {
        ("int".to_string(), 1)
    } else if t0 == "int8" {
        ("bigint".to_string(), 1)
    } else {
        (t0, 1)
    };

    let mut vlen = None;
    if tokens.get(scan_from).map(|s| s.as_str()) == Some("(") {
        if let Some(num) = tokens
            .get(scan_from + 1)
            .and_then(|s| s.parse::<usize>().ok())
        {
            vlen = Some(num);
        }
    }
    (base, vlen)
}

fn is_safe_pg_type_widening(
    old_type: &str,
    old_len: Option<usize>,
    new_type: &str,
    new_len: Option<usize>,
) -> bool {
    if old_type == "varchar" && new_type == "text" {
        return true;
    }
    if old_type == "varchar" && new_type == "varchar" {
        return match (old_len, new_len) {
            (_, None) => true,
            (Some(a), Some(b)) => b >= a,
            _ => false,
        };
    }
    if old_type == new_type && old_len == new_len {
        return true;
    }
    false
}

fn is_volatile_default(up_clause: &str) -> bool {
    let Some(pos) = up_clause.find("DEFAULT") else {
        return false;
    };
    let compact = up_clause[pos + "DEFAULT".len()..].replace(' ', "");
    [
        "RANDOM(",
        "GEN_RANDOM_UUID(",
        "UUID_GENERATE_",
        "CLOCK_TIMESTAMP(",
        "TIMEOFDAY(",
        "NEXTVAL(",
        "NOW(",
        "CURRENT_TIMESTAMP",
    ]
    .iter()
    .any(|kw| compact.contains(kw))
}

fn extract_is_not_null_col(tokens: &[String]) -> Option<String> {
    let up: Vec<String> = tokens.iter().map(|s| s.to_ascii_uppercase()).collect();
    for i in 0..up.len().saturating_sub(3) {
        if up[i + 1] == "IS" && up[i + 2] == "NOT" && up[i + 3] == "NULL" {
            let col = clean_ident(&tokens[i]);
            if !col.is_empty() && col != "(" {
                return Some(col);
            }
        }
    }
    None
}

fn extract_simple_target_table(stmt: &RawStatement) -> String {
    for (i, t) in stmt.tokens.iter().enumerate() {
        let u = t.to_ascii_uppercase();
        if i == 0
            || matches!(
                u.as_str(),
                "FULL" | "TABLE" | "ONLY" | "VERBOSE" | "ANALYZE"
            )
        {
            continue;
        }
        return clean_ident(t);
    }
    String::new()
}

fn truncate_sql(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let p: String = s.chars().take(max.saturating_sub(3)).collect();
        format!("{}...", p)
    }
}
