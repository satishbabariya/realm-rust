//! Nested collections and paths: `insert_collection`, `get_dictionary` /
//! `get_list` (`do_get_collection<T>`), the `CollectionParent` overrides
//! (`get/check/set_collection_ref`, `add_index`, `find_index`, the paths), the
//! inlined `Dictionary(CollectionParent&, Index)` and `Lst<Mixed>` constructors,
//! `clone_collection`, `swap_content`, and the `erase` error message.
//!
//! `StableIndex(int64 salt)` keeps only the low 32 bits of the salt, in the
//! high half of its 8 bytes (`m_is_column`, `m_is_collection`, `m_col_index`
//! are zero). It is passed and returned in one register.

use super::*;
use crate::cxx::{operator_delete, StdStringObj};
use crate::db::{sp_add_ref_lock, sp_weak_add_ref, sp_weak_release, Printable, SharedPtr};

// ---------------------------------------------------------------------------
// StableIndex
// ---------------------------------------------------------------------------

/// `StableIndex(int64_t salt)`
#[inline]
pub(crate) fn stable_index(salt: i64) -> u64 {
    ((salt as i32 as u32 as u64) << 32) & !0xffff_ffffu64 | 0
}
/// `StableIndex::get_salt()`
#[inline]
pub(crate) fn salt_of(index: u64) -> i64 {
    (index >> 32) as u32 as i32 as i64
}
const _: () = assert!(L::StableIndex_m_salt == 4 && L::StableIndex_SIZE == 8);

const CP_GET_COL_KEY_VSLOT: usize = 16;
const _: () = assert!(L::CollectionParent_get_short_path_VSLOT + 8 == CP_GET_COL_KEY_VSLOT);
const _: () = assert!(L::CollectionParent_get_stable_path_VSLOT == CP_GET_COL_KEY_VSLOT + 8);

unsafe fn cp_get_col_key(p: *mut u8) -> i64 {
    let f: unsafe extern "C-unwind" fn(*const u8) -> i64 = core::mem::transmute(vfn(p, CP_GET_COL_KEY_VSLOT));
    f(p)
}

// ---------------------------------------------------------------------------
// PathElement / Path
// ---------------------------------------------------------------------------

const PE_SIZE: usize = L::PathElement_SIZE;
const PE_TYPE: usize = L::PathElement_m_type;
const PE_KEY: i32 = L::PathElement_Type_key;

/// `PathElement(StringData str)`: `std::string(str)` (a null string with
/// size 0 gives an empty string), type `key`.
pub(crate) unsafe fn path_element_from_string(ret: *mut u8, s: StringData) {
    let bytes = if s.size == 0 { &[][..] } else { core::slice::from_raw_parts(s.data, s.size) };
    crate::unicode::std_string_from_bytes(ret, bytes);
    wr::<i32>(ret, PE_TYPE, PE_KEY);
}

/// `path_elem.get_key()` as a `Mixed` (`Mixed(const std::string&)`: a string
/// `Mixed`; a `std::string`'s data is never null).
unsafe fn path_key(path_elem: *const u8) -> Mixed {
    let s = crate::serializer::s_bytes(path_elem);
    m_string(StringData { data: s.as_ptr(), size: s.len() })
}

/// `std::vector<PathElement>::~vector()`
pub(crate) unsafe fn path_dispose(v: *mut u8) {
    let begin: *mut u8 = rd(v, 0);
    let end: *mut u8 = rd(v, 8);
    let mut e = begin;
    while e != end {
        if rd::<i32>(e, PE_TYPE) == PE_KEY {
            crate::unicode::std_string_dispose(e);
        }
        e = e.add(PE_SIZE);
    }
    if !begin.is_null() {
        operator_delete(begin, rd::<usize>(v, 16) - begin as usize);
    }
}

/// `path.emplace_back(StringData)` (`_M_realloc_append` when full).
pub(crate) unsafe fn path_emplace_back_string(v: *mut u8, s: StringData) {
    path_emplace_back(v, |e| path_element_from_string(e, s))
}

/// `path.emplace_back(size_t ndx)`: a `PathElement` of type `index`.
pub(crate) unsafe fn path_emplace_back_index(v: *mut u8, ndx: usize) {
    path_emplace_back(v, |e| {
        wr::<usize>(e, 0, ndx);
        wr::<i32>(e, PE_TYPE, L::PathElement_Type_index);
    })
}

/// `path.emplace_back(...)`, with `make` constructing the new element.
unsafe fn path_emplace_back(v: *mut u8, make: impl FnOnce(*mut u8)) {
    let begin: *mut u8 = rd(v, 0);
    let end: *mut u8 = rd(v, 8);
    let cap: *mut u8 = rd(v, 16);
    if end != cap {
        make(end);
        wr(v, 8, end.add(PE_SIZE));
        return;
    }
    let n = (end as usize - begin as usize) / PE_SIZE;
    const MAX: usize = isize::MAX as usize / PE_SIZE;
    if n == MAX {
        crate::table_view::throw_length_error(b"vector::_M_realloc_append\0");
    }
    let mut len = n + core::cmp::max(n, 1);
    if len > MAX {
        len = MAX;
    }
    let nb = operator_new(len * PE_SIZE);
    // Construct the new element first; free the block if that throws.
    struct FreeBlock(*mut u8, usize);
    impl Drop for FreeBlock {
        fn drop(&mut self) {
            unsafe { operator_delete(self.0, self.1) }
        }
    }
    let g = FreeBlock(nb, len * PE_SIZE);
    make(nb.add(n * PE_SIZE));
    core::mem::forget(g);
    // Relocate (PathElement's move constructor, then the old destructor).
    for i in 0..n {
        let src = begin.add(i * PE_SIZE);
        let dst = nb.add(i * PE_SIZE);
        let t: i32 = rd(src, PE_TYPE);
        if t == PE_KEY {
            crate::serializer::s_move_construct(dst, src);
            crate::unicode::std_string_dispose(src);
        } else {
            wr::<u64>(dst, 0, rd(src, 0));
        }
        wr::<i32>(dst, PE_TYPE, t);
    }
    if !begin.is_null() {
        operator_delete(begin, cap as usize - begin as usize);
    }
    wr(v, 0, nb);
    wr(v, 8, nb.add((n + 1) * PE_SIZE));
    wr(v, 16, nb.add(len * PE_SIZE));
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// `throw KeyNotFound(util::format("Cannot remove key %1 from dictionary: key not found", key))`
pub(super) unsafe fn throw_key_not_found_for(key: &Mixed) -> ! {
    use crate::exceptions::KeyNotFound;
    let pe = PendingException::new(L::Exception_SIZE);
    let mut msg = StdStringObj::new();
    let args = [crate::db::p_callback((key as *const Mixed).cast(), print_mixed_cb)];
    crate::db::format_into(msg.ptr(), c"Cannot remove key %1 from dictionary: key not found", &args);
    msg.constructed(crate::unicode::std_string_dispose);
    let s = crate::serializer::s_bytes(msg.ptr());
    let e = pe.ptr();
    crate::exceptions::logic_error_c1(e, crate::error_codes::code::KeyNotFound, s.len(), s.as_ptr());
    *(e as *mut *const u8) = (KeyNotFound::VTABLE.as_ptr() as *const u8).wrapping_add(16);
    msg.destroy();
    unsafe extern "C" fn d1(p: *mut u8) {
        KeyNotFound::d1(p)
    }
    pe.throw(KeyNotFound::TI.as_ptr().cast(), d1)
}

/// `Printable(Mixed)`'s callback: `os << mixed`.
pub(super) unsafe extern "C-unwind" fn print_mixed_cb(os: *mut u8, p: *const u8) {
    crate::mixed::ostream_mixed(os.cast(), p.cast());
}

/// `throw IllegalOperation(util::format("Not a %1", type))`
pub(crate) unsafe fn throw_not_a(ct: u32) -> ! {
    use crate::exceptions::IllegalOperation;
    let pe = PendingException::new(L::Exception_SIZE);
    let mut msg = StdStringObj::new();
    let args: [Printable; 1] = [collection_type_printable(ct)];
    crate::db::format_into(msg.ptr(), c"Not a %1", &args);
    msg.constructed(crate::unicode::std_string_dispose);
    let s = crate::serializer::s_bytes(msg.ptr());
    let e = pe.ptr();
    crate::exceptions::logic_error_c1(e, crate::error_codes::code::IllegalOperation, s.len(), s.as_ptr());
    *(e as *mut *const u8) = (IllegalOperation::VTABLE.as_ptr() as *const u8).wrapping_add(16);
    msg.destroy();
    unsafe extern "C" fn d1(p: *mut u8) {
        IllegalOperation::d1(p)
    }
    pe.throw(IllegalOperation::TI.as_ptr().cast(), d1)
}

/// `CollectionType` as a `Printable` (`operator<<(ostream&, CollectionType)`
/// prints "list", "set", "dictionary", or nothing).
fn collection_type_printable(ct: u32) -> Printable {
    crate::db::p_bytes(match ct {
        L::CollectionType_List => b"list",
        L::CollectionType_Set => b"set",
        L::CollectionType_Dictionary => b"dictionary",
        _ => b"",
    })
}

// ---------------------------------------------------------------------------
// Inlined constructors
// ---------------------------------------------------------------------------

#[allow(clashing_extern_declarations)]
extern "C" {
    #[link_name = "_ZTVN5realm19ObjCollectionParentE"]
    static OCP_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm14CollectionBaseE"]
    static COLLECTION_BASE_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm3LstINS_5MixedEEE"]
    static LST_MIXED_VTABLE: [*const u8; 0];
}
pub(crate) fn vt_ocp() -> *const u8 {
    (&raw const OCP_VTABLE).cast()
}
pub(crate) fn vt_collection_base() -> *const u8 {
    (&raw const COLLECTION_BASE_VTABLE).cast()
}
pub(crate) fn vt_lst_mixed() -> *const u8 {
    (&raw const LST_MIXED_VTABLE).cast()
}

/// `Lst<Mixed>` (0xe0), as `link_translator.rs` lays it out.
pub(crate) const LST_SIZE: usize = 0xe0;
const LST_OCP: usize = 0x10;
const LST_OBJ: usize = 0x30;
const LST_COL_PARENT: usize = 0x70;
const LST_INDEX: usize = 0x80;
const LST_COL: usize = 0x88;
const LST_NULLABLE: usize = 0xa4;
const LST_PARENT: usize = 0xa8;
const LST_ALLOC: usize = 0xb0;
const LST_CP: usize = 0xb8;
const LST_LEVEL: usize = 0xd0;
const LST_TREE: usize = 0xd8;
const _: () = assert!(LST_SIZE == SIZE - 0x18);

/// The `CollectionBaseImpl(CollectionParent& parent, Index index)` part shared
/// by both inlined constructors: `m_obj_mem(parent.get_object())`, `m_index`,
/// `m_col_key(parent.get_col_key())`, `m_parent(&parent)`,
/// `m_alloc(&m_obj_mem.get_alloc())`. The member offsets of `Lst<Mixed>` and
/// `Dictionary` agree up to `m_alloc`.
unsafe fn cbi_from_parent(p: *mut u8, parent: *mut u8, index: u64) {
    wr(p, OCP, vt_ocp().add(0x10));
    wr::<u64>(p, OCP + 8, 0);
    wr::<u64>(p, OCP + 16, 0);
    wr::<u8>(p, OCP + L::CollectionParent_m_level, 0);
    core::ptr::copy_nonoverlapping(cp_get_object(parent), p.add(OBJ), OBJ_COPY);
    wr::<u64>(p, COL_PARENT, 0);
    wr::<u64>(p, COL_PARENT + 8, 0);
    wr(p, INDEX, index);
    wr(p, COL_KEY, cp_get_col_key(parent));
    wr::<u64>(p, CONTENT_VERSION, 0);
    wr::<u64>(p, LAST_CONTENT_VERSION, 0);
    wr::<u32>(p, PARENT_VERSION, 0);
    wr::<u8>(p, NULLABLE, 0);
    wr(p, PARENT, parent);
    wr(p, ALLOC, obj_get_alloc(p.add(OBJ)));
}
const _: () = assert!(LST_OCP == OCP && LST_OBJ == OBJ && LST_COL_PARENT == COL_PARENT && LST_INDEX == INDEX);
const _: () = assert!(LST_COL == COL_KEY && LST_NULLABLE == NULLABLE && LST_PARENT == PARENT && LST_ALLOC == ALLOC);
const _: () = assert!(LST_CP == CP && LST_LEVEL == LEVEL);

/// `Dictionary(CollectionParent& parent, Index index)` at `d`. The key type
/// stays `type_String` (`get_key_type` is not called).
pub(crate) unsafe fn ctor_parent(d: *mut u8, parent: *mut u8, index: u64) {
    set_dict_vptrs(d);
    cbi_from_parent(d, parent, index);
    cp_and_members(d, 0);
}

/// `Lst<Mixed>(CollectionParent& parent, Index index)` at `l`.
pub(crate) unsafe fn lst_ctor_parent(l: *mut u8, parent: *mut u8, index: u64) {
    let vt = vt_lst_mixed();
    wr(l, 0, vt.add(0x10));
    wr(l, 8, vt.add(0x1d8));
    cbi_from_parent(l, parent, index);
    wr(l, LST_CP, vt.add(0x208));
    wr::<u64>(l, LST_CP + 8, 0);
    wr::<u64>(l, LST_CP + 16, 0);
    wr::<u8>(l, LST_LEVEL, 0);
    wr::<u64>(l, LST_TREE, 0);
}

/// `Lst<Mixed>(ColKey col_key, uint8_t level)` at `l`, then
/// `check_column_type<Mixed>(col_key)`. Returns false where that throws:
/// the caller destroys the partial object and throws.
pub(crate) unsafe fn lst_ctor_colkey(l: *mut u8, ck: i64, lvl: u8) -> bool {
    core::ptr::write_bytes(l, 0, LST_SIZE);
    let vt = vt_lst_mixed();
    wr(l, 0, vt.add(0x10));
    wr(l, 8, vt.add(0x1d8));
    wr(l, OCP, vt_ocp().add(0x10));
    obj_default(l.add(OBJ));
    wr(l, LST_COL, ck);
    wr::<u8>(l, LST_NULLABLE, ((ck as u64 >> ATTR_NULLABLE_SHIFT) & 1) as u8);
    wr(l, LST_CP, vt.add(0x208));
    wr::<u8>(l, LST_LEVEL, lvl);
    ck == NULL_COL_KEY || col_type(ck) == COL_TYPE_MIXED
}

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNK5realm3LstINS_5MixedEE16remove_backlinksERNS_12CascadeStateE"]
    pub(super) fn lst_mixed_remove_backlinks(l: *const u8, state: *mut u8) -> bool;
    #[link_name = "_ZN5realm3LstINS_5MixedEED1Ev"]
    pub(crate) fn lst_mixed_d1(l: *mut u8);
    #[link_name = "_ZN5realm3LstINS_5MixedEE7nullifyENS_7ObjLinkE"]
    pub(super) fn lst_mixed_nullify(l: *mut u8, link: ObjLink) -> bool;
    #[link_name = "_ZN5realm3LstINS_5MixedEE12replace_linkENS_7ObjLinkES3_"]
    pub(super) fn lst_mixed_replace_link(l: *mut u8, old: ObjLink, new: ObjLink) -> bool;
    #[link_name = "_ZN5realm18CollectionBaseImplINS_7LstBaseEE9set_ownerESt10shared_ptrINS_16CollectionParentEENS_11StableIndexE"]
    fn cbi_lst_set_owner_parent(l: *mut u8, parent: *mut [*mut u8; 2], index: u64);
}

// ---------------------------------------------------------------------------
// Nested collections
// ---------------------------------------------------------------------------

/// `void Dictionary::insert_collection(const PathElement&, CollectionType)`
#[export_name = "_ZN5realm10Dictionary17insert_collectionERKNS_11PathElementENS_14CollectionTypeE"]
pub unsafe extern "C-unwind" fn insert_collection(this: *mut u8, path_elem: *const u8, ct: u32) {
    if ct == COLLECTION_TYPE_SET {
        throw(Exc::IllegalOperation, 0, b"Set nested in Dictionary is not supported");
    }
    collection_parent_check_level(this.add(CP));
    insert_impl(this, path_key(path_elem), m_ref(0, ct));
}

/// `_Sp_counted_ptr_inplace<T>` layout: vptr, use/weak counts, then `T`.
pub(crate) const INPLACE_OBJ: usize = 16;
/// `.LC44`: use count 1, weak count 1.
pub(crate) const COUNTS_ONE_ONE: u64 = 0x0000_0001_0000_0001;

/// `__enable_shared_from_this_base(cb, p)` for a new owner `{obj, cb}`: when
/// the `CollectionParent` subobject's weak_this has expired, point it here.
pub(crate) unsafe fn enable_shared_from_this(cp: *mut u8, cb: *mut u8) {
    let old: *mut u8 = rd(cp, 16);
    if !old.is_null() && rd::<i32>(old, 8) != 0 {
        return;
    }
    wr(cp, 8, cp);
    sp_weak_add_ref(cb);
    if !old.is_null() {
        sp_weak_release(old);
    }
    wr(cp, 16, cb);
}

/// `std::make_shared<Dictionary>(*this)` converted to
/// `shared_ptr<CollectionParent>`: `{obj + CP, cb}`.
unsafe fn make_shared_copy(this: *const u8) -> [*mut u8; 2] {
    let cb = operator_new(INPLACE_OBJ + SIZE);
    wr(cb, 0, rtti::sp_inplace_dictionary_vtable().add(0x10));
    wr::<u64>(cb, 8, COUNTS_ONE_ONE);
    let obj = cb.add(INPLACE_OBJ);
    struct Undo(*mut u8);
    impl Drop for Undo {
        fn drop(&mut self) {
            unsafe { operator_delete(self.0, INPLACE_OBJ + SIZE) }
        }
    }
    let g = Undo(cb);
    copy_construct(obj, this);
    core::mem::forget(g);
    enable_shared_from_this(obj.add(CP), cb);
    [obj.add(CP), cb]
}

/// The `get_shared` lambda: `weak_from_this().lock()`, or a copy of this
/// dictionary when it is not owned by a shared_ptr.
unsafe fn get_shared(this: *mut u8) -> SharedPtr {
    get_shared_with(this, make_shared_copy)
}

/// `get_shared` for a collection whose `CollectionParent` base is at `CP`
/// (`Dictionary` and `Lst<Mixed>` agree), `copy` making the owned copy.
pub(crate) unsafe fn get_shared_with(this: *mut u8, copy: unsafe fn(*const u8) -> [*mut u8; 2]) -> SharedPtr {
    let make_shared_copy = copy;
    let wp: *mut u8 = rd(this, CP + 8);
    let wcb: *mut u8 = rd(this, CP + 16);
    if wcb.is_null() {
        return SharedPtr(make_shared_copy(this));
    }
    sp_weak_add_ref(wcb);
    struct WeakTmp(*mut u8);
    impl Drop for WeakTmp {
        fn drop(&mut self) {
            unsafe { sp_weak_release(self.0) }
        }
    }
    let weak = WeakTmp(wcb);
    if crate::db::sp_counts(wcb, crate::db::SP_USE).load(core::sync::atomic::Ordering::Relaxed) == 0 {
        let r = SharedPtr(make_shared_copy(this));
        drop(weak);
        return r;
    }
    let r = if sp_add_ref_lock(wcb) { SharedPtr([wp, wcb]) } else { SharedPtr::null() };
    drop(weak);
    r
}

/// `do_get_collection<T>(path_elem)` into `ret` (a `shared_ptr<T>`).
unsafe fn do_get_collection(ret: *mut [*mut u8; 2], this: *mut u8, path_elem: *const u8, dict: bool) {
    update(this);
    let shared = get_shared(this);
    let lvl = level(this).wrapping_add(1);
    let ck = col_key(this);
    make_nested(ret, shared, ck, lvl, dict, || build_index(this, path_key(path_elem)));
}

/// The rest of `do_get_collection<T>`: `std::make_shared<T>(col_key, lvl)`,
/// then `ret->set_owner(shared, index())`.
pub(crate) unsafe fn make_nested(
    ret: *mut [*mut u8; 2],
    shared: SharedPtr,
    ck: i64,
    lvl: u8,
    dict: bool,
    index: impl FnOnce() -> u64,
) {
    let (obj, cb, size, vt) = if dict {
        (INPLACE_OBJ, 0, SIZE, rtti::sp_inplace_dictionary_vtable())
    } else {
        (INPLACE_OBJ, 0, LST_SIZE, rtti::sp_inplace_lst_mixed_vtable())
    };
    let _ = cb;
    (*ret)[0] = core::ptr::null_mut();
    let block = operator_new(INPLACE_OBJ + size);
    wr(block, 0, vt.add(0x10));
    wr::<u64>(block, 8, COUNTS_ONE_ONE);
    let p = block.add(obj);
    if dict {
        struct Undo(*mut u8);
        impl Drop for Undo {
            fn drop(&mut self) {
                unsafe { operator_delete(self.0, INPLACE_OBJ + SIZE) }
            }
        }
        let g = Undo(block);
        ctor_colkey(p, ck, lvl.into());
        core::mem::forget(g);
    } else if !lst_ctor_colkey(p, ck, lvl) {
        // The exception is built inside the constructor, while the block is
        // still allocated; unwinding then destroys the built members and
        // frees the block, before the exception propagates.
        throw_invalid_column_key(|| {
            lst_partial_destroy(p);
            operator_delete(block, INPLACE_OBJ + LST_SIZE);
        });
    }
    (*ret)[0] = p;
    (*ret)[1] = block;
    // From here `ret` owns the new collection.
    struct RetGuard(*mut [*mut u8; 2]);
    impl Drop for RetGuard {
        fn drop(&mut self) {
            unsafe {
                let cb = (*self.0)[1];
                if !cb.is_null() {
                    sp_release(cb);
                }
            }
        }
    }
    let rg = RetGuard(ret);
    enable_shared_from_this(p.add(CP), block);
    let index = index();
    // ret->set_owner(shared, index): `shared` is copied into the argument.
    let mut arg = [shared.0[0], shared.0[1]];
    if !arg[1].is_null() {
        sp_add_ref(arg[1]);
    }
    struct ArgGuard<'a>(&'a mut [*mut u8; 2]);
    impl Drop for ArgGuard<'_> {
        fn drop(&mut self) {
            if !self.0[1].is_null() {
                unsafe { sp_release(self.0[1]) }
            }
        }
    }
    let ag = ArgGuard(&mut arg);
    if dict {
        set_owner_parent(p, ag.0, index);
    } else {
        // Lst<Mixed>::set_owner(shared_ptr, Index) is Base::set_owner.
        cbi_lst_set_owner_parent(p, ag.0, index);
    }
    drop(ag);
    core::mem::forget(rg);
    drop(shared);
}

/// The members a throwing `check_column_type<Mixed>` leaves to destroy.
pub(crate) unsafe fn lst_partial_destroy(l: *mut u8) {
    collection_parent_d2(l.add(LST_CP));
    collection_parent_d2(l.add(LST_OCP));
    wr(l, 0, vt_collection_base().add(0x10));
    crate::collection::collection_d2(l);
}

/// `throw InvalidColumnKey()` from `check_column_type<Mixed>`; `unwind`
/// runs once the exception object is built, as the enclosing
/// `make_shared`'s cleanup does.
#[cold]
unsafe fn throw_invalid_column_key(unwind: impl FnOnce()) -> ! {
    use crate::exceptions::InvalidColumnKey;
    /// Runs the cleanup once, also if building the exception throws.
    struct Cleanup<F: FnOnce()>(Option<F>);
    impl<F: FnOnce()> Drop for Cleanup<F> {
        fn drop(&mut self) {
            if let Some(f) = self.0.take() {
                f()
            }
        }
    }
    let cleanup = Cleanup(Some(unwind));
    let pe = PendingException::new(L::Exception_SIZE);
    let e = pe.ptr();
    let msg = b"Invalid column key";
    crate::exceptions::invalid_argument_c1(e, crate::error_codes::code::InvalidProperty, msg.len(), msg.as_ptr());
    *(e as *mut *const u8) = (InvalidColumnKey::VTABLE.as_ptr() as *const u8).wrapping_add(16);
    drop(cleanup);
    unsafe extern "C" fn d1(p: *mut u8) {
        InvalidColumnKey::d1(p)
    }
    pe.throw(InvalidColumnKey::TI.as_ptr().cast(), d1)
}

/// `DictionaryPtr Dictionary::get_dictionary(const PathElement&) const`
#[export_name = "_ZNK5realm10Dictionary14get_dictionaryERKNS_11PathElementE"]
pub unsafe extern "C-unwind" fn get_dictionary(ret: *mut [*mut u8; 2], this: *mut u8, path_elem: *const u8) -> *mut [*mut u8; 2] {
    do_get_collection(ret, this, path_elem, true);
    ret
}

/// `std::shared_ptr<Lst<Mixed>> Dictionary::get_list(const PathElement&) const`
#[export_name = "_ZNK5realm10Dictionary8get_listERKNS_11PathElementE"]
pub unsafe extern "C-unwind" fn get_list(ret: *mut [*mut u8; 2], this: *mut u8, path_elem: *const u8) -> *mut [*mut u8; 2] {
    do_get_collection(ret, this, path_elem, false);
    ret
}

/// `get_dictionary(key.get_string())` / `get_list(...)` with a temporary
/// `PathElement`.
pub(super) unsafe fn get_nested(this: *mut u8, key: &Mixed, dict: bool) -> SharedPtr {
    let mut pe = [0u64; PE_SIZE / 8];
    let pep = pe.as_mut_ptr().cast::<u8>();
    path_element_from_string(pep, m_get_string(key));
    struct PeGuard(*mut u8);
    impl Drop for PeGuard {
        fn drop(&mut self) {
            unsafe { crate::unicode::std_string_dispose(self.0) }
        }
    }
    let g = PeGuard(pep);
    let mut ret = [core::ptr::null_mut(); 2];
    do_get_collection(&mut ret, this, pep, dict);
    drop(g);
    SharedPtr(ret)
}

// ---------------------------------------------------------------------------
// CollectionParent overrides
// ---------------------------------------------------------------------------

/// `void Dictionary::add_index(Path& path, const Index& index) const`
#[export_name = "_ZNK5realm10Dictionary9add_indexERSt6vectorINS_11PathElementESaIS2_EERKNS_11StableIndexE"]
pub unsafe extern "C-unwind" fn add_index(this: *mut u8, path: *mut u8, index: *const u64) {
    let ndx = tree::mixed_find_key(values(this), salt_of(*index));
    let k = tree::string_get(keys(this), ndx);
    path_emplace_back_string(path, k);
}

/// `size_t Dictionary::find_index(const Index& index) const`
#[export_name = "_ZNK5realm10Dictionary10find_indexERKNS_11StableIndexE"]
pub unsafe extern "C-unwind" fn find_index(this: *mut u8, index: *const u64) -> usize {
    update(this);
    tree::mixed_find_key(values(this), salt_of(*index))
}

/// `ref_type Dictionary::get_collection_ref(Index, CollectionType) const`
#[export_name = "_ZNK5realm10Dictionary18get_collection_refENS_11StableIndexENS_14CollectionTypeE"]
pub unsafe extern "C-unwind" fn get_collection_ref(this: *mut u8, index: u64, ct: u32) -> usize {
    let ndx = tree::mixed_find_key(values(this), salt_of(index));
    if ndx != NPOS {
        let val = tree::mixed_get(values(this), ndx);
        if m_is(&val, ct as i32) {
            return val.w[0] as usize;
        }
        throw_not_a(ct);
    }
    throw_stale(b"This collection is no more")
}

/// `bool Dictionary::check_collection_ref(Index, CollectionType) const noexcept`
#[export_name = "_ZNK5realm10Dictionary20check_collection_refENS_11StableIndexENS_14CollectionTypeE"]
pub unsafe extern "C-unwind" fn check_collection_ref(this: *mut u8, index: u64, ct: u32) -> bool {
    crate::cxx::noexcept(|| {
        let ndx = tree::mixed_find_key(values(this), salt_of(index));
        if ndx != NPOS {
            return m_is(&tree::mixed_get(values(this), ndx), ct as i32);
        }
        false
    })
}

/// `void Dictionary::set_collection_ref(Index, ref_type, CollectionType)`
#[export_name = "_ZN5realm10Dictionary18set_collection_refENS_11StableIndexEmNS_14CollectionTypeE"]
pub unsafe extern "C-unwind" fn set_collection_ref(this: *mut u8, index: u64, r: usize, ct: u32) {
    let ndx = tree::mixed_find_key(values(this), salt_of(index));
    if ndx == NPOS {
        throw_stale(b"Collection has been deleted");
    }
    tree::mixed_set(values(this), ndx, m_ref(r, ct));
}

/// `FullPath Dictionary::get_path() const` = `Base::get_path()`.
#[export_name = "_ZNK5realm10Dictionary8get_pathEv"]
pub unsafe extern "C-unwind" fn get_path(ret: *mut u8, this: *const u8) -> *mut u8 {
    let p: *mut u8 = rd(this, PARENT);
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8) -> *mut u8 =
        core::mem::transmute(vfn(p, L::CollectionParent_get_path_VSLOT));
    f(ret, p);
    struct PathGuard(*mut u8);
    impl Drop for PathGuard {
        fn drop(&mut self) {
            unsafe { path_dispose(self.0) }
        }
    }
    let g = PathGuard(ret.add(L::FullPath_path_from_top));
    cp_add_index(p, ret.add(L::FullPath_path_from_top), this.add(INDEX));
    core::mem::forget(g);
    ret
}

/// `Path Dictionary::get_short_path() const` = `Base::get_short_path()`.
#[export_name = "_ZNK5realm10Dictionary14get_short_pathEv"]
pub unsafe extern "C-unwind" fn get_short_path(ret: *mut u8, this: *const u8) -> *mut u8 {
    let p: *mut u8 = rd(this, PARENT);
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8) -> *mut u8 =
        core::mem::transmute(vfn(p, L::CollectionParent_get_short_path_VSLOT));
    f(ret, p);
    struct PathGuard(*mut u8);
    impl Drop for PathGuard {
        fn drop(&mut self) {
            unsafe { path_dispose(self.0) }
        }
    }
    let g = PathGuard(ret);
    cp_add_index(p, ret, this.add(INDEX));
    core::mem::forget(g);
    ret
}

pub(crate) unsafe fn cp_add_index(p: *mut u8, path: *mut u8, index: *const u8) {
    let f: unsafe extern "C-unwind" fn(*const u8, *mut u8, *const u8) =
        core::mem::transmute(vfn(p, L::CollectionParent_add_index_VSLOT));
    f(p, path, index)
}

/// `StablePath Dictionary::get_stable_path() const` = `Base::get_stable_path()`.
#[export_name = "_ZNK5realm10Dictionary15get_stable_pathEv"]
pub unsafe extern "C-unwind" fn get_stable_path(ret: *mut u8, this: *const u8) -> *mut u8 {
    let p: *mut u8 = rd(this, PARENT);
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8) -> *mut u8 =
        core::mem::transmute(vfn(p, L::CollectionParent_get_stable_path_VSLOT));
    f(ret, p);
    // ret.push_back(m_index)
    let begin: *mut u64 = rd(ret, 0);
    let end: *mut u64 = rd(ret, 8);
    let cap: *mut u64 = rd(ret, 16);
    let idx: u64 = rd(this, INDEX);
    if end != cap {
        end.write(idx);
        wr(ret, 8, end.add(1));
        return ret;
    }
    let n = end.offset_from(begin) as usize;
    // `ret` is not yet a constructed return value, so the caller does not
    // destroy it if the push_back below throws: free the parent's buffer here.
    struct FreeBuf(*mut u64, *mut u64);
    impl Drop for FreeBuf {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { operator_delete(self.0.cast(), self.1 as usize - self.0 as usize) }
            }
        }
    }
    let guard = FreeBuf(begin, cap);
    const MAX: usize = isize::MAX as usize / 8;
    if n == MAX {
        crate::table_view::throw_length_error(b"vector::_M_realloc_append\0");
    }
    let mut len = n + core::cmp::max(n, 1);
    if len > MAX {
        len = MAX;
    }
    let nb = operator_new(len * 8) as *mut u64;
    core::mem::forget(guard);
    nb.add(n).write(idx);
    if n > 0 {
        core::ptr::copy_nonoverlapping(begin, nb, n);
    }
    if !begin.is_null() {
        operator_delete(begin.cast(), cap as usize - begin as usize);
    }
    wr(ret, 0, nb);
    wr(ret, 8, nb.add(n + 1));
    wr(ret, 16, nb.add(len));
    ret
}

// ---------------------------------------------------------------------------
// clone_collection
// ---------------------------------------------------------------------------

#[allow(clashing_extern_declarations)]
extern "C" {
    #[link_name = "_ZTVSt19_Sp_counted_deleterIPN5realm10DictionaryESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static SP_DELETER_DICTIONARY_VTABLE: [*const u8; 0];
}

/// `CollectionBasePtr Dictionary::clone_collection() const`:
/// `std::make_unique<Dictionary>(m_obj_mem, get_col_key())` converted to a
/// `shared_ptr` (a `_Sp_counted_deleter` block, then `enable_shared_from_this`).
#[export_name = "_ZNK5realm10Dictionary16clone_collectionEv"]
pub unsafe extern "C-unwind" fn clone_collection(ret: *mut [*mut u8; 2], this: *const u8) -> *mut [*mut u8; 2] {
    let ck = col_key(this);
    let d = operator_new(SIZE);
    struct FreeD(*mut u8);
    impl Drop for FreeD {
        fn drop(&mut self) {
            unsafe { operator_delete(self.0, SIZE) }
        }
    }
    let g = FreeD(d);
    ctor_colkey(d, ck, 1);
    let g2 = PartialDict(d);
    set_owner_obj(d, this.add(OBJ), ck);
    (*ret)[0] = d;
    (*ret)[1] = core::ptr::null_mut();
    let cb = operator_new(24);
    wr(cb, 0, (&raw const SP_DELETER_DICTIONARY_VTABLE).cast::<u8>().add(0x10));
    wr::<u64>(cb, 8, COUNTS_ONE_ONE);
    wr(cb, 16, d);
    (*ret)[1] = cb;
    core::mem::forget(g2);
    core::mem::forget(g);
    enable_shared_from_this(d.add(CP), cb);
    ret
}

// ---------------------------------------------------------------------------
// Linked objects
// ---------------------------------------------------------------------------

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNK5realm3Obj16get_target_tableENS_6ColKeyE"]
    fn obj_get_target_table(obj: *const u8, col: i64) -> TableRef;
    #[link_name = "_ZN5realm5Table20create_linked_objectEv"]
    fn table_create_linked_object(ret: *mut u8, t: *mut u8) -> *mut u8;
    #[link_name = "_ZN5realm5Table13create_objectENS_6ObjKeyERKNS_11FieldValuesE"]
    fn table_create_object(ret: *mut u8, t: *mut u8, key: i64, values: *const u8) -> *mut u8;
    #[link_name = "_ZN5realm5Group10get_objectENS_7ObjLinkE"]
    fn group_get_object(ret: *mut u8, g: *mut u8, link: ObjLink) -> *mut u8;
    #[link_name = "_ZNK5realm8TableRefdeEv"]
    fn table_ref_deref(r: *const TableRef) -> *mut u8;
}

/// `Obj Dictionary::create_and_insert_linked_object(Mixed key)`
#[export_name = "_ZN5realm10Dictionary31create_and_insert_linked_objectENS_5MixedE"]
pub unsafe extern "C-unwind" fn create_and_insert_linked_object(ret: *mut u8, this: *mut u8, key: Mixed) -> *mut u8 {
    // get_target_table() = get_obj().get_target_table(m_col_key)
    let tr = obj_get_target_table(this.add(OBJ), col_key(this));
    let t = table_ref_deref(&tr);
    if rd::<u8>(t, L::Table_m_table_type) == L::Table_Type_Embedded as u8 {
        table_create_linked_object(ret, t);
    } else {
        // create_object(ObjKey(), {}): an empty FieldValues (a vector).
        let fv = [0u64; 3];
        table_create_object(ret, t, -1, fv.as_ptr().cast());
    }
    let k: i64 = rd(ret, L::Obj_m_key);
    insert_impl(this, key, if k != -1 { Mixed { m_type: (T_LINK + 1) as u32, _pad: 0, w: [k as u64, 0] } } else { NULL_MIXED });
    ret
}

/// `Obj Dictionary::get_object(StringData key)`
#[export_name = "_ZN5realm10Dictionary10get_objectENS_10StringDataE"]
pub unsafe extern "C-unwind" fn get_object_by_key(ret: *mut u8, this: *mut u8, key: StringData) -> *mut u8 {
    if let Some(val) = try_get_impl(this, m_string(key)) {
        if m_is(&val, T_TYPED_LINK) {
            let tr = get_table(this);
            let t = table_ref_arrow(&tr);
            group_get_object(ret, table_get_parent_group(t), m_get_link(&val));
            return ret;
        }
    }
    obj_default(ret);
    ret
}

// ---------------------------------------------------------------------------
// swap_content
// ---------------------------------------------------------------------------

/// `void Dictionary::swap_content(Array& fields1, Array& fields2, size_t, size_t)`
pub(super) unsafe fn swap_content(this: *mut u8, fields1: *mut u8, fields2: *mut u8, index1: usize, index2: usize) {
    use crate::array_mixed as am;
    use crate::array_string as ast;
    let mut buf1 = StdStringObj::new();
    crate::serializer::s_init_empty(buf1.ptr());
    buf1.constructed(crate::unicode::std_string_dispose);
    let mut buf2 = StdStringObj::new();
    crate::serializer::s_init_empty(buf2.ptr());
    buf2.constructed(crate::unicode::std_string_dispose);

    // Swap keys
    use crate::cluster::leaf::{Kind, LeafBuf};
    let a = alloc(this);
    let mut kbuf = LeafBuf::new();
    let keys = kbuf.construct(Kind::String, a);
    let k = keys.p;
    let fp1 = fields1.add(L::Array_ARRAYPARENT_BASE);
    let fp2 = fields2.add(L::Array_ARRAYPARENT_BASE);
    keys.set_parent(fp1, 1);
    keys.init_from_parent();
    crate::serializer::s_assign(buf1.ptr(), sd_bytes(ast::get(k, index1)));

    keys.set_parent(fp2, 1);
    keys.init_from_parent();
    crate::serializer::s_assign(buf2.ptr(), sd_bytes(ast::get(k, index2)));
    ast::set(k, index2, s_sd(buf1.ptr()));

    keys.set_parent(fp1, 1);
    keys.init_from_parent();
    ast::set(k, index1, s_sd(buf2.ptr()));

    // Swap values
    let mut vbuf = LeafBuf::new();
    let vals = vbuf.construct(Kind::Mixed, a);
    let v = vals.p;
    vals.set_parent(fp1, 2);
    vals.init_from_parent();
    let mut val1 = NULL_MIXED;
    am::get(&mut val1, v, index1);
    mixed_use_buffer(&mut val1, buf1.ptr());

    vals.set_parent(fp2, 2);
    vals.init_from_parent();
    let mut val2 = NULL_MIXED;
    am::get(&mut val2, v, index2);
    mixed_use_buffer(&mut val2, buf2.ptr());
    am::set(v, index2, val1);

    vals.set_parent(fp1, 2);
    vals.init_from_parent();
    am::set(v, index1, val2);
    drop(vbuf);
    drop(kbuf);
}

fn sd_bytes<'a>(s: StringData) -> &'a [u8] {
    if s.size == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(s.data, s.size) }
    }
}
unsafe fn s_sd(s: *const u8) -> StringData {
    let b = crate::serializer::s_bytes(s);
    StringData { data: b.as_ptr(), size: b.len() }
}

/// `Mixed::use_buffer(std::string& buf)`: a string or binary value is copied
/// into `buf` and then refers to it.
unsafe fn mixed_use_buffer(m: &mut Mixed, buf: *mut u8) {
    if m_is_null(m) {
        return;
    }
    let t = m_get_type(m);
    if t == T_STRING || t == L::DataType_Binary {
        let src = sd_bytes(m_string_val(m));
        crate::serializer::s_assign(buf, src);
        let b = crate::serializer::s_bytes(buf);
        m.w = [b.as_ptr() as u64, b.len() as u64];
    }
}
