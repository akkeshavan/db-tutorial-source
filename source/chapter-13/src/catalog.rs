// https://github.com/akkeshavan/db-tutorial-source/chapter-13

use std::collections::HashMap;

use crate::btree::BTree;
use crate::schema::Schema;

/// Everything RustDB knows about one table.
pub struct TableMeta {
    pub name: String,
    pub schema: Schema,
    /// Page id of the first heap page.
    pub heap_root: u32,
    /// Optional B-Tree index on the first column (assumed INT).
    pub index: Option<BTree>,
}

impl TableMeta {
    pub fn new(name: impl Into<String>, schema: Schema, heap_root: u32) -> Self {
        TableMeta {
            name: name.into(),
            schema,
            heap_root,
            index: None,
        }
    }
}

/// The in-memory system catalog: a map from table name to metadata.
///
/// A production catalog would itself be persisted as special system
/// tables (like PostgreSQL's `pg_class`). For this tutorial we keep it
/// in a `HashMap` and rebuild it on every restart, which is acceptable
/// for an in-memory-only prototype.
#[derive(Default)]
pub struct Catalog {
    tables: HashMap<String, TableMeta>,
}

impl Catalog {
    pub fn new() -> Self {
        Catalog::default()
    }

    pub fn create_table(&mut self, meta: TableMeta) -> Result<(), String> {
        let name = meta.name.to_ascii_lowercase();
        if self.tables.contains_key(&name) {
            return Err(format!("table '{}' already exists", name));
        }
        self.tables.insert(name, meta);
        Ok(())
    }

    pub fn get(&self, name: &str) -> Option<&TableMeta> {
        self.tables.get(&name.to_ascii_lowercase())
    }

    pub fn get_mut(&mut self, name: &str) -> Option<&mut TableMeta> {
        self.tables.get_mut(&name.to_ascii_lowercase())
    }

    pub fn table_names(&self) -> Vec<&str> {
        self.tables.keys().map(|s| s.as_str()).collect()
    }

    pub fn exists(&self, name: &str) -> bool {
        self.tables.contains_key(&name.to_ascii_lowercase())
    }

    pub fn drop_table(&mut self, name: &str) -> Result<(), String> {
        let key = name.to_ascii_lowercase();
        if self.tables.remove(&key).is_none() {
            Err(format!("table '{}' does not exist", name))
        } else {
            Ok(())
        }
    }

    pub fn truncate_table(&mut self, name: &str, new_heap_root: u32) -> Result<(), String> {
        let key = name.to_ascii_lowercase();
        match self.tables.get_mut(&key) {
            None => Err(format!("table '{}' does not exist", name)),
            Some(meta) => {
                meta.heap_root = new_heap_root;
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::Column;
    use crate::types::DataType;

    #[test]
    fn create_and_get() {
        let mut cat = Catalog::new();
        let schema = Schema::new(vec![Column::new("id", DataType::Int)]);
        let meta = TableMeta::new("users", schema, 0);
        cat.create_table(meta).unwrap();

        assert!(cat.get("users").is_some());
        assert!(cat.get("USERS").is_some());
        assert!(cat.get("orders").is_none());
    }

    #[test]
    fn duplicate_table_error() {
        let mut cat = Catalog::new();
        let schema = Schema::new(vec![Column::new("id", DataType::Int)]);
        cat.create_table(TableMeta::new("t", schema.clone(), 0)).unwrap();
        let result = cat.create_table(TableMeta::new("t", schema, 1));
        assert!(result.is_err());
    }
}
