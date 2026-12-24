//! `LinkTranslator` (link_translator.cpp): the constructor, `run()`, the
//! class's vtable and RTTI, and the weak members that link_translator.cpp.o is
//! the first archive member to define (`ObjCollectionBase<SetBase>`'s
//! destructors and `Set<Mixed>::get`).
//!
//! `run()` builds the collection accessor on its own stack and hands it to
//! the subclass. The oracle inlines `Obj::get_linklist`, `Obj::get_list<Mixed>`,
//! `Obj::get_linkset` and `Obj::get_set<Mixed>` (constructors included), so the
//! accessors are built here store by store from the oracle's object code; every
//! out-of-line call (`Lst<ObjKey>(ColKey)`, `set_owner`, `build_index`,
//! `get_alloc`, `check_column_type<ObjKey>`, the destructors) is made in the
//! oracle's order. None of these locals touch the heap themselves, so the heap
//! history is the callees'.
//!
//! `Lst<ObjKey>::~Lst()` and `ObjCollectionBase<LstBase>::~ObjCollectionBase()`
//! are weak and first defined by copy_replication.cpp.o (ported): they are
//! reached through weak-undefined GOT thunks so that object is never pulled
//! back in.

use crate::abi::layout as L;
use crate::cxx::{PendingException, StdStringObj};
use crate::unicode::std_string_dispose;

const OBJ_WORDS: usize = L::Obj_SIZE / 8;
const _: () = assert!(L::Obj_SIZE == 0x40);
/// The bytes of `Obj` its copy constructor copies (not the tail padding).
const OBJ_COPY_BYTES: usize = 0x3d;

/// `LinkTranslator`: vptr, `Obj m_origin_obj`, `ColKey m_origin_col_key`.
const LT_OBJ: usize = 8;
const LT_COL: usize = 0x48;

/// The pure virtual slots, in declaration order.
const ON_LIST_OF_LINKS: usize = 0x00;
const ON_LIST_OF_MIXED: usize = 0x08;
const ON_SET_OF_LINKS: usize = 0x10;
const ON_SET_OF_MIXED: usize = 0x18;
const ON_DICTIONARY: usize = 0x20;
const ON_LINK_PROPERTY: usize = 0x28;
const ON_MIXED_PROPERTY: usize = 0x30;

/// `ColKey` bits: attributes start at bit 22, the type is bits 16..22.
const COL_ATTR_LIST: i64 = 1 << (22 + 5);
const COL_ATTR_DICTIONARY: i64 = 1 << (22 + 6);
const COL_ATTR_SET: i64 = 1 << (22 + 7);
const COL_NULLABLE_SHIFT: u32 = 26;
const COL_TYPE_MIXED: i64 = 6;
const COL_TYPE_LINK: i64 = 12;

#[inline]
fn col_type(col: i64) -> i64 {
    (col >> 16) & 0x3f
}

/// `LnkLst` (0xe8): `ObjCollectionBase<LstBase>` vptrs at 0 / 8, the
/// unresolved vector at 0x10, `Lst<ObjKey> m_list` at 0x28.
const LNKLST_SIZE: usize = L::LnkLst_SIZE;
const LL_LIST: usize = 0x28;
const _: () = assert!(LNKLST_SIZE == 0xe8);

/// `Lst<Mixed>` (0xe0). Member offsets as the inlined constructor stores them.
const LST_MIXED_SIZE: usize = 0xe0;
const LST_OCP: usize = 0x10;
const LST_SHARED: usize = 0x78;
const LST_OBJ: usize = 0x30;
const LST_INDEX: usize = 0x80;
const LST_COL: usize = 0x88;
const LST_NULLABLE: usize = 0xa4;
const LST_PARENT: usize = 0xa8;
const LST_ALLOC: usize = 0xb0;
const LST_CP2: usize = 0xb8;
const LST_TREE: usize = 0xd8;

/// `LnkSet` (0xf0): vptrs at 0 / 0x10, `Set<ObjKey> m_set` at 0x30.
const LNKSET_SIZE: usize = 0xf0;
const LS_SET: usize = 0x30;
/// `Set<T>` (0xc0) members.
const SET_SIZE: usize = 0xc0;
const SET_OCP: usize = 0x18;
const SET_OBJ: usize = 0x38;
const SET_COL: usize = 0x90;
const SET_NULLABLE: usize = 0xac;
const _: () = assert!(LS_SET + SET_SIZE == LNKSET_SIZE);

const DICTIONARY_SIZE: usize = L::Dictionary_SIZE;

#[allow(clashing_extern_declarations)]
extern "C" {
    #[link_name = "_ZTVN5realm6LnkLstE"]
    pub(crate) static LNKLST_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm6LnkSetE"]
    pub(crate) static LNKSET_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm3LstINS_5MixedEEE"]
    pub(crate) static LST_MIXED_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm3SetINS_6ObjKeyEEE"]
    pub(crate) static SET_OBJKEY_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm3SetINS_5MixedEEE"]
    pub(crate) static SET_MIXED_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm19ObjCollectionParentE"]
    static OCP_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm18CollectionBaseImplINS_7LstBaseEEE"]
    static CBI_LST_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm17ObjCollectionBaseINS_7SetBaseEEE"]
    static OCB_SET_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm7SetBaseE"]
    static SETBASE_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm14CollectionBaseE"]
    static COLLECTION_BASE_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN10__cxxabiv117__class_type_infoE"]
    static CLASS_TYPE_INFO_VTABLE: [*const u8; 0];

    #[link_name = "_ZTIN5realm15InvalidArgumentE"]
    pub(crate) static TI_INVALID_ARGUMENT: u8;
    #[link_name = "_ZTIN5realm16InvalidColumnKeyE"]
    pub(crate) static TI_INVALID_COLUMN_KEY: u8;
    #[link_name = "_ZTVN5realm16InvalidColumnKeyE"]
    pub(crate) static INVALID_COLUMN_KEY_VTABLE: [*const u8; 0];
    #[link_name = "_ZTISt13runtime_error"]
    static TI_RUNTIME_ERROR: u8;

    #[link_name = "_ZdlPvm"]
    fn operator_delete_sized(p: *mut u8, n: usize);
    #[link_name = "__cxa_pure_virtual"]
    fn cxa_pure_virtual();
    #[link_name = "_ZN5realm15InvalidArgumentD1Ev"]
    pub(crate) fn invalid_argument_d1(this: *mut u8);
    #[link_name = "_ZN5realm16InvalidColumnKeyD1Ev"]
    pub(crate) fn invalid_column_key_d1(this: *mut u8);
    #[link_name = "_ZNSt13runtime_errorD1Ev"]
    fn std_runtime_error_d1(this: *mut u8);
}

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZN5realm3LstINS_6ObjKeyEEC1ENS_6ColKeyE"]
    pub(crate) fn lst_objkey_c1(this: *mut u8, col: i64);
    #[link_name = "_ZN5realm18CollectionBaseImplINS_7LstBaseEE9set_ownerERKNS_3ObjENS_6ColKeyE"]
    pub(crate) fn cbi_lst_set_owner(this: *mut u8, obj: *const u8, col: i64);
    #[link_name = "_ZN5realm18CollectionBaseImplINS_7SetBaseEE9set_ownerERKNS_3ObjENS_6ColKeyE"]
    pub(crate) fn cbi_set_set_owner(this: *mut u8, obj: *const u8, col: i64);
    #[link_name = "_ZN5realm18CollectionBaseImplINS_7SetBaseEED2Ev"]
    pub(crate) fn cbi_set_d2(this: *mut u8);
    #[link_name = "_ZN5realm17check_column_typeINS_6ObjKeyEEEvNS_6ColKeyE"]
    pub(crate) fn check_column_type_objkey(col: i64);
    #[link_name = "_ZNK5realm3Obj11build_indexENS_6ColKeyE"]
    fn obj_build_index(obj: *const u8, col: i64) -> u64;
    #[link_name = "_ZNK5realm3Obj9get_allocEv"]
    fn obj_get_alloc(obj: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm3Obj14get_dictionaryENS_6ColKeyE"]
    fn obj_get_dictionary(ret: *mut u8, obj: *const u8, col: i64) -> *mut u8;
    #[link_name = "_ZN5realm10DictionaryD1Ev"]
    pub(crate) fn dictionary_d1(this: *mut u8);
    #[link_name = "_ZN5realm3LstINS_5MixedEED1Ev"]
    pub(crate) fn lst_mixed_d1(this: *mut u8);
    #[link_name = "_ZN5realm16CollectionParentD2Ev"]
    pub(crate) fn collection_parent_d2(this: *mut u8);
    #[link_name = "_ZN5realm10CollectionD2Ev"]
    fn collection_d2(this: *mut u8);
    #[link_name = "_ZN5realm7ObjListD2Ev"]
    fn obj_list_d2(this: *mut u8);
    #[link_name = "_ZN5realm15InvalidArgumentC1ENS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEE"]
    pub(crate) fn invalid_argument_c1(this: *mut u8, code: i32, len: usize, msg: *const u8);
    #[link_name = "_ZN5realm4util6formatB5cxx11EPKcSt16initializer_listINS0_9PrintableEE"]
    fn util_format(out: *mut u8, fmt: *const u8, list: *const u8, len: usize);
    #[link_name = "_ZNSt13runtime_errorC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn std_runtime_error_ctor(this: *mut u8, what: *const u8);
}

// Weak-undefined thunks for the copy_replication.cpp.o-first comdats.
core::arch::global_asm!(
    ".pushsection .text.realm_rs_link_translator_thunks,\"ax\",@progbits",
    ".hidden realm_rs_lt_lst_objkey_d1",
    ".globl realm_rs_lt_lst_objkey_d1",
    "realm_rs_lt_lst_objkey_d1:",
    "    movq _ZN5realm3LstINS_6ObjKeyEED1Ev@GOTPCREL(%rip), %rax",
    "    testq %rax, %rax",
    "    jz realm_rs_collection_weak_missing",
    "    jmp *%rax",
    ".hidden realm_rs_lt_ocb_lst_d2",
    ".globl realm_rs_lt_ocb_lst_d2",
    "realm_rs_lt_ocb_lst_d2:",
    "    movq _ZN5realm17ObjCollectionBaseINS_7LstBaseEED2Ev@GOTPCREL(%rip), %rax",
    "    testq %rax, %rax",
    "    jz realm_rs_collection_weak_missing",
    "    jmp *%rax",
    ".popsection",
    options(att_syntax)
);

extern "C-unwind" {
    pub(crate) fn realm_rs_lt_lst_objkey_d1(this: *mut u8);
    pub(crate) fn realm_rs_lt_ocb_lst_d2(this: *mut u8);
}

#[inline]
unsafe fn fld<T>(base: *const u8, off: usize) -> *mut T {
    base.add(off) as *mut T
}

#[inline]
unsafe fn vt(table: *const [*const u8; 0], off: usize) -> *const u8 {
    table.cast::<u8>().add(off)
}

#[inline]
unsafe fn vfn(obj: *const u8, slot: usize) -> *const u8 {
    *(*(obj as *const *const u8)).add(slot).cast::<*const u8>()
}

/// Runs its cleanup when dropped, i.e. also while an exception unwinds.
struct Cleanup<F: FnMut()>(Option<F>);
impl<F: FnMut()> Cleanup<F> {
    fn run(mut self) {
        if let Some(mut f) = self.0.take() {
            f()
        }
    }
    fn disarm(mut self) {
        self.0 = None;
    }
}
impl<F: FnMut()> Drop for Cleanup<F> {
    fn drop(&mut self) {
        if let Some(mut f) = self.0.take() {
            f()
        }
    }
}

/// `Obj::operator bool()` as inlined: either word of the `TableRef`.
#[inline]
unsafe fn obj_truthy(obj: *const u8) -> bool {
    *fld::<u64>(obj, 0) != 0 || *fld::<u64>(obj, 8) != 0
}

// ---------------------------------------------------------------------------
// Constructor
// ---------------------------------------------------------------------------

/// `Obj` passed by value (it is 64 bytes: in memory on the stack).
#[repr(C)]
pub struct ObjVal(pub(crate) [u64; OBJ_WORDS]);
const _: () = assert!(core::mem::size_of::<ObjVal>() == 64);

/// `LinkTranslator::LinkTranslator(Obj origin, ColKey origin_col_key)`
#[export_name = "_ZN5realm14LinkTranslatorC2ENS_3ObjENS_6ColKeyE"]
pub unsafe extern "C" fn link_translator_c2(this: *mut u8, origin: ObjVal, col: i64) {
    *fld::<i64>(this, LT_COL) = col;
    *fld::<*const u8>(this, 0) = LINK_TRANSLATOR_VTABLE.as_ptr().add(2).cast();
    *fld::<[u64; OBJ_WORDS]>(this, LT_OBJ) = origin.0;
}

/// `LinkTranslator::LinkTranslator(Obj origin, ColKey origin_col_key)`
#[export_name = "_ZN5realm14LinkTranslatorC1ENS_3ObjENS_6ColKeyE"]
pub unsafe extern "C" fn link_translator_c1(this: *mut u8, origin: ObjVal, col: i64) {
    link_translator_c2(this, origin, col)
}

// ---------------------------------------------------------------------------
// run()
// ---------------------------------------------------------------------------

type OnCollection = unsafe extern "C-unwind" fn(*mut u8, *mut u8);
type OnProperty = unsafe extern "C-unwind" fn(*mut u8, i64);

/// `void LinkTranslator::run()`
#[export_name = "_ZN5realm14LinkTranslator3runEv"]
pub unsafe extern "C-unwind" fn run(this: *mut u8) {
    let col: i64 = *fld(this, LT_COL);
    let obj = this.add(LT_OBJ) as *const u8;
    if col & COL_ATTR_LIST != 0 {
        match col_type(col) {
            COL_TYPE_LINK => on_lnklst(this, obj, col),
            COL_TYPE_MIXED => on_lst_mixed(this, obj, col),
            t => throw_unhandled(b"LinkTranslator unhandled list type: %1\0", t),
        }
    } else if col & COL_ATTR_SET != 0 {
        match col_type(col) {
            COL_TYPE_LINK => on_lnkset(this, obj, col),
            COL_TYPE_MIXED => on_set_mixed(this, obj, col),
            t => throw_unhandled(b"LinkTranslator unhandled set type: %1\0", t),
        }
    } else if col & COL_ATTR_DICTIONARY != 0 {
        let mut buf = [0u64; DICTIONARY_SIZE / 8];
        let d = buf.as_mut_ptr().cast::<u8>();
        obj_get_dictionary(d, obj, col);
        let g = Cleanup(Some(|| dictionary_d1(d)));
        let f: OnCollection = core::mem::transmute(vfn(this, ON_DICTIONARY));
        f(this, d);
        g.run();
    } else {
        // REALM_ASSERT_EX(!is_collection()) folds away: no collection bit is set.
        match col_type(col) {
            COL_TYPE_LINK => {
                let f: OnProperty = core::mem::transmute(vfn(this, ON_LINK_PROPERTY));
                f(this, col)
            }
            COL_TYPE_MIXED => {
                let f: OnProperty = core::mem::transmute(vfn(this, ON_MIXED_PROPERTY));
                f(this, col)
            }
            t => throw_unhandled(b"LinkTranslator unhandled property type: %1\0", t),
        }
    }
}

/// `LnkLst link_list = m_origin_obj.get_linklist(col); on_list_of_links(link_list);`
unsafe fn on_lnklst(this: *mut u8, obj: *const u8, col: i64) {
    with_lnklst(obj, col, |p| {
        let f: OnCollection = core::mem::transmute(vfn(this, ON_LIST_OF_LINKS));
        f(this, p)
    })
}

/// The `LnkLst` of `obj`'s column `col`, built in place as the inline
/// accessor builds it, handed to `body`, then destroyed.
pub(crate) unsafe fn with_lnklst(obj: *const u8, col: i64, body: impl FnOnce(*mut u8)) {
    let mut buf = [0u64; LNKLST_SIZE / 8];
    let p = buf.as_mut_ptr().cast::<u8>();
    let vp0 = vt(&raw const LNKLST_VTABLE, 0x10);
    let vp1 = vt(&raw const LNKLST_VTABLE, 0x1d8);
    *fld::<*const u8>(p, 0) = vp0;
    *fld::<*const u8>(p, 8) = vp1;
    // the unresolved vector at 0x10..0x28 stays zero
    let base = Cleanup(Some(|| realm_rs_lt_ocb_lst_d2(p)));
    lst_objkey_c1(p.add(LL_LIST), col);
    base.disarm();
    let g = Cleanup(Some(|| {
        // ~LnkLst(): own vptrs, then ~Lst<ObjKey> m_list, then the base.
        *fld::<*const u8>(p, 0) = vp0;
        *fld::<*const u8>(p, 8) = vp1;
        realm_rs_lt_lst_objkey_d1(p.add(LL_LIST));
        realm_rs_lt_ocb_lst_d2(p);
    }));
    cbi_lst_set_owner(p.add(LL_LIST), obj, col);
    body(p);
    g.run();
}

/// `Lst<Mixed> list = m_origin_obj.get_list<Mixed>(col); on_list_of_mixed(list);`
unsafe fn on_lst_mixed(this: *mut u8, obj: *const u8, col: i64) {
    with_lst_mixed(obj, col, |p| {
        let f: OnCollection = core::mem::transmute(vfn(this, ON_LIST_OF_MIXED));
        f(this, p)
    })
}

/// The `Lst<Mixed>` of `obj`'s column `col`, built in place as the inline
/// accessor builds it, handed to `body`, then destroyed.
pub(crate) unsafe fn with_lst_mixed(obj: *const u8, col: i64, body: impl FnOnce(*mut u8)) {
    let mut buf = [0u64; LST_MIXED_SIZE / 8];
    let p = buf.as_mut_ptr().cast::<u8>();
    lst_mixed_init_colkey(p, col);
    // set_owner(obj, col), inlined
    core::ptr::copy_nonoverlapping(obj, p.add(LST_OBJ), OBJ_COPY_BYTES);
    *fld::<*mut u8>(p, LST_PARENT) = p.add(LST_OCP);
    let g = Cleanup(Some(|| lst_mixed_d1(p)));
    *fld::<u64>(p, LST_INDEX) = obj_build_index(obj, col);
    if obj_truthy(obj) {
        *fld::<*mut u8>(p, LST_ALLOC) = obj_get_alloc(obj);
    }
    body(p);
    g.run();
}

/// The inlined `Lst<Mixed>(ColKey)` on the zeroed 0xe0 bytes at `p`: every
/// member as the oracle's stores leave it, then `check_column_type<Mixed>`.
pub(crate) unsafe fn lst_mixed_init_colkey(p: *mut u8, col: i64) {
    // Lst<Mixed>(ColKey): every member as the oracle's stores leave it.
    *fld::<*const u8>(p, 0) = vt(&raw const LST_MIXED_VTABLE, 0x10);
    *fld::<*const u8>(p, 8) = vt(&raw const LST_MIXED_VTABLE, 0x1d8);
    *fld::<*const u8>(p, LST_OCP) = vt(&raw const OCP_VTABLE, 0x10);
    *fld::<i64>(p, LST_OBJ + 16) = L::ObjKey_null_value;
    *fld::<u64>(p, LST_OBJ + 40) = u64::MAX;
    *fld::<u64>(p, LST_OBJ + 48) = u64::MAX;
    *fld::<i64>(p, LST_COL) = col;
    *fld::<u8>(p, LST_NULLABLE) = ((col as u64 >> COL_NULLABLE_SHIFT) & 1) as u8;
    *fld::<*const u8>(p, LST_CP2) = vt(&raw const LST_MIXED_VTABLE, 0x208);
    *fld::<u8>(p, 0xd0) = 1;
    // check_column_type<Mixed>(col)
    if col != L::ColKey_null_value && col_type(col) != COL_TYPE_MIXED {
        let partial = Cleanup(Some(|| lst_mixed_partial_destroy(p)));
        let e = PendingException::new(L::InvalidArgument_SIZE);
        let msg = b"Invalid column key";
        invalid_argument_c1(e.ptr(), crate::error_codes::code::InvalidProperty, msg.len(), msg.as_ptr());
        *fld::<*const u8>(e.ptr(), 0) = vt(&raw const INVALID_COLUMN_KEY_VTABLE, 0x10);
        let _keep = &partial;
        e.throw(&raw const TI_INVALID_COLUMN_KEY, invalid_column_key_d1);
    }
}

/// What the oracle's landing pad destroys when the inlined `Lst<Mixed>`
/// constructor throws: the members and bases built so far, all still empty.
unsafe fn lst_mixed_partial_destroy(p: *mut u8) {
    let tree = *fld::<*mut u8>(p, LST_TREE);
    if !tree.is_null() {
        let d0: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(tree, 8));
        d0(tree);
    }
    collection_parent_d2(p.add(LST_CP2));
    *fld::<*const u8>(p, 0) = vt(&raw const CBI_LST_VTABLE, 0x10);
    *fld::<*const u8>(p, 8) = vt(&raw const CBI_LST_VTABLE, 0x190);
    // The shared_ptr at LST_SHARED is still empty here, so the oracle's
    // `_M_release` call is skipped; nothing can have set it.
    debug_assert!((*fld::<u64>(p, LST_SHARED + 8)) == 0);
    collection_parent_d2(p.add(LST_OCP));
    *fld::<*const u8>(p, 0) = vt(&raw const COLLECTION_BASE_VTABLE, 0x10);
    collection_d2(p);
}

/// The stores of the inlined `Set<T>(ColKey)` at `s` (vptrs given).
pub(crate) unsafe fn set_init_at(s: *mut u8, vtable: *const [*const u8; 0], col: i64) {
    *fld::<*const u8>(s, 0) = vt(vtable, 0x10);
    *fld::<*const u8>(s, 0x10) = vt(vtable, 0x168);
    *fld::<*const u8>(s, SET_OCP) = vt(&raw const OCP_VTABLE, 0x10);
    *fld::<i64>(s, SET_OBJ + 16) = L::ObjKey_null_value;
    *fld::<u64>(s, SET_OBJ + 40) = u64::MAX;
    *fld::<u64>(s, SET_OBJ + 48) = u64::MAX;
    *fld::<i64>(s, SET_COL) = col;
    *fld::<u8>(s, SET_NULLABLE) = ((col as u64 >> COL_NULLABLE_SHIFT) & 1) as u8;
}

#[cold]
pub(crate) unsafe fn throw_property_not_a_set() -> ! {
    let e = PendingException::new(L::InvalidArgument_SIZE);
    let msg = b"Property not a set";
    invalid_argument_c1(e.ptr(), crate::error_codes::code::TypeMismatch, msg.len(), msg.as_ptr());
    e.throw(&raw const TI_INVALID_ARGUMENT, invalid_argument_d1)
}

/// `LnkSet set = m_origin_obj.get_linkset(col); on_set_of_links(set);`
unsafe fn on_lnkset(this: *mut u8, obj: *const u8, col: i64) {
    with_lnkset(obj, col, |p| {
        let f: OnCollection = core::mem::transmute(vfn(this, ON_SET_OF_LINKS));
        f(this, p)
    })
}

/// The `LnkSet` of `obj`'s column `col`, built in place as the inline
/// accessor builds it, handed to `body`, then destroyed.
pub(crate) unsafe fn with_lnkset(obj: *const u8, col: i64, body: impl FnOnce(*mut u8)) {
    let mut buf = [0u64; LNKSET_SIZE / 8];
    let p = buf.as_mut_ptr().cast::<u8>();
    let s = p.add(LS_SET);
    let vp0 = vt(&raw const LNKSET_VTABLE, 0x10);
    let vp1 = vt(&raw const LNKSET_VTABLE, 0x1b0);
    *fld::<*const u8>(p, 0) = vp0;
    *fld::<*const u8>(p, 0x10) = vp1;
    set_init_at(s, &raw const SET_OBJKEY_VTABLE, col);
    let g = Cleanup(Some(|| {
        // ~LnkSet(): own vptrs, ~Set<ObjKey> m_set, then the base.
        *fld::<*const u8>(p, 0) = vp0;
        *fld::<*const u8>(p, 0x10) = vp1;
        *fld::<*const u8>(s, 0) = vt(&raw const SET_OBJKEY_VTABLE, 0x10);
        *fld::<*const u8>(s, 0x10) = vt(&raw const SET_OBJKEY_VTABLE, 0x168);
        cbi_set_d2(s);
        ocb_set_d2(p);
    }));
    if col & COL_ATTR_SET == 0 {
        throw_property_not_a_set();
    }
    check_column_type_objkey(col);
    cbi_set_set_owner(s, obj, col);
    body(p);
    g.run();
}

/// `Set<Mixed> set = m_origin_obj.get_set<Mixed>(col); on_set_of_mixed(set);`
unsafe fn on_set_mixed(this: *mut u8, obj: *const u8, col: i64) {
    with_set_mixed(obj, col, |p| {
        let f: OnCollection = core::mem::transmute(vfn(this, ON_SET_OF_MIXED));
        f(this, p)
    })
}

/// The `Set<Mixed>` of `obj`'s column `col`, built in place as the inline
/// accessor builds it, handed to `body`, then destroyed.
pub(crate) unsafe fn with_set_mixed(obj: *const u8, col: i64, body: impl FnOnce(*mut u8)) {
    let mut buf = [0u64; SET_SIZE / 8];
    let p = buf.as_mut_ptr().cast::<u8>();
    set_init_at(p, &raw const SET_MIXED_VTABLE, col);
    let g = Cleanup(Some(|| {
        *fld::<*const u8>(p, 0) = vt(&raw const SET_MIXED_VTABLE, 0x10);
        *fld::<*const u8>(p, 0x10) = vt(&raw const SET_MIXED_VTABLE, 0x168);
        cbi_set_d2(p);
    }));
    if col & COL_ATTR_SET == 0 {
        throw_property_not_a_set();
    }
    // check_column_type<Mixed>(col)
    if col != L::ColKey_null_value && col_type(col) != COL_TYPE_MIXED {
        let e = PendingException::new(L::InvalidArgument_SIZE);
        let msg = b"Invalid column key";
        invalid_argument_c1(e.ptr(), crate::error_codes::code::InvalidProperty, msg.len(), msg.as_ptr());
        *fld::<*const u8>(e.ptr(), 0) = vt(&raw const INVALID_COLUMN_KEY_VTABLE, 0x10);
        e.throw(&raw const TI_INVALID_COLUMN_KEY, invalid_column_key_d1);
    }
    cbi_set_set_owner(p, obj, col);
    body(p);
    g.run();
}

/// `util::Printable` (24 bytes).
#[repr(C)]
struct Printable {
    kind: i32,
    _pad: u32,
    a: u64,
    b: u64,
}
const _: () = assert!(core::mem::size_of::<Printable>() == L::Printable_SIZE);

/// `operator<<(std::ostream&, ColumnType)` as `util::format` sees it: the
/// name for the known values, the number otherwise.
fn column_type_printable(t: i64) -> Printable {
    let name: &'static [u8] = match t {
        0 => b"col_type_Int",
        1 => b"col_type_Bool",
        2 => b"col_type_String",
        4 => b"col_type_Binary",
        6 => b"col_type_Mixed",
        8 => b"col_type_Timestamp",
        9 => b"col_type_Float",
        10 => b"col_type_Double",
        11 => b"col_type_Decimal",
        12 => b"col_type_Link",
        14 => b"col_type_BackLink",
        15 => b"col_type_ObjectId",
        16 => b"col_type_TypedLink",
        17 => b"col_type_UUID",
        5 => b"col_type_OldTable",
        7 => b"col_type_OldDateTime",
        3 => b"col_type_OldStringEnum",
        _ => return Printable { kind: L::Printable_Type_Int, _pad: 0, a: t as i32 as i64 as u64, b: 0 },
    };
    Printable { kind: L::Printable_Type_String, _pad: 0, a: name.len() as u64, b: name.as_ptr() as u64 }
}

/// `throw std::runtime_error(util::format(fmt, m_origin_col_key.get_type()))`
#[cold]
unsafe fn throw_unhandled(fmt: &'static [u8], t: i64) -> ! {
    let e = PendingException::new(L::StdRuntimeError_SIZE);
    let mut s = StdStringObj::new();
    let arg = column_type_printable(t);
    util_format(s.ptr(), fmt.as_ptr(), (&raw const arg).cast(), 1);
    s.constructed(std_string_dispose);
    std_runtime_error_ctor(e.ptr(), s.ptr());
    s.destroy();
    e.throw(&raw const TI_RUNTIME_ERROR, d_runtime_error)
}

unsafe extern "C" fn d_runtime_error(p: *mut u8) {
    std_runtime_error_d1(p)
}

// ---------------------------------------------------------------------------
// ObjCollectionBase<SetBase> destructors
// ---------------------------------------------------------------------------

/// `ObjCollectionBase<SetBase>` (0x30): `SetBase` vptr at 0 (+ `m_alloc`-less
/// `CollectionBase` word at 8), the `ObjList` subobject at 0x10, the
/// unresolved vector at 0x18.
const OCB_SET_SIZE: usize = 0x30;
const OCB_OBJLIST: usize = 0x10;

/// `ObjCollectionBase<SetBase>::~ObjCollectionBase()`
#[export_name = "_ZN5realm17ObjCollectionBaseINS_7SetBaseEED2Ev"]
pub unsafe extern "C-unwind" fn ocb_set_d2(this: *mut u8) {
    *fld::<*const u8>(this, 0) = vt(&raw const OCB_SET_VTABLE, 0x10);
    *fld::<*const u8>(this, OCB_OBJLIST) = vt(&raw const OCB_SET_VTABLE, 0x198);
    let begin = *fld::<*mut u8>(this, 0x18);
    if !begin.is_null() {
        let cap = *fld::<*mut u8>(this, 0x28);
        operator_delete_sized(begin, cap as usize - begin as usize);
    }
    obj_list_d2(this.add(OCB_OBJLIST));
    let owned = *fld::<*mut u8>(this, 8);
    *fld::<*const u8>(this, 0) = vt(&raw const SETBASE_VTABLE, 0x10);
    if !owned.is_null() {
        let d0: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(owned, 8));
        d0(owned);
    }
    *fld::<*const u8>(this, 0) = vt(&raw const COLLECTION_BASE_VTABLE, 0x10);
    collection_d2(this);
}

/// `ObjCollectionBase<SetBase>::~ObjCollectionBase()` (complete object)
#[export_name = "_ZN5realm17ObjCollectionBaseINS_7SetBaseEED1Ev"]
pub unsafe extern "C-unwind" fn ocb_set_d1(this: *mut u8) {
    ocb_set_d2(this)
}

/// `ObjCollectionBase<SetBase>::~ObjCollectionBase()` (deleting)
#[export_name = "_ZN5realm17ObjCollectionBaseINS_7SetBaseEED0Ev"]
pub unsafe extern "C-unwind" fn ocb_set_d0(this: *mut u8) {
    ocb_set_d2(this);
    operator_delete_sized(this, OCB_SET_SIZE);
}

/// non-virtual thunk (`ObjList` subobject) to the complete destructor
#[export_name = "_ZThn16_N5realm17ObjCollectionBaseINS_7SetBaseEED1Ev"]
pub unsafe extern "C-unwind" fn ocb_set_thunk16_d1(this: *mut u8) {
    ocb_set_d2(this.sub(OCB_OBJLIST))
}

/// non-virtual thunk (`ObjList` subobject) to the deleting destructor
#[export_name = "_ZThn16_N5realm17ObjCollectionBaseINS_7SetBaseEED0Ev"]
pub unsafe extern "C-unwind" fn ocb_set_thunk16_d0(this: *mut u8) {
    ocb_set_d0(this.sub(OCB_OBJLIST))
}

// ---------------------------------------------------------------------------
// Set<Mixed>::get
// ---------------------------------------------------------------------------

/// `Mixed Set<Mixed>::get(size_t ndx) const`
#[export_name = "_ZNK5realm3SetINS_5MixedEE3getEm"]
pub unsafe extern "C-unwind" fn set_mixed_get(ret: *mut crate::set::Mixed, this: *const u8, ndx: usize) -> *mut crate::set::Mixed {
    ret.write(crate::set::set_mixed_get(this, ndx));
    ret
}

// ---------------------------------------------------------------------------
// RTTI and vtable
// ---------------------------------------------------------------------------

#[repr(transparent)]
pub struct Slot(*const u8);
unsafe impl Sync for Slot {}
const _: () = assert!(core::mem::size_of::<Slot>() == 8);

#[export_name = "_ZTSN5realm14LinkTranslatorE"]
pub static LINK_TRANSLATOR_TS: [u8; 25] = *b"N5realm14LinkTranslatorE\0";

#[export_name = "_ZTIN5realm14LinkTranslatorE"]
pub static LINK_TRANSLATOR_TI: [Slot; 2] = [
    Slot((&raw const CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(LINK_TRANSLATOR_TS.as_ptr()),
];

#[export_name = "_ZTVN5realm14LinkTranslatorE"]
pub static LINK_TRANSLATOR_VTABLE: [Slot; 9] = [
    Slot(core::ptr::null()),
    Slot(LINK_TRANSLATOR_TI.as_ptr().cast()),
    Slot(cxa_pure_virtual as *const u8),
    Slot(cxa_pure_virtual as *const u8),
    Slot(cxa_pure_virtual as *const u8),
    Slot(cxa_pure_virtual as *const u8),
    Slot(cxa_pure_virtual as *const u8),
    Slot(cxa_pure_virtual as *const u8),
    Slot(cxa_pure_virtual as *const u8),
];
