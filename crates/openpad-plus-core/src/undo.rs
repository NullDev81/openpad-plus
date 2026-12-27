use crate::wal::EditOp;

pub type NodeId = usize;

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
        }
    }

    pub fn current(&self) -> NodeId {
        self.current
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn can_undo(&self) -> bool {
        self.nodes[self.current].parent.is_some()
    }

    pub fn can_redo(&self) -> bool {
        !self.nodes[self.current].children.is_empty()
    }

    pub fn branches_from_current(&self) -> &[NodeId] {
        &self.nodes[self.current].children
    }

    pub fn node(&self, id: NodeId) -> Option<&UndoNode> {
        self.nodes.get(id)
    }

    /// Record a new edit branching from the current node and advance to it.
    pub fn record(&mut self, forward: EditOp, inverse: EditOp) -> NodeId {
        let new_id = self.nodes.len();
        let parent_id = self.current;
        self.nodes.push(UndoNode {
            parent: Some(parent_id),
            children: Vec::new(),
            active_child: None,
            forward: Some(forward),
            inverse: Some(inverse),
            forward_batch: None,
            inverse_batch: None,
        });
        let child_idx = self.nodes[parent_id].children.len();
        self.nodes[parent_id].children.push(new_id);
        self.nodes[parent_id].active_child = Some(child_idx);
        self.current = new_id;
        new_id
    }

    /// Record an atomic multi-op edit (e.g., replace selection, paste, Format JSON, Clear All)
    /// as a single undo node.
    pub fn record_batch(&mut self, forward: Vec<EditOp>, inverse: Vec<EditOp>) -> NodeId {
        let new_id = self.nodes.len();
        let parent_id = self.current;
        self.nodes.push(UndoNode {
            parent: Some(parent_id),
            children: Vec::new(),
            active_child: None,
            forward: None,
            inverse: None,
            forward_batch: Some(forward),
            inverse_batch: Some(inverse),
        });
        let child_idx = self.nodes[parent_id].children.len();
        self.nodes[parent_id].children.push(new_id);
        self.nodes[parent_id].active_child = Some(child_idx);
        self.current = new_id;
        new_id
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
                return true;
            }
            // Forward Delete at the same offset
            if byte_idx == *f_idx
                && *i_idx == *f_idx
                && let Some(new_len) = f_len.checked_add(len)
            {
                *f_len = new_len;
                i_text.push_str(removed);
                return true;
            }
        }
        false
    }

    /// Move to the parent node and return the inverse op to revert the edit.
    pub fn undo(&mut self) -> Option<EditOp> {
        let cur_id = self.current;
        let parent_id = self.nodes[cur_id].parent?;
        let inverse = self.nodes[cur_id].inverse.clone()?;

        if let Some(pos) = self.nodes[parent_id]
            .children
            .iter()
            .position(|&id| id == cur_id)
        {
            self.nodes[parent_id].active_child = Some(pos);
        }
        self.current = parent_id;
        Some(inverse)
    }

    /// Move to the parent node and return all inverse ops (supports single and batch nodes).
    pub fn undo_ops(&mut self) -> Option<Vec<EditOp>> {
        let cur_id = self.current;
        let parent_id = self.nodes[cur_id].parent?;
        let ops = self.nodes[cur_id].inverse_ops()?;

        if let Some(pos) = self.nodes[parent_id]
            .children
            .iter()
            .position(|&id| id == cur_id)
        {
            self.nodes[parent_id].active_child = Some(pos);
        }
        self.current = parent_id;
        Some(ops)
    }

    /// Move forward along the active child branch (or most recent branch).
    pub fn redo(&mut self) -> Option<EditOp> {
        let children_len = self.nodes[self.current].children.len();
        if children_len == 0 {
            return None;
        }
        let branch_idx = self.nodes[self.current]
            .active_child
            .filter(|&idx| idx < children_len)
            .unwrap_or(children_len - 1);
        self.redo_branch(branch_idx)
    }

    /// Move forward along the active child branch and return all forward ops.
    pub fn redo_ops(&mut self) -> Option<Vec<EditOp>> {
        let children_len = self.nodes[self.current].children.len();
        if children_len == 0 {
            return None;
        }
        let branch_idx = self.nodes[self.current]
            .active_child
            .filter(|&idx| idx < children_len)
            .unwrap_or(children_len - 1);
        self.redo_branch_ops(branch_idx)
    }

    /// Move forward along a specific branch index from the current node.
    pub fn redo_branch(&mut self, branch_idx: usize) -> Option<EditOp> {
        let child_id = *self.nodes[self.current].children.get(branch_idx)?;
        let forward = self.nodes[child_id].forward.clone()?;
        self.nodes[self.current].active_child = Some(branch_idx);
        self.current = child_id;
        Some(forward)
    }

    /// Move forward along a specific branch index and return all forward ops.
    pub fn redo_branch_ops(&mut self, branch_idx: usize) -> Option<Vec<EditOp>> {
        let child_id = *self.nodes[self.current].children.get(branch_idx)?;
        let ops = self.nodes[child_id].forward_ops()?;
        self.nodes[self.current].active_child = Some(branch_idx);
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
}
