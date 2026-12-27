//! Header-inline functions, vtables and typeinfo that only `driver.o`
//! emitted among the objects still linked once it is dropped: lld would
//! otherwise pull a ported object (`query.o`, `query_expression.o`,
//! `exceptions.o`, `query_bison.o`) back in for them.
//!
//! - `NoArguments` (query_parser.hpp): every accessor throws `NoArgsError`;
//!   `ParserDriver::s_default_args` is one.
//! - `FalseExpression` (query_expression.hpp): its vtable is `query.o`'s
//!   (query/rtti.s), its members were driver.o's.
//! - `Expression::collect_dependencies` and
//!   `CollectionColumnAggregate<Mixed, *>::collect_dependencies`.
//! - `mpark::bad_variant_access` and `mpark::throw_bad_variant_access()`.
//! - `KeyPathMapping::~KeyPathMapping()` (implicit; registered for
//!   `ParserDriver::s_default_mapping`).
//! - `std::string`'s `~basic_string()` (D1) and `_M_assign`, as GCC 13's
//!   libstdc++ headers inline them (the crate calls both).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::cxx::{operator_delete, operator_new, PendingException};
use crate::libstdcxx::StdString;
use crate::exceptions::NoArgsError;
use crate::query_engine::{std_string_from_bytes, CxxVec, TableRef};
use crate::query_expression::link_map::link_map_collect_dependencies;

const NO_ARGUMENTS_SIZE: usize = 0x10;
const NO_ARGS_MSG: &[u8] = b"Attempt to retreive an argument when no arguments were given";
const _: () = assert!(NO_ARGS_MSG.len() == 0x3c);

// ---------------------------------------------------------------------------
// NoArguments
// ---------------------------------------------------------------------------

/// The destructor `__cxa_throw` is given for a `NoArgsError`.
///
/// # Safety
///
/// `p` points to a live `NoArgsError` that is not used afterwards.
unsafe extern "C" fn no_args_error_d1(p: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe { NoArgsError::d1(p) }
}

/// `throw NoArgsError()`
#[cold]
fn throw_no_args() -> ! {
    let pe = PendingException::new(crate::abi::layout::Exception_SIZE);
    // SAFETY: `pe` is fresh exception storage of the size of an `Exception`;
    // it is built as `InvalidArgument`, then given `NoArgsError`'s vptr,
    // and thrown with the matching typeinfo and destructor.
    unsafe {
        crate::exceptions::invalid_argument_c2(pe.ptr(), super::CODE_INVALID_QUERY_ARG, NO_ARGS_MSG.len(), NO_ARGS_MSG.as_ptr());
        *(pe.ptr() as *mut *const u8) = NoArgsError::VTABLE.as_ptr().cast::<u8>().add(16);
        pe.throw(NoArgsError::TI.as_ptr().cast(), no_args_error_d1)
    }
}

macro_rules! no_args_accessor {
    ($name:ident, $sym:literal) => {
        #[export_name = $sym]
        extern "C-unwind" fn $name() -> ! {
            throw_no_args()
        }
    };
}

no_args_accessor!(na_bool, "_ZN5realm12query_parser11NoArguments17bool_for_argumentEm");
no_args_accessor!(na_long, "_ZN5realm12query_parser11NoArguments17long_for_argumentEm");
no_args_accessor!(na_float, "_ZN5realm12query_parser11NoArguments18float_for_argumentEm");
no_args_accessor!(na_double, "_ZN5realm12query_parser11NoArguments19double_for_argumentEm");
no_args_accessor!(na_string, "_ZN5realm12query_parser11NoArguments19string_for_argumentEm");
no_args_accessor!(na_binary, "_ZN5realm12query_parser11NoArguments19binary_for_argumentEm");
no_args_accessor!(na_timestamp, "_ZN5realm12query_parser11NoArguments22timestamp_for_argumentEm");
no_args_accessor!(na_object_index, "_ZN5realm12query_parser11NoArguments25object_index_for_argumentEm");
no_args_accessor!(na_objectid, "_ZN5realm12query_parser11NoArguments21objectid_for_argumentEm");
no_args_accessor!(na_decimal, "_ZN5realm12query_parser11NoArguments23decimal128_for_argumentEm");
no_args_accessor!(na_uuid, "_ZN5realm12query_parser11NoArguments17uuid_for_argumentEm");
no_args_accessor!(na_objlink, "_ZN5realm12query_parser11NoArguments20objlink_for_argumentEm");
no_args_accessor!(na_geospatial, "_ZN5realm12query_parser11NoArguments23geospatial_for_argumentEm");
no_args_accessor!(na_list, "_ZN5realm12query_parser11NoArguments17list_for_argumentEm");
no_args_accessor!(na_is_null, "_ZN5realm12query_parser11NoArguments16is_argument_nullEm");
no_args_accessor!(na_is_list, "_ZN5realm12query_parser11NoArguments16is_argument_listEm");
no_args_accessor!(na_type, "_ZN5realm12query_parser11NoArguments17type_for_argumentEm");

/// `NoArguments::~NoArguments()` (D2 and D1): trivial.
#[export_name = "_ZN5realm12query_parser11NoArgumentsD2Ev"]
extern "C" fn na_d2(_this: *mut u8) {}
#[export_name = "_ZN5realm12query_parser11NoArgumentsD1Ev"]
pub(crate) extern "C" fn na_d1(_this: *mut u8) {}
/// # Safety
///
/// `this` was allocated by `new` as a `NoArguments` and is not used
/// afterwards.
#[export_name = "_ZN5realm12query_parser11NoArgumentsD0Ev"]
unsafe extern "C" fn na_d0(this: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe { operator_delete(this, NO_ARGUMENTS_SIZE) }
}

core::arch::global_asm!(
    r#"
    .section .rodata._ZTSN5realm12query_parser11NoArgumentsE,"a"
    .p2align 4
    .globl _ZTSN5realm12query_parser11NoArgumentsE
    .type _ZTSN5realm12query_parser11NoArgumentsE,@object
_ZTSN5realm12query_parser11NoArgumentsE:
    .asciz "N5realm12query_parser11NoArgumentsE"
    .size _ZTSN5realm12query_parser11NoArgumentsE,36
    .section .data.rel.ro._ZTIN5realm12query_parser11NoArgumentsE,"aw"
    .p2align 3
    .globl _ZTIN5realm12query_parser11NoArgumentsE
    .type _ZTIN5realm12query_parser11NoArgumentsE,@object
_ZTIN5realm12query_parser11NoArgumentsE:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad _ZTSN5realm12query_parser11NoArgumentsE
    .quad _ZTIN5realm12query_parser9ArgumentsE
    .size _ZTIN5realm12query_parser11NoArgumentsE,24
    .section .data.rel.ro._ZTVN5realm12query_parser11NoArgumentsE,"aw"
    .p2align 3
    .globl _ZTVN5realm12query_parser11NoArgumentsE
    .type _ZTVN5realm12query_parser11NoArgumentsE,@object
_ZTVN5realm12query_parser11NoArgumentsE:
    .quad 0
    .quad _ZTIN5realm12query_parser11NoArgumentsE
    .quad _ZN5realm12query_parser11NoArgumentsD1Ev
    .quad _ZN5realm12query_parser11NoArgumentsD0Ev
    .quad _ZN5realm12query_parser11NoArguments17bool_for_argumentEm
    .quad _ZN5realm12query_parser11NoArguments17long_for_argumentEm
    .quad _ZN5realm12query_parser11NoArguments18float_for_argumentEm
    .quad _ZN5realm12query_parser11NoArguments19double_for_argumentEm
    .quad _ZN5realm12query_parser11NoArguments19string_for_argumentEm
    .quad _ZN5realm12query_parser11NoArguments19binary_for_argumentEm
    .quad _ZN5realm12query_parser11NoArguments22timestamp_for_argumentEm
    .quad _ZN5realm12query_parser11NoArguments25object_index_for_argumentEm
    .quad _ZN5realm12query_parser11NoArguments21objectid_for_argumentEm
    .quad _ZN5realm12query_parser11NoArguments23decimal128_for_argumentEm
    .quad _ZN5realm12query_parser11NoArguments17uuid_for_argumentEm
    .quad _ZN5realm12query_parser11NoArguments20objlink_for_argumentEm
    .quad _ZN5realm12query_parser11NoArguments23geospatial_for_argumentEm
    .quad _ZN5realm12query_parser11NoArguments17list_for_argumentEm
    .quad _ZN5realm12query_parser11NoArguments16is_argument_nullEm
    .quad _ZN5realm12query_parser11NoArguments16is_argument_listEm
    .quad _ZN5realm12query_parser11NoArguments17type_for_argumentEm
    .quad _ZN5realm12query_parser9Arguments18mixed_for_argumentEm
    .size _ZTVN5realm12query_parser11NoArgumentsE,176

    .section .rodata._ZTSN5mpark18bad_variant_accessE,"a"
    .p2align 4
    .globl _ZTSN5mpark18bad_variant_accessE
    .type _ZTSN5mpark18bad_variant_accessE,@object
_ZTSN5mpark18bad_variant_accessE:
    .asciz "N5mpark18bad_variant_accessE"
    .size _ZTSN5mpark18bad_variant_accessE,29
    .section .data.rel.ro._ZTIN5mpark18bad_variant_accessE,"aw"
    .p2align 3
    .globl _ZTIN5mpark18bad_variant_accessE
    .type _ZTIN5mpark18bad_variant_accessE,@object
_ZTIN5mpark18bad_variant_accessE:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad _ZTSN5mpark18bad_variant_accessE
    .quad _ZTISt9exception
    .size _ZTIN5mpark18bad_variant_accessE,24
    .section .data.rel.ro._ZTVN5mpark18bad_variant_accessE,"aw"
    .p2align 3
    .globl _ZTVN5mpark18bad_variant_accessE
    .type _ZTVN5mpark18bad_variant_accessE,@object
_ZTVN5mpark18bad_variant_accessE:
    .quad 0
    .quad _ZTIN5mpark18bad_variant_accessE
    .quad _ZN5mpark18bad_variant_accessD1Ev
    .quad _ZN5mpark18bad_variant_accessD0Ev
    .quad _ZNK5mpark18bad_variant_access4whatEv
    .size _ZTVN5mpark18bad_variant_accessE,40
    .text
"#
);

/// `KeyPathMapping::~KeyPathMapping()` (D2 and D1, implicit)
///
/// # Safety
///
/// `this` points to a live `KeyPathMapping` that is not used afterwards.
#[export_name = "_ZN5realm12query_parser14KeyPathMappingD2Ev"]
unsafe extern "C" fn kpm_d2(this: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe { crate::parser::keypath_mapping::kpm_destroy(this) }
}
/// # Safety
///
/// As for [`kpm_d2`].
#[export_name = "_ZN5realm12query_parser14KeyPathMappingD1Ev"]
pub(crate) unsafe extern "C" fn kpm_d1(this: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe { crate::parser::keypath_mapping::kpm_destroy(this) }
}

// ---------------------------------------------------------------------------
// mpark::bad_variant_access
// ---------------------------------------------------------------------------

extern "C" {
    #[link_name = "_ZTVN5mpark18bad_variant_accessE"]
    static BAD_VARIANT_ACCESS_VT: [*const u8; 5];
    #[link_name = "_ZTIN5mpark18bad_variant_accessE"]
    static BAD_VARIANT_ACCESS_TI: [*const u8; 3];
    #[link_name = "_ZNSt9exceptionD2Ev"]
    fn std_exception_d2(this: *mut u8);
}

const BAD_VARIANT_ACCESS_SIZE: usize = 8;

/// # Safety
///
/// `this` is writable storage of at least 8 bytes, aligned to 8.
unsafe fn bva_set_vptr(this: *mut u8) {
    // SAFETY: the caller's contract; the vptr is the first word.
    unsafe { *(this as *mut *const u8) = (&raw const BAD_VARIANT_ACCESS_VT).cast::<u8>().add(16) }
}

/// `bad_variant_access::~bad_variant_access()` (D2 and D1)
///
/// # Safety
///
/// `this` points to a live `bad_variant_access` that is not used afterwards.
#[export_name = "_ZN5mpark18bad_variant_accessD2Ev"]
unsafe extern "C" fn bva_d2(this: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe {
        bva_set_vptr(this);
        std_exception_d2(this)
    }
}
/// # Safety
///
/// As for [`bva_d2`].
#[export_name = "_ZN5mpark18bad_variant_accessD1Ev"]
unsafe extern "C" fn bva_d1(this: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe {
        bva_set_vptr(this);
        std_exception_d2(this)
    }
}
/// # Safety
///
/// As for [`bva_d2`], and `this` was allocated by `new`.
#[export_name = "_ZN5mpark18bad_variant_accessD0Ev"]
unsafe extern "C" fn bva_d0(this: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe {
        bva_set_vptr(this);
        std_exception_d2(this);
        operator_delete(this, BAD_VARIANT_ACCESS_SIZE);
    }
}
/// `const char* bad_variant_access::what() const noexcept`
#[export_name = "_ZNK5mpark18bad_variant_access4whatEv"]
extern "C" fn bva_what(_this: *const u8) -> *const u8 {
    c"bad_variant_access".as_ptr().cast()
}
/// `[[noreturn]] void mpark::throw_bad_variant_access()`
#[export_name = "_ZN5mpark24throw_bad_variant_accessEv"]
pub(crate) extern "C-unwind" fn throw_bad_variant_access() -> ! {
    let pe = PendingException::new(BAD_VARIANT_ACCESS_SIZE);
    // SAFETY: `pe` is fresh exception storage of the object's size; it gets
    // the vptr and is thrown with the matching typeinfo and destructor.
    unsafe {
        bva_set_vptr(pe.ptr());
        pe.throw((&raw const BAD_VARIANT_ACCESS_TI).cast(), bva_d1)
    }
}

// ---------------------------------------------------------------------------
// Expression / FalseExpression / CollectionColumnAggregate<Mixed, *>
// ---------------------------------------------------------------------------

/// `virtual void Expression::collect_dependencies(std::vector<TableKey>&) const {}`
#[export_name = "_ZNK5realm10Expression20collect_dependenciesERSt6vectorINS_8TableKeyESaIS2_EE"]
extern "C" fn expression_collect_dependencies(_this: *const u8, _tables: *mut u8) {}

extern "C" {
    #[link_name = "_ZTVN5realm15FalseExpressionE"]
    static FALSE_EXPRESSION_VT: [*const u8; 0];
}

/// `size_t FalseExpression::find_first(size_t, size_t) const`: `not_found`.
#[export_name = "_ZNK5realm15FalseExpression10find_firstEmm"]
extern "C" fn fe_find_first(_this: *const u8, _start: usize, _end: usize) -> usize {
    usize::MAX
}
#[export_name = "_ZN5realm15FalseExpression14set_base_tableENS_13ConstTableRefE"]
extern "C" fn fe_set_base_table(_this: *mut u8, _ptr: *mut u8, _ver: u64) {}
#[export_name = "_ZN5realm15FalseExpression11set_clusterEPKNS_7ClusterE"]
extern "C" fn fe_set_cluster(_this: *mut u8, _cluster: *const u8) {}
#[export_name = "_ZNK5realm15FalseExpression14get_base_tableEv"]
extern "C" fn fe_get_base_table(_this: *const u8) -> TableRef {
    TableRef { table: core::ptr::null_mut(), version: 0 }
}
/// `std::string FalseExpression::description(SerialisationState&) const`
///
/// # Safety
///
/// `ret` is storage for the returned `std::string`.
#[export_name = "_ZNK5realm15FalseExpression11descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE"]
unsafe extern "C-unwind" fn fe_description(ret: *mut u8, _this: *const u8, _state: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract.
    unsafe { std_string_from_bytes(ret, b"FALSEPREDICATE") };
    ret
}
/// `std::unique_ptr<Expression> FalseExpression::clone() const`
///
/// # Safety
///
/// `ret` is writable storage for the returned pointer.
#[export_name = "_ZNK5realm15FalseExpression5cloneEv"]
unsafe extern "C-unwind" fn fe_clone(ret: *mut *mut u8, _this: *const u8) -> *mut *mut u8 {
    // SAFETY: the fresh 8-byte block gets the vptr; `ret` is the caller's.
    unsafe {
        let p = operator_new(8);
        *(p as *mut *const u8) = (&raw const FALSE_EXPRESSION_VT).cast::<u8>().add(16);
        *ret = p;
    }
    ret
}
#[export_name = "_ZN5realm15FalseExpressionD2Ev"]
extern "C" fn fe_d2(_this: *mut u8) {}
#[export_name = "_ZN5realm15FalseExpressionD1Ev"]
extern "C" fn fe_d1(_this: *mut u8) {}
/// # Safety
///
/// `this` was allocated by `new` as a `FalseExpression` and is not used
/// afterwards.
#[export_name = "_ZN5realm15FalseExpressionD0Ev"]
unsafe extern "C" fn fe_d0(this: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe { operator_delete(this, 8) }
}

/// `CollectionColumnAggregate<T, Op>::m_link_map`
const CCA_LINK_MAP: usize = 0x20;

macro_rules! cca_mixed_collect_dependencies {
    ($name:ident, $sym:literal) => {
        /// # Safety
        ///
        /// `this` points to a live `CollectionColumnAggregate<Mixed, Op>` and
        /// `tables` to a live `std::vector<TableKey>`.
        #[export_name = $sym]
        unsafe extern "C-unwind" fn $name(this: *const u8, tables: *mut CxxVec<4>) {
            // SAFETY: the caller's contract; the link map is at `CCA_LINK_MAP`.
            unsafe { link_map_collect_dependencies(this.add(CCA_LINK_MAP), tables) }
        }
    };
}
cca_mixed_collect_dependencies!(cca_avg, "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7AverageIS1_EEE20collect_dependenciesERSt6vectorINS_8TableKeyESaIS7_EE");
cca_mixed_collect_dependencies!(cca_sum, "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations3SumIS1_EEE20collect_dependenciesERSt6vectorINS_8TableKeyESaIS7_EE");
cca_mixed_collect_dependencies!(cca_min, "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MinimumIS1_EEE20collect_dependenciesERSt6vectorINS_8TableKeyESaIS7_EE");
cca_mixed_collect_dependencies!(cca_max, "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MaximumIS1_EEE20collect_dependenciesERSt6vectorINS_8TableKeyESaIS7_EE");

// ---------------------------------------------------------------------------
// std::string
// ---------------------------------------------------------------------------

/// `std::string::~basic_string()` (D1): `_M_dispose()`.
///
/// # Safety
///
/// `this` points to a live `std::string` that is not used afterwards.
#[export_name = "_ZNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEED1Ev"]
unsafe extern "C" fn string_d1(this: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe { StdString::destroy(this.cast()) }
}

/// `void std::string::_M_assign(const std::string&)`: `_M_create(n, cap)`
/// (at least doubling) when the buffer is too small, then copy.
///
/// # Safety
///
/// `this` and `src` point to live `std::string`s.
#[export_name = "_ZNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEE9_M_assignERKS4_"]
pub(crate) unsafe extern "C-unwind" fn string_m_assign(this: *mut u8, src: *const u8) {
    if this.cast_const() == src {
        return;
    }
    // SAFETY: the caller's contract; the two strings are distinct.
    let (dst, src) = unsafe { (&mut *this.cast::<StdString>(), &*src.cast::<StdString>()) };
    dst.copy_assign(src) // Throws
}
