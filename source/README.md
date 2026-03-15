# RustDB — Companion Source Code

This directory contains the complete working Rust implementation for the tutorial
**[Building a Relational Database from Scratch](../tutorial/00-introduction.md)**.

The tutorial explains every design decision in detail. Read the chapters alongside
this code — the source is intentionally kept small and readable rather than
optimised for production use.

---

## Quick start

```bash
cargo build        # compile
cargo run          # start the interactive REPL (creates rustdb.db in this directory)
cargo test         # run all unit tests
cargo test <name>  # run a specific test, e.g. cargo test btree
```

Zero external dependencies — only the Rust standard library is used.

> `cargo build` will print several `dead_code` warnings. These are intentional:
> helper functions are defined for tutorial clarity and exercised in tests, but
> not all are called from the main REPL path.

---

## What RustDB can do

```
rustdb> CREATE TABLE users (id INT, name TEXT, age INT);
table 'users' created

rustdb> INSERT INTO users VALUES (1, 'alice', 30);
1 row inserted

rustdb> INSERT INTO users VALUES (2, 'bob', 25);
1 row inserted

rustdb> SELECT name FROM users WHERE age > 28;
name
----
'alice'
(1 rows)

rustdb> UPDATE users SET age = 31 WHERE id = 1;
1 row updated

rustdb> DELETE FROM users WHERE id = 2;
1 row deleted

rustdb> CREATE TABLE orders (user_id INT, amount INT);
table 'orders' created

rustdb> INSERT INTO orders VALUES (1, 99);
1 row inserted

rustdb> SELECT users.name, orders.amount FROM users JOIN orders ON users.id = orders.user_id;
users.name | orders.amount
--------------------------
'alice' | 99
(1 rows)

rustdb> CREATE INDEX ON users (id);
index created on 'users.id' (1 entries)

rustdb> BEGIN;
BEGIN (txn 1)

rustdb> INSERT INTO users VALUES (3, 'carol', 35);
1 row inserted

rustdb> COMMIT;
COMMIT

rustdb> DROP TABLE orders;
table 'orders' dropped

rustdb> .tables
  users

rustdb> .quit
Bye.
```

---

## Source layout

All modules live flat under `src/` with one exception: `sql/` is a submodule.

| File | Chapter | Role |
|------|---------|------|
| `page.rs` | 3 | 4096-byte fixed-size page |
| `disk_manager.rs` | 3 | Raw file I/O — read/write pages at byte offsets |
| `buffer_pool.rs` | 4 | LRU page cache; `fetch_page` returns a frame index |
| `types.rs` | 5 | `Value` enum with self-describing serialisation |
| `schema.rs` | 5 | `Column` and `Schema` — type metadata |
| `row.rs` | 5 | `Row` — serialise/deserialise a tuple of values |
| `heap.rs` | 6 | Slotted-page table heap; `insert`, `scan`, `delete`, `update` |
| `catalog.rs` | 6 | In-memory system catalog; `TableMeta` registry |
| `btree.rs` | 7 | In-memory B-Tree index (i64 keys → RowId) |
| `sql/lexer.rs` | 8 | Hand-rolled tokeniser |
| `sql/ast.rs` | 8 | AST types: `Statement`, `Condition`, `JoinClause` |
| `sql/parser.rs` | 8 | Recursive-descent parser |
| `executor.rs` | 9 | Query engine: scan → filter → project; owns catalog + buffer pool |
| `wal.rs` | 10 | Write-Ahead Log: records, writer, recovery |
| `lock_manager.rs` | 16 | Table-level S/X lock manager for 2PL |
| `repl.rs` | 11 | Interactive loop; multi-line input; meta-commands |
| `main.rs` | — | Entry point; declares all modules |

**Bottom-up dependency order:**

```
page → disk_manager → buffer_pool
types → schema → row → heap → catalog
btree
sql/{lexer, ast, parser}
wal
lock_manager
executor  (owns catalog, buffer_pool, wal, lock_manager)
repl      (owns executor)
main      → repl::run()
```

---

## SQL subset supported

**Part I (Chapters 1–11)**

```sql
CREATE TABLE name (col type [PRIMARY KEY], ...)
INSERT INTO name VALUES (val, ...)
SELECT * | col, ... FROM name [WHERE condition]
CREATE INDEX ON name (col)
```

**Part II (Chapters 12–16)**

```sql
UPDATE name SET col = val [, ...] [WHERE condition]
DELETE FROM name [WHERE condition]
DROP TABLE name
TRUNCATE TABLE name
ALTER TABLE name ADD [COLUMN] col type
SELECT ... FROM t1 [INNER] JOIN t2 ON t1.col = t2.col [WHERE condition]
BEGIN
COMMIT
ROLLBACK
```

Supported types: `INT`, `FLOAT`, `TEXT`, `BOOL`

Condition operators: `=`, `!=`, `<`, `<=`, `>`, `>=`, `AND`, `OR`, `NOT`

---

## Known limitations

- **Catalog is not persisted.** Table definitions are lost on restart; re-run `CREATE TABLE` statements to rebuild.
- **B-Tree is in-memory only.** The index is rebuilt from scratch each session via `CREATE INDEX`.
- **WAL recovery replays INSERT records only.** UPDATE and DELETE redo, and full Undo, are left as exercises (the WAL records carry the necessary before/after images).
- **ROLLBACK does not undo heap changes.** It writes an Abort record and releases locks; data already written is not reverted.
- **No row-level locking.** The lock manager operates at the table level.
- **No query planner.** All queries use sequential scan; the B-Tree is not used for automatic index selection.

---

## Running the tests

Each source module has an inline `#[cfg(test)]` block:

```bash
cargo test                  # all tests
cargo test btree            # B-Tree insert/search tests
cargo test heap             # slotted-page tests
cargo test executor         # end-to-end SQL tests
cargo test wal              # WAL write and read tests
cargo test lock_manager     # lock conflict tests
```

---

## Tutorial

The full tutorial is in [`../tutorial/`](../tutorial/00-introduction.md).
Each chapter covers one layer of the stack: opening context, CS theory,
and a code walkthrough of the files listed above.
