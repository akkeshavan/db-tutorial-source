// https://github.com/akkeshavan/db-tutorial-source/chapter-12

use crate::schema::Schema;
use crate::types::Value;

/// A single row of data — an ordered list of typed values.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub values: Vec<Value>,
}

impl Row {
    pub fn new(values: Vec<Value>) -> Self {
        Row { values }
    }

    /// Encode the row as a flat byte sequence.
    /// Each `Value::serialize()` call is self-describing, so
    /// deserialization only needs the schema for the column count.
    pub fn serialize(&self) -> Vec<u8> {
        self.values.iter().flat_map(|v| v.serialize()).collect()
    }

    /// Decode `bytes` into a row with `schema.columns.len()` values.
    pub fn deserialize(bytes: &[u8], schema: &Schema) -> Option<Row> {
        let mut values = Vec::with_capacity(schema.columns.len());
        let mut offset = 0;
        for _ in &schema.columns {
            let (val, consumed) = Value::deserialize(&bytes[offset..])?;
            values.push(val);
            offset += consumed;
        }
        Some(Row { values })
    }

    /// Decode as many values as the bytes contain (for rows written before
    /// an ALTER TABLE ADD COLUMN — the caller pads the remainder with Null).
    pub fn deserialize_partial(bytes: &[u8], _schema: &Schema) -> Option<Row> {
        let mut values = Vec::new();
        let mut offset = 0;
        while offset < bytes.len() {
            match Value::deserialize(&bytes[offset..]) {
                Some((val, consumed)) => {
                    values.push(val);
                    offset += consumed;
                }
                None => break,
            }
        }
        if values.is_empty() && !bytes.is_empty() {
            return None;
        }
        Some(Row { values })
    }
}

impl std::fmt::Display for Row {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let parts: Vec<String> = self.values.iter().map(|v| v.to_string()).collect();
        write!(f, "({})", parts.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::Column;
    use crate::types::DataType;

    #[test]
    fn row_roundtrip() {
        let schema = Schema::new(vec![
            Column::new("id", DataType::Int),
            Column::new("name", DataType::Text),
            Column::new("active", DataType::Bool),
        ]);
        let row = Row::new(vec![
            Value::Int(1),
            Value::Text("Alice".into()),
            Value::Bool(true),
        ]);
        let bytes = row.serialize();
        let row2 = Row::deserialize(&bytes, &schema).unwrap();
        assert_eq!(row, row2);
    }
}
