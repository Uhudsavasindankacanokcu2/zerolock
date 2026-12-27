# zerolock SQL migration safety gate

Before committing or applying PostgreSQL, MySQL, or SQLite DDL migrations to production tables:

1. **Audit lock hazards offline:** run `zerolock audit migrations/ --fail-on high` (or MCP tool `zerolock_audit`) to catch blocking `ACCESS EXCLUSIVE` / `SHARE` locks, volatile `DEFAULT` table rewrites, `SET NOT NULL` full scans, and missing `lock_timeout` guards.
2. **Generate expand-contract SQL:** run `zerolock rewrite <migration.sql> -o safe.sql` (or `zerolock_rewrite`) to compile unsafe DDL into multi-phase `CONCURRENTLY`, `NOT VALID` + `VALIDATE CONSTRAINT`, and lock-timeout guarded statements.
3. **Inspect the lock timeline:** run `zerolock simulate migrations/` (or `zerolock_simulate`) to inspect exact read/write blocking per statement, or `zerolock html migrations/ -o lock-report.html` for an offline review report.
