---
name: zerolock-rewrite
description: Compile unsafe PostgreSQL, MySQL, or SQLite DDL migrations into multi-phase zero-downtime expand-contract SQL plans using zerolock rewrite.
---

# zerolock-rewrite

Use `zerolock rewrite` whenever a migration acquires `ACCESS EXCLUSIVE` or `SHARE` locks on existing tables or triggers a full table rewrite.

## Usage

```sh
zerolock rewrite migrations/0042_unsafe.sql --dialect postgres --pg-version 17 --preflight -o migrations/0042_safe.sql
```

Or pass SQL via stdin:

```sh
zerolock rewrite - --dialect postgres < unsafe.sql
```

## What It Generates

- Injects `SET lock_timeout = '2s';` and `SET statement_timeout = '30s';` guards before DDL.
- Converts `CREATE INDEX` / `DROP INDEX` to `CONCURRENTLY` outside explicit transactions.
- Splits `ADD FOREIGN KEY` and `ADD CHECK` into `NOT VALID` followed by `VALIDATE CONSTRAINT`.
- Replaces `SET NOT NULL` with a two-phase `CHECK (... IS NOT NULL) NOT VALID` + `VALIDATE CONSTRAINT` pattern.
- Rewrites inline `UNIQUE` / `PRIMARY KEY` constraints into `CREATE UNIQUE INDEX CONCURRENTLY` + `ADD CONSTRAINT ... USING INDEX`.
- Converts MySQL `ALTER TABLE` operations to `ALGORITHM=INPLACE, LOCK=NONE` where eligible and guards SQLite rebuilds with `PRAGMA busy_timeout`.
