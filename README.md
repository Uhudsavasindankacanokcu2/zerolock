<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="assets/logo-light.svg" />
    <img alt="zerolock" src="assets/logo-dark.svg" width="420" />
  </picture>
</p>

<p align="center">
  <a href="https://github.com/Uhudsavasindankacanokcu2/zerolock/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/Uhudsavasindankacanokcu2/zerolock/actions/workflows/ci.yml/badge.svg" /></a>
  <a href="https://github.com/Uhudsavasindankacanokcu2/zerolock/releases"><img alt="Release" src="https://img.shields.io/github/v/release/Uhudsavasindankacanokcu2/zerolock" /></a>
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue.svg" /></a>
  <a href="https://github.com/sponsors/Uhudsavasindankacanokcu2"><img alt="Sponsor" src="https://img.shields.io/badge/Sponsor-%E2%9D%A4-ea4aaa" /></a>
</p>

# zerolock

**[Try Live WebAssembly SQL Lock Studio](https://uhudsavasindankacanokcu2.github.io/zerolock/)** (runs 100% locally in your browser via `docs/zerolock.wasm`, zero backend)

Single-binary, zero-dependency Rust engine for offline zero-downtime SQL migration auditing, stateful lock-queue simulation, and automatic expand-contract SQL rewriting across PostgreSQL, MySQL/InnoDB, and SQLite.

A migration that runs in 2 ms against a 50-row local database can still take down production when `ALTER TABLE` queues behind a slow `SELECT`, acquires `ACCESS EXCLUSIVE`, or triggers a full heap rewrite. `zerolock` replays your schema history to track live tables, columns, and validated constraints (avoiding false positives on brand-new tables created in the same migration), calculates the exact lock mode and read/write blocking matrix for every statement, and compiles unsafe DDL into multi-phase zero-downtime SQL.

<p align="center">
  <img alt="zerolock terminal showcase" src="assets/terminal.svg" width="800" />
</p>

## Install

Claude Code Marketplace:

```sh
claude plugin install zerolock --marketplace Uhudsavasindankacanokcu2/zerolock
```

Homebrew:

```sh
brew install Uhudsavasindankacanokcu2/tap/zerolock
```

From source (Rust 1.85+, zero crates downloaded):

```sh
cargo build --release
install -m 755 target/release/zerolock ~/.local/bin/zerolock
```

## Commands

```text
zerolock audit <PATH...> [--history-dir DIR] [--schema FILE|DIR] [--dialect postgres|mysql|sqlite] [--pg-version 17] [--fail-on low|medium|high|critical] [--format text|json|sarif] [--comment-body]
zerolock rewrite <FILE.sql|-> [--dialect postgres|mysql|sqlite] [--pg-version 17] [--preflight] [-o SAFE.sql]
zerolock simulate <PATH...> [--history-dir DIR] [--schema FILE|DIR] [--dialect postgres|mysql|sqlite] [--pg-version 17] [--json]
zerolock html <PATH...> [--history-dir DIR] [--schema FILE|DIR] [--dialect postgres|mysql|sqlite] [-o lock-report.html]
zerolock mcp
zerolock selftest
zerolock bench
```

Baseline schema loaders (`--schema` and `--history-dir`) automatically parse `.sql`, Prisma (`schema.prisma`), Drizzle Kit (`*_snapshot.json`), and Alembic (`versions/*.py`) files into the stateful catalog before auditing new migrations. Pass `--preflight` to `zerolock rewrite` to prepend table-scoped `pg_stat_activity`, `pg_locks`, and `pg_stat_progress_vacuum` lock-holder checks (or `performance_schema.metadata_locks` for MySQL).

## Rules Covered

| Rule | Severity | What It Catches |
| :--- | :--- | :--- |
| `ZL-PG-001` / `002` | Critical | `CREATE INDEX` / `DROP INDEX` without `CONCURRENTLY` on existing tables |
| `ZL-PG-003` | Critical | `CONCURRENTLY` or pre-PG12 `ALTER TYPE ADD VALUE` inside `BEGIN..COMMIT` |
| `ZL-PG-004` | Critical | `ADD COLUMN ... DEFAULT` triggering a full table rewrite (volatile defaults on PG 11-17, any default on PG < 11) |
| `ZL-PG-005` | High | `ALTER COLUMN ... SET NOT NULL` without a previously validated `CHECK (col IS NOT NULL) NOT VALID` |
| `ZL-PG-006` | Critical | `ALTER COLUMN ... TYPE` table rewrite (allows safe metadata-only `VARCHAR` widening and `VARCHAR -> TEXT`) |
| `ZL-PG-007` / `008` | High | `ADD FOREIGN KEY` / `ADD CHECK` without `NOT VALID` + separate `VALIDATE CONSTRAINT` |
| `ZL-PG-009` | Critical | Inline `UNIQUE` / `PRIMARY KEY` without `USING INDEX` |
| `ZL-PG-010` | Medium | `SHARE` or stronger DDL lock without `SET [LOCAL] lock_timeout` |
| `ZL-PG-011` | High | Multi-table `ACCESS EXCLUSIVE` lock compounding or DDL + bulk DML in one transaction |
| `ZL-PG-012` | High | `RENAME TABLE`, `RENAME COLUMN`, or `DROP COLUMN` breaking rolling deploys |
| `ZL-PG-013` | Critical | `VACUUM FULL`, `CLUSTER`, or `TRUNCATE` on existing tables |
| `ZL-MY-001` / `002` | Critical / High | MySQL InnoDB `ALGORITHM=COPY` or `MODIFY`/`CHANGE` without `LOCK=NONE` |
| `ZL-SQ-001` | High | SQLite `DROP TABLE` rebuild without `PRAGMA busy_timeout` and `PRAGMA foreign_keys = OFF` |
| `ZL-ALL-001` | High | Unbounded `UPDATE` / `DELETE` backfill without `WHERE` or keyset batching |

Inline suppression is supported per statement via `-- zerolock:ignore ZL-PG-001`. Goose (`-- +goose Down`) and dbmate (`-- migrate:down`) rollback sections are automatically excluded from forward migration checks.

## AI Agent Integration (MCP + Plugins)

Start the stdio JSON-RPC 2.0 MCP server (`zerolock mcp`) exposing `zerolock_audit`, `zerolock_rewrite`, and `zerolock_simulate`:

```json
{
  "mcpServers": {
    "zerolock": {
      "command": "zerolock",
      "args": ["mcp"]
    }
  }
}
```

Native plugin manifests and skills are included for Antigravity (`plugin.json`), Claude Code (`.claude-plugin/plugin.json`), Codex (`.codex-plugin/plugin.json`), Cursor (`.cursor-plugin/plugin.json`), and Gemini CLI (`gemini-extension.json`).

## Performance

Measured on Apple M2 (`zerolock bench`, 5,001 DDL statements tracking 1,001 tables and 5,000 lock events):

- **Throughput:** ~340,000 statements/sec (14.7 ms end-to-end)
- **Binary size:** 587 KB stripped release binary, zero external dependencies

## License

MIT. See [LICENSE](LICENSE) and [SECURITY.md](SECURITY.md).
