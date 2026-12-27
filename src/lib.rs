pub mod analyze;
pub mod baseline;
pub mod json;
pub mod mcp;
pub mod report;
pub mod rewrite;
pub mod selftest;
pub mod sql;

#[cfg(test)]
mod tests {
    #[test]
    fn selftest_suite_passes() {
        let count = crate::selftest::run_selftest().expect("zerolock selftest failed");
        assert_eq!(count, 26);
    }
}
