// https://github.com/akkeshavan/db-tutorial-source/chapter-05

/// The set of column data types supported by RustDB.
#[derive(Debug, Clone, PartialEq)]
pub enum DataType {
    Int,
    Float,
    Text,
    Bool,
}

impl std::fmt::Display for DataType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DataType::Int => write!(f, "INT"),
            DataType::Float => write!(f, "FLOAT"),
            DataType::Text => write!(f, "TEXT"),
            DataType::Bool => write!(f, "BOOL"),
        }
    }
}

/// A single typed value that can live in a column.
///
/// The binary encoding uses a one-byte type tag followed by the
/// payload, keeping deserialization self-describing without a schema.
///
/// | Tag | Type  | Payload                              |
/// |-----|-------|--------------------------------------|
/// |  0  | Int   | 8 bytes little-endian i64            |
/// |  1  | Float | 8 bytes little-endian f64            |
/// |  2  | Text  | 4-byte length prefix + UTF-8 bytes   |
/// |  3  | Bool  | 1 byte (0 = false, 1 = true)         |
/// |  4  | Null  | (nothing)                            |
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Int(i64),
    Float(f64),
    Text(String),
    Bool(bool),
    Null,
}

impl Value {
    pub fn data_type(&self) -> Option<DataType> {
        match self {
            Value::Int(_) => Some(DataType::Int),
            Value::Float(_) => Some(DataType::Float),
            Value::Text(_) => Some(DataType::Text),
            Value::Bool(_) => Some(DataType::Bool),
            Value::Null => None,
        }
    }

    /// Encode the value into a portable byte sequence.
    pub fn serialize(&self) -> Vec<u8> {
        match self {
            Value::Int(n) => {
                let mut b = vec![0u8];
                b.extend_from_slice(&n.to_le_bytes());
                b
            }
            Value::Float(f) => {
                let mut b = vec![1u8];
                b.extend_from_slice(&f.to_le_bytes());
                b
            }
            Value::Text(s) => {
                let mut b = vec![2u8];
                let sb = s.as_bytes();
                b.extend_from_slice(&(sb.len() as u32).to_le_bytes());
                b.extend_from_slice(sb);
                b
            }
            Value::Bool(v) => vec![3u8, if *v { 1 } else { 0 }],
            Value::Null => vec![4u8],
        }
    }

    /// Decode one value from `bytes`, returning `(value, bytes_consumed)`.
    pub fn deserialize(bytes: &[u8]) -> Option<(Value, usize)> {
        let tag = *bytes.first()?;
        match tag {
            0 => {
                if bytes.len() < 9 {
                    return None;
                }
                let n = i64::from_le_bytes(bytes[1..9].try_into().ok()?);
                Some((Value::Int(n), 9))
            }
            1 => {
                if bytes.len() < 9 {
                    return None;
                }
                let f = f64::from_le_bytes(bytes[1..9].try_into().ok()?);
                Some((Value::Float(f), 9))
            }
            2 => {
                if bytes.len() < 5 {
                    return None;
                }
                let len = u32::from_le_bytes(bytes[1..5].try_into().ok()?) as usize;
                if bytes.len() < 5 + len {
                    return None;
                }
                let s = String::from_utf8(bytes[5..5 + len].to_vec()).ok()?;
                Some((Value::Text(s), 5 + len))
            }
            3 => {
                if bytes.len() < 2 {
                    return None;
                }
                Some((Value::Bool(bytes[1] != 0), 2))
            }
            4 => Some((Value::Null, 1)),
            _ => None,
        }
    }
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::Int(n) => write!(f, "{}", n),
            Value::Float(n) => write!(f, "{}", n),
            Value::Text(s) => write!(f, "'{}'", s),
            Value::Bool(b) => write!(f, "{}", if *b { "true" } else { "false" }),
            Value::Null => write!(f, "NULL"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_all_types_roundtrip() {
        let values = vec![
            Value::Int(-99),
            Value::Float(3.14),
            Value::Text("hello world".into()),
            Value::Bool(false),
            Value::Null,
        ];
        for v in &values {
            let bytes = v.serialize();
            let (v2, consumed) = Value::deserialize(&bytes).expect("deserialize failed");
            assert_eq!(consumed, bytes.len());
            match (&v, &v2) {
                (Value::Float(a), Value::Float(b)) => assert!((a - b).abs() < 1e-10),
                _ => assert_eq!(format!("{:?}", v), format!("{:?}", v2)),
            }
        }
    }

    #[test]
    fn test_chained_deserialization() {
        // Serialize multiple values end-to-end; verify sequential deserialization works.
        let vals = vec![Value::Int(1), Value::Text("ab".into()), Value::Bool(true)];
        let bytes: Vec<u8> = vals.iter().flat_map(|v| v.serialize()).collect();
        let mut offset = 0;
        for expected in &vals {
            let (got, consumed) = Value::deserialize(&bytes[offset..]).unwrap();
            assert_eq!(format!("{:?}", expected), format!("{:?}", got));
            offset += consumed;
        }
        assert_eq!(offset, bytes.len());
    }

    #[test]
    fn int_roundtrip() {
        let v = Value::Int(42);
        let b = v.serialize();
        let (v2, _) = Value::deserialize(&b).unwrap();
        assert_eq!(v, v2);
    }

    #[test]
    fn text_roundtrip() {
        let v = Value::Text("hello".into());
        let b = v.serialize();
        let (v2, _) = Value::deserialize(&b).unwrap();
        assert_eq!(v, v2);
    }

    #[test]
    fn null_roundtrip() {
        let v = Value::Null;
        let b = v.serialize();
        let (v2, _) = Value::deserialize(&b).unwrap();
        assert_eq!(v, v2);
    }
}
