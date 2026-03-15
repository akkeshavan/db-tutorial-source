// https://github.com/akkeshavan/db-tutorial-source/chapter-16

/// Recursive-descent parser.
///
/// Consumes a flat token list and produces a `Statement` AST node.
use crate::sql::ast::{AlterAction, ColumnDef, CompOp, Condition, JoinClause, Statement};
use crate::sql::lexer::{Lexer, Token};
use crate::types::{DataType, Value};

pub struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    pub fn new(input: &str) -> Result<Self, String> {
        let tokens = Lexer::new(input).tokenise()?;
        Ok(Parser { tokens, pos: 0 })
    }

    // ── helpers ───────────────────────────────────────────────────────────

    fn peek(&self) -> &Token {
        &self.tokens[self.pos]
    }

    fn advance(&mut self) -> &Token {
        let t = &self.tokens[self.pos];
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        t
    }

    fn expect(&mut self, expected: &Token) -> Result<(), String> {
        if self.peek() == expected {
            self.advance();
            Ok(())
        } else {
            Err(format!("expected {:?}, got {:?}", expected, self.peek()))
        }
    }

    fn expect_ident(&mut self) -> Result<String, String> {
        match self.advance().clone() {
            Token::Ident(s) => Ok(s),
            other => Err(format!("expected identifier, got {:?}", other)),
        }
    }

    // ── entry point ───────────────────────────────────────────────────────

    pub fn parse(&mut self) -> Result<Statement, String> {
        let stmt = match self.peek().clone() {
            Token::Create => {
                self.advance();
                match self.peek().clone() {
                    Token::Table => self.parse_create_table(),
                    Token::Index => self.parse_create_index(),
                    other => Err(format!("expected TABLE or INDEX, got {:?}", other)),
                }
            }
            Token::Insert => {
                self.advance();
                self.parse_insert()
            }
            Token::Select => {
                self.advance();
                self.parse_select()
            }
            Token::Update => {
                self.advance();
                self.parse_update()
            }
            Token::Delete => {
                self.advance();
                self.parse_delete()
            }
            Token::Drop => {
                self.advance();
                self.expect(&Token::Table)?;
                let table = self.expect_ident()?;
                Ok(Statement::DropTable { table })
            }
            Token::Truncate => {
                self.advance();
                self.expect(&Token::Table)?;
                let table = self.expect_ident()?;
                Ok(Statement::TruncateTable { table })
            }
            Token::Alter => {
                self.advance();
                self.parse_alter_table()
            }
            Token::Begin => {
                self.advance();
                Ok(Statement::Begin)
            }
            Token::Commit => {
                self.advance();
                Ok(Statement::Commit)
            }
            Token::Rollback => {
                self.advance();
                Ok(Statement::Rollback)
            }
            other => Err(format!("unexpected token {:?}", other)),
        }?;
        // Consume optional trailing semicolon.
        if self.peek() == &Token::Semicolon {
            self.advance();
        }
        Ok(stmt)
    }

    // ── CREATE TABLE ──────────────────────────────────────────────────────

    fn parse_create_table(&mut self) -> Result<Statement, String> {
        self.expect(&Token::Table)?;
        let table = self.expect_ident()?;
        self.expect(&Token::LParen)?;
        let mut columns = Vec::new();
        loop {
            columns.push(self.parse_col_def()?);
            match self.peek() {
                Token::Comma => {
                    self.advance();
                }
                Token::RParen => {
                    self.advance();
                    break;
                }
                other => {
                    return Err(format!("expected ',' or ')', got {:?}", other));
                }
            }
        }
        Ok(Statement::CreateTable { table, columns })
    }

    fn parse_col_def(&mut self) -> Result<ColumnDef, String> {
        let name = self.expect_ident()?;
        let data_type = self.parse_type()?;
        let mut primary_key = false;
        let mut nullable = true;
        // Optional PRIMARY KEY
        if self.peek() == &Token::Primary {
            self.advance();
            self.expect(&Token::Key)?;
            primary_key = true;
            nullable = false;
        }
        Ok(ColumnDef {
            name,
            data_type,
            nullable,
            primary_key,
        })
    }

    fn parse_type(&mut self) -> Result<DataType, String> {
        match self.advance().clone() {
            Token::Int => Ok(DataType::Int),
            Token::Float => Ok(DataType::Float),
            Token::Text => Ok(DataType::Text),
            Token::Bool => Ok(DataType::Bool),
            other => Err(format!("expected a type keyword, got {:?}", other)),
        }
    }

    // ── INSERT INTO ───────────────────────────────────────────────────────

    fn parse_insert(&mut self) -> Result<Statement, String> {
        self.expect(&Token::Into)?;
        let table = self.expect_ident()?;
        self.expect(&Token::Values)?;
        self.expect(&Token::LParen)?;
        let mut values = Vec::new();
        loop {
            values.push(self.parse_value()?);
            match self.peek() {
                Token::Comma => {
                    self.advance();
                }
                Token::RParen => {
                    self.advance();
                    break;
                }
                other => {
                    return Err(format!("expected ',' or ')', got {:?}", other));
                }
            }
        }
        Ok(Statement::Insert { table, values })
    }

    fn parse_value(&mut self) -> Result<Value, String> {
        match self.advance().clone() {
            Token::IntLit(n) => Ok(Value::Int(n)),
            Token::FloatLit(f) => Ok(Value::Float(f)),
            Token::StrLit(s) => Ok(Value::Text(s)),
            Token::True => Ok(Value::Bool(true)),
            Token::False => Ok(Value::Bool(false)),
            Token::Null => Ok(Value::Null),
            other => Err(format!("expected a value literal, got {:?}", other)),
        }
    }

    // ── SELECT ────────────────────────────────────────────────────────────

    fn parse_select(&mut self) -> Result<Statement, String> {
        let columns = self.parse_projections()?;
        self.expect(&Token::From)?;
        let table = self.expect_ident()?;

        // Parse optional JOIN clauses.
        let mut joins = Vec::new();
        loop {
            let is_inner = if self.peek() == &Token::Inner {
                self.advance();
                true
            } else {
                false
            };
            if self.peek() == &Token::Join || is_inner {
                if !is_inner {
                    self.advance(); // consume JOIN
                } else {
                    self.expect(&Token::Join)?;
                }
                let join_table = self.expect_ident()?;
                self.expect(&Token::On)?;
                let left_col = self.expect_ident()?;
                self.expect(&Token::Eq)?;
                let right_col = self.expect_ident()?;
                joins.push(JoinClause { table: join_table, left_col, right_col });
            } else {
                break;
            }
        }

        let condition = if self.peek() == &Token::Where {
            self.advance();
            Some(self.parse_condition()?)
        } else {
            None
        };
        Ok(Statement::Select {
            columns,
            table,
            joins,
            condition,
        })
    }

    fn parse_projections(&mut self) -> Result<Vec<String>, String> {
        if self.peek() == &Token::Star {
            self.advance();
            return Ok(Vec::new()); // empty = SELECT *
        }
        let mut cols = vec![self.expect_ident()?];
        while self.peek() == &Token::Comma {
            self.advance();
            cols.push(self.expect_ident()?);
        }
        Ok(cols)
    }

    // ── WHERE condition (recursive descent) ───────────────────────────────

    fn parse_condition(&mut self) -> Result<Condition, String> {
        self.parse_or()
    }

    fn parse_or(&mut self) -> Result<Condition, String> {
        let mut left = self.parse_and()?;
        while self.peek() == &Token::Or {
            self.advance();
            let right = self.parse_and()?;
            left = Condition::Or(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Condition, String> {
        let mut left = self.parse_not()?;
        while self.peek() == &Token::And {
            self.advance();
            let right = self.parse_not()?;
            left = Condition::And(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> Result<Condition, String> {
        if self.peek() == &Token::Not {
            self.advance();
            let inner = self.parse_not()?;
            return Ok(Condition::Not(Box::new(inner)));
        }
        self.parse_comparison()
    }

    fn parse_comparison(&mut self) -> Result<Condition, String> {
        let column = self.expect_ident()?;
        let op = match self.advance().clone() {
            Token::Eq => CompOp::Eq,
            Token::Ne => CompOp::Ne,
            Token::Lt => CompOp::Lt,
            Token::Le => CompOp::Le,
            Token::Gt => CompOp::Gt,
            Token::Ge => CompOp::Ge,
            other => return Err(format!("expected comparison operator, got {:?}", other)),
        };
        let value = self.parse_value()?;
        Ok(Condition::Comparison { column, op, value })
    }

    // ── UPDATE ────────────────────────────────────────────────────────────

    fn parse_update(&mut self) -> Result<Statement, String> {
        let table = self.expect_ident()?;
        self.expect(&Token::Set)?;
        let mut assignments = Vec::new();
        loop {
            let col = self.expect_ident()?;
            self.expect(&Token::Eq)?;
            let val = self.parse_value()?;
            assignments.push((col, val));
            if self.peek() == &Token::Comma {
                self.advance();
            } else {
                break;
            }
        }
        let condition = if self.peek() == &Token::Where {
            self.advance();
            Some(self.parse_condition()?)
        } else {
            None
        };
        Ok(Statement::Update { table, assignments, condition })
    }

    // ── DELETE ────────────────────────────────────────────────────────────

    fn parse_delete(&mut self) -> Result<Statement, String> {
        self.expect(&Token::From)?;
        let table = self.expect_ident()?;
        let condition = if self.peek() == &Token::Where {
            self.advance();
            Some(self.parse_condition()?)
        } else {
            None
        };
        Ok(Statement::Delete { table, condition })
    }

    // ── ALTER TABLE ───────────────────────────────────────────────────────

    fn parse_alter_table(&mut self) -> Result<Statement, String> {
        self.expect(&Token::Table)?;
        let table = self.expect_ident()?;
        self.expect(&Token::Add)?;
        // Optional COLUMN keyword
        if let Token::Ident(ref s) = self.peek().clone() {
            if s.to_ascii_uppercase() == "COLUMN" {
                self.advance();
            }
        }
        let col_def = self.parse_col_def()?;
        Ok(Statement::AlterTable {
            table,
            action: AlterAction::AddColumn(col_def),
        })
    }

    // ── CREATE INDEX ──────────────────────────────────────────────────────

    fn parse_create_index(&mut self) -> Result<Statement, String> {
        self.expect(&Token::Index)?;
        self.expect(&Token::On)?;
        let table = self.expect_ident()?;
        self.expect(&Token::LParen)?;
        let column = self.expect_ident()?;
        self.expect(&Token::RParen)?;
        Ok(Statement::CreateIndex { table, column })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_select_with_where() {
        let mut p = Parser::new("SELECT id, name FROM users WHERE id = 1").unwrap();
        let stmt = p.parse().unwrap();
        match stmt {
            Statement::Select { columns, table, condition, .. } => {
                assert_eq!(columns, vec!["id", "name"]);
                assert_eq!(table, "users");
                assert!(condition.is_some());
            }
            _ => panic!("expected Select"),
        }
    }

    #[test]
    fn parse_create_table() {
        let mut p = Parser::new("CREATE TABLE users (id INT PRIMARY KEY, name TEXT)").unwrap();
        let stmt = p.parse().unwrap();
        match stmt {
            Statement::CreateTable { table, columns } => {
                assert_eq!(table, "users");
                assert_eq!(columns.len(), 2);
                assert!(columns[0].primary_key);
            }
            _ => panic!("expected CreateTable"),
        }
    }
}
