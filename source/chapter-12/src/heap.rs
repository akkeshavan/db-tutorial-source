// https://github.com/akkeshavan/db-tutorial-source/chapter-12

/// Slotted-page heap storage for table rows.
use std::io;

use crate::buffer_pool::BufferPool;
use crate::row::Row;
use crate::schema::Schema;

/// (page_id, slot_index) uniquely identifies a stored row.
pub type RowId = (u32, u16);

const HDR_NUM_SLOTS: usize = 0; // u16
const HDR_FREE_PTR: usize = 2;  // u16
const HEADER_BYTES: usize = 4;
const SLOT_BYTES: usize = 4; // offset(u16) + length(u16)

fn read_u16(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([data[at], data[at + 1]])
}

fn write_u16(data: &mut [u8], at: usize, val: u16) {
    let b = val.to_le_bytes();
    data[at] = b[0];
    data[at + 1] = b[1];
}

fn slot_dir_offset(slot: u16) -> usize {
    HEADER_BYTES + slot as usize * SLOT_BYTES
}

fn init_page(data: &mut [u8]) {
    write_u16(data, HDR_NUM_SLOTS, 0);
    write_u16(data, HDR_FREE_PTR, data.len() as u16);
}

fn page_num_slots(data: &[u8]) -> u16 {
    read_u16(data, HDR_NUM_SLOTS)
}

fn page_free_ptr(data: &[u8]) -> u16 {
    read_u16(data, HDR_FREE_PTR)
}

fn page_insert(data: &mut [u8], record: &[u8]) -> Option<u16> {
    let num_slots = page_num_slots(data);
    let free_ptr = page_free_ptr(data) as usize;
    let dir_end = HEADER_BYTES + (num_slots as usize + 1) * SLOT_BYTES;

    if free_ptr < dir_end + record.len() {
        return None;
    }

    let new_free_ptr = free_ptr - record.len();
    data[new_free_ptr..free_ptr].copy_from_slice(record);

    let slot_off = slot_dir_offset(num_slots);
    write_u16(data, slot_off, new_free_ptr as u16);
    write_u16(data, slot_off + 2, record.len() as u16);

    write_u16(data, HDR_NUM_SLOTS, num_slots + 1);
    write_u16(data, HDR_FREE_PTR, new_free_ptr as u16);

    Some(num_slots)
}

fn page_get(data: &[u8], slot: u16) -> Option<&[u8]> {
    if slot >= page_num_slots(data) {
        return None;
    }
    let slot_off = slot_dir_offset(slot);
    let offset = read_u16(data, slot_off) as usize;
    let length = read_u16(data, slot_off + 2) as usize;
    if length == 0 {
        return None;
    }
    Some(&data[offset..offset + length])
}

pub struct TableHeap {
    pub first_page_id: u32,
}

const NEXT_PAGE_BYTES: usize = 4;

fn dp_next(data: &[u8]) -> u32 {
    u32::from_le_bytes(data[0..4].try_into().unwrap())
}

fn dp_set_next(data: &mut [u8], next: u32) {
    data[0..4].copy_from_slice(&next.to_le_bytes());
}

fn dp_slotted(data: &[u8]) -> &[u8] {
    &data[NEXT_PAGE_BYTES..]
}

fn dp_slotted_mut(data: &mut [u8]) -> &mut [u8] {
    &mut data[NEXT_PAGE_BYTES..]
}

impl TableHeap {
    pub fn create(bp: &mut BufferPool) -> io::Result<Self> {
        let (page_id, fi) = bp.new_page()?;
        let data = bp.page_mut(fi).data.as_mut();
        dp_set_next(data, u32::MAX);
        init_page(dp_slotted_mut(data));
        bp.unpin(page_id, true);
        Ok(TableHeap { first_page_id: page_id })
    }

    pub fn open(first_page_id: u32) -> Self {
        TableHeap { first_page_id }
    }

    pub fn insert(&self, row: &Row, bp: &mut BufferPool) -> io::Result<RowId> {
        let record = row.serialize();
        let mut cur_id = self.first_page_id;

        loop {
            let fi = bp.fetch_page(cur_id)?;
            let next_id = dp_next(bp.page(fi).data.as_ref());

            let slot = {
                let data = bp.page_mut(fi).data.as_mut();
                page_insert(dp_slotted_mut(data), &record)
            };

            if let Some(slot) = slot {
                bp.unpin(cur_id, true);
                return Ok((cur_id, slot));
            }

            bp.unpin(cur_id, false);

            if next_id == u32::MAX {
                let (new_id, new_fi) = bp.new_page()?;
                {
                    let data = bp.page_mut(new_fi).data.as_mut();
                    dp_set_next(data, u32::MAX);
                    init_page(dp_slotted_mut(data));
                    page_insert(dp_slotted_mut(data), &record);
                }
                bp.unpin(new_id, true);

                let fi2 = bp.fetch_page(cur_id)?;
                dp_set_next(bp.page_mut(fi2).data.as_mut(), new_id);
                bp.unpin(cur_id, true);

                return Ok((new_id, 0));
            }

            cur_id = next_id;
        }
    }

    /// Return every (non-deleted) row in the heap.
    pub fn scan(&self, schema: &Schema, bp: &mut BufferPool) -> io::Result<Vec<Row>> {
        Ok(self.scan_with_ids(schema, bp)?.into_iter().map(|(_, r)| r).collect())
    }

    /// Like scan, but also returns the RowId for each row.
    pub fn scan_with_ids(&self, schema: &Schema, bp: &mut BufferPool) -> io::Result<Vec<(RowId, Row)>> {
        let mut rows = Vec::new();
        let mut cur_id = self.first_page_id;

        loop {
            let fi = bp.fetch_page(cur_id)?;
            let (next_id, num_slots) = {
                let data = bp.page(fi).data.as_ref();
                let next = dp_next(data);
                let slots = page_num_slots(dp_slotted(data));
                (next, slots)
            };

            for slot in 0..num_slots {
                let maybe_row = {
                    let data = bp.page(fi).data.as_ref();
                    page_get(dp_slotted(data), slot)
                        .and_then(|bytes| Row::deserialize_partial(bytes, schema))
                };
                if let Some(mut r) = maybe_row {
                    while r.values.len() < schema.columns.len() {
                        r.values.push(crate::types::Value::Null);
                    }
                    rows.push(((cur_id, slot), r));
                }
            }

            bp.unpin(cur_id, false);

            if next_id == u32::MAX {
                break;
            }
            cur_id = next_id;
        }

        Ok(rows)
    }

    /// Mark a slot as deleted (tombstone: set length to 0 in slot directory).
    pub fn delete(&self, row_id: RowId, bp: &mut BufferPool) -> io::Result<()> {
        let (page_id, slot) = row_id;
        let fi = bp.fetch_page(page_id)?;
        {
            let data = bp.page_mut(fi).data.as_mut();
            let slotted = dp_slotted_mut(data);
            let num_slots = page_num_slots(slotted);
            if slot < num_slots {
                let slot_off = slot_dir_offset(slot);
                write_u16(slotted, slot_off + 2, 0);
            }
        }
        bp.unpin(page_id, true);
        Ok(())
    }

    /// Update a row in-place if the new serialised bytes fit; otherwise tombstone
    /// the old slot and insert the new row.
    pub fn update(&self, row_id: RowId, new_row: &Row, bp: &mut BufferPool) -> io::Result<RowId> {
        let (page_id, slot) = row_id;
        let new_bytes = new_row.serialize();

        let fits = {
            let fi = bp.fetch_page(page_id)?;
            let data = bp.page(fi).data.as_ref();
            let slotted = dp_slotted(data);
            let slot_off = slot_dir_offset(slot);
            let old_len = read_u16(slotted, slot_off + 2) as usize;
            bp.unpin(page_id, false);
            new_bytes.len() <= old_len
        };

        if fits {
            let fi = bp.fetch_page(page_id)?;
            {
                let data = bp.page_mut(fi).data.as_mut();
                let slotted = dp_slotted_mut(data);
                let slot_off = slot_dir_offset(slot);
                let offset = read_u16(slotted, slot_off) as usize;
                let old_len = read_u16(slotted, slot_off + 2) as usize;
                slotted[offset..offset + new_bytes.len()].copy_from_slice(&new_bytes);
                if new_bytes.len() < old_len {
                    for b in &mut slotted[offset + new_bytes.len()..offset + old_len] {
                        *b = 0;
                    }
                }
                write_u16(slotted, slot_off + 2, new_bytes.len() as u16);
            }
            bp.unpin(page_id, true);
            Ok(row_id)
        } else {
            self.delete(row_id, bp)?;
            self.insert(new_row, bp)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer_pool::BufferPool;
    use crate::disk_manager::DiskManager;
    use crate::schema::Column;
    use crate::types::{DataType, Value};
    use std::fs;

    fn make_bp(path: &str) -> BufferPool {
        let _ = fs::remove_file(path);
        let dm = DiskManager::new(path).unwrap();
        BufferPool::new(16, dm)
    }

    fn make_schema() -> Schema {
        Schema::new(vec![
            Column::new("id", DataType::Int),
            Column::new("name", DataType::Text),
        ])
    }

    #[test]
    fn test_update_larger_row_forces_reinsert() {
        // Update a row with more bytes than the original to trigger tombstone+reinsert.
        use crate::disk_manager::DiskManager;
        use crate::buffer_pool::BufferPool;
        use crate::schema::{Column, Schema};
        use crate::types::{DataType, Value};
        use crate::row::Row;
        let path = "/tmp/rustdb_ch12_reinsert.db";
        let _ = std::fs::remove_file(path);
        let dm = DiskManager::new(path).unwrap();
        let mut bp = BufferPool::new(16, dm);
        let schema = Schema::new(vec![Column::new("v", DataType::Text)]);
        let heap = TableHeap::create(&mut bp).unwrap();
        let row = Row::new(vec![Value::Text("hi".into())]);
        let rid = heap.insert(&row, &mut bp).unwrap();
        // Update with a much larger row to force reinsert
        let big_row = Row::new(vec![Value::Text("x".repeat(200))]);
        let new_rid = heap.update(rid, &big_row, &mut bp).unwrap();
        // RowId changes when row is moved
        assert_ne!(rid, new_rid, "larger row should get a new slot");
        let rows = heap.scan(&schema, &mut bp).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].values[0], Value::Text("x".repeat(200)));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn insert_and_scan() {
        let path = "/tmp/ch12_heap_test.db";
        let mut bp = make_bp(path);
        let schema = make_schema();
        let heap = TableHeap::create(&mut bp).unwrap();

        let r1 = Row::new(vec![Value::Int(1), Value::Text("Alice".into())]);
        let r2 = Row::new(vec![Value::Int(2), Value::Text("Bob".into())]);
        heap.insert(&r1, &mut bp).unwrap();
        heap.insert(&r2, &mut bp).unwrap();

        let rows = heap.scan(&schema, &mut bp).unwrap();
        assert_eq!(rows.len(), 2);

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn delete_marks_tombstone() {
        let path = "/tmp/ch12_delete_test.db";
        let mut bp = make_bp(path);
        let schema = make_schema();
        let heap = TableHeap::create(&mut bp).unwrap();

        let row = Row::new(vec![Value::Int(1), Value::Text("Alice".into())]);
        let rid = heap.insert(&row, &mut bp).unwrap();
        heap.delete(rid, &mut bp).unwrap();

        let rows = heap.scan(&schema, &mut bp).unwrap();
        assert_eq!(rows.len(), 0);

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn update_row() {
        let path = "/tmp/ch12_update_test.db";
        let mut bp = make_bp(path);
        let schema = make_schema();
        let heap = TableHeap::create(&mut bp).unwrap();

        let row = Row::new(vec![Value::Int(1), Value::Text("Alice".into())]);
        let rid = heap.insert(&row, &mut bp).unwrap();

        let new_row = Row::new(vec![Value::Int(1), Value::Text("Alicia".into())]);
        heap.update(rid, &new_row, &mut bp).unwrap();

        let rows = heap.scan(&schema, &mut bp).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].values[1], Value::Text("Alicia".into()));

        fs::remove_file(path).unwrap();
    }
}
