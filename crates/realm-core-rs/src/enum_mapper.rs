//! Port of `upstream/src/realm/util/enum.cpp`: `_impl::EnumMapper`'s
//! constructor and `parse`.
//!
//! `EnumMapper` holds `std::map<int, std::string> value_to_name` and
//! `std::map<std::string, int> name_to_value`. Both are built here exactly as
//! libstdc++ (GCC 13, C++17) builds them, because the nodes are heap objects
//! whose sizes and order the unwind probe compares:
//!
//! * `map::emplace(k, v)` is `lower_bound(k)`, then, only when `k` is absent,
//!   `_M_emplace_hint_unique`: allocate the node (72 bytes), construct the
//!   pair (the string is copied with capacity == length), find the slot and
//!   `_Rb_tree_insert_and_rebalance`. A duplicate allocates nothing
//!   (`REALM_ASSERT(was_inserted)` compiles to nothing in this build).
//! * The insertion slot for an absent key in a BST is unique (the empty child
//!   between its neighbours), so a plain descent finds the same parent and
//!   side as the hint path.
//! * `ctype<char>::tolower` of the classic locale maps only `A`..`Z`.
//!
//! On an exception (only `bad_alloc` can occur) the local `name` and both
//! member maps are destroyed, as the C++ constructor's cleanup does.

use crate::abi::layout as L;
use crate::cxx::operator_new;
use crate::unicode::{std_string_dispose, std_string_from_bytes};

extern "C" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    #[link_name = "_ZSt29_Rb_tree_insert_and_rebalancebPSt18_Rb_tree_node_baseS0_RS_"]
    fn rb_insert_and_rebalance(left: bool, z: *mut u8, p: *mut u8, header: *mut u8);
    fn strlen(s: *const u8) -> usize;
}

const _: () = assert!(
    L::EnumMapper_SIZE == 96
        && L::RbNodeIntString_SIZE == 72
        && L::RbNodeStringInt_SIZE == 72
        && L::PairIntString_second == 8
        && L::PairStringInt_second == 32
        && L::RbNode_value == 32
);

/// `util::EnumAssoc { const int value; const char* const name; }`.
#[repr(C)]
pub struct EnumAssoc {
    value: i32,
    name: *const u8,
}

#[inline]
unsafe fn link(n: *mut u8, off: usize) -> *mut *mut u8 {
    n.add(off) as *mut *mut u8
}

unsafe fn str_bytes<'a>(s: *const u8) -> &'a [u8] {
    let p = *(s.add(L::StdString_ptr) as *const *const u8);
    let n = *(s.add(L::StdString_len) as *const usize);
    core::slice::from_raw_parts(p, n)
}

unsafe fn tolower_in_place(s: *mut u8) {
    let p = *(s.add(L::StdString_ptr) as *const *mut u8);
    let n = *(s.add(L::StdString_len) as *const usize);
    for i in 0..n {
        let c = p.add(i);
        if (*c).is_ascii_uppercase() {
            *c += b'a' - b'A';
        }
    }
}

/// A `std::map` (its `_Rb_tree`) at `m`, keyed through `less(k, node)` /
/// `greater(k, node)` predicates on the node.
struct Tree(*mut u8);

impl Tree {
    unsafe fn header(&self) -> *mut u8 {
        self.0.add(L::RbTree_header)
    }
    unsafe fn root(&self) -> *mut u8 {
        *link(self.header(), L::RbNode_parent)
    }
    unsafe fn init(&self) {
        let h = self.header();
        *(h.add(L::RbNode_color) as *mut i32) = L::RbNode_red;
        *link(h, L::RbNode_parent) = core::ptr::null_mut();
        *link(h, L::RbNode_left) = h;
        *link(h, L::RbNode_right) = h;
        *(self.0.add(L::RbTree_node_count) as *mut usize) = 0;
    }
    /// `lower_bound`: the first node whose key is not less than `k`.
    unsafe fn lower_bound(&self, node_less_k: impl Fn(*mut u8) -> bool) -> *mut u8 {
        let mut x = self.root();
        let mut y = self.header();
        while !x.is_null() {
            if !node_less_k(x) {
                y = x;
                x = *link(x, L::RbNode_left);
            } else {
                x = *link(x, L::RbNode_right);
            }
        }
        y
    }
    /// Link `z` (key absent from the tree) into its unique slot.
    unsafe fn insert(&self, z: *mut u8, k_less_node: impl Fn(*mut u8) -> bool) {
        let h = self.header();
        let mut x = self.root();
        let mut y = h;
        let mut left = true;
        while !x.is_null() {
            y = x;
            left = k_less_node(x);
            x = *link(x, if left { L::RbNode_left } else { L::RbNode_right });
        }
        rb_insert_and_rebalance(y == h || left, z, y, h);
        *(self.0.add(L::RbTree_node_count) as *mut usize) += 1;
    }
    /// `_M_erase(root)`: right subtree recursively, then walk left.
    unsafe fn erase(&self, string_off: usize) {
        unsafe fn go(mut x: *mut u8, string_off: usize) {
            while !x.is_null() {
                go(*link(x, L::RbNode_right), string_off);
                let y = *link(x, L::RbNode_left);
                std_string_dispose(x.add(L::RbNode_value + string_off));
                operator_delete(x, 72);
                x = y;
            }
        }
        go(self.root(), string_off);
    }
}

unsafe fn value_to_name(this: *mut u8) -> Tree {
    Tree(this.add(L::EnumMapper_value_to_name))
}
unsafe fn name_to_value(this: *mut u8) -> Tree {
    Tree(this.add(L::EnumMapper_name_to_value))
}

#[inline]
unsafe fn int_key(n: *mut u8) -> i32 {
    *(n.add(L::RbNode_value) as *const i32)
}
#[inline]
unsafe fn str_key<'a>(n: *mut u8) -> &'a [u8] {
    str_bytes(n.add(L::RbNode_value))
}

/// Destroys both member maps if the constructor body unwinds.
struct MapsGuard {
    this: *mut u8,
    armed: bool,
}
impl Drop for MapsGuard {
    fn drop(&mut self) {
        if self.armed {
            unsafe {
                name_to_value(self.this).erase(0);
                value_to_name(self.this).erase(L::PairIntString_second);
            }
        }
    }
}

unsafe fn ctor(this: *mut u8, map: *const EnumAssoc, ignore_case: bool) {
    let v2n = value_to_name(this);
    let n2v = name_to_value(this);
    v2n.init();
    n2v.init();
    // u64 storage: std::string's pointer/length/capacity words need 8-byte alignment.
    let mut name = [0u64; L::StdString_SIZE / 8];
    let name = name.as_mut_ptr() as *mut u8;
    let mut maps = MapsGuard { this, armed: true };
    let mut i = map;
    while !(*i).name.is_null() {
        let value = (*i).value;
        let c = (*i).name;
        std_string_from_bytes(name, core::slice::from_raw_parts(c, strlen(c)));
        let name_guard = StrGuard(name);

        // value_to_name.emplace(i->value, name)
        let pos = v2n.lower_bound(|x| int_key(x) < value);
        if pos == v2n.header() || value < int_key(pos) {
            let z = operator_new(L::RbNodeIntString_SIZE);
            *(z.add(L::RbNode_value) as *mut i32) = value;
            let s = z.add(L::RbNode_value + L::PairIntString_second);
            // A throwing string copy frees the node first.
            let node = NodeGuard(z);
            std_string_from_bytes(s, str_bytes(name));
            core::mem::forget(node);
            v2n.insert(z, |x| value < int_key(x));
        }

        if ignore_case {
            tolower_in_place(name);
        }

        // name_to_value.emplace(name, i->value)
        let key = str_bytes(name);
        let pos = n2v.lower_bound(|x| str_key(x) < key);
        if pos == n2v.header() || key < str_key(pos) {
            let z = operator_new(L::RbNodeStringInt_SIZE);
            let node = NodeGuard(z);
            std_string_from_bytes(z.add(L::RbNode_value), key);
            core::mem::forget(node);
            *(z.add(L::RbNode_value + L::PairStringInt_second) as *mut i32) = value;
            n2v.insert(z, |x| key < str_key(x));
        }

        drop(name_guard);
        i = i.add(1);
    }
    maps.armed = false;
}

/// Frees an allocated, not yet constructed node on unwind.
struct NodeGuard(*mut u8);
impl Drop for NodeGuard {
    fn drop(&mut self) {
        unsafe { operator_delete(self.0, 72) }
    }
}

#[export_name = "_ZN5realm5_impl10EnumMapperC2EPKNS_4util9EnumAssocEb"]
pub unsafe extern "C-unwind" fn enum_mapper_c2(this: *mut u8, map: *const EnumAssoc, ignore_case: i32) {
    ctor(this, map, ignore_case as u8 != 0)
}

#[export_name = "_ZN5realm5_impl10EnumMapperC1EPKNS_4util9EnumAssocEb"]
pub unsafe extern "C-unwind" fn enum_mapper_c1(this: *mut u8, map: *const EnumAssoc, ignore_case: i32) {
    ctor(this, map, ignore_case as u8 != 0)
}

/// Disposes the local copy on unwind.
struct StrGuard(*mut u8);
impl Drop for StrGuard {
    fn drop(&mut self) {
        unsafe { std_string_dispose(self.0) }
    }
}

#[export_name = "_ZNK5realm5_impl10EnumMapper5parseERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERib"]
pub unsafe extern "C-unwind" fn enum_mapper_parse(
    this: *mut u8,
    string: *const u8,
    value: *mut i32,
    ignore_case: i32,
) -> bool {
    let mut s2 = [0u64; L::StdString_SIZE / 8];
    let s2 = s2.as_mut_ptr() as *mut u8;
    std_string_from_bytes(s2, str_bytes(string));
    let guard = StrGuard(s2);
    if ignore_case as u8 != 0 {
        tolower_in_place(s2);
    }
    let n2v = name_to_value(this);
    let key = str_bytes(s2);
    let i = n2v.lower_bound(|x| str_key(x) < key);
    let found = i != n2v.header() && !(key < str_key(i));
    if found {
        *value = *(i.add(L::RbNode_value + L::PairStringInt_second) as *const i32);
    }
    drop(guard);
    found
}
