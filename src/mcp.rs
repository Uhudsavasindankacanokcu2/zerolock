//! Stdio JSON-RPC 2.0 Model Context Protocol (MCP) server for zerolock.

use std::fs;
use std::io::{self, BufRead, Write};

use crate::analyze::{analyze_migrations, AnalyzeOptions, Dialect};
use crate::baseline::collect_baseline_inputs;
use crate::json::{escape_json, parse_json, JsonVal};
use crate::report::{format_simulate_text, format_text};
use crate::rewrite::{rewrite_migration_with_options, RewriteOptions};

pub fn serve_stdio() -> Result<(), String> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();

    for line in stdin.lock().lines() {
        let raw = line.map_err(|e| format!("stdin read error: {}", e))?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(resp) = handle_mcp_request(trimmed) {
            writeln!(out, "{}", resp).map_err(|e| format!("stdout write error: {}", e))?;
            out.flush().map_err(|e| format!("flush error: {}", e))?;
        }
    }
    Ok(())
}

pub fn handle_mcp_request(line: &str) -> Option<String> {
    let req = parse_json(line).ok()?;
    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let id_json = match req.get("id") {
        Some(JsonVal::Str(s)) => escape_json(s),
        Some(JsonVal::Num(n)) => format!("{}", *n as i64),
        _ => {
            if method.starts_with("notifications/") {
                return None;
            }
            "null".to_string()
        }
    };

    match method {
        "initialize" => Some(format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{\"protocolVersion\":\"2024-11-05\",\"capabilities\":{{\"tools\":{{}}}},\"serverInfo\":{{\"name\":\"zerolock\",\"version\":\"{}\"}}}}}}",
            id_json,
            env!("CARGO_PKG_VERSION")
        )),
        "notifications/initialized" => None,
        "tools/list" => Some(format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{\"tools\":[{{\"name\":\"zerolock_audit\",\"description\":\"Audit SQL migration files or raw DDL text for production lock queues, full table rewrites, and zero-downtime hazards across Postgres, MySQL, and SQLite. Supports Prisma, Drizzle, and Alembic baseline schemas.\",\"inputSchema\":{{\"type\":\"object\",\"properties\":{{\"path\":{{\"type\":\"string\"}},\"sql\":{{\"type\":\"string\"}},\"schema\":{{\"type\":\"string\"}},\"dialect\":{{\"type\":\"string\"}},\"pg_version\":{{\"type\":\"integer\"}}}}}}}},{{\"name\":\"zerolock_rewrite\",\"description\":\"Compile an unsafe SQL migration into a multi-phase zero-downtime expand-contract SQL plan with lock_timeout, CONCURRENTLY, NOT VALID + VALIDATE CONSTRAINT, and optional pg_stat_activity pre-flight lock checks.\",\"inputSchema\":{{\"type\":\"object\",\"properties\":{{\"path\":{{\"type\":\"string\"}},\"sql\":{{\"type\":\"string\"}},\"dialect\":{{\"type\":\"string\"}},\"pg_version\":{{\"type\":\"integer\"}},\"preflight\":{{\"type\":\"boolean\"}}}}}}}},{{\"name\":\"zerolock_simulate\",\"description\":\"Simulate the lock acquisition timeline (ACCESS EXCLUSIVE / SHARE / INSTANT) and read/write blocking matrix across SQL migrations.\",\"inputSchema\":{{\"type\":\"object\",\"properties\":{{\"path\":{{\"type\":\"string\"}},\"sql\":{{\"type\":\"string\"}},\"schema\":{{\"type\":\"string\"}},\"dialect\":{{\"type\":\"string\"}}}}}}}}]}}}}",
            id_json
        )),
        "tools/call" => {
            let params = req.get("params");
            let tool = params
                .and_then(|p| p.get("name"))
                .and_then(|n| n.as_str())
                .unwrap_or("");
            let args = params.and_then(|p| p.get("arguments"));
            match dispatch_tool(tool, args) {
                Ok(text) => Some(format!(
                    "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{\"content\":[{{\"type\":\"text\",\"text\":{}}}]}}}}",
                    id_json,
                    escape_json(&text)
                )),
                Err(err) => Some(format!(
                    "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{\"isError\":true,\"content\":[{{\"type\":\"text\",\"text\":{}}}]}}}}",
                    id_json,
                    escape_json(&err)
                )),
            }
        }
        _ => Some(format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{},\"error\":{{\"code\":-32601,\"message\":\"method not found\"}}}}",
            id_json
        )),
    }
}

fn dispatch_tool(name: &str, args: Option<&JsonVal>) -> Result<String, String> {
    let dialect = args
        .and_then(|a| a.get("dialect"))
        .and_then(|v| v.as_str())
        .and_then(Dialect::parse)
        .unwrap_or(Dialect::Postgres);
    let pg_version = args
        .and_then(|a| a.get("pg_version"))
        .and_then(|v| v.as_i64())
        .unwrap_or(17)
        .clamp(10, 18) as u32;
    let opts = AnalyzeOptions {
        dialect,
        pg_version,
    };

    let (label, sql_text) =
        if let Some(s) = args.and_then(|a| a.get("sql")).and_then(|v| v.as_str()) {
            ("inline.sql".to_string(), s.to_string())
        } else if let Some(p) = args.and_then(|a| a.get("path")).and_then(|v| v.as_str()) {
            let body = fs::read_to_string(p).map_err(|e| format!("read {}: {}", p, e))?;
            (p.to_string(), body)
        } else {
            return Err(format!("{} requires 'path' or 'sql'", name));
        };

    let history = if let Some(sp) = args.and_then(|a| a.get("schema")).and_then(|v| v.as_str()) {
        collect_baseline_inputs(&[sp.to_string()])?
    } else {
        Vec::new()
    };
    let preflight = args
        .and_then(|a| a.get("preflight"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    match name {
        "zerolock_audit" => {
            let rep = analyze_migrations(&history, &[(label, sql_text)], &opts);
            Ok(format_text(&rep, None))
        }
        "zerolock_rewrite" => {
            let plan = rewrite_migration_with_options(
                &label,
                &sql_text,
                &opts,
                &RewriteOptions { preflight },
            );
            Ok(plan.sql)
        }
        "zerolock_simulate" => {
            let rep = analyze_migrations(&history, &[(label, sql_text)], &opts);
            Ok(format_simulate_text(&rep))
        }
        other => Err(format!("unknown tool '{}'", other)),
    }
}
