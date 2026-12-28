//! A queue that allocates as `std::deque`: nodes with room for 512 bytes, and a map of them.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::{size_of, MaybeUninit};
use core::ptr::null_mut;

use crate::cxx::{operator_delete, operator_new};
use crate::libstdcxx::{LocalVec, Movable};

/// The size of the map of a new queue.
const INITIAL_MAP_SIZE: usize = 8;
/// `__deque_buf_size(sizeof(T))`, for elements of 8 bytes.
const NODE_LEN: usize = 64;

type Node<T> = [MaybeUninit<T>; NODE_LEN];

/// The place of an element.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Position {
    /// The index of the node in the map.
    node: usize,
    /// The index of the element in the node.
    slot: usize,
}

/// A first-in, first-out queue. The elements from `start` to `finish` are constructed, and the
/// map has nodes from that of `start` to that of `finish`.
pub(crate) struct Deque<T: Movable> {
    map: LocalVec<*mut Node<T>>,
    start: Position,
    finish: Position,
}
// SAFETY: a queue has pointers only to its nodes.
unsafe impl<T: Movable> Movable for Deque<T> {}

fn new_node<T>() -> *mut Node<T> {
    const { assert!(size_of::<T>() == 8 && align_of::<T>() <= 16) };
    // SAFETY: this only allocates.
    unsafe { operator_new(size_of::<Node<T>>()).cast() } // Throws
}

/// # Safety
/// `node` must be from [`new_node`] and is not used again.
unsafe fn free_node<T>(node: *mut Node<T>) {
    // SAFETY: same contract.
    unsafe { operator_delete(node.cast(), size_of::<Node<T>>()) }
}

fn new_map<T>(len: usize) -> LocalVec<*mut Node<T>> {
    let mut map = LocalVec::new();
    map.0.resize(len, null_mut()); // Throws
    map
}

impl<T: Movable> Deque<T> {
    /// `std::deque()`, which allocates the map and one node.
    pub(crate) fn new() -> Self {
        let mut map = new_map(INITIAL_MAP_SIZE); // Throws
        let middle = Position { node: (INITIAL_MAP_SIZE - 1) / 2, slot: 0 };
        map[middle.node] = new_node(); // Throws
        Deque { map, start: middle, finish: middle }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.start == self.finish
    }

    fn slot(&mut self, at: Position) -> &mut MaybeUninit<T> {
        let node = self.map[at.node];
        assert!(!node.is_null());
        // SAFETY: the map has only nodes that this owns.
        unsafe { &mut (*node)[at.slot] }
    }

    /// `_M_reallocate_map(1, false)`: makes room in the map for one more node at the end, in the
    /// same map if less than half of it is in use.
    fn reallocate_map(&mut self) {
        let nodes = self.start.node..self.finish.node + 1;
        let (len, new_len) = (nodes.len(), nodes.len() + 1);
        let map_size = self.map.len();
        let first = if map_size > 2 * new_len {
            let first = (map_size - new_len) / 2;
            self.map.copy_within(nodes, first);
            first
        } else {
            let mut map = new_map(map_size + map_size.max(1) + 2); // Throws
            let first = (map.len() - new_len) / 2;
            map[first..first + len].copy_from_slice(&self.map[nodes]);
            self.map = map;
            first
        };
        self.start.node = first;
        self.finish.node = first + len - 1;
    }

    /// `emplace_back(std::move(value))`
    pub(crate) fn push(&mut self, value: T) {
        let mut next = Position { slot: self.finish.slot + 1, ..self.finish };
        if next.slot == NODE_LEN {
            if self.map.len() - self.finish.node < 2 {
                self.reallocate_map(); // Throws
            }
            next = Position { node: self.finish.node + 1, slot: 0 };
            self.map[next.node] = new_node(); // Throws
        }
        self.slot(self.finish).write(value);
        self.finish = next;
    }

    /// Moves the first element out: `front()`, then `pop_front()`.
    pub(crate) fn pop(&mut self) -> Option<T> {
        if self.is_empty() {
            return None;
        }
        // SAFETY: the element at the start is constructed, and is not used again.
        let value = unsafe { self.slot(self.start).assume_init_read() };
        self.start.slot += 1;
        if self.start.slot == NODE_LEN {
            // SAFETY: the queue does not use the node again.
            unsafe { free_node(self.map[self.start.node]) };
            self.start = Position { node: self.start.node + 1, slot: 0 };
        }
        Some(value)
    }
}

/// Destroys the elements, then frees the nodes and the map.
impl<T: Movable> Drop for Deque<T> {
    fn drop(&mut self) {
        let mut at = self.start;
        while at != self.finish {
            // SAFETY: the element is constructed, and is not used again.
            unsafe { self.slot(at).assume_init_drop() };
            at.slot += 1;
            if at.slot == NODE_LEN {
                at = Position { node: at.node + 1, slot: 0 };
            }
        }
        for &node in &self.map[self.start.node..=self.finish.node] {
            // SAFETY: the queue does not use the node again.
            unsafe { free_node(node) };
        }
    }
}
