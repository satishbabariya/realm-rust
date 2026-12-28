//! The C++ names of the members of [`ClusterTree`].

use core::ptr::NonNull;

use super::node::NodeBox;
use super::{ClusterTree, FieldValue, FunctionRef, ReturnedRoot};
use crate::cluster::{ClusterNode, IteratorState};
use crate::libstdcxx::StdVec;
use crate::obj::{CascadeState, Obj, State};
use crate::table::Table;
use crate::types::TableRef;

/// `ClusterTree(Table* owner, Allocator& alloc, size_t top_position_for_cluster_tree)`
///
/// # Safety
/// As for [`ClusterTree::construct`].
#[export_name = "_ZN5realm11ClusterTreeC1EPNS_5TableERNS_9AllocatorEm"]
pub unsafe extern "C" fn tree_c1(this: *mut ClusterTree, owner: *mut Table, alloc: *mut u8, top_position: usize) {
    // SAFETY: same contract.
    unsafe { ClusterTree::construct(this, owner, alloc, top_position) }
}
/// # Safety
/// As for [`tree_c1`].
#[export_name = "_ZN5realm11ClusterTreeC2EPNS_5TableERNS_9AllocatorEm"]
pub unsafe extern "C" fn tree_c2(this: *mut ClusterTree, owner: *mut Table, alloc: *mut u8, top_position: usize) {
    // SAFETY: same contract.
    unsafe { ClusterTree::construct(this, owner, alloc, top_position) }
}

/// `std::unique_ptr<ClusterNode> create_root_from_parent(ArrayParent*, size_t)`
///
/// # Safety
/// As for [`ClusterTree::create_root_from_parent`].
#[export_name = "_ZN5realm11ClusterTree23create_root_from_parentEPNS_11ArrayParentEm"]
pub unsafe extern "C-unwind" fn tree_create_root_from_parent<'a>(
    ret: &'a mut ReturnedRoot,
    this: &ClusterTree,
    parent: *mut u8,
    ndx_in_parent: usize,
) -> &'a mut ReturnedRoot {
    // SAFETY: same contract.
    ret.write(unsafe { this.create_root_from_parent(parent, ndx_in_parent) }); // Throws
    ret
}
/// `std::unique_ptr<ClusterNode> get_root_from_parent()`, which is virtual.
#[export_name = "_ZN5realm11ClusterTree20get_root_from_parentEv"]
pub extern "C-unwind" fn tree_get_root_from_parent<'a>(
    ret: &'a mut ReturnedRoot,
    this: &ClusterTree,
) -> &'a mut ReturnedRoot {
    let parent = this.table().top.as_array_parent();
    // SAFETY: the top array of the table has the ref in this slot.
    ret.write(unsafe { this.create_root_from_parent(parent, this.top_position()) }); // Throws
    ret
}
/// `std::unique_ptr<ClusterNode> get_node(ArrayParent*, size_t) const`
///
/// # Safety
/// `parent` must be the `ArrayParent` of a node of the tree, with the ref of a child in this slot.
#[export_name = "_ZNK5realm11ClusterTree8get_nodeEPNS_11ArrayParentEm"]
pub unsafe extern "C-unwind" fn tree_get_node<'a>(
    ret: &'a mut ReturnedRoot,
    this: &ClusterTree,
    parent: *mut u8,
    ndx_in_parent: usize,
) -> &'a mut ReturnedRoot {
    // SAFETY: same contract.
    ret.write(Some(unsafe { this.new_node(parent, ndx_in_parent) })); // Throws
    ret
}
/// `void replace_root(std::unique_ptr<ClusterNode>)`. The caller destroys what is left in the argument.
///
/// # Safety
/// The node must be an accessor of this tree.
#[export_name = "_ZN5realm11ClusterTree12replace_rootESt10unique_ptrINS_11ClusterNodeESt14default_deleteIS2_EE"]
pub unsafe extern "C-unwind" fn tree_replace_root(this: &ClusterTree, new_root: &mut Option<NonNull<ClusterNode>>) {
    if *new_root != this.root.get() {
        let new_root = new_root.take().expect("the new root is not null");
        // SAFETY: the caller has given up the node.
        this.replace_root(unsafe { NodeBox::from_raw(new_root) }) // Throws
    }
}
#[export_name = "_ZN5realm11ClusterTree16init_from_parentEv"]
pub extern "C-unwind" fn tree_init_from_parent(this: &ClusterTree) -> bool {
    this.init_from_parent() // Throws
}
#[export_name = "_ZN5realm11ClusterTree18update_from_parentEv"]
pub extern "C" fn tree_update_from_parent(this: &ClusterTree) {
    this.update_from_parent()
}

#[export_name = "_ZN5realm11ClusterTree11insert_fastENS_6ObjKeyERKNS_11FieldValuesERNS_11ClusterNode5StateE"]
pub extern "C-unwind" fn tree_insert_fast(
    this: &ClusterTree,
    key: i64,
    values: &StdVec<FieldValue>,
    state: &mut State,
) {
    this.insert_fast(key, values, state) // Throws
}
#[export_name = "_ZN5realm11ClusterTree6insertENS_6ObjKeyERKNS_11FieldValuesE"]
pub extern "C-unwind" fn tree_insert(this: &ClusterTree, key: i64, values: &StdVec<FieldValue>) -> Obj {
    this.insert(key, values) // Throws
}
#[export_name = "_ZNK5realm11ClusterTree8is_validENS_6ObjKeyE"]
pub extern "C" fn tree_is_valid(this: &ClusterTree, key: i64) -> bool {
    this.contains(key)
}
/// `ClusterNode::State try_get(ObjKey) const noexcept`: the index is `npos` if there is no such object.
#[export_name = "_ZNK5realm11ClusterTree7try_getENS_6ObjKeyE"]
pub extern "C" fn tree_try_get(this: &ClusterTree, key: i64) -> State {
    this.state(key).unwrap_or_else(State::new)
}
/// `ClusterNode::State get(size_t ndx, ObjKey& k) const`
#[export_name = "_ZNK5realm11ClusterTree3getEmRNS_6ObjKeyE"]
pub extern "C-unwind" fn tree_get(this: &ClusterTree, ndx: usize, key: &mut i64) -> State {
    let state;
    (*key, state) = this.state_at(ndx); // Throws
    state
}
#[export_name = "_ZNK5realm11ClusterTree7get_ndxENS_6ObjKeyE"]
pub extern "C" fn tree_get_ndx(this: &ClusterTree, key: i64) -> usize {
    this.index_of(key).unwrap_or(usize::MAX)
}
#[export_name = "_ZN5realm11ClusterTree5eraseENS_6ObjKeyERNS_12CascadeStateE"]
pub extern "C-unwind" fn tree_erase(this: &ClusterTree, key: i64, state: &mut CascadeState) {
    this.erase(key, state) // Throws
}
#[export_name = "_ZN5realm11ClusterTree5clearERNS_12CascadeStateE"]
pub extern "C-unwind" fn tree_clear(this: &ClusterTree, state: &mut CascadeState) {
    this.clear(state) // Throws
}
#[export_name = "_ZN5realm11ClusterTree22nullify_incoming_linksENS_6ObjKeyERNS_12CascadeStateE"]
pub extern "C-unwind" fn tree_nullify_incoming_links(this: &ClusterTree, key: i64, state: &mut CascadeState) {
    this.nullify_incoming_links(key, state) // Throws
}
#[export_name = "_ZNK5realm11ClusterTree8get_leafENS_6ObjKeyERNS_11ClusterNode13IteratorStateE"]
pub extern "C" fn tree_get_leaf(this: &ClusterTree, key: i64, state: &IteratorState) -> bool {
    this.get_leaf(key, state)
}
/// `bool traverse(TraverseFunction) const`
#[export_name = "_ZNK5realm11ClusterTree8traverseENS_4util11FunctionRefIFNS_15IteratorControlEPKNS_7ClusterEEEE"]
pub extern "C-unwind" fn tree_traverse(this: &ClusterTree, visit: FunctionRef<i32>) -> bool {
    this.traverse(|cluster| visit.step(cluster)) // Throws
}
/// `void update(UpdateFunction)`
#[export_name = "_ZN5realm11ClusterTree6updateENS_4util11FunctionRefIFvPNS_7ClusterEEEE"]
pub extern "C-unwind" fn tree_update(this: &ClusterTree, visit: FunctionRef<()>) {
    this.update(|cluster| visit.call(cluster)) // Throws
}
/// `void set_spec(ArrayPayload&, ColKey::Idx) const`
///
/// # Safety
/// As for [`ClusterTree::set_spec`].
#[export_name = "_ZNK5realm11ClusterTree8set_specERNS_12ArrayPayloadENS_6ColKey3IdxE"]
pub unsafe extern "C-unwind" fn tree_set_spec(this: &ClusterTree, leaf: *mut u8, col_ndx: u32) {
    // SAFETY: same contract.
    unsafe { this.set_spec(leaf, col_ndx as usize) }
}
#[export_name = "_ZNK5realm11ClusterTree13get_table_refEv"]
pub extern "C" fn tree_get_table_ref(this: &ClusterTree) -> TableRef {
    this.table_ref()
}
/// `void verify() const`, which does nothing in a release build.
#[export_name = "_ZNK5realm11ClusterTree6verifyEv"]
pub extern "C" fn tree_verify(_this: &ClusterTree) {}
#[export_name = "_ZNK5realm11ClusterTree19is_string_enum_typeENS_6ColKey3IdxE"]
pub extern "C-unwind" fn tree_is_string_enum_type(this: &ClusterTree, col_ndx: u32) -> bool {
    let table = this.table();
    table.is_string_enum(table.leaf_ndx2spec_ndx(col_ndx as usize))
}
#[export_name = "_ZN5realm11ClusterTree23enumerate_string_columnENS_6ColKeyE"]
pub extern "C-unwind" fn tree_enumerate_string_column(this: &ClusterTree, col_key: i64) {
    this.enumerate_string_column(col_key) // Throws
}
#[export_name = "_ZN5realm11ClusterTree16remove_all_linksERNS_12CascadeStateE"]
pub extern "C-unwind" fn tree_remove_all_links(this: &ClusterTree, state: &mut CascadeState) {
    super::links::remove_all_links(this, state) // Throws
}
