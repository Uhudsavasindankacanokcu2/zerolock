//! 26 built-in deterministic verification tests and 5,000-statement benchmark suite.

use std::time::Instant;

use crate::analyze::{analyze_migrations, AnalyzeOptions, Dialect, Severity};
use crate::baseline::{parse_alembic_python, parse_drizzle_snapshot, parse_prisma_schema};
use crate::mcp::handle_mcp_request;
use crate::report::{format_json, format_pr_comment, format_sarif, render_html};
use crate::rewrite::{rewrite_migration, rewrite_migration_with_options, RewriteOptions};
use crate::sql::split_sql_statements;

type TestCase = (&'static str, fn() -> Result<(), String>);

pub fn run_selftest() -> Result<usize, String> {
    let tests: [TestCase; 26] = [
        ("01_lexer_dollar_quoted_and_comments", t01_dollar_quoted),
        ("02_goose_down_section_ignored", t02_goose_down),
        (
            "03_pg_create_index_without_concurrently",
            t03_pg_create_index,
        ),
        ("04_pg_drop_index_without_concurrently", t04_pg_drop_index),
        (
            "05_pg_concurrently_inside_transaction",
            t05_concurrent_in_tx,
        ),
        ("06_pg_volatile_default_rewrite", t06_volatile_default),
        ("07_pg11_nonvolatile_default_safe", t07_pg11_nonvolatile),
        ("08_pg10_any_default_rewrites", t08_pg10_default),
        ("09_pg_set_not_null_unsafe_vs_validated", t09_set_not_null),
        ("10_pg_alter_type_rewrite_vs_safe_widen", t10_alter_type),
        ("11_pg_fk_and_check_not_valid", t11_fk_and_check),
        ("12_pg_unique_inline_vs_using_index", t12_unique_using_index),
        ("13_pg_lock_timeout_guard", t13_lock_timeout),
        (
            "14_pg_multi_table_tx_lock_compounding",
            t14_lock_compounding,
        ),
        (
            "15_pg_brand_new_table_no_false_positive",
            t15_brand_new_table,
        ),
        ("16_pg_rename_drop_and_vacuum_full", t16_rename_vacuum),
        ("17_mysql_copy_and_lock_none", t17_mysql_rules),
        ("18_sqlite_drop_table_and_unbounded_dml", t18_sqlite_and_dml),
        ("19_inline_ignore_pragma", t19_ignore_pragma),
        ("20_expand_contract_rewriter", t20_rewriter),
        ("21_json_sarif_pr_comment_and_html", t21_reports),
        ("22_mcp_jsonrpc_roundtrip", t22_mcp_roundtrip),
        ("23_prisma_baseline_schema_loader", t23_prisma_baseline),
        ("24_drizzle_snapshot_baseline_loader", t24_drizzle_baseline),
        ("25_alembic_python_history_loader", t25_alembic_baseline),
        (
            "26_preflight_pg_stat_activity_generator",
            t26_preflight_queries,
        ),
    ];

    for (name, f) in tests {
        f().map_err(|e| format!("FAIL {}: {}", name, e))?;
        println!("  [PASS] {}", name);
    }
    Ok(tests.len())
}

fn check(cond: bool, msg: &str) -> Result<(), String> {
    if cond {
        Ok(())
    } else {
        Err(msg.to_string())
    }
}

fn has_rule(rep: &crate::analyze::AuditReport, id: &str) -> bool {
    rep.findings.iter().any(|f| f.rule_id == id)
}

fn t01_dollar_quoted() -> Result<(), String> {
    let sql = "CREATE FUNCTION bump() RETURNS trigger AS $fn$\nBEGIN\n  NEW.x := 1;\n  RETURN NEW;\nEND;\n$fn$ LANGUAGE plpgsql;\nCREATE INDEX idx_a ON orders(user_id);";
    let stmts = split_sql_statements("01.sql", sql);
    check(
        stmts.len() == 2,
        &format!("expected 2 statements, got {}", stmts.len()),
    )
}

fn t02_goose_down() -> Result<(), String> {
    let sql = "-- +goose Up\nCREATE TABLE fresh_t (id INT);\n-- +goose Down\nDROP TABLE fresh_t;\nVACUUM FULL orders;";
    let rep = analyze_migrations(
        &[],
        &[("02.sql".into(), sql.into())],
        &AnalyzeOptions::default(),
    );
    check(
        rep.findings.is_empty(),
        "goose Down statements must be skipped",
    )
}

fn t03_pg_create_index() -> Result<(), String> {
    let rep = analyze_migrations(
        &[],
        &[(
            "m.sql".into(),
            "CREATE INDEX idx_orders_user ON orders(user_id);".into(),
        )],
        &AnalyzeOptions::default(),
    );
    check(has_rule(&rep, "ZL-PG-001"), "expected ZL-PG-001")
}

fn t04_pg_drop_index() -> Result<(), String> {
    let rep = analyze_migrations(
        &[],
        &[("m.sql".into(), "DROP INDEX idx_orders_user;".into())],
        &AnalyzeOptions::default(),
    );
    check(has_rule(&rep, "ZL-PG-002"), "expected ZL-PG-002")
}

fn t05_concurrent_in_tx() -> Result<(), String> {
    let sql = "BEGIN;\nCREATE INDEX CONCURRENTLY idx_orders_u ON orders(user_id);\nCOMMIT;";
    let rep = analyze_migrations(
        &[],
        &[("m.sql".into(), sql.into())],
        &AnalyzeOptions::default(),
    );
    check(
        has_rule(&rep, "ZL-PG-003"),
        "expected ZL-PG-003 for CONCURRENTLY inside BEGIN..COMMIT",
    )
}

fn t06_volatile_default() -> Result<(), String> {
    let sql = "SET lock_timeout = '2s';\nALTER TABLE orders ADD COLUMN token UUID DEFAULT gen_random_uuid();";
    let rep = analyze_migrations(
        &[],
        &[("m.sql".into(), sql.into())],
        &AnalyzeOptions::default(),
    );
    check(
        has_rule(&rep, "ZL-PG-004"),
        "expected ZL-PG-004 for volatile default",
    )
}

fn t07_pg11_nonvolatile() -> Result<(), String> {
    let sql = "SET lock_timeout = '2s';\nALTER TABLE orders ADD COLUMN status TEXT DEFAULT 'pending' NOT NULL;";
    let rep = analyze_migrations(
        &[],
        &[("m.sql".into(), sql.into())],
        &AnalyzeOptions::default(),
    );
    check(
        !has_rule(&rep, "ZL-PG-004"),
        "non-volatile DEFAULT on PG17 should not trigger ZL-PG-004",
    )
}

fn t08_pg10_default() -> Result<(), String> {
    let sql =
        "SET lock_timeout = '2s';\nALTER TABLE orders ADD COLUMN status TEXT DEFAULT 'pending';";
    let opts = AnalyzeOptions {
        dialect: Dialect::Postgres,
        pg_version: 10,
    };
    let rep = analyze_migrations(&[], &[("m.sql".into(), sql.into())], &opts);
    check(
        has_rule(&rep, "ZL-PG-004"),
        "expected ZL-PG-004 on PG10 for constant DEFAULT",
    )
}

fn t09_set_not_null() -> Result<(), String> {
    let hist = vec![(
        "001.sql".into(),
        "CREATE TABLE users (id BIGINT, email TEXT);".into(),
    )];
    let unsafe_sql = "SET lock_timeout = '2s';\nALTER TABLE users ALTER COLUMN email SET NOT NULL;";
    let r_bad = analyze_migrations(
        &hist,
        &[("002.sql".into(), unsafe_sql.into())],
        &AnalyzeOptions::default(),
    );
    check(
        has_rule(&r_bad, "ZL-PG-005"),
        "expected ZL-PG-005 on unvalidated SET NOT NULL",
    )?;

    let safe_sql = "SET lock_timeout = '2s';\n\
        ALTER TABLE users ADD CONSTRAINT users_email_nn CHECK (email IS NOT NULL) NOT VALID;\n\
        ALTER TABLE users VALIDATE CONSTRAINT users_email_nn;\n\
        ALTER TABLE users ALTER COLUMN email SET NOT NULL;";
    let r_ok = analyze_migrations(
        &hist,
        &[("002.sql".into(), safe_sql.into())],
        &AnalyzeOptions::default(),
    );
    check(
        !has_rule(&r_ok, "ZL-PG-005"),
        "validated NOT NULL check should clear ZL-PG-005 on PG17",
    )
}

fn t10_alter_type() -> Result<(), String> {
    let hist = vec![(
        "001.sql".into(),
        "CREATE TABLE items (id INT, code VARCHAR(32));".into(),
    )];
    let bad = "SET lock_timeout = '2s';\nALTER TABLE items ALTER COLUMN id TYPE BIGINT;";
    let r_bad = analyze_migrations(
        &hist,
        &[("002.sql".into(), bad.into())],
        &AnalyzeOptions::default(),
    );
    check(
        has_rule(&r_bad, "ZL-PG-006"),
        "INT -> BIGINT must trigger ZL-PG-006",
    )?;

    let ok = "SET lock_timeout = '2s';\nALTER TABLE items ALTER COLUMN code TYPE VARCHAR(128);";
    let r_ok = analyze_migrations(
        &hist,
        &[("002.sql".into(), ok.into())],
        &AnalyzeOptions::default(),
    );
    check(
        !has_rule(&r_ok, "ZL-PG-006"),
        "VARCHAR(32) -> VARCHAR(128) widening must be safe",
    )
}

fn t11_fk_and_check() -> Result<(), String> {
    let sql = "SET lock_timeout = '2s';\n\
        ALTER TABLE orders ADD CONSTRAINT fk_user FOREIGN KEY (user_id) REFERENCES users(id);\n\
        ALTER TABLE orders ADD CONSTRAINT chk_amt CHECK (amount >= 0);";
    let rep = analyze_migrations(
        &[],
        &[("m.sql".into(), sql.into())],
        &AnalyzeOptions::default(),
    );
    check(
        has_rule(&rep, "ZL-PG-007") && has_rule(&rep, "ZL-PG-008"),
        "expected ZL-PG-007 and ZL-PG-008",
    )
}

fn t12_unique_using_index() -> Result<(), String> {
    let bad = "SET lock_timeout = '2s';\nALTER TABLE users ADD CONSTRAINT uq_email UNIQUE (email);";
    let r_bad = analyze_migrations(
        &[],
        &[("m.sql".into(), bad.into())],
        &AnalyzeOptions::default(),
    );
    check(
        has_rule(&r_bad, "ZL-PG-009"),
        "inline UNIQUE must trigger ZL-PG-009",
    )?;

    let ok = "CREATE UNIQUE INDEX CONCURRENTLY idx_u ON users(email);\nSET lock_timeout = '2s';\nALTER TABLE users ADD CONSTRAINT uq_email UNIQUE USING INDEX idx_u;";
    let r_ok = analyze_migrations(
        &[],
        &[("m.sql".into(), ok.into())],
        &AnalyzeOptions::default(),
    );
    check(
        !has_rule(&r_ok, "ZL-PG-009"),
        "UNIQUE USING INDEX must pass ZL-PG-009",
    )
}

fn t13_lock_timeout() -> Result<(), String> {
    let sql = "ALTER TABLE orders ADD COLUMN note TEXT;";
    let rep = analyze_migrations(
        &[],
        &[("m.sql".into(), sql.into())],
        &AnalyzeOptions::default(),
    );
    check(
        has_rule(&rep, "ZL-PG-010"),
        "expected ZL-PG-010 when lock_timeout is absent",
    )
}

fn t14_lock_compounding() -> Result<(), String> {
    let sql = "BEGIN;\nSET LOCAL lock_timeout = '2s';\nALTER TABLE orders ADD COLUMN a TEXT;\nALTER TABLE users ADD COLUMN b TEXT;\nCOMMIT;";
    let rep = analyze_migrations(
        &[],
        &[("m.sql".into(), sql.into())],
        &AnalyzeOptions::default(),
    );
    check(
        has_rule(&rep, "ZL-PG-011"),
        "expected ZL-PG-011 for multi-table ACCESS EXCLUSIVE in one tx",
    )
}

fn t15_brand_new_table() -> Result<(), String> {
    let sql = "CREATE TABLE audit_events (id BIGINT PRIMARY KEY, payload TEXT);\nCREATE INDEX idx_audit_id ON audit_events(id);\nALTER TABLE audit_events ADD CONSTRAINT chk_p CHECK (payload IS NOT NULL);";
    let rep = analyze_migrations(
        &[],
        &[("m.sql".into(), sql.into())],
        &AnalyzeOptions::default(),
    );
    check(
        rep.findings.is_empty(),
        &format!(
            "brand new table should have 0 findings, got {:?}",
            rep.findings
        ),
    )
}

fn t16_rename_vacuum() -> Result<(), String> {
    let sql = "SET lock_timeout = '2s';\nALTER TABLE orders RENAME COLUMN total TO total_cents;\nVACUUM FULL orders;";
    let rep = analyze_migrations(
        &[],
        &[("m.sql".into(), sql.into())],
        &AnalyzeOptions::default(),
    );
    check(
        has_rule(&rep, "ZL-PG-012") && has_rule(&rep, "ZL-PG-013"),
        "expected ZL-PG-012 and ZL-PG-013",
    )
}

fn t17_mysql_rules() -> Result<(), String> {
    let opts = AnalyzeOptions {
        dialect: Dialect::Mysql,
        pg_version: 17,
    };
    let bad = "ALTER TABLE orders MODIFY COLUMN amount BIGINT, ALGORITHM=COPY;";
    let r_bad = analyze_migrations(&[], &[("m.sql".into(), bad.into())], &opts);
    check(
        has_rule(&r_bad, "ZL-MY-001"),
        "expected ZL-MY-001 for ALGORITHM=COPY",
    )?;

    let ok = "ALTER TABLE orders ADD COLUMN note VARCHAR(64), ALGORITHM=INSTANT;";
    let r_ok = analyze_migrations(&[], &[("m.sql".into(), ok.into())], &opts);
    check(
        r_ok.findings.is_empty(),
        "ALGORITHM=INSTANT should be clean",
    )
}

fn t18_sqlite_and_dml() -> Result<(), String> {
    let opts = AnalyzeOptions {
        dialect: Dialect::Sqlite,
        pg_version: 17,
    };
    let sql = "DROP TABLE legacy_users;\nUPDATE orders SET status = 'done';";
    let rep = analyze_migrations(&[], &[("m.sql".into(), sql.into())], &opts);
    check(
        has_rule(&rep, "ZL-SQ-001") && has_rule(&rep, "ZL-ALL-001"),
        "expected ZL-SQ-001 and ZL-ALL-001",
    )
}

fn t19_ignore_pragma() -> Result<(), String> {
    let sql =
        "-- zerolock:ignore ZL-PG-001, ZL-PG-010\nCREATE INDEX idx_small ON tiny_lookup(code);";
    let rep = analyze_migrations(
        &[],
        &[("m.sql".into(), sql.into())],
        &AnalyzeOptions::default(),
    );
    check(
        rep.findings.is_empty(),
        "ignore pragma should suppress listed rules",
    )
}

fn t20_rewriter() -> Result<(), String> {
    let sql = "CREATE INDEX idx_o ON orders(user_id);\n\
               ALTER TABLE orders ADD CONSTRAINT fk_u FOREIGN KEY (user_id) REFERENCES users(id);\n\
               ALTER TABLE orders ALTER COLUMN email SET NOT NULL;\n\
               ALTER TABLE orders ADD CONSTRAINT uq_code UNIQUE (code);";
    let plan = rewrite_migration("m.sql", sql, &AnalyzeOptions::default());
    check(
        plan.statements_rewritten == 4
            && plan.sql.contains("CONCURRENTLY")
            && plan.sql.contains("NOT VALID")
            && plan.sql.contains("VALIDATE CONSTRAINT")
            && plan.sql.contains("USING INDEX"),
        &format!("unexpected rewrite output:\n{}", plan.sql),
    )
}

fn t21_reports() -> Result<(), String> {
    let sql = "CREATE INDEX idx_o ON orders(user_id);";
    let rep = analyze_migrations(
        &[],
        &[("m.sql".into(), sql.into())],
        &AnalyzeOptions::default(),
    );
    let plan = rewrite_migration("m.sql", sql, &AnalyzeOptions::default());
    let j = format_json(&rep);
    let s = format_sarif(&rep, "1.0.0");
    let pr = format_pr_comment(&rep, Some(Severity::High), Some(&plan));
    let h = render_html(&rep);
    check(
        j.contains("ZL-PG-001")
            && s.contains("\"2.1.0\"")
            && pr.contains("<!-- zerolock-pr-comment -->")
            && h.contains("zerolock Migration Lock Matrix"),
        "report formatter check failed",
    )
}

fn t22_mcp_roundtrip() -> Result<(), String> {
    let init = handle_mcp_request(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
        .ok_or("no init")?;
    check(init.contains("zerolock"), "init missing serverInfo")?;
    let list =
        handle_mcp_request(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#).ok_or("no list")?;
    check(
        list.contains("zerolock_rewrite"),
        "missing zerolock_rewrite",
    )?;
    let call = handle_mcp_request(
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"zerolock_audit","arguments":{"sql":"CREATE INDEX idx_x ON orders(id);"}}}"#,
    )
    .ok_or("no call")?;
    check(
        call.contains("ZL-PG-001"),
        "MCP audit should flag ZL-PG-001",
    )
}

fn t23_prisma_baseline() -> Result<(), String> {
    let prisma = r#"
model User {
  id Int @id
  orders Order[]
}
model Order {
  id Int @id
  code String @db.VarChar(32) @map("order_code")
  note String?
  user User @relation(fields: [userId], references: [id])
  @@map("orders")
}
"#;
    let base_sql = parse_prisma_schema(prisma);
    check(
        base_sql.contains("CREATE TABLE orders") && base_sql.contains("order_code VARCHAR(32)"),
        "prisma schema should map @@map and @db.VarChar(32)",
    )?;
    let opts = AnalyzeOptions::default();
    let safe_widen = analyze_migrations(
        &[("schema.prisma".into(), base_sql.clone())],
        &[(
            "m1.sql".into(),
            "SET lock_timeout = '2s';\nALTER TABLE orders ALTER COLUMN order_code TYPE VARCHAR(128);"
                .into(),
        )],
        &opts,
    );
    check(
        !safe_widen.findings.iter().any(|f| f.rule_id == "ZL-PG-006"),
        "widening VARCHAR(32)->VARCHAR(128) from Prisma baseline must be safe",
    )?;
    let unsafe_narrow = analyze_migrations(
        &[("schema.prisma".into(), base_sql)],
        &[(
            "m2.sql".into(),
            "SET lock_timeout = '2s';\nALTER TABLE orders ALTER COLUMN order_code TYPE VARCHAR(16);"
                .into(),
        )],
        &opts,
    );
    check(
        unsafe_narrow
            .findings
            .iter()
            .any(|f| f.rule_id == "ZL-PG-006"),
        "narrowing VARCHAR(32)->VARCHAR(16) from Prisma baseline must trigger ZL-PG-006",
    )
}

fn t24_drizzle_baseline() -> Result<(), String> {
    let drizzle = r#"{
  "version": "7",
  "dialect": "postgresql",
  "tables": {
    "public.accounts": {
      "name": "accounts",
      "columns": {
        "id": { "name": "id", "type": "integer", "primaryKey": true, "notNull": true },
        "code": { "name": "code", "type": "varchar(32)", "notNull": true }
      }
    }
  }
}"#;
    let base_sql = parse_drizzle_snapshot(drizzle)?;
    check(
        base_sql.contains("CREATE TABLE accounts") && base_sql.contains("code VARCHAR(32)"),
        "drizzle snapshot should emit CREATE TABLE accounts",
    )?;
    let rep = analyze_migrations(
        &[("0000_snapshot.json".into(), base_sql)],
        &[(
            "m.sql".into(),
            "SET lock_timeout = '2s';\nALTER TABLE accounts ALTER COLUMN code TYPE VARCHAR(64);"
                .into(),
        )],
        &AnalyzeOptions::default(),
    );
    check(
        !rep.findings.iter().any(|f| f.rule_id == "ZL-PG-006"),
        "widening from Drizzle snapshot baseline must be safe",
    )
}

fn t25_alembic_baseline() -> Result<(), String> {
    let py = r#"
def upgrade():
    op.create_table(
        'invoices',
        sa.Column('id', sa.Integer(), primary_key=True),
        sa.Column('ref_code', sa.String(32), nullable=False),
    )

def downgrade():
    op.drop_table('invoices')
"#;
    let base_sql = parse_alembic_python(py);
    check(
        base_sql.contains("CREATE TABLE invoices") && base_sql.contains("ref_code VARCHAR(32)"),
        "alembic parser should emit CREATE TABLE invoices and ignore downgrade()",
    )?;
    let rep = analyze_migrations(
        &[("0001_init.py".into(), base_sql)],
        &[(
            "m.sql".into(),
            "SET lock_timeout = '2s';\nALTER TABLE invoices ALTER COLUMN ref_code TYPE VARCHAR(12);"
                .into(),
        )],
        &AnalyzeOptions::default(),
    );
    check(
        rep.findings.iter().any(|f| f.rule_id == "ZL-PG-006"),
        "narrowing Alembic baseline column must trigger ZL-PG-006",
    )
}

fn t26_preflight_queries() -> Result<(), String> {
    let sql =
        "ALTER TABLE orders ADD CONSTRAINT fk_user FOREIGN KEY (user_id) REFERENCES users(id);";
    let plan = rewrite_migration_with_options(
        "m.sql",
        sql,
        &AnalyzeOptions::default(),
        &RewriteOptions { preflight: true },
    );
    check(
        plan.sql.contains("pg_stat_activity")
            && plan.sql.contains("pg_locks")
            && plan.sql.contains("pg_stat_progress_vacuum")
            && plan.sql.contains("'orders'"),
        "preflight rewrite must emit pg_stat_activity, pg_locks, and autovacuum checks scoped to orders",
    )?;
    let mcp = handle_mcp_request(
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"zerolock_rewrite","arguments":{"sql":"CREATE INDEX idx_u ON orders(user_id);","preflight":true}}}"#,
    )
    .ok_or("no mcp preflight")?;
    check(
        mcp.contains("pg_stat_activity") && mcp.contains("CONCURRENTLY"),
        "MCP zerolock_rewrite with preflight:true should include pre-flight checks",
    )
}

pub fn run_bench() -> Result<(), String> {
    let n_stmts = 5_000usize;
    let mut sql = String::with_capacity(n_stmts * 72);
    sql.push_str("SET lock_timeout = '2s';\n");
    for i in 0..n_stmts {
        match i % 5 {
            0 => sql.push_str(&format!("CREATE TABLE t_{} (id INT, code VARCHAR(32));\n", i)),
            1 => sql.push_str(&format!("CREATE INDEX idx_{} ON prod_orders(col_{});\n", i, i % 10)),
            2 => sql.push_str(&format!("ALTER TABLE prod_orders ADD CONSTRAINT fk_{} FOREIGN KEY (u_{}) REFERENCES users(id) NOT VALID;\n", i, i % 5)),
            3 => sql.push_str(&format!("ALTER TABLE prod_orders VALIDATE CONSTRAINT fk_{};\n", i.saturating_sub(1))),
            _ => sql.push_str(&format!("ALTER TABLE prod_orders ADD COLUMN note_{} TEXT;\n", i)),
        }
    }

    let t0 = Instant::now();
    let rep = analyze_migrations(
        &[],
        &[("bench.sql".into(), sql)],
        &AnalyzeOptions::default(),
    );
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    let sps = (rep.statements_analyzed as f64) / (ms / 1000.0);
    println!(
        "zerolock bench ({} statements):\n  audit+simulate: {:.2} ms ({:.0} stmts/sec, {} tables tracked, {} lock events, {} findings)",
        rep.statements_analyzed,
        ms,
        sps,
        rep.tables_tracked,
        rep.locks.len(),
        rep.findings.len()
    );
    Ok(())
}
