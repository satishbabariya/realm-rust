//! `ClusterNodeInner::dump_objects(int64_t key_offset, std::string lead) const`:
//! the debug printer (LCOV-excluded upstream). Writes to `std::cout`:
//!
//! ```text
//! <lead>node
//! <lead>compact form          (only without a key array)
//! <lead>split: <hex key>      (per child, then the child's dump with lead + "   ")
//! ```

use super::*;

extern "C" {
    #[link_name = "_ZSt4cout"]
    static mut STD_COUT: [u8; 0];
}
extern "C-unwind" {
    #[allow(clashing_extern_declarations)]
    #[link_name = "_ZSt16__ostream_insertIcSt11char_traitsIcEERSt13basic_ostreamIT_T0_ES6_PKS3_l"]
    fn ostream_insert(os: *mut u8, s: *const u8, n: isize) -> *mut u8;
    #[allow(clashing_extern_declarations)]
    #[link_name = "_ZNSo9_M_insertIlEERSoT_"]
    fn ostream_insert_long(os: *mut u8, v: i64) -> *mut u8;
    #[allow(clashing_extern_declarations)]
    #[link_name = "_ZSt4endlIcSt11char_traitsIcEERSt13basic_ostreamIT_T0_ES6_"]
    fn std_endl(os: *mut u8) -> *mut u8;
}

#[inline]
unsafe fn cout() -> *mut u8 {
    (&raw mut STD_COUT).cast()
}
#[inline]
unsafe fn put(os: *mut u8, b: &[u8]) {
    ostream_insert(os, b.as_ptr(), b.len() as isize);
}
/// `os << std::hex` / `os << std::dec`: replace the basefield bits.
unsafe fn set_base(os: *mut u8, base: u32) {
    let vptr = *(os as *const *const isize);
    let ios = os.offset(*vptr.sub(3));
    let flags = fld::<u32>(ios, L::IosBase_M_flags);
    *flags = (*flags & !L::IosFmt_basefield) | base;
}

/// A `std::string` owned by this frame.
struct LocalStr([u64; L::StdString_SIZE / 8]);
impl LocalStr {
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for LocalStr {
    fn drop(&mut self) {
        unsafe { crate::unicode::std_string_dispose(self.0.as_mut_ptr().cast()) }
    }
}

pub(super) unsafe fn dump_inner(this: *const u8, key_offset: i64, lead: *mut u8) {
    let lead_bytes = crate::serializer::s_bytes(lead);
    let os = cout();
    put(os, lead_bytes);
    put(os, b"node");
    std_endl(os);
    if !keys_attached(this) {
        put(os, lead_bytes);
        put(os, b"compact form");
        std_endl(os);
    }
    let sz = inner_node_size(this);
    let mut i: u32 = 0;
    while (i as usize) < sz {
        let key_value: i64 = if keys_attached(this) {
            (keys_get(this, i as usize) as i64).wrapping_add(key_offset)
        } else {
            // `(i << m_shift_factor)` is an `unsigned` shift.
            (i.wrapping_shl(shift(this) as u32) as i64).wrapping_add(key_offset)
        };
        put(os, lead_bytes);
        set_base(os, L::IosFmt_hex);
        put(os, b"split: ");
        ostream_insert_long(os, key_value);
        set_base(os, 2); // std::dec
        std_endl(os);

        // Temporaries die in reverse order: the string, then the node.
        let mut up: *mut u8 = core::ptr::null_mut();
        tree_get_node(&mut up, tree_top(this), as_parent(this.cast_mut()), i as usize + S_FIRST_NODE_INDEX);
        let node = UniqueNode(up);
        {
        // lead + "   "
        let mut s = LocalStr([0; L::StdString_SIZE / 8]);
        crate::serializer::s_init_empty(s.ptr());
        crate::serializer::string_reserve(s.ptr(), lead_bytes.len() + 3);
        crate::serializer::s_append(s.ptr(), lead_bytes);
        crate::serializer::s_append(s.ptr(), b"   ");
        let f: unsafe extern "C-unwind" fn(*const u8, i64, *mut u8) = core::mem::transmute(vf(node.0, VS_DUMP_OBJECTS));
        f(node.0, key_value, s.ptr());
        }
        let _ = &node;
        i = i.wrapping_add(1);
    }
}
