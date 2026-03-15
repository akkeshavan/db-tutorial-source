// https://github.com/akkeshavan/db-tutorial-source/chapter-16

/// Query executor — wired with WAL and a lock manager for concurrent access.
use std::io;

use crate::btree::BTree;
use crate::buffer_pool::BufferPool;
use crate::catalog::{Catalog, TableMeta};
use crate::disk_manager::DiskManager;
use crate::heap::TableHeap;
use crate::lock_manager::{LockManager, LockMode};
use crate::row::Row;
use crate::schema::{Column, Schema};
use crate::sql::ast::{AlterAction, CompOp, Condition, JoinClause, Statement};
use crate::types::Value;
use crate::wal::TransactionManager;

#[derive(Debug)]
pub enum ResultSet {
    Rows { columns: Vec<String>, rows: Vec<Row> },
    Ok(String),
    Error(String),
}

impl ResultSet {
    pub fn display(&self) {
        match self {
            ResultSet::Rows { columns, rows } => {
                println!("{}", columns.join(" | "));
                println!("{}", "-".repeat(columns.join(" | ").len()));
                for row in rows {
                    let parts: Vec<String> = row.values.iter().map(|v| v.to_string()).collect();
                    println!("{}", parts.join(" | "));
                }
                println!("({} row{})", rows.len(), if rows.len() == 1 { "" } else { "s" });
            }
            ResultSet::Ok(msg) => println!("{}", msg),
            ResultSet::Error(msg) => println!("ERROR: {}", msg),
        }
    }
}

pub struct Executor {
    pub catalog: Catalog,
    pub bp: BufferPool,
    pub txn_mgr: Option<TransactionManager>,
    pub lock_manager: LockManager,
    /// The transaction id of the currently open explicit transaction (BEGIN…COMMIT).
    pub active_txn: Option<u64>,
}

impl Executor {
    pub fn new(db_path: &str) -> io::Result<Self> {
        let disk = DiskManager::new(db_path)?;
        let bp = BufferPool::new(64, disk);
        let wal_path = format!("{}.wal", db_path.trim_end_matches(".db"));
        let txn_mgr = TransactionManager::new(&wal_path).ok();
        Ok(Executor {
            catalog: Catalog::new(),
            bp,
            txn_mgr,
            lock_manager: LockManager::new(),
            active_txn: None,
        })
    }

    pub fn execute(&mut self, stmt: Statement) -> ResultSet {
        match stmt {
            Statement::CreateTable { table, columns } => self.exec_create_table(table, columns),
            Statement::Insert { table, values } => self.exec_insert(table, values),
            Statement::Select { columns, table, joins, condition } => self.exec_select(columns, table, joins, condition),
            Statement::CreateIndex { table, column } => self.exec_create_index(table, column),
            Statement::Update { table, assignments, condition } => self.exec_update(table, assignments, condition),
            Statement::Delete { table, condition } => self.exec_delete(table, condition),
            Statement::DropTable { table } => self.exec_drop_table(table),
            Statement::TruncateTable { table } => self.exec_truncate(table),
            Statement::AlterTable { table, action } => self.exec_alter_table(table, action),
            Statement::Begin => self.exec_begin(),
            Statement::Commit => self.exec_commit(),
            Statement::Rollback => self.exec_rollback(),
        }
    }

    // ── transaction control ───────────────────────────────────────────────

    fn exec_begin(&mut self) -> ResultSet {
        if self.active_txn.is_some() {
            return ResultSet::Error("transaction already active".into());
        }
        let tid = if let Some(ref mut tm) = self.txn_mgr {
            match tm.begin() {
                Ok(t) => t,
                Err(e) => return ResultSet::Error(e.to_string()),
            }
        } else {
            1 // fallback id when WAL not available
        };
        self.active_txn = Some(tid);
        ResultSet::Ok(format!("transaction {} started", tid))
    }

    fn exec_commit(&mut self) -> ResultSet {
        match self.active_txn.take() {
            None => ResultSet::Error("no active transaction".into()),
            Some(tid) => {
                if let Some(ref mut tm) = self.txn_mgr {
                    let _ = tm.commit(tid);
                }
                self.lock_manager.release_all(tid);
                ResultSet::Ok(format!("transaction {} committed", tid))
            }
        }
    }

    fn exec_rollback(&mut self) -> ResultSet {
        match self.active_txn.take() {
            None => ResultSet::Error("no active transaction".into()),
            Some(tid) => {
                if let Some(ref mut tm) = self.txn_mgr {
                    let _ = tm.abort(tid);
                }
                self.lock_manager.release_all(tid);
                ResultSet::Ok(format!("transaction {} rolled back", tid))
            }
        }
    }

    // ── helpers ───────────────────────────────────────────────────────────

    /// Current effective transaction id (explicit or auto).
    fn current_txn_id(&self) -> u64 {
        self.active_txn.unwrap_or(0)
    }

    fn exec_create_table(&mut self, table: String, col_defs: Vec<crate::sql::ast::ColumnDef>) -> ResultSet {
        let schema_cols: Vec<Column> = col_defs.iter().map(|c| {
            let mut col = Column::new(c.name.clone(), c.data_type.clone());
            if !c.nullable { col = col.not_null(); }
            col
        }).collect();
        let schema = Schema::new(schema_cols);
        let heap = match TableHeap::create(&mut self.bp) {
            Ok(h) => h,
            Err(e) => return ResultSet::Error(e.to_string()),
        };
        let meta = TableMeta::new(table.clone(), schema, heap.first_page_id);
        match self.catalog.create_table(meta) {
            Ok(_) => ResultSet::Ok(format!("table '{}' created", table)),
            Err(e) => ResultSet::Error(e),
        }
    }

    fn exec_insert(&mut self, table: String, values: Vec<Value>) -> ResultSet {
        let txn_id = self.current_txn_id();

        // Acquire exclusive lock.
        if let Err(e) = self.lock_manager.acquire(txn_id, &table, LockMode::Exclusive) {
            return ResultSet::Error(format!("lock error: {}", e));
        }

        let (schema, heap_root) = match self.catalog.get(&table) {
            Some(m) => (m.schema.clone(), m.heap_root),
            None => return ResultSet::Error(format!("table '{}' not found", table)),
        };
        if let Err(e) = schema.validate(&values) { return ResultSet::Error(e); }

        let row = Row::new(values.clone());
        let row_bytes = row.serialize();
        let heap = TableHeap::open(heap_root);

        // WAL: log insert (auto-txn when no explicit transaction).
        let auto_txn = if self.active_txn.is_none() {
            if let Some(ref mut tm) = self.txn_mgr {
                let tid = tm.begin().unwrap_or(0);
                let _ = tm.log_insert(tid, &table, row_bytes.clone());
                Some(tid)
            } else { None }
        } else {
            if let Some(ref mut tm) = self.txn_mgr {
                let _ = tm.log_insert(txn_id, &table, row_bytes.clone());
            }
            None
        };

        let row_id = match heap.insert(&row, &mut self.bp) {
            Ok(rid) => rid,
            Err(e) => return ResultSet::Error(e.to_string()),
        };

        if let Some(tid) = auto_txn {
            if let Some(ref mut tm) = self.txn_mgr { let _ = tm.commit(tid); }
            self.lock_manager.release_all(tid);
        }

        if let Some(meta) = self.catalog.get_mut(&table) {
            if let Some(btree) = &mut meta.index {
                if let Some(Value::Int(key)) = values.first() { btree.insert(*key, row_id); }
            }
        }

        ResultSet::Ok("1 row inserted".into())
    }

    /// Insert without WAL logging (used by recovery).
    pub fn exec_insert_raw(&mut self, table: String, row: Row) -> ResultSet {
        let heap_root = match self.catalog.get(&table) {
            Some(m) => m.heap_root,
            None => return ResultSet::Error(format!("table '{}' not found", table)),
        };
        let heap = TableHeap::open(heap_root);
        let values = row.values.clone();
        let row_id = match heap.insert(&row, &mut self.bp) {
            Ok(rid) => rid,
            Err(e) => return ResultSet::Error(e.to_string()),
        };
        if let Some(meta) = self.catalog.get_mut(&table) {
            if let Some(btree) = &mut meta.index {
                if let Some(Value::Int(key)) = values.first() { btree.insert(*key, row_id); }
            }
        }
        ResultSet::Ok("1 row inserted (raw)".into())
    }

    fn exec_select(
        &mut self,
        proj_cols: Vec<String>,
        table: String,
        joins: Vec<JoinClause>,
        condition: Option<Condition>,
    ) -> ResultSet {
        let txn_id = self.current_txn_id();
        if let Err(e) = self.lock_manager.acquire(txn_id, &table, LockMode::Shared) {
            return ResultSet::Error(format!("lock error: {}", e));
        }

        if joins.is_empty() {
            self.exec_select_simple(proj_cols, table, condition)
        } else {
            self.exec_select_join(proj_cols, table, joins, condition)
        }
    }

    fn exec_select_simple(&mut self, proj_cols: Vec<String>, table: String, condition: Option<Condition>) -> ResultSet {
        let (schema, heap_root) = match self.catalog.get(&table) {
            Some(m) => (m.schema.clone(), m.heap_root),
            None => return ResultSet::Error(format!("table '{}' not found", table)),
        };
        let heap = TableHeap::open(heap_root);
        let all_rows = match heap.scan(&schema, &mut self.bp) {
            Ok(r) => r,
            Err(e) => return ResultSet::Error(e.to_string()),
        };
        let filtered: Vec<Row> = all_rows.into_iter()
            .filter(|row| condition.as_ref().map(|c| eval_condition(c, row, &schema)).unwrap_or(true))
            .collect();
        project(proj_cols, schema, filtered)
    }

    fn exec_select_join(
        &mut self,
        proj_cols: Vec<String>,
        left_table: String,
        joins: Vec<JoinClause>,
        condition: Option<Condition>,
    ) -> ResultSet {
        let (left_schema, left_heap_root) = match self.catalog.get(&left_table) {
            Some(m) => (m.schema.clone(), m.heap_root),
            None => return ResultSet::Error(format!("table '{}' not found", left_table)),
        };
        let left_rows = match TableHeap::open(left_heap_root).scan(&left_schema, &mut self.bp) {
            Ok(r) => r, Err(e) => return ResultSet::Error(e.to_string()),
        };

        let mut combined_rows = left_rows;
        let mut combined_schema = left_schema;

        for join in &joins {
            let (right_schema, right_heap_root) = match self.catalog.get(&join.table) {
                Some(m) => (m.schema.clone(), m.heap_root),
                None => return ResultSet::Error(format!("table '{}' not found", join.table)),
            };
            let right_rows = match TableHeap::open(right_heap_root).scan(&right_schema, &mut self.bp) {
                Ok(r) => r, Err(e) => return ResultSet::Error(e.to_string()),
            };

            let mut new_schema_cols = combined_schema.columns.clone();
            new_schema_cols.extend(right_schema.columns.clone());
            let new_schema = Schema::new(new_schema_cols);

            let mut joined: Vec<Row> = Vec::new();
            for lrow in &combined_rows {
                for rrow in &right_rows {
                    let lv = resolve_col(&join.left_col, lrow, &combined_schema);
                    let rv = resolve_col(&join.right_col, rrow, &right_schema);
                    if let (Some(l), Some(r)) = (lv, rv) {
                        if l == r {
                            let mut vals = lrow.values.clone();
                            vals.extend(rrow.values.clone());
                            joined.push(Row::new(vals));
                        }
                    }
                }
            }
            combined_rows = joined;
            combined_schema = new_schema;
        }

        let filtered: Vec<Row> = combined_rows.into_iter()
            .filter(|row| condition.as_ref().map(|c| eval_condition(c, row, &combined_schema)).unwrap_or(true))
            .collect();

        project(proj_cols, combined_schema, filtered)
    }

    fn exec_update(&mut self, table: String, assignments: Vec<(String, Value)>, condition: Option<Condition>) -> ResultSet {
        let txn_id = self.current_txn_id();
        if let Err(e) = self.lock_manager.acquire(txn_id, &table, LockMode::Exclusive) {
            return ResultSet::Error(format!("lock error: {}", e));
        }

        let (schema, heap_root) = match self.catalog.get(&table) {
            Some(m) => (m.schema.clone(), m.heap_root),
            None => return ResultSet::Error(format!("table '{}' not found", table)),
        };
        let heap = TableHeap::open(heap_root);
        let rows_with_ids = match heap.scan_with_ids(&schema, &mut self.bp) {
            Ok(r) => r, Err(e) => return ResultSet::Error(e.to_string()),
        };
        let mut assign_map: Vec<(usize, Value)> = Vec::new();
        for (col_name, new_val) in &assignments {
            match schema.column_index(col_name) {
                Some(idx) => assign_map.push((idx, new_val.clone())),
                None => return ResultSet::Error(format!("column '{}' not found", col_name)),
            }
        }
        let mut count = 0usize;
        for (row_id, row) in rows_with_ids {
            if !condition.as_ref().map(|c| eval_condition(c, &row, &schema)).unwrap_or(true) { continue; }
            let mut new_values = row.values.clone();
            for (idx, val) in &assign_map { new_values[*idx] = val.clone(); }
            let new_row = Row::new(new_values);

            // WAL: log update
            let auto_txn = if self.active_txn.is_none() {
                if let Some(ref mut tm) = self.txn_mgr {
                    let tid = tm.begin().unwrap_or(0);
                    let _ = tm.log_update(tid, &table, row_id, row.serialize(), new_row.serialize());
                    Some(tid)
                } else { None }
            } else {
                if let Some(ref mut tm) = self.txn_mgr {
                    let _ = tm.log_update(txn_id, &table, row_id, row.serialize(), new_row.serialize());
                }
                None
            };

            let heap2 = TableHeap::open(heap_root);
            let new_row_id = match heap2.update(row_id, &new_row, &mut self.bp) {
                Ok(rid) => rid, Err(e) => return ResultSet::Error(e.to_string()),
            };
            if let Some(tid) = auto_txn {
                if let Some(ref mut tm) = self.txn_mgr { let _ = tm.commit(tid); }
                self.lock_manager.release_all(tid);
            }
            if let Some(meta) = self.catalog.get_mut(&table) {
                if meta.index.is_some() {
                    if let (Some(Value::Int(_ok)), Some(Value::Int(nk))) = (row.values.first(), new_row.values.first()) {
                        meta.index.as_mut().unwrap().insert(*nk, new_row_id);
                    }
                }
            }
            count += 1;
        }
        ResultSet::Ok(format!("{} row{} updated", count, if count == 1 { "" } else { "s" }))
    }

    fn exec_delete(&mut self, table: String, condition: Option<Condition>) -> ResultSet {
        let txn_id = self.current_txn_id();
        if let Err(e) = self.lock_manager.acquire(txn_id, &table, LockMode::Exclusive) {
            return ResultSet::Error(format!("lock error: {}", e));
        }

        let (schema, heap_root) = match self.catalog.get(&table) {
            Some(m) => (m.schema.clone(), m.heap_root),
            None => return ResultSet::Error(format!("table '{}' not found", table)),
        };
        let heap = TableHeap::open(heap_root);
        let rows_with_ids = match heap.scan_with_ids(&schema, &mut self.bp) {
            Ok(r) => r, Err(e) => return ResultSet::Error(e.to_string()),
        };
        let to_delete: Vec<_> = rows_with_ids.into_iter()
            .filter(|(_, row)| condition.as_ref().map(|c| eval_condition(c, row, &schema)).unwrap_or(true))
            .collect();
        let count = to_delete.len();
        for (row_id, row) in to_delete {
            let auto_txn = if self.active_txn.is_none() {
                if let Some(ref mut tm) = self.txn_mgr {
                    let tid = tm.begin().unwrap_or(0);
                    let _ = tm.log_delete(tid, &table, row_id, row.serialize());
                    Some(tid)
                } else { None }
            } else {
                if let Some(ref mut tm) = self.txn_mgr {
                    let _ = tm.log_delete(txn_id, &table, row_id, row.serialize());
                }
                None
            };
            let heap2 = TableHeap::open(heap_root);
            if let Err(e) = heap2.delete(row_id, &mut self.bp) { return ResultSet::Error(e.to_string()); }
            if let Some(tid) = auto_txn {
                if let Some(ref mut tm) = self.txn_mgr { let _ = tm.commit(tid); }
                self.lock_manager.release_all(tid);
            }
        }
        ResultSet::Ok(format!("{} row{} deleted", count, if count == 1 { "" } else { "s" }))
    }

    fn exec_drop_table(&mut self, table: String) -> ResultSet {
        match self.catalog.drop_table(&table) {
            Ok(_) => ResultSet::Ok(format!("table '{}' dropped", table)),
            Err(e) => ResultSet::Error(e),
        }
    }

    fn exec_truncate(&mut self, table: String) -> ResultSet {
        let new_heap = match TableHeap::create(&mut self.bp) {
            Ok(h) => h, Err(e) => return ResultSet::Error(e.to_string()),
        };
        match self.catalog.truncate_table(&table, new_heap.first_page_id) {
            Ok(_) => ResultSet::Ok(format!("table '{}' truncated", table)),
            Err(e) => ResultSet::Error(e),
        }
    }

    fn exec_alter_table(&mut self, table: String, action: AlterAction) -> ResultSet {
        match action {
            AlterAction::AddColumn(col_def) => {
                let meta = match self.catalog.get_mut(&table) {
                    Some(m) => m,
                    None => return ResultSet::Error(format!("table '{}' not found", table)),
                };
                let mut new_col = Column::new(col_def.name.clone(), col_def.data_type.clone());
                if !col_def.nullable { new_col = new_col.not_null(); }
                meta.schema.columns.push(new_col);
                ResultSet::Ok(format!("column '{}' added to '{}'", col_def.name, table))
            }
        }
    }

    fn exec_create_index(&mut self, table: String, column: String) -> ResultSet {
        let (schema, heap_root) = match self.catalog.get(&table) {
            Some(m) => (m.schema.clone(), m.heap_root),
            None => return ResultSet::Error(format!("table '{}' not found", table)),
        };
        let col_idx = match schema.column_index(&column) {
            Some(i) => i,
            None => return ResultSet::Error(format!("column '{}' not found in '{}'", column, table)),
        };
        let heap = TableHeap::open(heap_root);
        let rows_with_ids = match heap.scan_with_ids(&schema, &mut self.bp) {
            Ok(r) => r, Err(e) => return ResultSet::Error(e.to_string()),
        };
        let mut btree = BTree::new();
        for (row_id, row) in &rows_with_ids {
            if let Value::Int(key) = &row.values[col_idx] { btree.insert(*key, *row_id); }
        }
        let count = btree.len();
        if let Some(meta) = self.catalog.get_mut(&table) { meta.index = Some(btree); }
        ResultSet::Ok(format!("index created on '{}.{}' ({} entries)", table, column, count))
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.bp.flush_all()
    }
}

fn resolve_col<'a>(col_ref: &str, row: &'a Row, schema: &Schema) -> Option<&'a Value> {
    if let Some(idx) = schema.column_index(col_ref) {
        return row.values.get(idx);
    }
    let bare = col_ref.split('.').last().unwrap_or(col_ref);
    let idx = schema.column_index(bare)?;
    row.values.get(idx)
}

pub fn eval_condition(cond: &Condition, row: &Row, schema: &Schema) -> bool {
    match cond {
        Condition::Comparison { column, op, value } => {
            let idx = match schema.column_index(column) { Some(i) => i, None => return false };
            compare(&row.values[idx], op, value)
        }
        Condition::And(l, r) => eval_condition(l, row, schema) && eval_condition(r, row, schema),
        Condition::Or(l, r) => eval_condition(l, row, schema) || eval_condition(r, row, schema),
        Condition::Not(inner) => !eval_condition(inner, row, schema),
    }
}

fn compare(cell: &Value, op: &CompOp, rhs: &Value) -> bool {
    use std::cmp::Ordering;
    let ord = match (cell, rhs) {
        (Value::Int(a), Value::Int(b)) => a.partial_cmp(b),
        (Value::Float(a), Value::Float(b)) => a.partial_cmp(b),
        (Value::Text(a), Value::Text(b)) => a.partial_cmp(b),
        (Value::Bool(a), Value::Bool(b)) => a.partial_cmp(b),
        _ => return false,
    };
    match ord {
        Some(Ordering::Less) => matches!(op, CompOp::Lt | CompOp::Le | CompOp::Ne),
        Some(Ordering::Equal) => matches!(op, CompOp::Eq | CompOp::Le | CompOp::Ge),
        Some(Ordering::Greater) => matches!(op, CompOp::Gt | CompOp::Ge | CompOp::Ne),
        None => false,
    }
}

fn project(proj_cols: Vec<String>, schema: Schema, filtered: Vec<Row>) -> ResultSet {
    if proj_cols.is_empty() {
        let names: Vec<String> = schema.columns.iter().map(|c| c.name.clone()).collect();
        return ResultSet::Rows { columns: names, rows: filtered };
    }
    let indices: Result<Vec<usize>, String> = proj_cols.iter()
        .map(|name| schema.column_index(name).ok_or_else(|| format!("column '{}' not found", name)))
        .collect();
    let indices = match indices { Ok(i) => i, Err(e) => return ResultSet::Error(e) };
    let projected: Vec<Row> = filtered.into_iter()
        .map(|row| Row::new(indices.iter().map(|&i| row.values[i].clone()).collect()))
        .collect();
    ResultSet::Rows { columns: proj_cols, rows: projected }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::Parser;
    use std::fs;

    #[test]
    fn test_rollback_releases_locks() {
        let path = "/tmp/rustdb_ch16_rollback.db";
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file("/tmp/rustdb_ch16_rollback.wal");
        let mut exec = Executor::new(path).unwrap();
        let run = |exec: &mut Executor, sql: &str| {
            let stmt = crate::sql::Parser::new(sql).unwrap().parse().unwrap();
            exec.execute(stmt)
        };
        run(&mut exec, "CREATE TABLE t (id INT)");
        run(&mut exec, "BEGIN");
        run(&mut exec, "INSERT INTO t VALUES (1)");
        run(&mut exec, "ROLLBACK");
        // After rollback, lock is released; a new BEGIN should succeed
        match run(&mut exec, "BEGIN") {
            ResultSet::Ok(_) => {}
            other => panic!("expected Ok after rollback, got {:?}", other),
        }
        run(&mut exec, "ROLLBACK");
        std::fs::remove_file(path).unwrap();
        let _ = std::fs::remove_file("/tmp/rustdb_ch16_rollback.wal");
    }

    #[test]
    fn create_insert_select() {
        let path = "/tmp/ch16_exec_test.db";
        let _ = fs::remove_file(path);
        let _ = fs::remove_file("/tmp/ch16_exec_test.wal");
        let mut exec = Executor::new(path).unwrap();

        exec.execute(Parser::new("CREATE TABLE users (id INT, name TEXT)").unwrap().parse().unwrap());
        exec.execute(Parser::new("INSERT INTO users VALUES (1, 'Alice')").unwrap().parse().unwrap());
        exec.execute(Parser::new("INSERT INTO users VALUES (2, 'Bob')").unwrap().parse().unwrap());

        match exec.execute(Parser::new("SELECT * FROM users").unwrap().parse().unwrap()) {
            ResultSet::Rows { rows, .. } => assert_eq!(rows.len(), 2),
            _ => panic!("expected rows"),
        }

        fs::remove_file(path).unwrap();
        let _ = fs::remove_file("/tmp/ch16_exec_test.wal");
    }

    #[test]
    fn inner_join() {
        let path = "/tmp/ch16_join_test.db";
        let _ = fs::remove_file(path);
        let _ = fs::remove_file("/tmp/ch16_join_test.wal");
        let mut exec = Executor::new(path).unwrap();

        exec.execute(Parser::new("CREATE TABLE users (id INT, name TEXT)").unwrap().parse().unwrap());
        exec.execute(Parser::new("CREATE TABLE orders (uid INT, item TEXT)").unwrap().parse().unwrap());
        exec.execute(Parser::new("INSERT INTO users VALUES (1, 'Alice')").unwrap().parse().unwrap());
        exec.execute(Parser::new("INSERT INTO users VALUES (2, 'Bob')").unwrap().parse().unwrap());
        exec.execute(Parser::new("INSERT INTO orders VALUES (1, 'book')").unwrap().parse().unwrap());
        exec.execute(Parser::new("INSERT INTO orders VALUES (1, 'pen')").unwrap().parse().unwrap());

        let rs = exec.execute(
            Parser::new("SELECT * FROM users JOIN orders ON id = uid").unwrap().parse().unwrap()
        );
        match rs {
            ResultSet::Rows { rows, .. } => assert_eq!(rows.len(), 2),
            _ => panic!("expected rows"),
        }

        fs::remove_file(path).unwrap();
        let _ = fs::remove_file("/tmp/ch16_join_test.wal");
    }

    #[test]
    fn explicit_transaction_commit() {
        let path = "/tmp/ch16_txn_test.db";
        let _ = fs::remove_file(path);
        let _ = fs::remove_file("/tmp/ch16_txn_test.wal");
        let mut exec = Executor::new(path).unwrap();

        exec.execute(Parser::new("CREATE TABLE accounts (id INT, balance INT)").unwrap().parse().unwrap());
        // BEGIN; INSERT; COMMIT;
        match exec.execute(Parser::new("BEGIN").unwrap().parse().unwrap()) {
            ResultSet::Ok(_) => {}
            _ => panic!("expected Ok from BEGIN"),
        }
        exec.execute(Parser::new("INSERT INTO accounts VALUES (1, 1000)").unwrap().parse().unwrap());
        match exec.execute(Parser::new("COMMIT").unwrap().parse().unwrap()) {
            ResultSet::Ok(_) => {}
            _ => panic!("expected Ok from COMMIT"),
        }
        match exec.execute(Parser::new("SELECT * FROM accounts").unwrap().parse().unwrap()) {
            ResultSet::Rows { rows, .. } => assert_eq!(rows.len(), 1),
            _ => panic!("expected rows"),
        }

        fs::remove_file(path).unwrap();
        let _ = fs::remove_file("/tmp/ch16_txn_test.wal");
    }
}
