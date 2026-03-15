/// Query executor — the bridge between parsed SQL and stored data.
///
/// Architecture (Volcano / iterator model):
///   Parser → AST → Executor
///
/// The executor owns the `Catalog`, `BufferPool`, `TransactionManager`,
/// and `LockManager`. Each `execute()` call interprets one statement and
/// returns a `ResultSet`.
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

/// The output of executing a statement.
pub enum ResultSet {
    /// Rows produced by SELECT.
    Rows {
        columns: Vec<String>,
        rows: Vec<Row>,
    },
    /// A non-query statement succeeded.
    Ok(String),
    /// An error message.
    Error(String),
}

impl ResultSet {
    pub fn display(&self) {
        match self {
            ResultSet::Rows { columns, rows } => {
                // Print header.
                println!("{}", columns.join(" | "));
                println!("{}", "-".repeat(columns.join(" | ").len()));
                for row in rows {
                    let parts: Vec<String> =
                        row.values.iter().map(|v| v.to_string()).collect();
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
            Statement::Select { columns, table, joins, condition } => {
                self.exec_select(columns, table, joins, condition)
            }
            Statement::CreateIndex { table, column } => self.exec_create_index(table, column),
            Statement::Update { table, assignments, condition } => {
                self.exec_update(table, assignments, condition)
            }
            Statement::Delete { table, condition } => self.exec_delete(table, condition),
            Statement::DropTable { table } => self.exec_drop_table(table),
            Statement::TruncateTable { table } => self.exec_truncate(table),
            Statement::AlterTable { table, action } => self.exec_alter_table(table, action),
            Statement::Begin => self.exec_begin(),
            Statement::Commit => self.exec_commit(),
            Statement::Rollback => self.exec_rollback(),
        }
    }

    // ── CREATE TABLE ──────────────────────────────────────────────────────

    fn exec_create_table(
        &mut self,
        table: String,
        col_defs: Vec<crate::sql::ast::ColumnDef>,
    ) -> ResultSet {
        let schema_cols: Vec<Column> = col_defs
            .iter()
            .map(|c| {
                let mut col = Column::new(c.name.clone(), c.data_type.clone());
                if !c.nullable {
                    col = col.not_null();
                }
                col
            })
            .collect();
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

    // ── INSERT ────────────────────────────────────────────────────────────

    fn exec_insert(&mut self, table: String, values: Vec<Value>) -> ResultSet {
        // Acquire exclusive lock.
        let txn_id = self.active_txn;
        let lock_txn = txn_id.unwrap_or(0);
        if let Err(e) = self.lock_manager.acquire(&table, lock_txn, LockMode::Exclusive) {
            return ResultSet::Error(e);
        }

        let (schema, heap_root) = match self.catalog.get(&table) {
            Some(m) => (m.schema.clone(), m.heap_root),
            None => return ResultSet::Error(format!("table '{}' not found", table)),
        };

        if let Err(e) = schema.validate(&values) {
            return ResultSet::Error(e);
        }

        let row = Row::new(values.clone());
        let row_bytes = row.serialize();
        let heap = TableHeap::open(heap_root);

        // WAL: Begin + Insert + Commit (auto-commit if no active txn).
        let wal_txn = if let Some(ref mut tm) = self.txn_mgr {
            let tid = match tm.begin() {
                Ok(id) => id,
                Err(_) => 0,
            };
            let _ = tm.log_insert(tid, &table, row_bytes.clone());
            Some(tid)
        } else {
            None
        };

        let row_id = match heap.insert(&row, &mut self.bp) {
            Ok(rid) => rid,
            Err(e) => return ResultSet::Error(e.to_string()),
        };

        if let Some(tid) = wal_txn {
            if let Some(ref mut tm) = self.txn_mgr {
                let _ = tm.commit(tid);
            }
        }

        // Update B-Tree index if one exists and the first column is an Int.
        if let Some(meta) = self.catalog.get_mut(&table) {
            if let Some(btree) = &mut meta.index {
                if let Some(Value::Int(key)) = values.first() {
                    btree.insert(*key, row_id);
                }
            }
        }

        // Release lock if auto-commit (no active transaction).
        if txn_id.is_none() {
            self.lock_manager.release_all(lock_txn);
        }

        ResultSet::Ok("1 row inserted".into())
    }

    /// Insert a row without WAL logging (used by recovery to avoid re-logging).
    pub fn exec_insert_raw(&mut self, table: String, row: Row) -> ResultSet {
        let (schema, heap_root) = match self.catalog.get(&table) {
            Some(m) => (m.schema.clone(), m.heap_root),
            None => return ResultSet::Error(format!("table '{}' not found", table)),
        };

        let values = row.values.clone();
        if schema.validate(&values).is_err() {
            // Best-effort: skip rows that don't conform (schema evolved).
        }

        let heap = TableHeap::open(heap_root);
        let row_id = match heap.insert(&row, &mut self.bp) {
            Ok(rid) => rid,
            Err(e) => return ResultSet::Error(e.to_string()),
        };

        if let Some(meta) = self.catalog.get_mut(&table) {
            if let Some(btree) = &mut meta.index {
                if let Some(Value::Int(key)) = values.first() {
                    btree.insert(*key, row_id);
                }
            }
        }

        ResultSet::Ok("1 row inserted (raw)".into())
    }

    // ── SELECT ────────────────────────────────────────────────────────────

    fn exec_select(
        &mut self,
        proj_cols: Vec<String>,
        table: String,
        joins: Vec<JoinClause>,
        condition: Option<Condition>,
    ) -> ResultSet {
        // Acquire shared lock.
        let txn_id = self.active_txn;
        let lock_txn = txn_id.unwrap_or(0);
        if let Err(e) = self.lock_manager.acquire(&table, lock_txn, LockMode::Shared) {
            return ResultSet::Error(e);
        }

        let result = if joins.is_empty() {
            self.exec_select_simple(proj_cols, table.clone(), condition)
        } else {
            self.exec_select_join(proj_cols, table.clone(), joins, condition)
        };

        // Release lock if auto-commit.
        if txn_id.is_none() {
            self.lock_manager.release_all(lock_txn);
        }

        result
    }

    fn exec_select_simple(
        &mut self,
        proj_cols: Vec<String>,
        table: String,
        condition: Option<Condition>,
    ) -> ResultSet {
        let (schema, heap_root) = match self.catalog.get(&table) {
            Some(m) => (m.schema.clone(), m.heap_root),
            None => return ResultSet::Error(format!("table '{}' not found", table)),
        };

        let heap = TableHeap::open(heap_root);
        let all_rows = match heap.scan(&schema, &mut self.bp) {
            Ok(r) => r,
            Err(e) => return ResultSet::Error(e.to_string()),
        };

        // Filter.
        let filtered: Vec<Row> = all_rows
            .into_iter()
            .filter(|row| {
                condition
                    .as_ref()
                    .map(|c| eval_condition(c, row, &schema))
                    .unwrap_or(true)
            })
            .collect();

        // Project.
        project(proj_cols, schema, filtered)
    }

    fn exec_select_join(
        &mut self,
        proj_cols: Vec<String>,
        left_table: String,
        joins: Vec<JoinClause>,
        condition: Option<Condition>,
    ) -> ResultSet {
        // Scan left table.
        let (left_schema, left_heap_root) = match self.catalog.get(&left_table) {
            Some(m) => (m.schema.clone(), m.heap_root),
            None => return ResultSet::Error(format!("table '{}' not found", left_table)),
        };

        let left_rows = match TableHeap::open(left_heap_root).scan(&left_schema, &mut self.bp) {
            Ok(r) => r,
            Err(e) => return ResultSet::Error(e.to_string()),
        };

        // For each join clause, scan the right table and perform nested loop join.
        let mut combined_rows = left_rows;
        let mut combined_schema = left_schema;

        for join in &joins {
            let (right_schema, right_heap_root) = match self.catalog.get(&join.table) {
                Some(m) => (m.schema.clone(), m.heap_root),
                None => return ResultSet::Error(format!("table '{}' not found", join.table)),
            };

            let right_rows =
                match TableHeap::open(right_heap_root).scan(&right_schema, &mut self.bp) {
                    Ok(r) => r,
                    Err(e) => return ResultSet::Error(e.to_string()),
                };

            // Build combined schema (left ++ right).
            let mut new_schema_cols = combined_schema.columns.clone();
            new_schema_cols.extend(right_schema.columns.clone());
            let new_schema = Schema::new(new_schema_cols);

            // Nested loop join.
            let mut joined: Vec<Row> = Vec::new();
            for lrow in &combined_rows {
                for rrow in &right_rows {
                    // Find left column value.
                    let left_val = resolve_col(&join.left_col, lrow, &combined_schema);
                    let right_val = resolve_col(&join.right_col, rrow, &right_schema);
                    if let (Some(lv), Some(rv)) = (left_val, right_val) {
                        if values_eq(lv, rv) {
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

        // Apply WHERE on combined schema.
        let filtered: Vec<Row> = combined_rows
            .into_iter()
            .filter(|row| {
                condition
                    .as_ref()
                    .map(|c| eval_condition_joined(c, row, &combined_schema, &left_table, &joins))
                    .unwrap_or(true)
            })
            .collect();

        // Project with dotted column name support.
        project_joined(proj_cols, combined_schema, filtered)
    }

    // ── UPDATE ────────────────────────────────────────────────────────────

    fn exec_update(
        &mut self,
        table: String,
        assignments: Vec<(String, Value)>,
        condition: Option<Condition>,
    ) -> ResultSet {
        // Acquire exclusive lock.
        let txn_id = self.active_txn;
        let lock_txn = txn_id.unwrap_or(0);
        if let Err(e) = self.lock_manager.acquire(&table, lock_txn, LockMode::Exclusive) {
            return ResultSet::Error(e);
        }

        let (schema, heap_root) = match self.catalog.get(&table) {
            Some(m) => (m.schema.clone(), m.heap_root),
            None => return ResultSet::Error(format!("table '{}' not found", table)),
        };

        let heap = TableHeap::open(heap_root);
        let rows_with_ids = match heap.scan_with_ids(&schema, &mut self.bp) {
            Ok(r) => r,
            Err(e) => return ResultSet::Error(e.to_string()),
        };

        // Build update assignment index map.
        let mut assign_map: Vec<(usize, Value)> = Vec::new();
        for (col_name, new_val) in &assignments {
            match schema.column_index(col_name) {
                Some(idx) => assign_map.push((idx, new_val.clone())),
                None => {
                    return ResultSet::Error(format!("column '{}' not found", col_name))
                }
            }
        }

        let mut count = 0usize;
        for (row_id, row) in rows_with_ids {
            if !condition
                .as_ref()
                .map(|c| eval_condition(c, &row, &schema))
                .unwrap_or(true)
            {
                continue;
            }

            // Build the updated row.
            let mut new_values = row.values.clone();
            for (idx, val) in &assign_map {
                new_values[*idx] = val.clone();
            }
            let new_row = Row::new(new_values);

            // WAL: log before/after.
            let wal_txn = if let Some(ref mut tm) = self.txn_mgr {
                let tid = match tm.begin() { Ok(id) => id, Err(_) => 0 };
                let _ = tm.log_update(tid, &table, row_id, row.serialize(), new_row.serialize());
                Some(tid)
            } else {
                None
            };

            let heap2 = TableHeap::open(heap_root);
            let new_row_id = match heap2.update(row_id, &new_row, &mut self.bp) {
                Ok(rid) => rid,
                Err(e) => return ResultSet::Error(e.to_string()),
            };

            if let Some(tid) = wal_txn {
                if let Some(ref mut tm) = self.txn_mgr {
                    let _ = tm.commit(tid);
                }
            }

            // Update B-Tree index: remove old key, insert new key.
            if let Some(meta) = self.catalog.get_mut(&table) {
                if meta.index.is_some() {
                    if let (Some(Value::Int(old_key)), Some(Value::Int(new_key))) =
                        (row.values.first(), new_row.values.first())
                    {
                        // Remove old entry by rebuilding (simple approach for tutorial).
                        let btree = meta.index.as_mut().unwrap();
                        // BTree doesn't support delete; rebuild is complex.
                        // For tutorial purposes, just insert the new key.
                        btree.insert(*new_key, new_row_id);
                        let _ = old_key; // suppress warning
                    }
                }
            }

            count += 1;
        }

        // Release lock if auto-commit.
        if txn_id.is_none() {
            self.lock_manager.release_all(lock_txn);
        }

        ResultSet::Ok(format!("{} row{} updated", count, if count == 1 { "" } else { "s" }))
    }

    // ── DELETE ────────────────────────────────────────────────────────────

    fn exec_delete(&mut self, table: String, condition: Option<Condition>) -> ResultSet {
        // Acquire exclusive lock.
        let txn_id = self.active_txn;
        let lock_txn = txn_id.unwrap_or(0);
        if let Err(e) = self.lock_manager.acquire(&table, lock_txn, LockMode::Exclusive) {
            return ResultSet::Error(e);
        }

        let (schema, heap_root) = match self.catalog.get(&table) {
            Some(m) => (m.schema.clone(), m.heap_root),
            None => return ResultSet::Error(format!("table '{}' not found", table)),
        };

        let heap = TableHeap::open(heap_root);
        let rows_with_ids = match heap.scan_with_ids(&schema, &mut self.bp) {
            Ok(r) => r,
            Err(e) => return ResultSet::Error(e.to_string()),
        };

        let to_delete: Vec<_> = rows_with_ids
            .into_iter()
            .filter(|(_, row)| {
                condition
                    .as_ref()
                    .map(|c| eval_condition(c, row, &schema))
                    .unwrap_or(true)
            })
            .collect();

        let count = to_delete.len();
        for (row_id, row) in to_delete {
            // WAL: log before-image.
            let wal_txn = if let Some(ref mut tm) = self.txn_mgr {
                let tid = match tm.begin() { Ok(id) => id, Err(_) => 0 };
                let _ = tm.log_delete(tid, &table, row_id, row.serialize());
                Some(tid)
            } else {
                None
            };

            let heap2 = TableHeap::open(heap_root);
            if let Err(e) = heap2.delete(row_id, &mut self.bp) {
                return ResultSet::Error(e.to_string());
            }

            if let Some(tid) = wal_txn {
                if let Some(ref mut tm) = self.txn_mgr {
                    let _ = tm.commit(tid);
                }
            }
        }

        // Release lock if auto-commit.
        if txn_id.is_none() {
            self.lock_manager.release_all(lock_txn);
        }

        ResultSet::Ok(format!("{} row{} deleted", count, if count == 1 { "" } else { "s" }))
    }

    // ── DROP TABLE ────────────────────────────────────────────────────────

    fn exec_drop_table(&mut self, table: String) -> ResultSet {
        // Pages are abandoned (no free-list yet — a future enhancement).
        match self.catalog.drop_table(&table) {
            Ok(_) => ResultSet::Ok(format!("table '{}' dropped", table)),
            Err(e) => ResultSet::Error(e),
        }
    }

    // ── TRUNCATE TABLE ────────────────────────────────────────────────────

    fn exec_truncate(&mut self, table: String) -> ResultSet {
        let new_heap = match TableHeap::create(&mut self.bp) {
            Ok(h) => h,
            Err(e) => return ResultSet::Error(e.to_string()),
        };
        // Old pages are abandoned (no free-list yet).
        match self.catalog.truncate_table(&table, new_heap.first_page_id) {
            Ok(_) => ResultSet::Ok(format!("table '{}' truncated", table)),
            Err(e) => ResultSet::Error(e),
        }
    }

    // ── ALTER TABLE ───────────────────────────────────────────────────────

    fn exec_alter_table(&mut self, table: String, action: AlterAction) -> ResultSet {
        match action {
            AlterAction::AddColumn(col_def) => {
                let meta = match self.catalog.get_mut(&table) {
                    Some(m) => m,
                    None => return ResultSet::Error(format!("table '{}' not found", table)),
                };
                let mut new_col = Column::new(col_def.name.clone(), col_def.data_type.clone());
                if !col_def.nullable {
                    new_col = new_col.not_null();
                }
                meta.schema.columns.push(new_col);
                ResultSet::Ok(format!(
                    "column '{}' added to '{}'",
                    col_def.name, table
                ))
            }
        }
    }

    // ── BEGIN / COMMIT / ROLLBACK ─────────────────────────────────────────

    fn exec_begin(&mut self) -> ResultSet {
        if self.active_txn.is_some() {
            return ResultSet::Error("transaction already active".into());
        }
        let tid = if let Some(ref mut tm) = self.txn_mgr {
            match tm.begin() {
                Ok(id) => id,
                Err(e) => return ResultSet::Error(e.to_string()),
            }
        } else {
            1
        };
        self.active_txn = Some(tid);
        ResultSet::Ok(format!("BEGIN (txn {})", tid))
    }

    fn exec_commit(&mut self) -> ResultSet {
        match self.active_txn.take() {
            None => ResultSet::Error("no active transaction".into()),
            Some(tid) => {
                if let Some(ref mut tm) = self.txn_mgr {
                    let _ = tm.commit(tid);
                }
                self.lock_manager.release_all(tid);
                ResultSet::Ok("COMMIT".into())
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
                // Full undo is not implemented — heap changes remain.
                ResultSet::Ok("ROLLBACK (heap changes NOT undone — undo is a future exercise)".into())
            }
        }
    }

    // ── CREATE INDEX ──────────────────────────────────────────────────────

    fn exec_create_index(&mut self, table: String, column: String) -> ResultSet {
        let (schema, heap_root) = match self.catalog.get(&table) {
            Some(m) => (m.schema.clone(), m.heap_root),
            None => return ResultSet::Error(format!("table '{}' not found", table)),
        };

        let col_idx = match schema.column_index(&column) {
            Some(i) => i,
            None => {
                return ResultSet::Error(format!("column '{}' not found in '{}'", column, table))
            }
        };

        let heap = TableHeap::open(heap_root);
        let rows_with_ids = match heap.scan_with_ids(&schema, &mut self.bp) {
            Ok(r) => r,
            Err(e) => return ResultSet::Error(e.to_string()),
        };

        let mut btree = BTree::new();
        for (row_id, row) in &rows_with_ids {
            if let Value::Int(key) = &row.values[col_idx] {
                btree.insert(*key, *row_id);
            }
        }

        let count = btree.len();
        if let Some(meta) = self.catalog.get_mut(&table) {
            meta.index = Some(btree);
        }

        ResultSet::Ok(format!(
            "index created on '{}.{}' ({} entries)",
            table, column, count
        ))
    }

    /// Flush all dirty pages to disk.
    pub fn flush(&mut self) -> io::Result<()> {
        self.bp.flush_all()
    }
}

// ── condition evaluation ──────────────────────────────────────────────────────

pub fn eval_condition(cond: &Condition, row: &Row, schema: &Schema) -> bool {
    match cond {
        Condition::Comparison { column, op, value } => {
            let idx = match schema.column_index(column) {
                Some(i) => i,
                None => return false,
            };
            let cell = &row.values[idx];
            compare(cell, op, value)
        }
        Condition::And(l, r) => eval_condition(l, row, schema) && eval_condition(r, row, schema),
        Condition::Or(l, r) => eval_condition(l, row, schema) || eval_condition(r, row, schema),
        Condition::Not(inner) => !eval_condition(inner, row, schema),
    }
}

/// Evaluate a condition on a joined row, resolving `table.col` references.
fn eval_condition_joined(
    cond: &Condition,
    row: &Row,
    combined_schema: &Schema,
    _left_table: &str,
    _joins: &[JoinClause],
) -> bool {
    // For joined rows, column references may be "table.col" or just "col".
    // We resolve them by stripping the table prefix and searching in the combined schema.
    match cond {
        Condition::Comparison { column, op, value } => {
            // Try exact match first, then strip table prefix.
            let idx = combined_schema.column_index(column).or_else(|| {
                // Try stripping "table." prefix.
                let bare = column.split('.').last().unwrap_or(column);
                combined_schema.column_index(bare)
            });
            match idx {
                Some(i) => compare(&row.values[i], op, value),
                None => false,
            }
        }
        Condition::And(l, r) => {
            eval_condition_joined(l, row, combined_schema, _left_table, _joins)
                && eval_condition_joined(r, row, combined_schema, _left_table, _joins)
        }
        Condition::Or(l, r) => {
            eval_condition_joined(l, row, combined_schema, _left_table, _joins)
                || eval_condition_joined(r, row, combined_schema, _left_table, _joins)
        }
        Condition::Not(inner) => {
            !eval_condition_joined(inner, row, combined_schema, _left_table, _joins)
        }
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

/// Resolve a possibly-dotted column reference ("table.col" or "col") against a row.
fn resolve_col<'a>(col_ref: &str, row: &'a Row, schema: &Schema) -> Option<&'a Value> {
    // Try exact match first.
    if let Some(idx) = schema.column_index(col_ref) {
        return row.values.get(idx);
    }
    // Try stripping table prefix.
    let bare = col_ref.split('.').last().unwrap_or(col_ref);
    let idx = schema.column_index(bare)?;
    row.values.get(idx)
}

fn values_eq(a: &Value, b: &Value) -> bool {
    a == b
}

/// Project columns from filtered rows.
fn project(proj_cols: Vec<String>, schema: Schema, filtered: Vec<Row>) -> ResultSet {
    if proj_cols.is_empty() {
        // SELECT *
        let names: Vec<String> = schema.columns.iter().map(|c| c.name.clone()).collect();
        return ResultSet::Rows { columns: names, rows: filtered };
    }
    let indices: Result<Vec<usize>, String> = proj_cols
        .iter()
        .map(|name| {
            schema
                .column_index(name)
                .ok_or_else(|| format!("column '{}' not found", name))
        })
        .collect();
    let indices = match indices {
        Ok(i) => i,
        Err(e) => return ResultSet::Error(e),
    };
    let projected: Vec<Row> = filtered
        .into_iter()
        .map(|row| {
            let vals: Vec<Value> = indices.iter().map(|&i| row.values[i].clone()).collect();
            Row::new(vals)
        })
        .collect();
    ResultSet::Rows { columns: proj_cols, rows: projected }
}

/// Project from a combined (joined) schema, supporting "table.col" references.
fn project_joined(proj_cols: Vec<String>, combined_schema: Schema, filtered: Vec<Row>) -> ResultSet {
    if proj_cols.is_empty() {
        // SELECT * — use combined column names.
        let names: Vec<String> = combined_schema.columns.iter().map(|c| c.name.clone()).collect();
        return ResultSet::Rows { columns: names, rows: filtered };
    }

    // Resolve each projected column — try exact match, then bare name.
    let indices: Result<Vec<usize>, String> = proj_cols
        .iter()
        .map(|col_ref| {
            combined_schema.column_index(col_ref).or_else(|| {
                let bare = col_ref.split('.').last().unwrap_or(col_ref);
                combined_schema.column_index(bare)
            }).ok_or_else(|| format!("column '{}' not found", col_ref))
        })
        .collect();

    let indices = match indices {
        Ok(i) => i,
        Err(e) => return ResultSet::Error(e),
    };

    let projected: Vec<Row> = filtered
        .into_iter()
        .map(|row| {
            let vals: Vec<Value> = indices.iter().map(|&i| row.values[i].clone()).collect();
            Row::new(vals)
        })
        .collect();

    ResultSet::Rows { columns: proj_cols, rows: projected }
}
