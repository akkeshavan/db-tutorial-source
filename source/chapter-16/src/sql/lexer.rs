// https://github.com/akkeshavan/db-tutorial-source/chapter-16

/// Hand-rolled SQL lexer (tokeniser).
///
/// Converts a raw SQL string into a flat list of `Token`s.
/// Whitespace is discarded; string literals are delimited by
/// single quotes; identifiers and keywords are case-insensitive.
#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    // ── keywords ──────────────────────────────────────────────────────────
    Select,
    From,
    Where,
    Insert,
    Into,
    Values,
    Create,
    Table,
    And,
    Or,
    Not,
    Null,
    True,
    False,
    Int,
    Float,
    Text,
    Bool,
    Primary,
    Key,
    Index,
    On,
    Update,
    Set,
    Delete,
    Drop,
    Alter,
    Truncate,
    Add,
    Join,
    Inner,
    Begin,
    Commit,
    Rollback,
    // ── punctuation ───────────────────────────────────────────────────────
    LParen,
    RParen,
    Comma,
    Semicolon,
    Star,
    // ── operators ─────────────────────────────────────────────────────────
    Eq,    // =
    Ne,    // !=  or  <>
    Lt,    // <
    Le,    // <=
    Gt,    // >
    Ge,    // >=
    // ── literals ──────────────────────────────────────────────────────────
    IntLit(i64),
    FloatLit(f64),
    StrLit(String),
    // ── identifiers ───────────────────────────────────────────────────────
    Ident(String),
    // ── end of input ──────────────────────────────────────────────────────
    Eof,
}

pub struct Lexer {
    chars: Vec<char>,
    pos: usize,
}

impl Lexer {
    pub fn new(input: &str) -> Self {
        Lexer {
            chars: input.chars().collect(),
            pos: 0,
        }
    }

    /// Tokenise the entire input and return the token list (including Eof).
    pub fn tokenise(mut self) -> Result<Vec<Token>, String> {
        let mut tokens = Vec::new();
        loop {
            let tok = self.next_token()?;
            let done = tok == Token::Eof;
            tokens.push(tok);
            if done {
                break;
            }
        }
        Ok(tokens)
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn advance(&mut self) -> Option<char> {
        let c = self.chars.get(self.pos).copied();
        self.pos += 1;
        c
    }

    fn skip_whitespace(&mut self) {
        while self.peek().map(|c| c.is_whitespace()).unwrap_or(false) {
            self.advance();
        }
    }

    fn next_token(&mut self) -> Result<Token, String> {
        self.skip_whitespace();
        match self.peek() {
            None => Ok(Token::Eof),
            Some(c) => match c {
                '(' => {
                    self.advance();
                    Ok(Token::LParen)
                }
                ')' => {
                    self.advance();
                    Ok(Token::RParen)
                }
                ',' => {
                    self.advance();
                    Ok(Token::Comma)
                }
                ';' => {
                    self.advance();
                    Ok(Token::Semicolon)
                }
                '*' => {
                    self.advance();
                    Ok(Token::Star)
                }
                '=' => {
                    self.advance();
                    Ok(Token::Eq)
                }
                '!' => {
                    self.advance();
                    if self.peek() == Some('=') {
                        self.advance();
                        Ok(Token::Ne)
                    } else {
                        Err("unexpected '!' — did you mean '!='?".into())
                    }
                }
                '<' => {
                    self.advance();
                    if self.peek() == Some('=') {
                        self.advance();
                        Ok(Token::Le)
                    } else if self.peek() == Some('>') {
                        self.advance();
                        Ok(Token::Ne)
                    } else {
                        Ok(Token::Lt)
                    }
                }
                '>' => {
                    self.advance();
                    if self.peek() == Some('=') {
                        self.advance();
                        Ok(Token::Ge)
                    } else {
                        Ok(Token::Gt)
                    }
                }
                '\'' => self.lex_string(),
                '-' | '0'..='9' => self.lex_number(),
                _ if c.is_alphabetic() || c == '_' => Ok(self.lex_word()),
                other => Err(format!("unexpected character '{}'", other)),
            },
        }
    }

    fn lex_string(&mut self) -> Result<Token, String> {
        self.advance(); // consume opening '
        let mut s = String::new();
        loop {
            match self.advance() {
                None => return Err("unterminated string literal".into()),
                Some('\'') => break,
                Some(c) => s.push(c),
            }
        }
        Ok(Token::StrLit(s))
    }

    fn lex_number(&mut self) -> Result<Token, String> {
        let mut raw = String::new();
        if self.peek() == Some('-') {
            raw.push('-');
            self.advance();
        }
        while self.peek().map(|c| c.is_ascii_digit()).unwrap_or(false) {
            raw.push(self.advance().unwrap());
        }
        if self.peek() == Some('.') {
            raw.push('.');
            self.advance();
            while self.peek().map(|c| c.is_ascii_digit()).unwrap_or(false) {
                raw.push(self.advance().unwrap());
            }
            raw.parse::<f64>()
                .map(Token::FloatLit)
                .map_err(|e| e.to_string())
        } else {
            raw.parse::<i64>()
                .map(Token::IntLit)
                .map_err(|e| e.to_string())
        }
    }

    fn lex_word(&mut self) -> Token {
        let mut word = String::new();
        while self
            .peek()
            .map(|c| c.is_alphanumeric() || c == '_')
            .unwrap_or(false)
        {
            word.push(self.advance().unwrap());
        }
        match word.to_ascii_uppercase().as_str() {
            "SELECT" => Token::Select,
            "FROM" => Token::From,
            "WHERE" => Token::Where,
            "INSERT" => Token::Insert,
            "INTO" => Token::Into,
            "VALUES" => Token::Values,
            "CREATE" => Token::Create,
            "TABLE" => Token::Table,
            "AND" => Token::And,
            "OR" => Token::Or,
            "NOT" => Token::Not,
            "NULL" => Token::Null,
            "TRUE" => Token::True,
            "FALSE" => Token::False,
            "INT" | "INTEGER" => Token::Int,
            "FLOAT" | "REAL" | "DOUBLE" => Token::Float,
            "TEXT" | "VARCHAR" | "STRING" => Token::Text,
            "BOOL" | "BOOLEAN" => Token::Bool,
            "PRIMARY" => Token::Primary,
            "KEY" => Token::Key,
            "INDEX" => Token::Index,
            "ON" => Token::On,
            "UPDATE" => Token::Update,
            "SET" => Token::Set,
            "DELETE" => Token::Delete,
            "DROP" => Token::Drop,
            "ALTER" => Token::Alter,
            "TRUNCATE" => Token::Truncate,
            "ADD" => Token::Add,
            "JOIN" => Token::Join,
            "INNER" => Token::Inner,
            "BEGIN" => Token::Begin,
            "COMMIT" => Token::Commit,
            "ROLLBACK" => Token::Rollback,
            _ => Token::Ident(word),
        }
    }
}
