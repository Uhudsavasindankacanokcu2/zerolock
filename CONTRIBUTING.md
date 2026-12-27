# Contributing

`zerolock` intentionally stays at zero external Cargo crates and ships as a single static Rust binary.

Before opening a pull request:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```
