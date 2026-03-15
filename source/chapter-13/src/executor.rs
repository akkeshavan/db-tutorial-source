// https://github.com/akkeshavan/db-tutorial-source/chapter-13

/// Query executor — the bridge between parsed SQL and stored data.
use std::io;

use crate::btree::BTree;
use crate::buffer_pool::BufferPool;
use crate::catalog::{Catalog, TableMeta};
use crate::disk_manager::DiskManager;
use crate::heap::TableHeap;
use crate::row::Row;
use crate::schema::{Column, Schema};
use crate::sql::ast::{AlterAction, CompOp, Condition, Statement};
use crate::types::Value;

/// The output of executing a statement.
#[derive(Debug)]
pub enum ResultSet {
    Rows {
        columns: Vec<String>,
        rows: Vec<Row>,
    },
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
}

impl Executor {
    pub fn new(db_path: &str) -> io::Result<Self> {
        let disk = DiskManager::new(db_path)?;
        let bp = BufferPool::new(64, disk);
        Ok(Executor {
            catalog: Catalog::new(),
            bp,
        })
    }

    pub fn execute(&mut self, stmt: Statement) -> ResultSet {
        match stmt {
            Statement::CreateTable { table, columns } => self.exec_create_table(table, columns),
            Statement::Insert { table, values } => self.exec_insert(table, values),
            Statement::Select { columns, table, condition } => {
                self.exec_select(columns, table, condition)
            }
            Statement::CreateIndex { table, column } => self.exec_create_index(table, column),
            Statement::Update { table, assignments, condition } => {
                self.exec_update(table, assignments, condition)
            }
            Statement::Delete { table, condition } => self.exec_delete(table, condition),
            Statement::DropTable { table } => self.exec_drop_table(table),
            Statement::TruncateTable { table } => self.exec_truncate(table),
            Statement::AlterTable { table, action } => self.exec_alter_table(table, action),
        }
    }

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

    fn exec_insert(&mut self, table: String, values: Vec<Value>) -> ResultSet {
        let (schema, heap_root) = match self.catalog.get(&table) {
            Some(m) => (m.schema.clone(), m.heap_root),
            None => return ResultSet::Error(format!("table '{}' not found", table)),
        };

        if let Err(e) = schema.validate(&values) {
            return ResultSet::Error(e);
        }

        let row = Row::new(values.clone());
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

        ResultSet::Ok("1 row inserted".into())
    }

    fn exec_select(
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

        let filtered: Vec<Row> = all_rows
            .into_iter()
            .filter(|row| {
                condition
                    .as_ref()
                    .map(|c| eval_condition(c, row, &schema))
                    .unwrap_or(true)
            })
            .collect();

        project(proj_cols, schema, filtered)
    }

    fn exec_update(
        &mut self,
        table: String,
        assignments: Vec<(String, Value)>,
        condition: Option<Condition>,
    ) -> ResultSet {
        let (schema, heap_root) = match self.catalog.get(&table) {
            Some(m) => (m.schema.clone(), m.heap_root),
            None => return ResultSet::Error(format!("table '{}' not found", table)),
        };

        let heap = TableHeap::open(heap_root);
        let rows_with_ids = match heap.scan_with_ids(&schema, &mut self.bp) {
            Ok(r) => r,
            Err(e) => return ResultSet::Error(e.to_string()),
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
            if !condition
                .as_ref()
                .map(|c| eval_condition(c, &row, &schema))
                .unwrap_or(true)
            {
                continue;
            }

            let mut new_values = row.values.clone();
            for (idx, val) in &assign_map {
                new_values[*idx] = val.clone();
            }
            let new_row = Row::new(new_values);

            let heap2 = TableHeap::open(heap_root);
            let new_row_id = match heap2.update(row_id, &new_row, &mut self.bp) {
                Ok(rid) => rid,
                Err(e) => return ResultSet::Error(e.to_string()),
            };

            if let Some(meta) = self.catalog.get_mut(&table) {
                if meta.index.is_some() {
                    if let (Some(Value::Int(_old_key)), Some(Value::Int(new_key))) =
                        (row.values.first(), new_row.values.first())
                    {
                        let btree = meta.index.as_mut().unwrap();
                        btree.insert(*new_key, new_row_id);
                    }
                }
            }

            count += 1;
        }

        ResultSet::Ok(format!("{} row{} updated", count, if count == 1 { "" } else { "s" }))
    }

    fn exec_delete(&mut self, table: String, condition: Option<Condition>) -> ResultSet {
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
        for (row_id, _row) in to_delete {
            let heap2 = TableHeap::open(heap_root);
            if let Err(e) = heap2.delete(row_id, &mut self.bp) {
                return ResultSet::Error(e.to_string());
            }
        }

        ResultSet::Ok(format!("{} row{} deleted", count, if count == 1 { "" } else { "s" }))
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

        ResultSet::Ok(format!("index created on '{}.{}' ({} entries)", table, column, count))
    }

    // ── DROP TABLE ────────────────────────────────────────────────────────

    fn exec_drop_table(&mut self, table: String) -> ResultSet {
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
                ResultSet::Ok(format!("column '{}' added to '{}'", col_def.name, table))
            }
        }
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.bp.flush_all()
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::Parser;
    use std::fs;

    #[test]
    fn test_alter_table_existing_rows_get_null() {
        let path = "/tmp/rustdb_ch13_alter.db";
        let _ = std::fs::remove_file(path);
        let mut exec = Executor::new(path).unwrap();
        let run = |exec: &mut Executor, sql: &str| {
            let stmt = crate::sql::Parser::new(sql).unwrap().parse().unwrap();
            exec.execute(stmt)
        };
        run(&mut exec, "CREATE TABLE t (id INT)");
        run(&mut exec, "INSERT INTO t VALUES (42)");
        run(&mut exec, "ALTER TABLE t ADD COLUMN name TEXT");
        match run(&mut exec, "SELECT * FROM t") {
            ResultSet::Rows { rows, .. } => {
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].values.len(), 2);
                assert_eq!(rows[0].values[1], Value::Null, "new column should be NULL for existing rows");
            }
            _ => panic!(),
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn test_drop_nonexistent_table_errors() {
        let path = "/tmp/rustdb_ch13_drop.db";
        let _ = std::fs::remove_file(path);
        let mut exec = Executor::new(path).unwrap();
        let stmt = crate::sql::Parser::new("DROP TABLE ghost").unwrap().parse().unwrap();
        match exec.execute(stmt) {
            ResultSet::Error(_) => {} // expected
            other => panic!("expected error, got {:?}", other),
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn test_truncate_removes_all_rows() {
        let path = "/tmp/rustdb_ch13_trunc.db";
        let _ = std::fs::remove_file(path);
        let mut exec = Executor::new(path).unwrap();
        let run = |exec: &mut Executor, sql: &str| {
            let stmt = crate::sql::Parser::new(sql).unwrap().parse().unwrap();
            exec.execute(stmt)
        };
        run(&mut exec, "CREATE TABLE t (id INT)");
        run(&mut exec, "INSERT INTO t VALUES (1)");
        run(&mut exec, "INSERT INTO t VALUES (2)");
        run(&mut exec, "TRUNCATE TABLE t");
        match run(&mut exec, "SELECT * FROM t") {
            ResultSet::Rows { rows, .. } => assert_eq!(rows.len(), 0),
            _ => panic!(),
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn create_insert_select() {
        let path = "/tmp/ch13_exec_test.db";
        let _ = fs::remove_file(path);
        let mut exec = Executor::new(path).unwrap();

        let mut p = Parser::new("CREATE TABLE users (id INT, name TEXT)").unwrap();
        exec.execute(p.parse().unwrap());
        let mut p = Parser::new("INSERT INTO users VALUES (1, 'Alice')").unwrap();
        exec.execute(p.parse().unwrap());
        let mut p = Parser::new("INSERT INTO users VALUES (2, 'Bob')").unwrap();
        exec.execute(p.parse().unwrap());

        let mut p = Parser::new("SELECT * FROM users").unwrap();
        match exec.execute(p.parse().unwrap()) {
            ResultSet::Rows { rows, .. } => assert_eq!(rows.len(), 2),
            _ => panic!("expected rows"),
        }

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn update_and_delete() {
        let path = "/tmp/ch13_upd_del_test.db";
        let _ = fs::remove_file(path);
        let mut exec = Executor::new(path).unwrap();

        exec.execute(Parser::new("CREATE TABLE t (id INT, val TEXT)").unwrap().parse().unwrap());
        exec.execute(Parser::new("INSERT INTO t VALUES (1, 'a')").unwrap().parse().unwrap());
        exec.execute(Parser::new("INSERT INTO t VALUES (2, 'b')").unwrap().parse().unwrap());

        // UPDATE
        exec.execute(Parser::new("UPDATE t SET val = 'z' WHERE id = 1").unwrap().parse().unwrap());
        match exec.execute(Parser::new("SELECT * FROM t WHERE id = 1").unwrap().parse().unwrap()) {
            ResultSet::Rows { rows, .. } => {
                assert_eq!(rows[0].values[1], Value::Text("z".into()));
            }
            _ => panic!(),
        }

        // DELETE
        exec.execute(Parser::new("DELETE FROM t WHERE id = 2").unwrap().parse().unwrap());
        match exec.execute(Parser::new("SELECT * FROM t").unwrap().parse().unwrap()) {
            ResultSet::Rows { rows, .. } => assert_eq!(rows.len(), 1),
            _ => panic!(),
        }

        fs::remove_file(path).unwrap();
    }
}
