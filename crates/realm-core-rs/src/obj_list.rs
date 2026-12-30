//! `ObjList`: what a query, a table view and the collections of links have in common. It is a list of keys of objects in one
//! table.

use crate::abi::layout as L;
use crate::obj::Obj;
use crate::table::TableVersions;

pub(crate) trait ObjList {
    fn len(&self) -> usize;

    /// The key of an object. Throws or panics if there is no such one.
    fn key(&self, ndx: usize) -> i64;

    /// The object, which is a null object if it was removed.
    fn object(&self, ndx: usize) -> Obj;

    fn sync_if_needed(&self);

    /// `get_dependencies()`: adds the versions of the tables that this depends on.
    fn add_dependencies(&self, versions: &mut TableVersions);

    /// `clone_obj_list()`
    fn clone_list(&self) -> Box<dyn ObjList>;

    /// The object with the collection, or a null object.
    fn owning_obj(&self) -> Obj {
        Obj::null()
    }

    /// The column of the collection, or the null key.
    fn owning_col_key(&self) -> i64 {
        L::ColKey_null_value
    }
}
