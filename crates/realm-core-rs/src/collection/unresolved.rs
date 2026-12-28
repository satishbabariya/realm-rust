//! The unresolved links of a `LnkLst` or `LnkSet`: those to a tombstone. The indices that callers
//! use do not count them. An index that does is a real one.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::bplustree::TreeRef;
use crate::bpt::Tree;
use crate::libstdcxx::VecCell;
use crate::lst::key::KeyE;

/// `ObjKey::is_unresolved()`
pub(crate) fn is_unresolved(key: i64) -> bool {
    key <= -2
}

/// `ObjCollectionBase::m_unresolved`: the real indices of the unresolved links, in order.
#[repr(transparent)]
pub struct Unresolved(VecCell<usize>);

impl Unresolved {
    pub(crate) const fn new() -> Self {
        Unresolved(VecCell::new())
    }

    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    pub(crate) fn clear(&self) {
        self.0.clear();
    }

    /// Frees the memory. There are then no indices.
    pub(crate) fn free(&self) {
        self.0.free();
    }

    pub(crate) fn copy_from(&self, other: &Self) {
        self.0.copy_from(&other.0); // Throws
    }

    /// `_impl::update_unresolved(m_unresolved, tree)`: finds the links again.
    ///
    /// # Safety
    /// `tree` must be null or a `BPlusTree<ObjKey>`.
    pub(crate) unsafe fn update(&self, tree: *const u8) {
        self.clear();
        if tree.is_null() {
            return;
        }
        // SAFETY: same contract. The function only uses its arguments.
        unsafe {
            let base = TreeRef::from_ptr(tree.cast_mut());
            if !base.is_attached() || !base.context_flag() {
                return;
            }
            Tree::<KeyE>::from_ptr(tree).for_each(|key, ndx| {
                if is_unresolved(key) {
                    self.0.push(ndx); // Throws
                }
            });
        }
    }

    /// `virtual2real(ndx)`
    pub(crate) fn to_real(&self, ndx: usize) -> usize {
        let mut real = ndx;
        for unresolved in self.0.iter() {
            if unresolved > real {
                break;
            }
            real += 1;
        }
        real
    }

    /// `real2virtual(ndx)`
    pub(crate) fn to_virtual(&self, ndx: usize) -> usize {
        ndx - self.0.iter().take_while(|&unresolved| unresolved < ndx).count()
    }
}
