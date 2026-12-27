# Changelog

## v1.0.0 (2026-12-27)

- Clean-room multi-dialect SQL DDL lexer and stateful schema catalog simulator for PostgreSQL (10-17), MySQL/InnoDB, and SQLite.
- 18+ deterministic production lock-queue and table-rewrite rules (`ZL-PG-*`, `ZL-MY-*`, `ZL-SQ-*`, `ZL-ALL-*`) with new-table exemption and goose/dbmate Down-section handling.
- Automatic multi-phase expand-contract SQL rewriter (`zerolock rewrite`).
- SARIF 2.1.0, JSON, GitHub PR `--comment-body`, zero-CDN dark-mode HTML Lock Matrix (`zerolock html`), and stdio JSON-RPC 2.0 MCP server (`zerolock mcp`).
- 22 built-in deterministic self-tests and 5,000-statement benchmark.
