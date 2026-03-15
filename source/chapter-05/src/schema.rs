// https://github.com/akkeshavan/db-tutorial-source/chapter-05

use crate::types::{DataType, Value};

/// Metadata for a single column.
#[derive(Debug, Clone)]
pub struct Column {
    pub name: String,
    pub data_type: DataType,
    pub nullable: bool,
}

impl Column {
    pub fn new(name: impl Into<String>, data_type: DataType) -> Self {
        Column {
            name: name.into(),
            data_type,
            nullable: true,
        }
    }

    pub fn not_null(mut self) -> Self {
        self.nullable = false;
        self
    }
}

/// The ordered list of columns that defines a table's shape.
#[derive(Debug, Clone)]
pub struct Schema {
    pub columns: Vec<Column>,
}

impl Schema {
    pub fn new(columns: Vec<Column>) -> Self {
        Schema { columns }
    }

    /// Return the zero-based index of a column by name.
    pub fn column_index(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.name.eq_ignore_ascii_case(name))
    }

    /// Check that `values` conforms to this schema.
    pub fn validate(&self, values: &[Value]) -> Result<(), String> {
        if values.len() != self.columns.len() {
            return Err(format!(
                "expected {} value(s), got {}",
                self.columns.len(),
                values.len()
            ));
        }
        for (col, val) in self.columns.iter().zip(values.iter()) {
            match val {
                Value::Null if !col.nullable => {
                    return Err(format!("column '{}' is NOT NULL", col.name));
                }
                Value::Null => {}
                other => {
                    if let Some(vt) = other.data_type() {
                        if vt != col.data_type {
                            return Err(format!(
                                "column '{}': expected {}, got {}",
                                col.name, col.data_type, vt
                            ));
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{DataType, Value};

    #[test]
    fn test_schema_validate_wrong_type() {
        let schema = Schema::new(vec![Column::new("id", DataType::Int)]);
        let result = schema.validate(&[Value::Text("oops".into())]);
        assert!(result.is_err(), "wrong type should fail validation");
    }

    #[test]
    fn test_schema_validate_null_not_null() {
        let schema = Schema::new(vec![Column::new("id", DataType::Int).not_null()]);
        let result = schema.validate(&[Value::Null]);
        assert!(result.is_err(), "NULL in NOT NULL column should fail");
    }
}
