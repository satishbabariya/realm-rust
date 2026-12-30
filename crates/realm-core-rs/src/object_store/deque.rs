//! The `std::deque` that a realm has its asynchronous writes in.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::cxx::{operator_delete, operator_new};
use crate::query::inline::{rd, wr};

/// Runs its closure when dropped, which a guard is only on unwind (the
/// normal path forgets it).
struct OnUnwind<F: FnMut()>(F);
impl<F: FnMut()> Drop for OnUnwind<F> {
    fn drop(&mut self) {
        (self.0)()
    }
}

const DQ_MAP: usize = 0;
const DQ_MAP_SIZE: usize = 8;
const DQ_START: usize = 16;
const DQ_FINISH: usize = 48;
const IT_CUR: usize = 0;
const IT_FIRST: usize = 8;
const IT_LAST: usize = 16;
const IT_NODE: usize = 24;

/// One deque instantiation: element size (`__deque_buf_size` gives the
/// elements per node) and the element destructor.
pub(super) struct Dq {
    elem: usize,
    destroy: unsafe fn(*mut u8),
}
impl Dq {
    fn per_node(&self) -> usize {
        if self.elem < 512 {
            512 / self.elem
        } else {
            1
        }
    }
    fn node_bytes(&self) -> usize {
        self.per_node() * self.elem
    }
    /// # Safety
    ///
    /// `it` points to a deque iterator; `node` to an entry of the deque's map whose node is allocated.
    unsafe fn set_node(&self, it: *mut u8, node: *mut *mut u8) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            wr(it, IT_NODE, node);
            let first = *node;
            wr(it, IT_FIRST, first);
            wr(it, IT_LAST, first.add(self.node_bytes()));
        }
    }
    /// `_M_initialize_map(0)`: an 8-slot map, then one node at slot 3.
    ///
    /// # Safety
    ///
    /// `d` is storage for a deque of this instantiation.
    pub(super) unsafe fn init(&self, d: *mut u8) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let map = operator_new(8 * 8) as *mut *mut u8;
            wr(d, DQ_MAP, map);
            wr(d, DQ_MAP_SIZE, 8usize);
            let nstart = map.add(3);
            let guard = OnUnwind(|| operator_delete(map as *mut u8, 64));
            *nstart = operator_new(self.node_bytes());
            core::mem::forget(guard);
            self.set_node(d.add(DQ_START), nstart);
            self.set_node(d.add(DQ_FINISH), nstart);
            wr(d, DQ_START + IT_CUR, *nstart);
            wr(d, DQ_FINISH + IT_CUR, *nstart);
        }
    }
    /// # Safety
    ///
    /// `d` points to a valid deque of this instantiation.
    pub(super) unsafe fn empty(&self, d: *const u8) -> bool {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            rd::<*mut u8>(d, DQ_START + IT_CUR) == rd::<*mut u8>(d, DQ_FINISH + IT_CUR)
        }
    }
    /// # Safety
    ///
    /// `d` points to a valid deque of this instantiation. It is not empty.
    pub(super) unsafe fn front(&self, d: *const u8) -> *mut u8 {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            rd(d, DQ_START + IT_CUR)
        }
    }
    /// `_M_reallocate_map(1, false)`
    ///
    /// # Safety
    ///
    /// `d` points to a valid deque of this instantiation.
    unsafe fn reallocate_map(&self, d: *mut u8) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let map: *mut *mut u8 = rd(d, DQ_MAP);
            let map_size: usize = rd(d, DQ_MAP_SIZE);
            let snode: *mut *mut u8 = rd(d, DQ_START + IT_NODE);
            let fnode: *mut *mut u8 = rd(d, DQ_FINISH + IT_NODE);
            let old_num = fnode.offset_from(snode) as usize + 1;
            let new_num = old_num + 1;
            let nstart;
            if map_size > 2 * new_num {
                nstart = map.add((map_size - new_num) / 2);
                core::ptr::copy(snode, nstart, old_num);
            } else {
                let new_size = map_size + map_size.max(1) + 2;
                let new_map = operator_new(new_size * 8) as *mut *mut u8;
                nstart = new_map.add((new_size - new_num) / 2);
                core::ptr::copy_nonoverlapping(snode, nstart, old_num);
                operator_delete(map as *mut u8, map_size * 8);
                wr(d, DQ_MAP, new_map);
                wr(d, DQ_MAP_SIZE, new_size);
            }
            let scur: *mut u8 = rd(d, DQ_START + IT_CUR);
            let fcur: *mut u8 = rd(d, DQ_FINISH + IT_CUR);
            self.set_node(d.add(DQ_START), nstart);
            self.set_node(d.add(DQ_FINISH), nstart.add(old_num - 1));
            wr(d, DQ_START + IT_CUR, scur);
            wr(d, DQ_FINISH + IT_CUR, fcur);
        }
    }
    /// `push_back(x)` of an element built in place by `build`.
    ///
    /// # Safety
    ///
    /// `d` points to a valid deque of this instantiation. `build` constructs one element in the slot it is given.
    pub(super) unsafe fn push_back(&self, d: *mut u8, build: &mut dyn FnMut(*mut u8)) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let cur: *mut u8 = rd(d, DQ_FINISH + IT_CUR);
            let last: *mut u8 = rd(d, DQ_FINISH + IT_LAST);
            if cur != last.sub(self.elem) {
                build(cur);
                wr(d, DQ_FINISH + IT_CUR, cur.add(self.elem));
                return;
            }
            // _M_push_back_aux
            let map: *mut *mut u8 = rd(d, DQ_MAP);
            let map_size: usize = rd(d, DQ_MAP_SIZE);
            let fnode: *mut *mut u8 = rd(d, DQ_FINISH + IT_NODE);
            if 2 > map_size - fnode.offset_from(map) as usize {
                self.reallocate_map(d);
            }
            let fnode: *mut *mut u8 = rd(d, DQ_FINISH + IT_NODE);
            let node = operator_new(self.node_bytes());
            *fnode.add(1) = node;
            {
                let nb = self.node_bytes();
                let guard = OnUnwind(|| operator_delete(node, nb));
                build(rd(d, DQ_FINISH + IT_CUR));
                core::mem::forget(guard);
            }
            self.set_node(d.add(DQ_FINISH), fnode.add(1));
            wr(d, DQ_FINISH + IT_CUR, node);
        }
    }
    /// `pop_front()`
    ///
    /// # Safety
    ///
    /// `d` points to a valid deque of this instantiation. It is not empty.
    pub(super) unsafe fn pop_front(&self, d: *mut u8) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let cur: *mut u8 = rd(d, DQ_START + IT_CUR);
            let last: *mut u8 = rd(d, DQ_START + IT_LAST);
            (self.destroy)(cur);
            if cur != last.sub(self.elem) {
                wr(d, DQ_START + IT_CUR, cur.add(self.elem));
                return;
            }
            let first: *mut u8 = rd(d, DQ_START + IT_FIRST);
            operator_delete(first, self.node_bytes());
            let snode: *mut *mut u8 = rd(d, DQ_START + IT_NODE);
            self.set_node(d.add(DQ_START), snode.add(1));
            wr(d, DQ_START + IT_CUR, *snode.add(1));
        }
    }
    /// `~deque()`: the elements (full middle nodes first), then every node,
    /// then the map.
    ///
    /// # Safety
    /// `d` points to a valid deque of this instantiation, not used again.
    pub(super) unsafe fn destroy(&self, d: *mut u8) {
        // SAFETY: the caller guarantees the deque.
        unsafe {
            let snode: *mut *mut u8 = rd(d, DQ_START + IT_NODE);
            let fnode: *mut *mut u8 = rd(d, DQ_FINISH + IT_NODE);
            let scur: *mut u8 = rd(d, DQ_START + IT_CUR);
            let slast: *mut u8 = rd(d, DQ_START + IT_LAST);
            let ffirst: *mut u8 = rd(d, DQ_FINISH + IT_FIRST);
            let fcur: *mut u8 = rd(d, DQ_FINISH + IT_CUR);
            let destroy_span = |mut a: *mut u8, b: *mut u8| {
                while a != b {
                    (self.destroy)(a);
                    a = a.add(self.elem);
                }
            };
            let mut n = snode.add(1);
            while n < fnode {
                destroy_span(*n, (*n).add(self.node_bytes()));
                n = n.add(1);
            }
            if snode != fnode {
                destroy_span(scur, slast);
                destroy_span(ffirst, fcur);
            } else {
                destroy_span(scur, fcur);
            }
            let mut n = snode;
            while n <= fnode {
                operator_delete(*n, self.node_bytes());
                n = n.add(1);
            }
            operator_delete(rd(d, DQ_MAP), rd::<usize>(d, DQ_MAP_SIZE) * 8);
        }
    }
    pub(super) const fn new(elem: usize, destroy: unsafe fn(*mut u8)) -> Self {
        Dq { elem, destroy }
    }
    /// `size()`
    ///
    /// # Safety
    ///
    /// `d` points to a valid deque of this instantiation.
    pub(super) unsafe fn size(&self, d: *const u8) -> usize {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let snode: *mut *mut u8 = rd(d, DQ_START + IT_NODE);
            let fnode: *mut *mut u8 = rd(d, DQ_FINISH + IT_NODE);
            let scur: *mut u8 = rd(d, DQ_START + IT_CUR);
            let slast: *mut u8 = rd(d, DQ_START + IT_LAST);
            let ffirst: *mut u8 = rd(d, DQ_FINISH + IT_FIRST);
            let fcur: *mut u8 = rd(d, DQ_FINISH + IT_CUR);
            // libstdc++ `operator-`: buffer_size * (nodes - 1) + (cur - first) + (last - cur).
            // With both ends in one node the `- 1` takes a whole node back off.
            let nodes = fnode.offset_from(snode);
            (self.per_node() as isize * (nodes - 1)
                + (fcur as isize - ffirst as isize) / self.elem as isize
                + (slast as isize - scur as isize) / self.elem as isize) as usize
        }
    }
    /// `begin()[i]`
    ///
    /// # Safety
    ///
    /// `d` points to a valid deque of this instantiation. `i < size`.
    pub(super) unsafe fn at(&self, d: *const u8, i: usize) -> *mut u8 {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let snode: *mut *mut u8 = rd(d, DQ_START + IT_NODE);
            let scur: *mut u8 = rd(d, DQ_START + IT_CUR);
            let sfirst: *mut u8 = rd(d, DQ_START + IT_FIRST);
            let off = i + (scur as usize - sfirst as usize) / self.elem;
            let per = self.per_node();
            (*snode.add(off / per)).add((off % per) * self.elem)
        }
    }
    /// `pop_back()`
    ///
    /// # Safety
    ///
    /// `d` points to a valid deque of this instantiation. It is not empty.
    pub(super) unsafe fn pop_back(&self, d: *mut u8) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let cur: *mut u8 = rd(d, DQ_FINISH + IT_CUR);
            let first: *mut u8 = rd(d, DQ_FINISH + IT_FIRST);
            if cur != first {
                let p = cur.sub(self.elem);
                wr(d, DQ_FINISH + IT_CUR, p);
                (self.destroy)(p);
                return;
            }
            // _M_pop_back_aux
            operator_delete(first, self.node_bytes());
            let fnode: *mut *mut u8 = rd(d, DQ_FINISH + IT_NODE);
            self.set_node(d.add(DQ_FINISH), fnode.sub(1));
            let p = rd::<*mut u8>(d, DQ_FINISH + IT_LAST).sub(self.elem);
            wr(d, DQ_FINISH + IT_CUR, p);
            (self.destroy)(p);
        }
    }
    /// `_M_erase(begin() + index)`: shift the shorter side over the erased
    /// element with `move_assign(dst, src)`, then pop that end.
    ///
    /// # Safety
    ///
    /// `d` points to a valid deque of this instantiation. `index < size`; `move_assign` move-assigns one element.
    pub(super) unsafe fn erase(&self, d: *mut u8, index: usize, move_assign: unsafe fn(*mut u8, *mut u8)) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let n = self.size(d);
            if index < (n >> 1) {
                let mut i = index;
                while i > 0 {
                    move_assign(self.at(d, i), self.at(d, i - 1));
                    i -= 1;
                }
                self.pop_front(d);
            } else {
                let mut i = index;
                while i + 1 < n {
                    move_assign(self.at(d, i), self.at(d, i + 1));
                    i += 1;
                }
                self.pop_back(d);
            }
        }
    }
    /// `clear()` (`_M_erase_at_end(begin())`): the elements (full middle
    /// nodes first), then every node but the first; `finish = start`.
    ///
    /// # Safety
    ///
    /// `d` points to a valid deque of this instantiation.
    pub(super) unsafe fn clear(&self, d: *mut u8) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let snode: *mut *mut u8 = rd(d, DQ_START + IT_NODE);
            let fnode: *mut *mut u8 = rd(d, DQ_FINISH + IT_NODE);
            let scur: *mut u8 = rd(d, DQ_START + IT_CUR);
            let slast: *mut u8 = rd(d, DQ_START + IT_LAST);
            let ffirst: *mut u8 = rd(d, DQ_FINISH + IT_FIRST);
            let fcur: *mut u8 = rd(d, DQ_FINISH + IT_CUR);
            let destroy_span = |mut a: *mut u8, b: *mut u8| {
                while a != b {
                    (self.destroy)(a);
                    a = a.add(self.elem);
                }
            };
            let mut n = snode.add(1);
            while n < fnode {
                destroy_span(*n, (*n).add(self.node_bytes()));
                n = n.add(1);
            }
            if snode != fnode {
                destroy_span(scur, slast);
                destroy_span(ffirst, fcur);
            } else {
                destroy_span(scur, fcur);
            }
            let mut n = snode.add(1);
            while n <= fnode {
                operator_delete(*n, self.node_bytes());
                n = n.add(1);
            }
            core::ptr::copy_nonoverlapping(d.add(DQ_START), d.add(DQ_FINISH), DQ_FINISH - DQ_START);
        }
    }
}
