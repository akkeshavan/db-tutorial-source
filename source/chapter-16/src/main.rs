// https://github.com/akkeshavan/db-tutorial-source/chapter-16

mod btree;
mod buffer_pool;
mod catalog;
mod disk_manager;
mod executor;
mod heap;
mod lock_manager;
mod page;
mod repl;
mod row;
mod schema;
mod sql;
mod types;
mod wal;

fn main() {
    repl::run();
}
