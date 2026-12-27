---
name: zerolock
description: Offline zero-downtime SQL migration lock simulator, table-rewrite detector, and expand-contract rewriter for PostgreSQL, MySQL/InnoDB, and SQLite. Use before reviewing, writing, or shipping SQL schema migrations.
---

# zerolock

Use `zerolock` to verify SQL migrations offline without connecting to a live database.

## Quick Commands

- Audit a migration directory or file:
  ```sh
  zerolock audit migrations/ --dialect postgres --pg-version 17 --fail-on high
  ```
- Replay historical migrations or Prisma/Drizzle/Alembic baseline schemas first so existing column types and brand-new tables are tracked accurately:
  ```sh
  zerolock audit migrations/0042_add_idx.sql --history-dir migrations/ --schema prisma/schema.prisma --fail-on medium
  ```
- Inspect the statement-by-statement lock acquisition matrix:
  ```sh
  zerolock simulate migrations/ --dialect postgres
  ```
- Emit a zero-CDN dark-mode HTML lock report or SARIF / PR comment:
  ```sh
  zerolock html migrations/ -o lock-report.html
  zerolock audit migrations/ --format sarif
  zerolock audit migrations/0042.sql --comment-body
  ```

## MCP Tools

When running `zerolock mcp`, call `zerolock_audit`, `zerolock_rewrite`, or `zerolock_simulate` with either `path` or inline `sql`, plus optional `dialect` (`postgres`, `mysql`, `sqlite`) and `pg_version`.
