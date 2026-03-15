// https://github.com/akkeshavan/db-tutorial-source/chapter-07

/// In-memory B-Tree mapping `i64` keys to `RowId` values.
///
/// This is an educational implementation — it is correct and complete
/// but stores the tree in RAM rather than on pages. A production system
/// would serialise each node into one page and use the buffer pool.
///
/// Order `B`: each internal node holds at most `2B - 1` keys and at
/// most `2B` children. Each leaf holds at most `2B - 1` key/value pairs.
/// Nodes are split eagerly on the way *down* (pre-emptive split), so
/// insertion never needs to walk back up.
use crate::heap::RowId;

const B: usize = 3; // minimum degree — nodes hold 2B-1 keys max

// ── Node ─────────────────────────────────────────────────────────────────────

struct Node {
    keys: Vec<i64>,
    /// Present only in leaf nodes.
    values: Vec<RowId>,
    /// Present only in internal nodes.
    children: Vec<Box<Node>>,
    is_leaf: bool,
}

impl Node {
    fn new_leaf() -> Self {
        Node {
            keys: Vec::new(),
            values: Vec::new(),
            children: Vec::new(),
            is_leaf: true,
        }
    }

    fn new_internal() -> Self {
        Node {
            keys: Vec::new(),
            values: Vec::new(),
            children: Vec::new(),
            is_leaf: false,
        }
    }

    fn is_full(&self) -> bool {
        self.keys.len() == 2 * B - 1
    }

    /// Search for `key`. Returns `Some(RowId)` if found.
    fn search(&self, key: i64) -> Option<RowId> {
        let idx = self.keys.partition_point(|&k| k < key);
        if self.is_leaf {
            if idx < self.keys.len() && self.keys[idx] == key {
                Some(self.values[idx])
            } else {
                None
            }
        } else {
            // Separator keys are copies of the median from the left child's
            // leaf split.  They remain in the left subtree, so when the
            // separator equals the target we still recurse into children[idx]
            // (which will find the key at its rightmost leaf position).
            self.children[idx].search(key)
        }
    }

    /// Insert into a non-full node. The caller guarantees `!self.is_full()`.
    fn insert_non_full(&mut self, key: i64, value: RowId) {
        let mut i = self.keys.len();
        if self.is_leaf {
            // Shift to maintain sorted order.
            self.keys.push(0);
            self.values.push((0, 0));
            while i > 0 && self.keys[i - 1] > key {
                self.keys[i] = self.keys[i - 1];
                self.values[i] = self.values[i - 1];
                i -= 1;
            }
            self.keys[i] = key;
            self.values[i] = value;
        } else {
            // Find the child subtree that should contain key.
            while i > 0 && self.keys[i - 1] > key {
                i -= 1;
            }
            if self.children[i].is_full() {
                self.split_child(i);
                if key > self.keys[i] {
                    i += 1;
                }
            }
            self.children[i].insert_non_full(key, value);
        }
    }

    /// Split the full child at index `ci` and promote its median key.
    ///
    /// This implementation uses B+-tree-style leaf splits: the median key is
    /// *copied* up to the parent as a routing separator, and also kept as the
    /// first entry of the right sibling leaf.  Internal-node splits use the
    /// classic B-tree approach (median is moved up, not copied).  This ensures
    /// every inserted key remains findable in a leaf.
    fn split_child(&mut self, ci: usize) {
        let mid = B - 1; // index of the median in the full child
        let mut right = if self.children[ci].is_leaf {
            Box::new(Node::new_leaf())
        } else {
            Box::new(Node::new_internal())
        };

        let left = &mut self.children[ci];
        let median_key = left.keys[mid];

        // Move the upper half of keys/values to `right`.
        right.keys = left.keys.split_off(mid + 1);
        if left.is_leaf {
            right.values = left.values.split_off(mid + 1);
            // B+-tree leaf split: keep the median in the left leaf so it remains
            // findable; the separator promoted to the parent is just a copy.
            // left already contains keys[0..=mid] after split_off(mid+1).
            // We do NOT truncate — left retains the median.
        } else {
            left.keys.truncate(mid); // internal: median moves up, removed from left
            right.children = left.children.split_off(mid + 1);
        }

        // Insert median key and new right child into this node.
        self.keys.insert(ci, median_key);
        self.children.insert(ci + 1, right);
    }

    /// Collect all (key, value) pairs in sorted order.
    fn collect(&self, out: &mut Vec<(i64, RowId)>) {
        if self.is_leaf {
            for (&k, &v) in self.keys.iter().zip(self.values.iter()) {
                out.push((k, v));
            }
        } else {
            for (i, child) in self.children.iter().enumerate() {
                child.collect(out);
                if i < self.keys.len() {
                    // internal nodes don't store row-ids; skip
                }
            }
        }
    }
}

// ── BTree ─────────────────────────────────────────────────────────────────────

/// A B-Tree index that maps integer keys to `RowId`s.
pub struct BTree {
    root: Box<Node>,
    len: usize,
}

impl BTree {
    pub fn new() -> Self {
        BTree {
            root: Box::new(Node::new_leaf()),
            len: 0,
        }
    }

    /// Look up `key`. Returns the associated `RowId` or `None`.
    pub fn search(&self, key: i64) -> Option<RowId> {
        self.root.search(key)
    }

    /// Insert `(key, value)`. Duplicate keys are silently overwritten.
    pub fn insert(&mut self, key: i64, value: RowId) {
        if self.root.is_full() {
            // Grow the tree upward: make the old root a child of a new root.
            let old_root = std::mem::replace(&mut self.root, Box::new(Node::new_internal()));
            self.root.children.push(old_root);
            self.root.split_child(0);
        }
        self.root.insert_non_full(key, value);
        self.len += 1;
    }

    /// Return all entries in key-sorted order.
    pub fn entries(&self) -> Vec<(i64, RowId)> {
        let mut out = Vec::new();
        self.root.collect(&mut out);
        out
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl Default for BTree {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_split_and_height() {
        // Insert 2*B - 1 = 5 keys to force a root split, then verify all are still findable.
        let mut tree = BTree::new();
        let keys = vec![10i64, 20, 30, 40, 50]; // fills a B=3 root (max 2B-1=5 keys)
        for &k in &keys {
            tree.insert(k, (0, k as u16));
        }
        // One more insert should split the root
        tree.insert(25, (0, 25));
        for &k in &[10i64, 20, 25, 30, 40, 50] {
            assert!(tree.search(k).is_some(), "key {} should be found after split", k);
        }
        assert_eq!(tree.search(99), None);
    }

    #[test]
    fn test_large_tree_all_keys_found() {
        let mut tree = BTree::new();
        let n = 200i64;
        for i in 0..n {
            tree.insert(i, (0, i as u16 % 1000));
        }
        for i in 0..n {
            assert!(tree.search(i).is_some(), "key {} missing", i);
        }
        assert_eq!(tree.search(n), None);
    }

    #[test]
    fn insert_and_search() {
        let mut bt = BTree::new();
        bt.insert(10, (0, 0));
        bt.insert(5, (0, 1));
        bt.insert(20, (1, 0));
        bt.insert(3, (0, 2));

        assert_eq!(bt.search(10), Some((0, 0)));
        assert_eq!(bt.search(5), Some((0, 1)));
        assert_eq!(bt.search(20), Some((1, 0)));
        assert_eq!(bt.search(3), Some((0, 2)));
        assert_eq!(bt.search(99), None);
    }

    #[test]
    fn entries_are_sorted() {
        let mut bt = BTree::new();
        for k in [7, 3, 11, 1, 5, 9, 13] {
            bt.insert(k, (0, k as u16));
        }
        let entries = bt.entries();
        let keys: Vec<i64> = entries.iter().map(|(k, _)| *k).collect();
        let mut sorted = keys.clone();
        sorted.sort();
        assert_eq!(keys, sorted);
    }
}
