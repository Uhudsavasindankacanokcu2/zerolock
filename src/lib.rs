pub mod analyze;
pub mod baseline;
pub mod json;
#[cfg(not(target_arch = "wasm32"))]
pub mod mcp;
pub mod report;
pub mod rewrite;
#[cfg(not(target_arch = "wasm32"))]
pub mod selftest;
pub mod sql;
#[cfg(target_arch = "wasm32")]
pub mod wasm;

#[cfg(test)]
mod tests {
    #[test]
    fn selftest_suite_passes() {
        let count = crate::selftest::run_selftest().expect("zerolock selftest failed");
        assert_eq!(count, 26);
    }
}
