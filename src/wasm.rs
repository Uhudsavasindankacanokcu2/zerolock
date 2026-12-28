//! Zero-dependency C-ABI WebAssembly bindings for the live browser zerolock Studio (`docs/zerolock.wasm`).

use std::cell::RefCell;

use crate::analyze::{analyze_migrations, AnalyzeOptions, Dialect};
use crate::report::format_json;
use crate::rewrite::{rewrite_migration_with_options, RewriteOptions};

thread_local! {
    static INPUT_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static OUTPUT_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

#[no_mangle]
pub extern "C" fn zerolock_alloc_input(len: usize) -> *mut u8 {
    INPUT_BUF.with(|cell| {
        let mut v = cell.borrow_mut();
        v.clear();
        v.resize(len, 0);
        v.as_mut_ptr()
    })
}

#[no_mangle]
pub extern "C" fn zerolock_result_ptr() -> *const u8 {
    OUTPUT_BUF.with(|cell| cell.borrow().as_ptr())
}

#[no_mangle]
pub extern "C" fn zerolock_result_len() -> usize {
    OUTPUT_BUF.with(|cell| cell.borrow().len())
}

fn read_input_str() -> String {
    INPUT_BUF.with(|cell| String::from_utf8_lossy(&cell.borrow()).into_owned())
}

fn store_output(bytes: Vec<u8>) -> i32 {
    OUTPUT_BUF.with(|cell| {
        *cell.borrow_mut() = bytes;
    });
    0
}

fn dialect_from_code(code: u32) -> Dialect {
    match code {
        1 => Dialect::Mysql,
        2 => Dialect::Sqlite,
        _ => Dialect::Postgres,
    }
}

/// Audit + simulate a SQL migration and return full JSON (`locks`, `findings`, `summary`).
#[no_mangle]
pub extern "C" fn zerolock_wasm_audit_json(dialect_code: u32, pg_version: u32) -> i32 {
    let sql = read_input_str();
    let opts = AnalyzeOptions {
        dialect: dialect_from_code(dialect_code),
        pg_version: pg_version.clamp(10, 18),
    };
    let rep = analyze_migrations(&[], &[("migration.sql".to_string(), sql)], &opts);
    store_output(format_json(&rep).into_bytes())
}

/// Compile an unsafe SQL migration into a zero-downtime expand-contract SQL plan.
#[no_mangle]
pub extern "C" fn zerolock_wasm_rewrite(dialect_code: u32, pg_version: u32, preflight: u32) -> i32 {
    let sql = read_input_str();
    let opts = AnalyzeOptions {
        dialect: dialect_from_code(dialect_code),
        pg_version: pg_version.clamp(10, 18),
    };
    let plan = rewrite_migration_with_options(
        "migration.sql",
        &sql,
        &opts,
        &RewriteOptions {
            preflight: preflight != 0,
        },
    );
    store_output(plan.sql.into_bytes())
}
