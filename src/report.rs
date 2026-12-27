//! Output formatters for zerolock: text, JSON, SARIF 2.1.0, GitHub PR --comment-body,
//! and zero-CDN dark-mode HTML Lock Matrix report.

use crate::analyze::{AuditReport, Severity};
use crate::json::escape_json;
use crate::rewrite::RewritePlan;

pub fn format_text(rep: &AuditReport, fail_on: Option<Severity>) -> String {
    let (c, h, m, l) = rep.count_by_severity();
    let status = match fail_on {
        Some(min) if rep.exceeds(min) => "FAIL",
        _ if c > 0 => "WARN",
        _ => "PASS",
    };
    let mut out = format!(
        "zerolock audit  [{}]  dialect={} (pg={})  files={}  stmts={}  tables={}\n",
        status,
        rep.dialect.as_str(),
        rep.pg_version,
        rep.files_scanned,
        rep.statements_analyzed,
        rep.tables_tracked
    );
    if rep.findings.is_empty() {
        out.push_str("\nno blocking lock or table-rewrite hazards detected.\n");
        return out;
    }
    out.push('\n');
    for f in &rep.findings {
        let mut flags = Vec::new();
        if f.blocks_reads {
            flags.push("BLOCKS_READS");
        }
        if f.blocks_writes {
            flags.push("BLOCKS_WRITES");
        }
        if f.rewrites_table {
            flags.push("TABLE_REWRITE");
        }
        let flag_str = if flags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", flags.join(", "))
        };
        out.push_str(&format!(
            "[{}] {:<10} {}:{}  table={}  lock={}{}\n",
            f.severity.as_str().to_ascii_uppercase(),
            f.rule_id,
            f.file,
            f.line,
            f.table,
            f.lock_mode,
            flag_str
        ));
        out.push_str(&format!("  {}\n  fix: {}\n", f.title, f.remediation));
    }
    out.push_str(&format!(
        "\nsummary: {} critical, {} high, {} medium, {} low\n",
        c, h, m, l
    ));
    out
}

pub fn format_json(rep: &AuditReport) -> String {
    let mut locks_json = Vec::new();
    for lk in &rep.locks {
        locks_json.push(format!(
            "    {{\"file\":{},\"line\":{},\"table\":{},\"operation\":{},\"lock_mode\":{},\"blocks_reads\":{},\"blocks_writes\":{},\"rewrites_table\":{},\"in_transaction\":{},\"has_lock_timeout\":{},\"sql\":{}}}",
            escape_json(&lk.file),
            lk.line,
            escape_json(&lk.table),
            escape_json(&lk.operation),
            escape_json(&lk.lock_mode),
            lk.blocks_reads,
            lk.blocks_writes,
            lk.rewrites_table,
            lk.in_transaction,
            lk.has_lock_timeout,
            escape_json(&lk.sql_preview)
        ));
    }
    let mut findings_json = Vec::new();
    for f in &rep.findings {
        findings_json.push(format!(
            "    {{\"rule_id\":{},\"severity\":{},\"file\":{},\"line\":{},\"table\":{},\"lock_mode\":{},\"blocks_reads\":{},\"blocks_writes\":{},\"rewrites_table\":{},\"title\":{},\"detail\":{},\"remediation\":{}}}",
            escape_json(&f.rule_id),
            escape_json(f.severity.as_str()),
            escape_json(&f.file),
            f.line,
            escape_json(&f.table),
            escape_json(&f.lock_mode),
            f.blocks_reads,
            f.blocks_writes,
            f.rewrites_table,
            escape_json(&f.title),
            escape_json(&f.detail),
            escape_json(&f.remediation)
        ));
    }
    let (c, h, m, l) = rep.count_by_severity();
    format!(
        "{{\n  \"dialect\": {},\n  \"pg_version\": {},\n  \"files_scanned\": {},\n  \"statements_analyzed\": {},\n  \"tables_tracked\": {},\n  \"summary\": {{\"critical\":{},\"high\":{},\"medium\":{},\"low\":{}}},\n  \"locks\": [\n{}\n  ],\n  \"findings\": [\n{}\n  ]\n}}\n",
        escape_json(rep.dialect.as_str()),
        rep.pg_version,
        rep.files_scanned,
        rep.statements_analyzed,
        rep.tables_tracked,
        c,
        h,
        m,
        l,
        locks_json.join(",\n"),
        findings_json.join(",\n")
    )
}

pub fn format_sarif(rep: &AuditReport, version: &str) -> String {
    let mut results = Vec::new();
    for f in &rep.findings {
        results.push(format!(
            "        {{\"ruleId\":{},\"level\":{},\"message\":{{\"text\":{}}},\"locations\":[{{\"physicalLocation\":{{\"artifactLocation\":{{\"uri\":{}}},\"region\":{{\"startLine\":{}}}}}}}]}}",
            escape_json(&f.rule_id),
            escape_json(f.severity.sarif_level()),
            escape_json(&format!("{} ({} on '{}'). Fix: {}", f.title, f.lock_mode, f.table, f.remediation)),
            escape_json(&f.file),
            f.line.max(1)
        ));
    }
    format!(
        "{{\n  \"$schema\": \"https://json.schemastore.org/sarif-2.1.0.json\",\n  \"version\": \"2.1.0\",\n  \"runs\": [\n    {{\n      \"tool\": {{\"driver\": {{\"name\": \"zerolock\", \"version\": {}, \"informationUri\": \"https://github.com/Uhudsavasindankacanokcu2/zerolock\"}}}},\n      \"results\": [\n{}\n      ]\n    }}\n  ]\n}}\n",
        escape_json(version),
        results.join(",\n")
    )
}

pub fn format_pr_comment(
    rep: &AuditReport,
    fail_on: Option<Severity>,
    rewrite: Option<&RewritePlan>,
) -> String {
    let (c, h, m, l) = rep.count_by_severity();
    let verdict = match fail_on {
        Some(min) if rep.exceeds(min) => "FAIL",
        _ if c > 0 || h > 0 => "FAIL",
        _ => "PASS",
    };
    let mut out = String::new();
    out.push_str("<!-- zerolock-pr-comment -->\n");
    out.push_str(&format!(
        "### zerolock Migration Lock Audit: `{}`\n\n",
        verdict
    ));
    out.push_str(&format!(
        "Analyzed **{}** statement(s) across **{}** file(s) (`dialect={}`, `pg={}`).\n\n",
        rep.statements_analyzed,
        rep.files_scanned,
        rep.dialect.as_str(),
        rep.pg_version
    ));
    out.push_str(&format!(
        "| Critical | High | Medium | Low |\n| ---: | ---: | ---: | ---: |\n| {} | {} | {} | {} |\n\n",
        c, h, m, l
    ));
    if rep.findings.is_empty() {
        out.push_str("No production lock-queue or table-rewrite hazards detected.\n");
        return out;
    }
    out.push_str("| Severity | Rule | Location | Table | Lock | Impact |\n");
    out.push_str("| --- | --- | --- | --- | --- | --- |\n");
    for f in &rep.findings {
        let rw = if f.rewrites_table {
            "TABLE REWRITE"
        } else if f.blocks_reads {
            "Blocks R+W"
        } else if f.blocks_writes {
            "Blocks Writes"
        } else {
            "Non-blocking"
        };
        out.push_str(&format!(
            "| **{}** | `{}` | `{}:{}` | `{}` | `{}` | {} |\n",
            f.severity.as_str().to_ascii_uppercase(),
            f.rule_id,
            f.file,
            f.line,
            f.table,
            f.lock_mode,
            rw
        ));
    }
    if let Some(plan) = rewrite {
        if plan.statements_rewritten > 0 {
            out.push_str("\n<details>\n<summary>Suggested zero-downtime expand-contract rewrite</summary>\n\n```sql\n");
            out.push_str(&plan.sql);
            out.push_str("```\n</details>\n");
        }
    }
    out
}

pub fn format_simulate_text(rep: &AuditReport) -> String {
    let mut out = format!(
        "zerolock simulate  dialect={} (pg={})  tables={}  lock_events={}\n\n",
        rep.dialect.as_str(),
        rep.pg_version,
        rep.tables_tracked,
        rep.locks.len()
    );
    out.push_str("LOCATION                  TABLE            LOCK MODE                READS   WRITES  REWRITE\n");
    out.push_str("---------------------------------------------------------------------------------------------\n");
    for lk in &rep.locks {
        let loc = format!("{}:{}", lk.file, lk.line);
        out.push_str(&format!(
            "{:<25} {:<16} {:<24} {:<7} {:<7} {}\n",
            if loc.len() > 24 {
                &loc[loc.len() - 24..]
            } else {
                &loc
            },
            lk.table,
            lk.lock_mode,
            if lk.blocks_reads { "BLOCK" } else { "ok" },
            if lk.blocks_writes { "BLOCK" } else { "ok" },
            if lk.rewrites_table { "YES" } else { "no" }
        ));
    }
    out
}

pub fn render_html(rep: &AuditReport) -> String {
    let (c, h, m, l) = rep.count_by_severity();
    let mut lock_rows = String::new();
    for lk in &rep.locks {
        let badge_cls = if lk.rewrites_table || lk.blocks_reads {
            "crit"
        } else if lk.blocks_writes {
            "high"
        } else {
            "ok"
        };
        lock_rows.push_str(&format!(
            "<tr><td><code>{}:{}</code></td><td><code>{}</code></td><td><span class=\"b {}\">{}</span></td><td>{}</td><td>{}</td><td>{}</td><td><code>{}</code></td></tr>\n",
            html_esc(&lk.file),
            lk.line,
            html_esc(&lk.table),
            badge_cls,
            html_esc(&lk.lock_mode),
            if lk.blocks_reads { "BLOCKED" } else { "open" },
            if lk.blocks_writes { "BLOCKED" } else { "open" },
            if lk.rewrites_table { "REWRITE" } else { "no" },
            html_esc(&lk.sql_preview)
        ));
    }
    let mut finding_cards = String::new();
    for f in &rep.findings {
        finding_cards.push_str(&format!(
            "<div class=\"card\"><div class=\"row\"><span class=\"b {}\">{}</span><code>{}</code><span class=\"mut\">{}:{} ({})</span></div><p><strong>{}</strong></p><p class=\"mut\">{}</p><p class=\"fix\">Fix: {}</p></div>\n",
            f.severity.as_str(),
            f.severity.as_str().to_ascii_uppercase(),
            html_esc(&f.rule_id),
            html_esc(&f.file),
            f.line,
            html_esc(&f.table),
            html_esc(&f.title),
            html_esc(&f.detail),
            html_esc(&f.remediation)
        ));
    }
    if finding_cards.is_empty() {
        finding_cards.push_str(
            "<div class=\"card\"><p>No blocking lock or rewrite hazards detected.</p></div>",
        );
    }

    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>zerolock Migration Lock Matrix</title><style>\
        body{{margin:0;padding:32px;background:#111110;color:#eceae4;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',sans-serif;line-height:1.5}}\
        .wrap{{max-width:1120px;margin:0 auto}}h1{{font-size:24px;margin:0 0 6px}}h2{{font-size:16px;margin:28px 0 12px;color:#c9c6be;text-transform:uppercase;letter-spacing:.08em}}\
        .mut{{color:#8a8880;font-size:13px}}.fix{{color:#34d399;font-size:13px}}.kpi{{display:grid;grid-template-columns:repeat(4,1fr);gap:12px;margin:20px 0}}\
        .k{{background:#181816;border:1px solid #2c2b28;border-radius:8px;padding:14px}}.k b{{font-size:22px;display:block}}\
        table{{width:100%;border-collapse:collapse;background:#181816;border:1px solid #2c2b28;border-radius:8px;overflow:hidden;font-size:13px}}\
        th,td{{text-align:left;padding:10px 12px;border-bottom:1px solid #252421}}th{{color:#8a8880;font-weight:600}}\
        code{{font-family:ui-monospace,SFMono-Regular,Menlo,monospace;font-size:12px;color:#d6d3cb}}\
        .card{{background:#181816;border:1px solid #2c2b28;border-radius:8px;padding:14px 16px;margin-bottom:10px}}\
        .row{{display:flex;gap:10px;align-items:center;margin-bottom:6px}}\
        .b{{display:inline-block;padding:2px 8px;border-radius:4px;font-size:11px;font-weight:700;font-family:ui-monospace,monospace}}\
        .critical,.crit{{background:#450a0a;color:#fca5a5}}.high{{background:#431407;color:#fdba74}}.medium{{background:#422006;color:#fde047}}.low{{background:#1e293b;color:#93c5fd}}.ok{{background:#064e3b;color:#6ee7b7}}\
        </style></head><body><div class=\"wrap\"><h1>zerolock Migration Lock Matrix</h1>\
        <div class=\"mut\">Dialect: {} (PG {}) · {} file(s) · {} statement(s) · {} table(s) tracked</div>\
        <div class=\"kpi\"><div class=\"k\"><b>{}</b><span class=\"mut\">Critical</span></div><div class=\"k\"><b>{}</b><span class=\"mut\">High</span></div><div class=\"k\"><b>{}</b><span class=\"mut\">Medium</span></div><div class=\"k\"><b>{}</b><span class=\"mut\">Low</span></div></div>\
        <h2>Lock Acquisition Timeline</h2><table><thead><tr><th>Location</th><th>Table</th><th>Lock Mode</th><th>Reads</th><th>Writes</th><th>Rewrite</th><th>Statement</th></tr></thead><tbody>{}</tbody></table>\
        <h2>Findings &amp; Remediations</h2>{}</div></body></html>",
        rep.dialect.as_str(),
        rep.pg_version,
        rep.files_scanned,
        rep.statements_analyzed,
        rep.tables_tracked,
        c,
        h,
        m,
        l,
        lock_rows,
        finding_cards
    )
}

fn html_esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
