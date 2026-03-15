/// Slotted-page heap storage for table rows.
///
/// Page layout (all multi-byte integers are little-endian):
///
/// ```text
/// Byte 0-1:   num_slots  (u16)  — total slots ever written
/// Byte 2-3:   free_ptr   (u16)  — offset of the next free byte (grows downward)
/// Byte 4+:    slot directory, 4 bytes per slot:
///               [offset: u16][length: u16]
///               length == 0  means the slot was deleted
/// ... (gap) ...
/// <data grows from page end toward front>
/// ```
///
/// Rows are appended to the *end* of the page data area and the slot
/// directory grows from the *start*. The invariant `free_ptr >= dir_end`
/// is maintained; insertion fails when there is no room.
use std::io;

use crate::buffer_pool::BufferPool;
use crate::page::PAGE_SIZE;
use crate::row::Row;
use crate::schema::Schema;

/// (page_id, slot_index) uniquely identifies a stored row.
pub type RowId = (u32, u16);

const HDR_NUM_SLOTS: usize = 0; // u16
const HDR_FREE_PTR: usize = 2;  // u16
const HEADER_BYTES: usize = 4;
const SLOT_BYTES: usize = 4; // offset(u16) + length(u16)

// ── low-level page helpers ────────────────────────────────────────────────────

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

/// Initialise a blank page as an empty slotted page.
fn init_page(data: &mut [u8]) {
    write_u16(data, HDR_NUM_SLOTS, 0);
    write_u16(data, HDR_FREE_PTR, PAGE_SIZE as u16);
}

fn page_num_slots(data: &[u8]) -> u16 {
    read_u16(data, HDR_NUM_SLOTS)
}

fn page_free_ptr(data: &[u8]) -> u16 {
    read_u16(data, HDR_FREE_PTR)
}

/// Try to append `record` to the page. Returns the slot index on success.
fn page_insert(data: &mut [u8], record: &[u8]) -> Option<u16> {
    let num_slots = page_num_slots(data);
    let free_ptr = page_free_ptr(data) as usize;
    let dir_end = HEADER_BYTES + (num_slots as usize + 1) * SLOT_BYTES;

    if free_ptr < dir_end + record.len() {
        return None; // page full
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

/// Read the record at `slot` from `data`, returning the raw bytes.
fn page_get(data: &[u8], slot: u16) -> Option<&[u8]> {
    if slot >= page_num_slots(data) {
        return None;
    }
    let slot_off = slot_dir_offset(slot);
    let offset = read_u16(data, slot_off) as usize;
    let length = read_u16(data, slot_off + 2) as usize;
    if length == 0 {
        return None; // deleted
    }
    Some(&data[offset..offset + length])
}

// ── TableHeap ────────────────────────────────────────────────────────────────

/// A linked list of slotted pages that stores all rows for one table.
///
/// The very first page (the "header page") stores a single u32 at byte 0
/// pointing to the id of the last data page. All other pages begin with
/// a 4-byte "next page" pointer (u32, 0xFFFF_FFFF = no next page) followed
/// by the slotted-page layout.
pub struct TableHeap {
    pub first_page_id: u32,
}

// Data-page layout: bytes 0-3 = next_page_id (u32, LE); bytes 4.. = slotted page.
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
    /// Create a brand-new heap (one empty data page).
    pub fn create(bp: &mut BufferPool) -> io::Result<Self> {
        let (page_id, fi) = bp.new_page()?;
        let data = bp.page_mut(fi).data.as_mut();
        dp_set_next(data, u32::MAX); // no next page
        init_page(dp_slotted_mut(data));
        bp.unpin(page_id, true);
        Ok(TableHeap {
            first_page_id: page_id,
        })
    }

    /// Re-open an existing heap whose first page is `first_page_id`.
    pub fn open(first_page_id: u32) -> Self {
        TableHeap { first_page_id }
    }

    /// Append a row to the heap. Returns the `RowId` where it was stored.
    pub fn insert(&self, row: &Row, bp: &mut BufferPool) -> io::Result<RowId> {
        let record = row.serialize();
        let mut cur_id = self.first_page_id;

        loop {
            let fi = bp.fetch_page(cur_id)?;
            let next_id = dp_next(bp.page(fi).data.as_ref());

            // Try to insert into this page.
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
                // Allocate a new data page and link it.
                let (new_id, new_fi) = bp.new_page()?;
                {
                    let data = bp.page_mut(new_fi).data.as_mut();
                    dp_set_next(data, u32::MAX);
                    init_page(dp_slotted_mut(data));
                    page_insert(dp_slotted_mut(data), &record);
                    // The slot index is 0 on the fresh page.
                }
                bp.unpin(new_id, true);

                // Update the previous page's next pointer.
                let fi2 = bp.fetch_page(cur_id)?;
                dp_set_next(bp.page_mut(fi2).data.as_mut(), new_id);
                bp.unpin(cur_id, true);

                return Ok((new_id, 0));
            }

            cur_id = next_id;
        }
    }

    /// Return every (non-deleted) row in the heap.
    /// If the schema has more columns than the serialised row (due to ALTER TABLE
    /// ADD COLUMN), the missing trailing values are padded with `Value::Null`.
    pub fn scan(&self, schema: &Schema, bp: &mut BufferPool) -> io::Result<Vec<Row>> {
        Ok(self.scan_with_ids(schema, bp)?.into_iter().map(|(_, r)| r).collect())
    }

    /// Like `scan`, but also returns the `RowId` for each row.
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
                    // Pad missing columns with Null (for ALTER TABLE ADD COLUMN).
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
                // Set length to 0 (tombstone), leave offset as-is.
                write_u16(slotted, slot_off + 2, 0);
            }
        }
        bp.unpin(page_id, true);
        Ok(())
    }

    /// Update a row in-place if the new serialised bytes fit; otherwise tombstone
    /// the old slot and insert the new row.
    /// Returns the new RowId (may differ from old if the row was moved).
    pub fn update(&self, row_id: RowId, new_row: &Row, bp: &mut BufferPool) -> io::Result<RowId> {
        let (page_id, slot) = row_id;
        let new_bytes = new_row.serialize();

        // Check if new bytes fit in the existing slot.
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
            // Overwrite in place.
            let fi = bp.fetch_page(page_id)?;
            {
                let data = bp.page_mut(fi).data.as_mut();
                let slotted = dp_slotted_mut(data);
                let slot_off = slot_dir_offset(slot);
                let offset = read_u16(slotted, slot_off) as usize;
                let old_len = read_u16(slotted, slot_off + 2) as usize;
                // Write new bytes; pad with zeros if shorter.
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
            // Tombstone the old slot and insert into a new slot.
            self.delete(row_id, bp)?;
            self.insert(new_row, bp)
        }
    }
}
