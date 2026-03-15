/// Interactive REPL (Read-Eval-Print Loop).
///
/// Connects every subsystem — parser → executor → result display.
/// Type `.help` for a list of meta-commands; type any SQL statement
/// (ending with `;`) to execute it.
use std::io::{self, BufRead, Write};

use crate::executor::Executor;
use crate::sql::Parser;
use crate::wal;

const DB_FILE: &str = "rustdb.db";
const PROMPT: &str = "rustdb> ";

pub fn run() {
    println!("RustDB v0.1  —  type .help for commands");
    println!("Database file: {}", DB_FILE);
    println!();

    let mut exec = match Executor::new(DB_FILE) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("failed to open database: {}", e);
            return;
        }
    };

    // Attempt WAL recovery on startup.
    if let Err(e) = wal::recover("rustdb.wal", &mut exec) {
        eprintln!("recovery warning: {}", e);
    }

    let stdin = io::stdin();
    let mut input_buf = String::new();

    loop {
        if input_buf.is_empty() {
            print!("{}", PROMPT);
        } else {
            print!("...> ");
        }
        io::stdout().flush().unwrap();

        let mut line = String::new();
        match stdin.lock().read_line(&mut line) {
            Ok(0) => break, // EOF
            Ok(_) => {}
            Err(e) => {
                eprintln!("read error: {}", e);
                break;
            }
        }

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        // Meta-commands start with '.'.
        if trimmed.starts_with('.') {
            handle_meta(trimmed, &mut exec);
            continue;
        }

        input_buf.push(' ');
        input_buf.push_str(trimmed);

        // Execute when we see a semicolon at the end.
        if input_buf.trim_end().ends_with(';') {
            let sql = input_buf.trim().to_string();
            input_buf.clear();
            execute_sql(&sql, &mut exec);
        }
    }

    println!("Bye.");
    if let Err(e) = exec.flush() {
        eprintln!("warning: flush failed: {}", e);
    }
}

fn execute_sql(sql: &str, exec: &mut Executor) {
    match Parser::new(sql) {
        Err(e) => println!("parse error: {}", e),
        Ok(mut parser) => match parser.parse() {
            Err(e) => println!("parse error: {}", e),
            Ok(stmt) => exec.execute(stmt).display(),
        },
    }
}

fn handle_meta(cmd: &str, exec: &mut Executor) {
    match cmd {
        ".help" => {
            println!("Meta-commands:");
            println!("  .help          — show this message");
            println!("  .tables        — list all tables");
            println!("  .quit / .exit  — exit RustDB");
            println!();
            println!("SQL support:");
            println!("  CREATE TABLE t (col type, ...)");
            println!("  INSERT INTO t VALUES (v, ...)");
            println!("  SELECT * FROM t [WHERE col op val]");
            println!("  CREATE INDEX ON t (col)");
        }
        ".tables" => {
            let mut names = exec.catalog.table_names();
            if names.is_empty() {
                println!("(no tables)");
            } else {
                names.sort();
                for name in names {
                    println!("  {}", name);
                }
            }
        }
        ".quit" | ".exit" => {
            println!("Bye.");
            if let Err(e) = exec.flush() {
                eprintln!("warning: flush failed: {}", e);
            }
            std::process::exit(0);
        }
        other => println!("unknown command '{}' — try .help", other),
    }
}
