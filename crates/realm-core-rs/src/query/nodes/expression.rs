//! The conditions that the query parser makes: `ExpressionNode`.

use core::mem::transmute;
use core::ops::Range;
use core::ptr::null_mut;

use super::{Base, Condition, Description, Node};
use crate::abi::layout as L;
use crate::cluster::Cluster;
use crate::col_key::COLKEY_NULL;
use crate::libstdcxx::{LocalVec, StdVec};
use crate::types::TableRef;

const TIME: f64 = 50.0;
const CLASS: (&str, &str) = ("14ExpressionNodeE", "");
const DELETE_SLOT: usize = 8;

/// A C++ `Expression`.
struct Expression(*mut u8);

impl Expression {
    /// Calls the virtual function in this slot.
    ///
    /// # Safety
    /// `F` must be its type, without the first argument, which is the expression.
    unsafe fn slot(&self, slot: usize) -> *const u8 {
        // SAFETY: the expression starts with the address of its virtual functions.
        unsafe { *(*self.0.cast::<*const *const u8>()).byte_add(slot) }
    }

    fn init(&mut self) -> f64 {
        // SAFETY: this is the type of the function.
        unsafe {
            let init: unsafe extern "C-unwind" fn(*mut u8) -> f64 = transmute(self.slot(L::Expression_init_VSLOT));
            init(self.0) // Throws
        }
    }

    fn set_table(&mut self, table: TableRef) {
        // SAFETY: this is the type of the function.
        unsafe {
            let set: unsafe extern "C-unwind" fn(*mut u8, TableRef) = transmute(self.slot(L::Expression_set_base_table_VSLOT));
            set(self.0, table) // Throws
        }
    }

    /// # Safety
    /// As for [`Condition::set_cluster`].
    unsafe fn set_cluster(&mut self, cluster: &Cluster) {
        // SAFETY: this is the type of the function. Same contract.
        unsafe {
            let set: unsafe extern "C-unwind" fn(*mut u8, *const u8) = transmute(self.slot(L::Expression_set_cluster_VSLOT));
            set(self.0, cluster.as_ptr()) // Throws
        }
    }

    fn find_first(&self, rows: Range<usize>) -> Option<usize> {
        // SAFETY: this is the type of the function.
        let row = unsafe {
            let find: unsafe extern "C-unwind" fn(*const u8, usize, usize) -> usize = transmute(self.slot(L::Expression_find_first_VSLOT));
            find(self.0, rows.start, rows.end) // Throws
        };
        (row != usize::MAX).then_some(row)
    }

    fn describe(&self, out: &mut Description) {
        // SAFETY: this is the type of the function, which constructs the string.
        unsafe {
            let describe: unsafe extern "C-unwind" fn(*mut u8, *const u8, *mut u8) -> *mut u8 =
                transmute(self.slot(L::Expression_description_VSLOT));
            out.write_built(|text, state| _ = describe(text, self.0, state)) // Throws
        }
    }

    fn collect_dependencies(&self, tables: &mut Vec<u32>) {
        let mut keys = LocalVec::new();
        // SAFETY: this is the type of the function.
        unsafe {
            let collect: unsafe extern "C-unwind" fn(*const u8, *mut StdVec<u32>) =
                transmute(self.slot(L::Expression_collect_dependencies_VSLOT));
            collect(self.0, &mut keys.0); // Throws
        }
        for &key in keys.iter() {
            if !tables.contains(&key) {
                tables.push(key);
            }
        }
    }
}

impl Clone for Expression {
    fn clone(&self) -> Self {
        let mut copy = null_mut();
        // SAFETY: this is the type of the function.
        unsafe {
            let clone: unsafe extern "C-unwind" fn(*mut *mut u8, *const u8) -> *mut *mut u8 =
                transmute(self.slot(L::Expression_clone_VSLOT));
            clone(&mut copy, self.0); // Throws
        }
        Expression(copy)
    }
}

impl Drop for Expression {
    fn drop(&mut self) {
        // SAFETY: this owns the expression.
        unsafe {
            let delete: unsafe extern "C" fn(*mut u8) = transmute(self.slot(DELETE_SLOT));
            delete(self.0)
        }
    }
}

/// # Safety
/// `expression` must be an `Expression` in a block of `operator new`, which the node owns then.
pub(crate) unsafe fn expression(expression: *mut u8) -> Node {
    Node::new(COLKEY_NULL, TIME, Expression(expression))
}

impl Condition for Expression {
    fn clone_box(&self) -> Box<dyn Condition> {
        Box::new(self.clone()) // Throws
    }

    fn set_table(&mut self, base: &Base) {
        Expression::set_table(self, base.table); // Throws
    }

    fn init(&mut self, base: &mut Base, _will_query_ranges: bool) {
        base.time = Expression::init(self); // Throws
    }

    unsafe fn set_cluster(&mut self, _base: &Base, cluster: &Cluster) {
        // SAFETY: same contract.
        unsafe { Expression::set_cluster(self, cluster) } // Throws
    }

    fn find_first(&mut self, _base: &Base, _cluster: &Cluster, rows: Range<usize>) -> Option<usize> {
        Expression::find_first(self, rows) // Throws
    }

    fn describe(&self, _base: &Base, out: &mut Description) {
        Expression::describe(self, out); // Throws
    }

    fn collect_dependencies(&self, tables: &mut Vec<u32>) {
        Expression::collect_dependencies(self, tables); // Throws
    }

    fn class_name(&self) -> (&'static str, &'static str) {
        CLASS
    }
}

/// `FalseExpression`
struct Never;

/// A condition that is never true.
pub(crate) fn never() -> Node {
    Node::new(COLKEY_NULL, TIME, Never)
}

impl Condition for Never {
    fn clone_box(&self) -> Box<dyn Condition> {
        Box::new(Never)
    }

    unsafe fn set_cluster(&mut self, _base: &Base, _cluster: &Cluster) {}

    fn find_first(&mut self, _base: &Base, _cluster: &Cluster, _rows: Range<usize>) -> Option<usize> {
        None
    }

    fn describe(&self, _base: &Base, out: &mut Description) {
        out.write(b"FALSEPREDICATE");
    }

    fn class_name(&self) -> (&'static str, &'static str) {
        CLASS
    }
}
