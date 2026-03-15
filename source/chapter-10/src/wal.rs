// https://github.com/akkeshavan/db-tutorial-source/chapter-10

/// Write-Ahead Log (WAL).
///
/// Every modification is first written to the append-only log file
/// *before* the corresponding page is flushed to the data file.
/// On recovery the engine reads the log, redoes committed transactions,
/// and rolls back incomplete ones.
///
/// Log record format (all integers little-endian):
///
/// ```text
/// [record_len: u32][type_tag: u8][payload...]
/// ```
///
/// | Tag | Type   | Payload                                                        |
/// |-----|--------|----------------------------------------------------------------|
/// |  0  | Begin  | txn_id: u64                                                    |
/// |  1  | Insert | txn_id: u64, table_len: u32, table: UTF-8,                    |
/// |     |        | data_len: u32, serialised_row                                  |
/// |  2  | Commit | txn_id: u64                                                    |
/// |  3  | Abort  | txn_id: u64                                                    |
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Write};

// ── WalRecord ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub enum WalRecord {
    Begin(u64),
    Insert {
        txn_id: u64,
        table: String,
        row_bytes: Vec<u8>,
    },
    Commit(u64),
    Abort(u64),
}

impl WalRecord {
    fn tag(&self) -> u8 {
        match self {
            WalRecord::Begin(_) => 0,
            WalRecord::Insert { .. } => 1,
            WalRecord::Commit(_) => 2,
            WalRecord::Abort(_) => 3,
        }
    }

    fn serialise(&self) -> Vec<u8> {
        let mut payload = Vec::new();
        match self {
            WalRecord::Begin(id) | WalRecord::Commit(id) | WalRecord::Abort(id) => {
                payload.extend_from_slice(&id.to_le_bytes());
            }
            WalRecord::Insert {
                txn_id,
                table,
                row_bytes,
            } => {
                payload.extend_from_slice(&txn_id.to_le_bytes());
                let tb = table.as_bytes();
                payload.extend_from_slice(&(tb.len() as u32).to_le_bytes());
                payload.extend_from_slice(tb);
                payload.extend_from_slice(&(row_bytes.len() as u32).to_le_bytes());
                payload.extend_from_slice(row_bytes);
            }
        }
        let mut out = Vec::new();
        out.extend_from_slice(&((1 + payload.len()) as u32).to_le_bytes());
        out.push(self.tag());
        out.extend_from_slice(&payload);
        out
    }
}

// ── WalWriter ─────────────────────────────────────────────────────────────────

/// Appends `WalRecord`s to a log file.
pub struct WalWriter {
    writer: BufWriter<File>,
}

impl WalWriter {
    pub fn new(path: &str) -> io::Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        Ok(WalWriter {
            writer: BufWriter::new(file),
        })
    }

    pub fn append(&mut self, record: &WalRecord) -> io::Result<()> {
        let bytes = record.serialise();
        self.writer.write_all(&bytes)?;
        self.writer.flush()?;
        Ok(())
    }
}

// ── TransactionManager ────────────────────────────────────────────────────────

/// Tracks active transactions and writes WAL records on their behalf.
pub struct TransactionManager {
    wal: WalWriter,
    next_txn_id: u64,
}

impl TransactionManager {
    pub fn new(wal_path: &str) -> io::Result<Self> {
        Ok(TransactionManager {
            wal: WalWriter::new(wal_path)?,
            next_txn_id: 1,
        })
    }

    /// Start a new transaction and return its id.
    pub fn begin(&mut self) -> io::Result<u64> {
        let id = self.next_txn_id;
        self.next_txn_id += 1;
        self.wal.append(&WalRecord::Begin(id))?;
        Ok(id)
    }

    /// Log an insert operation for transaction `txn_id`.
    pub fn log_insert(&mut self, txn_id: u64, table: &str, row_bytes: Vec<u8>) -> io::Result<()> {
        self.wal.append(&WalRecord::Insert {
            txn_id,
            table: table.to_string(),
            row_bytes,
        })
    }

    /// Commit transaction `txn_id`.
    pub fn commit(&mut self, txn_id: u64) -> io::Result<()> {
        self.wal.append(&WalRecord::Commit(txn_id))
    }

    /// Abort transaction `txn_id`.
    pub fn abort(&mut self, txn_id: u64) -> io::Result<()> {
        self.wal.append(&WalRecord::Abort(txn_id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn test_multiple_transactions() {
        let path = "/tmp/rustdb_ch10_multi.wal";
        let _ = std::fs::remove_file(path);
        let mut mgr = TransactionManager::new(path).unwrap();

        let t1 = mgr.begin().unwrap();
        mgr.log_insert(t1, "users", vec![1, 2, 3]).unwrap();
        mgr.commit(t1).unwrap();

        let t2 = mgr.begin().unwrap();
        mgr.log_insert(t2, "orders", vec![4, 5, 6]).unwrap();
        mgr.abort(t2).unwrap();

        // Verify the WAL file grew (contains records for both transactions)
        let size = std::fs::metadata(path).unwrap().len();
        assert!(size > 30, "WAL should have records for 2 transactions, got {} bytes", size);

        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn test_txn_ids_increment() {
        let path = "/tmp/rustdb_ch10_ids.wal";
        let _ = std::fs::remove_file(path);
        let mut mgr = TransactionManager::new(path).unwrap();
        let t1 = mgr.begin().unwrap();
        let t2 = mgr.begin().unwrap();
        assert!(t2 > t1, "transaction IDs should be monotonically increasing");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn write_and_read_wal() {
        let path = "/tmp/ch10_test.wal";
        let _ = fs::remove_file(path);

        let mut tm = TransactionManager::new(path).unwrap();
        let tid = tm.begin().unwrap();
        tm.log_insert(tid, "users", vec![0u8, 1, 2, 3]).unwrap();
        tm.commit(tid).unwrap();

        // Verify file was written (non-zero length).
        let meta = fs::metadata(path).unwrap();
        assert!(meta.len() > 0);

        fs::remove_file(path).unwrap();
    }
}
