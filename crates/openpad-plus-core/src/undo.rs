use crate::wal::EditOp;

pub type NodeId = usize;

pub const MAX_UNDO_NODES: usize = 2_000;
pub const MAX_UNDO_BYTES: usize = 32 * 1024 * 1024;

fn op_bytes(op: &EditOp) -> usize {
    match op {
        EditOp::Insert { text, .. } => text.len(),
        EditOp::Delete { .. } => 0,
    }
}

fn node_bytes(node: &UndoNode) -> usize {
    let f = node.forward.as_ref().map_or(0, op_bytes);
    let i = node.inverse.as_ref().map_or(0, op_bytes);
    let fb = node
        .forward_batch
        .as_ref()
        .map_or(0, |v| v.iter().map(op_bytes).sum());
    let ib = node
        .inverse_batch
        .as_ref()
        .map_or(0, |v| v.iter().map(op_bytes).sum());
    f.saturating_add(i).saturating_add(fb).saturating_add(ib)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoNode {
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub active_child: Option<usize>,
    pub forward: Option<EditOp>,
    pub inverse: Option<EditOp>,
    pub forward_batch: Option<Vec<EditOp>>,
    pub inverse_batch: Option<Vec<EditOp>>,
}

impl UndoNode {
    fn forward_ops(&self) -> Option<Vec<EditOp>> {
        if let Some(batch) = &self.forward_batch {
            Some(batch.clone())
        } else {
            self.forward.clone().map(|op| vec![op])
        }
    }

    fn inverse_ops(&self) -> Option<Vec<EditOp>> {
        if let Some(batch) = &self.inverse_batch {
            Some(batch.clone())
        } else {
            self.inverse.clone().map(|op| vec![op])
        }
    }
}

/// Branching undo tree storing `EditOp` deltas and their inverses.
///
/// Undoing and performing a new edit appends a new branch from the current node
/// instead of discarding previously undone history.
#[derive(Debug, Clone)]
pub struct UndoTree {
    nodes: Vec<UndoNode>,
    current: NodeId,
    total_bytes: usize,
}

impl Default for UndoTree {
    fn default() -> Self {
        Self::new()
    }
}

impl UndoTree {
    pub fn new() -> Self {
        let root = UndoNode {
            parent: None,
            children: Vec::new(),
            active_child: None,
            forward: None,
            inverse: None,
            forward_batch: None,
            inverse_batch: None,
        };
        Self {
            nodes: vec![root],
            current: 0,
            total_bytes: 0,
        }
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn current(&self) -> NodeId {
        self.current
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn can_undo(&self) -> bool {
        self.nodes
            .get(self.current)
            .is_some_and(|n| n.parent.is_some())
    }

    pub fn can_redo(&self) -> bool {
        self.nodes
            .get(self.current)
            .is_some_and(|n| !n.children.is_empty())
    }

    pub fn branches_from_current(&self) -> &[NodeId] {
        self.nodes
            .get(self.current)
            .map_or(&[], |n| n.children.as_slice())
    }

    pub fn node(&self, id: NodeId) -> Option<&UndoNode> {
        self.nodes.get(id)
    }

    fn prune_if_needed(&mut self) {
        if self.nodes.len() <= MAX_UNDO_NODES && self.total_bytes <= MAX_UNDO_BYTES {
            return;
        }
        let max_keep_nodes = MAX_UNDO_NODES / 2;
        let max_keep_bytes = MAX_UNDO_BYTES / 2;
        let mut chain_rev = Vec::new();
        let mut kept_bytes = 0usize;
        let mut cursor = Some(self.current);
        let mut steps = 0usize;

        while let Some(id) = cursor
            && steps < self.nodes.len()
        {
            steps += 1;
            let Some(node) = self.nodes.get(id) else {
                break;
            };
            if node.parent.is_none() {
                break;
            }
            let nb = node_bytes(node);
            if !chain_rev.is_empty()
                && (chain_rev.len() >= max_keep_nodes
                    || kept_bytes.saturating_add(nb) > max_keep_bytes)
            {
                break;
            }
            kept_bytes = kept_bytes.saturating_add(nb);
            chain_rev.push(node.clone());
            cursor = node.parent;
        }

        let root = UndoNode {
            parent: None,
            children: Vec::new(),
            active_child: None,
            forward: None,
            inverse: None,
            forward_batch: None,
            inverse_batch: None,
        };
        let mut compacted = Vec::with_capacity(chain_rev.len() + 1);
        compacted.push(root);
        for (i, mut node) in chain_rev.into_iter().rev().enumerate() {
            let parent_id = i;
            let new_id = i + 1;
            node.parent = Some(parent_id);
            node.children.clear();
            node.active_child = None;
            if let Some(parent) = compacted.get_mut(parent_id) {
                parent.children.push(new_id);
                parent.active_child = Some(0);
            }
            compacted.push(node);
        }
        self.current = compacted.len().saturating_sub(1);
        self.nodes = compacted;
        self.total_bytes = kept_bytes;
    }

    /// Record a new edit branching from the current node and advance to it.
    pub fn record(&mut self, forward: EditOp, inverse: EditOp) -> NodeId {
        let new_id = self.nodes.len();
        let parent_id = self.current;
        let node = UndoNode {
            parent: Some(parent_id),
            children: Vec::new(),
            active_child: None,
            forward: Some(forward),
            inverse: Some(inverse),
            forward_batch: None,
            inverse_batch: None,
        };
        self.total_bytes = self.total_bytes.saturating_add(node_bytes(&node));
        self.nodes.push(node);
        if let Some(parent) = self.nodes.get_mut(parent_id) {
            let child_idx = parent.children.len();
            parent.children.push(new_id);
            parent.active_child = Some(child_idx);
        }
        self.current = new_id;
        self.prune_if_needed();
        self.current
    }

    /// Record an atomic multi-op edit (e.g., replace selection, paste, Format JSON, Clear All)
    /// as a single undo node.
    pub fn record_batch(&mut self, forward: Vec<EditOp>, inverse: Vec<EditOp>) -> NodeId {
        let new_id = self.nodes.len();
        let parent_id = self.current;
        let node = UndoNode {
            parent: Some(parent_id),
            children: Vec::new(),
            active_child: None,
            forward: None,
            inverse: None,
            forward_batch: Some(forward),
            inverse_batch: Some(inverse),
        };
        self.total_bytes = self.total_bytes.saturating_add(node_bytes(&node));
        self.nodes.push(node);
        if let Some(parent) = self.nodes.get_mut(parent_id) {
            let child_idx = parent.children.len();
            parent.children.push(new_id);
            parent.active_child = Some(child_idx);
        }
        self.current = new_id;
        self.prune_if_needed();
        self.current
    }

    /// Attempts to coalesce a contiguous single-character insert into the current node.
    pub fn try_coalesce_insert(&mut self, byte_idx: usize, s: &str) -> bool {
        let Some(node) = self.nodes.get_mut(self.current) else {
            return false;
        };
        if node.forward_batch.is_some() || !node.children.is_empty() {
            return false;
        }
        if let (
            Some(EditOp::Insert {
                byte_idx: f_idx,
                text: f_text,
            }),
            Some(EditOp::Delete {
                byte_idx: i_idx,
                len: i_len,
            }),
        ) = (&mut node.forward, &mut node.inverse)
            && f_idx.checked_add(f_text.len()) == Some(byte_idx)
            && *i_idx == *f_idx
            && *i_len == f_text.len()
            && let Some(new_len) = i_len.checked_add(s.len())
        {
            f_text.push_str(s);
            *i_len = new_len;
            self.total_bytes = self.total_bytes.saturating_add(s.len());
            self.prune_if_needed();
            return true;
        }
        false
    }

    /// Attempts to coalesce a contiguous single-character delete (Backspace or Delete)
    /// into the current node.
    pub fn try_coalesce_delete(&mut self, byte_idx: usize, len: usize, removed: &str) -> bool {
        let Some(node) = self.nodes.get_mut(self.current) else {
            return false;
        };
        if node.forward_batch.is_some() || !node.children.is_empty() {
            return false;
        }
        if let (
            Some(EditOp::Delete {
                byte_idx: f_idx,
                len: f_len,
            }),
            Some(EditOp::Insert {
                byte_idx: i_idx,
                text: i_text,
            }),
        ) = (&mut node.forward, &mut node.inverse)
        {
            // Backspace moving leftwards
            if byte_idx.checked_add(len) == Some(*f_idx)
                && *i_idx == *f_idx
                && let Some(new_len) = f_len.checked_add(len)
            {
                *f_idx = byte_idx;
                *f_len = new_len;
                *i_idx = byte_idx;
                i_text.insert_str(0, removed);
                self.total_bytes = self.total_bytes.saturating_add(removed.len());
                self.prune_if_needed();
                return true;
            }
            // Forward Delete at the same offset
            if byte_idx == *f_idx
                && *i_idx == *f_idx
                && let Some(new_len) = f_len.checked_add(len)
            {
                *f_len = new_len;
                i_text.push_str(removed);
                self.total_bytes = self.total_bytes.saturating_add(removed.len());
                self.prune_if_needed();
                return true;
            }
        }
        false
    }

    /// Move to the parent node and return the inverse op to revert the edit.
    pub fn undo(&mut self) -> Option<EditOp> {
        let cur_id = self.current;
        let (parent_id, inverse) = {
            let cur = self.nodes.get(cur_id)?;
            (cur.parent?, cur.inverse.clone()?)
        };
        if let Some(parent) = self.nodes.get_mut(parent_id)
            && let Some(pos) = parent.children.iter().position(|&id| id == cur_id)
        {
            parent.active_child = Some(pos);
        }
        self.current = parent_id;
        Some(inverse)
    }

    /// Move to the parent node and return all inverse ops (supports single and batch nodes).
    pub fn undo_ops(&mut self) -> Option<Vec<EditOp>> {
        let cur_id = self.current;
        let (parent_id, ops) = {
            let cur = self.nodes.get(cur_id)?;
            (cur.parent?, cur.inverse_ops()?)
        };
        if let Some(parent) = self.nodes.get_mut(parent_id)
            && let Some(pos) = parent.children.iter().position(|&id| id == cur_id)
        {
            parent.active_child = Some(pos);
        }
        self.current = parent_id;
        Some(ops)
    }

    /// Move forward along the active child branch (or most recent branch).
    pub fn redo(&mut self) -> Option<EditOp> {
        let cur = self.nodes.get(self.current)?;
        let children_len = cur.children.len();
        if children_len == 0 {
            return None;
        }
        let branch_idx = cur
            .active_child
            .filter(|&idx| idx < children_len)
            .unwrap_or(children_len - 1);
        self.redo_branch(branch_idx)
    }

    /// Move forward along the active child branch and return all forward ops.
    pub fn redo_ops(&mut self) -> Option<Vec<EditOp>> {
        let cur = self.nodes.get(self.current)?;
        let children_len = cur.children.len();
        if children_len == 0 {
            return None;
        }
        let branch_idx = cur
            .active_child
            .filter(|&idx| idx < children_len)
            .unwrap_or(children_len - 1);
        self.redo_branch_ops(branch_idx)
    }

    /// Move forward along a specific branch index from the current node.
    pub fn redo_branch(&mut self, branch_idx: usize) -> Option<EditOp> {
        let child_id = *self.nodes.get(self.current)?.children.get(branch_idx)?;
        let forward = self.nodes.get(child_id)?.forward.clone()?;
        if let Some(cur) = self.nodes.get_mut(self.current) {
            cur.active_child = Some(branch_idx);
        }
        self.current = child_id;
        Some(forward)
    }

    /// Move forward along a specific branch index and return all forward ops.
    pub fn redo_branch_ops(&mut self, branch_idx: usize) -> Option<Vec<EditOp>> {
        let child_id = *self.nodes.get(self.current)?.children.get(branch_idx)?;
        let ops = self.nodes.get(child_id)?.forward_ops()?;
        if let Some(cur) = self.nodes.get_mut(self.current) {
            cur.active_child = Some(branch_idx);
        }
        self.current = child_id;
        Some(ops)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ins(byte_idx: usize, text: &str) -> EditOp {
        EditOp::Insert {
            byte_idx,
            text: text.to_owned(),
        }
    }

    fn del(byte_idx: usize, len: usize) -> EditOp {
        EditOp::Delete { byte_idx, len }
    }

    #[test]
    fn linear_undo_redo() {
        let mut tree = UndoTree::new();
        assert!(!tree.can_undo());
        assert!(!tree.can_redo());

        tree.record(ins(0, "hi"), del(0, 2));
        tree.record(ins(2, "!"), del(2, 1));
        assert_eq!(tree.node_count(), 3);
        assert!(tree.can_undo());
        assert!(!tree.can_redo());

        assert_eq!(tree.undo(), Some(del(2, 1)));
        assert_eq!(tree.undo(), Some(del(0, 2)));
        assert_eq!(tree.undo(), None);
        assert!(tree.can_redo());

        assert_eq!(tree.redo(), Some(ins(0, "hi")));
        assert_eq!(tree.redo(), Some(ins(2, "!")));
        assert_eq!(tree.redo(), None);
    }

    #[test]
    fn branching_preserves_history() {
        let mut tree = UndoTree::new();
        let n1 = tree.record(ins(0, "a"), del(0, 1));
        let branch_a = tree.record(ins(1, "b"), del(1, 1));

        assert_eq!(tree.undo(), Some(del(1, 1)));
        assert_eq!(tree.current(), n1);

        // Typing a new edit after undo creates a second branch rather than overwriting branch_a.
        let branch_b = tree.record(ins(1, "c"), del(1, 1));
        assert_ne!(branch_a, branch_b);
        assert_eq!(tree.node_count(), 4);

        assert_eq!(tree.undo(), Some(del(1, 1)));
        assert_eq!(tree.branches_from_current(), &[branch_a, branch_b]);

        // Default redo returns to the last active branch (branch_b).
        assert_eq!(tree.redo(), Some(ins(1, "c")));
        assert_eq!(tree.current(), branch_b);

        // Explicit branch switch restores branch_a.
        assert_eq!(tree.undo(), Some(del(1, 1)));
        assert_eq!(tree.redo_branch(0), Some(ins(1, "b")));
        assert_eq!(tree.current(), branch_a);

        // Subsequent undo/redo remembers branch_a as active.
        assert_eq!(tree.undo(), Some(del(1, 1)));
        assert_eq!(tree.redo(), Some(ins(1, "b")));
    }

    #[test]
    fn bounds_nodes_and_retained_bytes() {
        let mut tree = UndoTree::new();
        for i in 0..(MAX_UNDO_NODES + 200) {
            tree.record(ins(i, "x"), del(i, 1));
        }
        assert!(tree.node_count() <= MAX_UNDO_NODES);
        assert!(tree.can_undo());
        assert_eq!(tree.undo(), Some(del(MAX_UNDO_NODES + 199, 1)));

        let mut big_tree = UndoTree::new();
        let chunk = "a".repeat(2 * 1024 * 1024);
        for _ in 0..24 {
            big_tree.record(ins(0, &chunk), del(0, chunk.len()));
        }
        assert!(big_tree.total_bytes() <= MAX_UNDO_BYTES);
        assert!(big_tree.can_undo());
        assert_eq!(big_tree.undo(), Some(del(0, chunk.len())));
    }
}
