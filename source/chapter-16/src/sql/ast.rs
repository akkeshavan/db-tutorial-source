// https://github.com/akkeshavan/db-tutorial-source/chapter-16

use crate::types::{DataType, Value};

/// An action for ALTER TABLE.
#[derive(Debug, Clone)]
pub enum AlterAction {
    AddColumn(ColumnDef),
}

/// A JOIN clause for SELECT statements.
#[derive(Debug, Clone)]
pub struct JoinClause {
    pub table: String,
    pub left_col: String,
    pub right_col: String,
}

/// A column definition used in `CREATE TABLE`.
#[derive(Debug, Clone)]
pub struct ColumnDef {
    pub name: String,
    pub data_type: DataType,
    pub nullable: bool,
    pub primary_key: bool,
}

/// A condition that can appear after `WHERE`.
#[derive(Debug, Clone)]
pub enum Condition {
    /// `column op literal`
    Comparison {
        column: String,
        op: CompOp,
        value: Value,
    },
    And(Box<Condition>, Box<Condition>),
    Or(Box<Condition>, Box<Condition>),
    Not(Box<Condition>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum CompOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl std::fmt::Display for CompOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CompOp::Eq => write!(f, "="),
            CompOp::Ne => write!(f, "!="),
            CompOp::Lt => write!(f, "<"),
            CompOp::Le => write!(f, "<="),
            CompOp::Gt => write!(f, ">"),
            CompOp::Ge => write!(f, ">="),
        }
    }
}

/// The top-level SQL statements RustDB understands.
#[derive(Debug, Clone)]
pub enum Statement {
    /// `CREATE TABLE name (col type, ...)`
    CreateTable {
        table: String,
        columns: Vec<ColumnDef>,
    },
    /// `INSERT INTO name VALUES (v, ...)`
    Insert {
        table: String,
        values: Vec<Value>,
    },
    /// `SELECT col,... FROM table [JOIN ...] [WHERE cond]`
    Select {
        columns: Vec<String>, // empty = SELECT *
        table: String,
        joins: Vec<JoinClause>,
        condition: Option<Condition>,
    },
    /// `CREATE INDEX ON table (column)`
    CreateIndex {
        table: String,
        column: String,
    },
    /// `UPDATE table SET col=val [, ...] [WHERE cond]`
    Update {
        table: String,
        assignments: Vec<(String, Value)>,
        condition: Option<Condition>,
    },
    /// `DELETE FROM table [WHERE cond]`
    Delete {
        table: String,
        condition: Option<Condition>,
    },
    /// `DROP TABLE table`
    DropTable { table: String },
    /// `TRUNCATE TABLE table`
    TruncateTable { table: String },
    /// `ALTER TABLE table ADD COLUMN col type`
    AlterTable { table: String, action: AlterAction },
    /// `BEGIN`
    Begin,
    /// `COMMIT`
    Commit,
    /// `ROLLBACK`
    Rollback,
}
