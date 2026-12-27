use std::env;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process;

use zerolock::analyze::{analyze_migrations, AnalyzeOptions, Dialect, Severity};
use zerolock::baseline::collect_baseline_inputs;
use zerolock::mcp::serve_stdio;
use zerolock::report::{
    format_json, format_pr_comment, format_sarif, format_simulate_text, format_text, render_html,
};
use zerolock::rewrite::{rewrite_migration, rewrite_migration_with_options, RewriteOptions};
use zerolock::selftest::{run_bench, run_selftest};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn print_help() {
    println!(
        "zerolock {VERSION} - Offline zero-downtime SQL migration lock simulator and expand-contract plan generator

USAGE:
  zerolock <COMMAND> [ARGS]

COMMANDS:
  audit <PATH...> [--history-dir DIR] [--schema FILE|DIR] [--dialect postgres|mysql|sqlite] [--pg-version 17]
                  [--fail-on low|medium|high|critical] [--format text|json|sarif] [--comment-body]
                        Audit SQL migrations for blocking locks, table rewrites, and lock-queue hazards
  rewrite <FILE.sql|-> [--dialect postgres|mysql|sqlite] [--pg-version 17] [--preflight] [-o SAFE.sql]
                        Compile unsafe DDL into a multi-phase zero-downtime expand-contract SQL plan
  simulate <PATH...> [--history-dir DIR] [--schema FILE|DIR] [--dialect postgres|mysql|sqlite] [--pg-version 17] [--json]
                        Print the full statement-by-statement lock mode and read/write blocking timeline
  html <PATH...> [--history-dir DIR] [--schema FILE|DIR] [--dialect postgres|mysql|sqlite] [-o lock-report.html]
                        Generate a zero-CDN dark-mode HTML Lock Matrix report
  mcp                   Run stdio JSON-RPC 2.0 MCP server
  selftest              Run 26 built-in deterministic verification tests
  bench                 Run 5,000-statement migration simulation benchmark

FLAGS:
  -h, --help            Print help
  -V, --version         Print version"
    );
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        print_help();
        return;
    }
    if args[0] == "-V" || args[0] == "--version" || args[0] == "version" {
        println!("zerolock {}", VERSION);
        return;
    }

    let cmd = args[0].as_str();
    let rest = &args[1..];
    if rest.iter().any(|a| a == "-h" || a == "--help") {
        print_help();
        return;
    }

    let code = match cmd {
        "audit" => cmd_audit(rest),
        "rewrite" => cmd_rewrite(rest),
        "simulate" => cmd_simulate(rest),
        "html" => cmd_html(rest),
        "mcp" => match serve_stdio() {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("mcp error: {}", e);
                1
            }
        },
        "selftest" => {
            println!("Running zerolock {} self-tests...", VERSION);
            match run_selftest() {
                Ok(n) => {
                    println!("All {}/{} self-tests passed.", n, n);
                    0
                }
                Err(e) => {
                    eprintln!("{}", e);
                    1
                }
            }
        }
        "bench" => match run_bench() {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("bench error: {}", e);
                1
            }
        },
        other => {
            eprintln!("unknown command: {} (run `zerolock --help`)", other);
            2
        }
    };
    process::exit(code);
}

fn collect_sql_files(paths: &[String]) -> Result<Vec<(String, String)>, String> {
    let mut files = Vec::new();
    for raw in paths {
        if raw == "-" {
            let mut buf = String::new();
            io::stdin()
                .read_to_string(&mut buf)
                .map_err(|e| format!("stdin read failed: {}", e))?;
            files.push(("stdin.sql".to_string(), buf));
            continue;
        }
        let p = Path::new(raw);
        if p.is_dir() {
            let mut found = Vec::new();
            walk_sql(p, &mut found)?;
            found.sort();
            for fp in found {
                let body =
                    fs::read_to_string(&fp).map_err(|e| format!("read {}: {}", fp.display(), e))?;
                files.push((fp.to_string_lossy().into_owned(), body));
            }
        } else {
            let body = fs::read_to_string(p).map_err(|e| format!("read {}: {}", raw, e))?;
            files.push((raw.clone(), body));
        }
    }
    Ok(files)
}

fn walk_sql(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("read_dir {}: {}", dir.display(), e))?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !matches!(name, ".git" | "node_modules" | "target" | "vendor") {
                walk_sql(&p, out)?;
            }
        } else if p
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("sql"))
            .unwrap_or(false)
        {
            out.push(p);
        }
    }
    Ok(())
}

fn cmd_audit(args: &[String]) -> i32 {
    let mut paths = Vec::new();
    let mut history_dirs: Vec<String> = Vec::new();
    let mut dialect = Dialect::Postgres;
    let mut pg_version = 17u32;
    let mut fail_on: Option<Severity> = None;
    let mut format = "text".to_string();
    let mut comment_body = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--history-dir" | "--schema" if i + 1 < args.len() => {
                history_dirs.push(args[i + 1].clone());
                i += 2;
            }
            "--dialect" if i + 1 < args.len() => {
                let Some(d) = Dialect::parse(&args[i + 1]) else {
                    eprintln!("invalid dialect: {}", args[i + 1]);
                    return 2;
                };
                dialect = d;
                i += 2;
            }
            "--pg-version" if i + 1 < args.len() => {
                pg_version = args[i + 1].parse().unwrap_or(17);
                i += 2;
            }
            "--fail-on" if i + 1 < args.len() => {
                fail_on = Severity::parse(&args[i + 1]);
                if fail_on.is_none() {
                    eprintln!("invalid --fail-on severity: {}", args[i + 1]);
                    return 2;
                }
                i += 2;
            }
            "--format" | "-f" if i + 1 < args.len() => {
                format = args[i + 1].to_ascii_lowercase();
                i += 2;
            }
            "--json" => {
                format = "json".to_string();
                i += 1;
            }
            "--sarif" => {
                format = "sarif".to_string();
                i += 1;
            }
            "--comment-body" => {
                comment_body = true;
                i += 1;
            }
            other => {
                paths.push(other.to_string());
                i += 1;
            }
        }
    }
    if paths.is_empty() {
        paths.push(".".to_string());
    }

    let history = if history_dirs.is_empty() {
        Vec::new()
    } else {
        match collect_baseline_inputs(&history_dirs) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("{}", e);
                return 1;
            }
        }
    };
    let targets = match collect_sql_files(&paths) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{}", e);
            return 1;
        }
    };
    let opts = AnalyzeOptions {
        dialect,
        pg_version,
    };
    let rep = analyze_migrations(&history, &targets, &opts);

    if comment_body {
        let rw = if targets.len() == 1 {
            Some(rewrite_migration(&targets[0].0, &targets[0].1, &opts))
        } else {
            None
        };
        print!("{}", format_pr_comment(&rep, fail_on, rw.as_ref()));
    } else {
        match format.as_str() {
            "json" => print!("{}", format_json(&rep)),
            "sarif" => print!("{}", format_sarif(&rep, VERSION)),
            _ => print!("{}", format_text(&rep, fail_on)),
        }
    }

    if let Some(min) = fail_on {
        if rep.exceeds(min) {
            return 1;
        }
    }
    0
}

fn cmd_rewrite(args: &[String]) -> i32 {
    let mut file: Option<String> = None;
    let mut out_path: Option<String> = None;
    let mut dialect = Dialect::Postgres;
    let mut pg_version = 17u32;
    let mut preflight = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dialect" if i + 1 < args.len() => {
                let Some(d) = Dialect::parse(&args[i + 1]) else {
                    eprintln!("invalid dialect: {}", args[i + 1]);
                    return 2;
                };
                dialect = d;
                i += 2;
            }
            "--pg-version" if i + 1 < args.len() => {
                pg_version = args[i + 1].parse().unwrap_or(17);
                i += 2;
            }
            "--preflight" => {
                preflight = true;
                i += 1;
            }
            "-o" | "--out" if i + 1 < args.len() => {
                out_path = Some(args[i + 1].clone());
                i += 2;
            }
            other if file.is_none() => {
                file = Some(other.to_string());
                i += 1;
            }
            _ => i += 1,
        }
    }
    let path = file.unwrap_or_else(|| "-".to_string());
    let files = match collect_sql_files(&[path]) {
        Ok(f) if !f.is_empty() => f,
        Ok(_) => {
            eprintln!("no SQL input found");
            return 1;
        }
        Err(e) => {
            eprintln!("{}", e);
            return 1;
        }
    };
    let opts = AnalyzeOptions {
        dialect,
        pg_version,
    };
    let plan = rewrite_migration_with_options(
        &files[0].0,
        &files[0].1,
        &opts,
        &RewriteOptions { preflight },
    );
    if let Some(op) = out_path {
        if let Err(e) = fs::write(&op, &plan.sql) {
            eprintln!("failed to write {}: {}", op, e);
            return 1;
        }
        println!(
            "Wrote zero-downtime plan to {} ({} statement(s) rewritten).",
            op, plan.statements_rewritten
        );
    } else {
        print!("{}", plan.sql);
    }
    0
}

fn cmd_simulate(args: &[String]) -> i32 {
    let mut paths = Vec::new();
    let mut history_dirs: Vec<String> = Vec::new();
    let mut dialect = Dialect::Postgres;
    let mut pg_version = 17u32;
    let mut as_json = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--history-dir" | "--schema" if i + 1 < args.len() => {
                history_dirs.push(args[i + 1].clone());
                i += 2;
            }
            "--dialect" if i + 1 < args.len() => {
                if let Some(d) = Dialect::parse(&args[i + 1]) {
                    dialect = d;
                }
                i += 2;
            }
            "--pg-version" if i + 1 < args.len() => {
                pg_version = args[i + 1].parse().unwrap_or(17);
                i += 2;
            }
            "--json" => {
                as_json = true;
                i += 1;
            }
            other => {
                paths.push(other.to_string());
                i += 1;
            }
        }
    }
    if paths.is_empty() {
        paths.push(".".to_string());
    }
    let history = if history_dirs.is_empty() {
        Vec::new()
    } else {
        match collect_baseline_inputs(&history_dirs) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("{}", e);
                return 1;
            }
        }
    };
    let targets = match collect_sql_files(&paths) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{}", e);
            return 1;
        }
    };
    let opts = AnalyzeOptions {
        dialect,
        pg_version,
    };
    let rep = analyze_migrations(&history, &targets, &opts);
    if as_json {
        print!("{}", format_json(&rep));
    } else {
        print!("{}", format_simulate_text(&rep));
    }
    0
}

fn cmd_html(args: &[String]) -> i32 {
    let mut paths = Vec::new();
    let mut history_dirs: Vec<String> = Vec::new();
    let mut dialect = Dialect::Postgres;
    let mut out_path = "lock-report.html".to_string();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--history-dir" | "--schema" if i + 1 < args.len() => {
                history_dirs.push(args[i + 1].clone());
                i += 2;
            }
            "--dialect" if i + 1 < args.len() => {
                if let Some(d) = Dialect::parse(&args[i + 1]) {
                    dialect = d;
                }
                i += 2;
            }
            "-o" | "--out" if i + 1 < args.len() => {
                out_path = args[i + 1].clone();
                i += 2;
            }
            other => {
                paths.push(other.to_string());
                i += 1;
            }
        }
    }
    if paths.is_empty() {
        paths.push(".".to_string());
    }
    let history = if history_dirs.is_empty() {
        Vec::new()
    } else {
        match collect_baseline_inputs(&history_dirs) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("{}", e);
                return 1;
            }
        }
    };
    let targets = match collect_sql_files(&paths) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{}", e);
            return 1;
        }
    };
    let rep = analyze_migrations(
        &history,
        &targets,
        &AnalyzeOptions {
            dialect,
            pg_version: 17,
        },
    );
    let html = render_html(&rep);
    if let Err(e) = fs::write(&out_path, &html) {
        eprintln!("write {}: {}", out_path, e);
        return 1;
    }
    println!(
        "Wrote offline lock matrix report to {} ({} bytes).",
        out_path,
        html.len()
    );
    0
}
