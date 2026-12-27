# Changelog

## v1.1.0 (2026-12-27)

- Added declarative ORM baseline schema auto-loaders (`--schema` and `--history-dir` auto-discovery) supporting Prisma `schema.prisma`, Drizzle Kit `*_snapshot.json`, and Alembic `versions/*.py` migration files.
- Added `--preflight` flag to `zerolock rewrite` (and `preflight: true` to `zerolock_rewrite` MCP) to prepend table-scoped PostgreSQL `pg_stat_activity` / `pg_locks` / `pg_stat_progress_vacuum` and MySQL `performance_schema.metadata_locks` lock-holder verification queries.
- Expanded built-in self-test suite from 22 to 26 deterministic tests.

## v1.0.0 (2026-12-27)

- Clean-room multi-dialect SQL DDL lexer and stateful schema catalog simulator for PostgreSQL (10-17), MySQL/InnoDB, and SQLite.
- 18+ deterministic production lock-queue and table-rewrite rules (`ZL-PG-*`, `ZL-MY-*`, `ZL-SQ-*`, `ZL-ALL-*`) with new-table exemption and goose/dbmate Down-section handling.
- Automatic multi-phase expand-contract SQL rewriter (`zerolock rewrite`).
- SARIF 2.1.0, JSON, GitHub PR `--comment-body`, zero-CDN dark-mode HTML Lock Matrix (`zerolock html`), and stdio JSON-RPC 2.0 MCP server (`zerolock mcp`).
- 22 built-in deterministic self-tests and 5,000-statement benchmark.
