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
/// |  4  | Update | txn_id: u64, table_len: u32, table: UTF-8,                    |
/// |     |        | page_id: u32, slot: u16,                                       |
/// |     |        | before_len: u32, before_bytes, after_len: u32, after_bytes     |
/// |  5  | Delete | txn_id: u64, table_len: u32, table: UTF-8,                    |
/// |     |        | page_id: u32, slot: u16,                                       |
/// |     |        | before_len: u32, before_bytes                                  |
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};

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
    Update {
        txn_id: u64,
        table: String,
        row_id: (u32, u16),
        before_bytes: Vec<u8>,
        after_bytes: Vec<u8>,
    },
    Delete {
        txn_id: u64,
        table: String,
        row_id: (u32, u16),
        before_bytes: Vec<u8>,
    },
}

impl WalRecord {
    fn tag(&self) -> u8 {
        match self {
            WalRecord::Begin(_) => 0,
            WalRecord::Insert { .. } => 1,
            WalRecord::Commit(_) => 2,
            WalRecord::Abort(_) => 3,
            WalRecord::Update { .. } => 4,
            WalRecord::Delete { .. } => 5,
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
            WalRecord::Update { txn_id, table, row_id, before_bytes, after_bytes } => {
                payload.extend_from_slice(&txn_id.to_le_bytes());
                let tb = table.as_bytes();
                payload.extend_from_slice(&(tb.len() as u32).to_le_bytes());
                payload.extend_from_slice(tb);
                payload.extend_from_slice(&row_id.0.to_le_bytes());
                payload.extend_from_slice(&row_id.1.to_le_bytes());
                payload.extend_from_slice(&(before_bytes.len() as u32).to_le_bytes());
                payload.extend_from_slice(before_bytes);
                payload.extend_from_slice(&(after_bytes.len() as u32).to_le_bytes());
                payload.extend_from_slice(after_bytes);
            }
            WalRecord::Delete { txn_id, table, row_id, before_bytes } => {
                payload.extend_from_slice(&txn_id.to_le_bytes());
                let tb = table.as_bytes();
                payload.extend_from_slice(&(tb.len() as u32).to_le_bytes());
                payload.extend_from_slice(tb);
                payload.extend_from_slice(&row_id.0.to_le_bytes());
                payload.extend_from_slice(&row_id.1.to_le_bytes());
                payload.extend_from_slice(&(before_bytes.len() as u32).to_le_bytes());
                payload.extend_from_slice(before_bytes);
            }
        }
        let mut out = Vec::new();
        // record_len = 1 (tag) + payload.len()
        out.extend_from_slice(&((1 + payload.len()) as u32).to_le_bytes());
        out.push(self.tag());
        out.extend_from_slice(&payload);
        out
    }

    /// Deserialise a single `WalRecord` from raw bytes (the tag+payload portion,
    /// NOT including the leading record_len u32).
    pub fn deserialise(bytes: &[u8]) -> Option<WalRecord> {
        if bytes.is_empty() {
            return None;
        }
        let tag = bytes[0];
        let payload = &bytes[1..];
        match tag {
            0 => {
                if payload.len() < 8 { return None; }
                let id = u64::from_le_bytes(payload[0..8].try_into().ok()?);
                Some(WalRecord::Begin(id))
            }
            1 => {
                if payload.len() < 16 { return None; }
                let txn_id = u64::from_le_bytes(payload[0..8].try_into().ok()?);
                let tlen = u32::from_le_bytes(payload[8..12].try_into().ok()?) as usize;
                if payload.len() < 12 + tlen + 4 { return None; }
                let table = String::from_utf8(payload[12..12 + tlen].to_vec()).ok()?;
                let dlen = u32::from_le_bytes(payload[12 + tlen..16 + tlen].try_into().ok()?) as usize;
                if payload.len() < 16 + tlen + dlen { return None; }
                let row_bytes = payload[16 + tlen..16 + tlen + dlen].to_vec();
                Some(WalRecord::Insert { txn_id, table, row_bytes })
            }
            2 => {
                if payload.len() < 8 { return None; }
                let id = u64::from_le_bytes(payload[0..8].try_into().ok()?);
                Some(WalRecord::Commit(id))
            }
            3 => {
                if payload.len() < 8 { return None; }
                let id = u64::from_le_bytes(payload[0..8].try_into().ok()?);
                Some(WalRecord::Abort(id))
            }
            4 => {
                if payload.len() < 22 { return None; }
                let txn_id = u64::from_le_bytes(payload[0..8].try_into().ok()?);
                let tlen = u32::from_le_bytes(payload[8..12].try_into().ok()?) as usize;
                if payload.len() < 12 + tlen + 10 { return None; }
                let table = String::from_utf8(payload[12..12 + tlen].to_vec()).ok()?;
                let mut off = 12 + tlen;
                let page_id = u32::from_le_bytes(payload[off..off + 4].try_into().ok()?);
                off += 4;
                let slot = u16::from_le_bytes(payload[off..off + 2].try_into().ok()?);
                off += 2;
                let blen = u32::from_le_bytes(payload[off..off + 4].try_into().ok()?) as usize;
                off += 4;
                if payload.len() < off + blen + 4 { return None; }
                let before_bytes = payload[off..off + blen].to_vec();
                off += blen;
                let alen = u32::from_le_bytes(payload[off..off + 4].try_into().ok()?) as usize;
                off += 4;
                if payload.len() < off + alen { return None; }
                let after_bytes = payload[off..off + alen].to_vec();
                Some(WalRecord::Update { txn_id, table, row_id: (page_id, slot), before_bytes, after_bytes })
            }
            5 => {
                if payload.len() < 18 { return None; }
                let txn_id = u64::from_le_bytes(payload[0..8].try_into().ok()?);
                let tlen = u32::from_le_bytes(payload[8..12].try_into().ok()?) as usize;
                if payload.len() < 12 + tlen + 6 { return None; }
                let table = String::from_utf8(payload[12..12 + tlen].to_vec()).ok()?;
                let mut off = 12 + tlen;
                let page_id = u32::from_le_bytes(payload[off..off + 4].try_into().ok()?);
                off += 4;
                let slot = u16::from_le_bytes(payload[off..off + 2].try_into().ok()?);
                off += 2;
                let blen = u32::from_le_bytes(payload[off..off + 4].try_into().ok()?) as usize;
                off += 4;
                if payload.len() < off + blen { return None; }
                let before_bytes = payload[off..off + blen].to_vec();
                Some(WalRecord::Delete { txn_id, table, row_id: (page_id, slot), before_bytes })
            }
            _ => None,
        }
    }
}

/// Read all WAL records sequentially from `path`.
pub fn read_all(path: &str) -> io::Result<Vec<WalRecord>> {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    file.seek(SeekFrom::Start(0))?;
    let mut records = Vec::new();
    let mut len_buf = [0u8; 4];
    loop {
        match file.read_exact(&mut len_buf) {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e),
        }
        let record_len = u32::from_le_bytes(len_buf) as usize;
        let mut record_buf = vec![0u8; record_len];
        file.read_exact(&mut record_buf)?;
        if let Some(rec) = WalRecord::deserialise(&record_buf) {
            records.push(rec);
        }
    }
    Ok(records)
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
        self.writer.flush()?; // fsync not called here for brevity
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

    /// Log an update operation for transaction `txn_id`.
    pub fn log_update(
        &mut self,
        txn_id: u64,
        table: &str,
        row_id: (u32, u16),
        before_bytes: Vec<u8>,
        after_bytes: Vec<u8>,
    ) -> io::Result<()> {
        self.wal.append(&WalRecord::Update {
            txn_id,
            table: table.to_string(),
            row_id,
            before_bytes,
            after_bytes,
        })
    }

    /// Log a delete operation for transaction `txn_id`.
    pub fn log_delete(
        &mut self,
        txn_id: u64,
        table: &str,
        row_id: (u32, u16),
        before_bytes: Vec<u8>,
    ) -> io::Result<()> {
        self.wal.append(&WalRecord::Delete {
            txn_id,
            table: table.to_string(),
            row_id,
            before_bytes,
        })
    }
}

// ── Recovery ──────────────────────────────────────────────────────────────────

/// Redo recovery: re-apply committed transactions from the WAL.
///
/// This implements the Analysis and Redo passes of ARIES. Undo is left
/// as an exercise — it requires before-images for all operations plus
/// compensation log records (CLRs).
///
/// Limitation: the catalog is not persisted, so recovery can only redo
/// rows for tables that already exist in the in-memory catalog (populated
/// by the application before calling `recover`).
pub fn recover(log_path: &str, exec: &mut crate::executor::Executor) -> io::Result<()> {
    let records = read_all(log_path)?;
    if records.is_empty() {
        return Ok(());
    }

    // Pass 1 — Analysis: collect the set of committed txn_ids.
    let committed: HashSet<u64> = records
        .iter()
        .filter_map(|r| if let WalRecord::Commit(id) = r { Some(*id) } else { None })
        .collect();

    // Pass 2 — Redo: re-insert rows for committed Insert records.
    for record in &records {
        if let WalRecord::Insert { txn_id, table, row_bytes } = record {
            if !committed.contains(txn_id) {
                continue;
            }
            // Skip if table not in catalog (catalog not persisted across restarts).
            let schema = match exec.catalog.get(table) {
                Some(m) => m.schema.clone(),
                None => continue,
            };
            if let Some(row) = crate::row::Row::deserialize_partial(row_bytes, &schema) {
                let _ = exec.exec_insert_raw(table.clone(), row);
            }
        }
    }

    Ok(())
}
