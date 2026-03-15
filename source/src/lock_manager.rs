/// Table-level lock manager.
///
/// Implements a simplified Two-Phase Locking (2PL) protocol at table
/// granularity. In a production database this would be row-level, but
/// table-level locking is sufficient to demonstrate 2PL and prevent the
/// classic isolation anomalies for tutorial purposes.
///
/// Lock compatibility matrix:
///
/// ```text
///                  Requested
///              Shared   Exclusive
/// Held  Shared    ✓         ✗
///    Exclusive    ✗         ✗
/// ```
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq)]
pub enum LockMode {
    Shared,
    Exclusive,
}

/// The lock manager tracks which transactions hold which locks.
///
/// `held` maps each table name to a list of `(txn_id, mode)` pairs.
pub struct LockManager {
    held: HashMap<String, Vec<(u64, LockMode)>>,
}

impl LockManager {
    pub fn new() -> Self {
        LockManager {
            held: HashMap::new(),
        }
    }

    /// Try to acquire `mode` lock on `table` for `txn_id`.
    ///
    /// Returns `Ok(())` if the lock is granted immediately.
    /// Returns `Err(String)` if the lock conflicts with a lock held by another
    /// transaction (in a real implementation this would block; here we return
    /// an error to keep the tutorial code single-threaded and simple).
    pub fn acquire(&mut self, table: &str, txn_id: u64, mode: LockMode) -> Result<(), String> {
        let holders = self.held.entry(table.to_string()).or_default();

        // Check for conflicts with other transactions.
        for (holder_txn, holder_mode) in holders.iter() {
            if *holder_txn == txn_id {
                // Same transaction — upgrade or re-acquire is fine.
                continue;
            }
            if !Self::is_compatible(holder_mode, &mode) {
                return Err(format!(
                    "lock conflict on '{}': txn {} holds {:?}, txn {} requested {:?}",
                    table, holder_txn, holder_mode, txn_id, mode
                ));
            }
        }

        // Check if this txn already holds this lock (avoid duplicates).
        let already = holders.iter().any(|(t, _)| *t == txn_id);
        if !already {
            holders.push((txn_id, mode));
        } else {
            // Upgrade: replace with the stronger lock mode if needed.
            for entry in holders.iter_mut() {
                if entry.0 == txn_id {
                    if mode == LockMode::Exclusive {
                        entry.1 = LockMode::Exclusive;
                    }
                    break;
                }
            }
        }
        Ok(())
    }

    /// Release all locks held by `txn_id`.
    pub fn release_all(&mut self, txn_id: u64) {
        for holders in self.held.values_mut() {
            holders.retain(|(t, _)| *t != txn_id);
        }
    }

    /// Returns true if `requested` is compatible with an already-`held` lock.
    pub fn is_compatible(existing: &LockMode, requested: &LockMode) -> bool {
        matches!(
            (existing, requested),
            (LockMode::Shared, LockMode::Shared)
        )
    }
}

impl Default for LockManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_shared_compatible() {
        let mut lm = LockManager::new();
        lm.acquire("users", 1, LockMode::Shared).unwrap();
        lm.acquire("users", 2, LockMode::Shared).unwrap();
    }

    #[test]
    fn exclusive_exclusive_conflict() {
        let mut lm = LockManager::new();
        lm.acquire("users", 1, LockMode::Exclusive).unwrap();
        let result = lm.acquire("users", 2, LockMode::Exclusive);
        assert!(result.is_err(), "exclusive+exclusive should conflict");
    }

    #[test]
    fn release_clears_locks() {
        let mut lm = LockManager::new();
        lm.acquire("users", 1, LockMode::Exclusive).unwrap();
        lm.release_all(1);
        lm.acquire("users", 2, LockMode::Exclusive).unwrap();
    }
}
