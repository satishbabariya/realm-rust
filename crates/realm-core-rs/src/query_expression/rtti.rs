//! Vtables, typeinfo and typeinfo names whose only linked definer was
//! query_expression.o. `rtti.s` is generated slot for slot from the oracle
//! object by `migration/tools/gen_rtti.py` (JOURNAL unit 97); the functions
//! it names are defined in this module tree.
//!
//! An object's vptr is its vtable's address plus 16 (offset-to-top and
//! typeinfo come first). The classes that also derive from `ColumnListBase`
//! carry a second vptr at offset 8, pointing 240 bytes into the vtable
//! (after the 28 primary entries, the offset-to-top `-8` and the typeinfo).

core::arch::global_asm!(include_str!("rtti.s"), options(att_syntax));

extern "C" {
    #[link_name = "_ZTVN5realm5ValueIlEE"]
    static VALUE_INT_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm12SizeOperatorIlEE"]
    static SIZE_OPERATOR_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm9LinkCountE"]
    static LINK_COUNT_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm7ColumnsINS_4LinkEEE"]
    static COLUMNS_LINK_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm17ColumnsCollectionINS_5MixedEEE"]
    static COLUMNS_COLLECTION_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm14ColumnListSizeINS_5MixedEEE"]
    static COLUMN_LIST_SIZE_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm23ColumnListElementLengthINS_5MixedEEE"]
    static ELEMENT_LENGTH_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations3SumIS1_EEEE"]
    static AGG_SUM_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MinimumIS1_EEEE"]
    static AGG_MIN_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MaximumIS1_EEEE"]
    static AGG_MAX_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7AverageIS1_EEEE"]
    static AGG_AVG_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm7ColumnsINS_10DictionaryEEE"]
    static COLUMNS_DICTIONARY_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm14DictionarySizeE"]
    static DICTIONARY_SIZE_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm20ColumnDictionaryKeysE"]
    static DICTIONARY_KEYS_VTABLE: [*const u8; 0];
}

/// Byte offset of the `ColumnListBase` vptr target inside the vtables of
/// `ColumnsCollection<Mixed>` and its subclasses.
pub(crate) const SECONDARY_VPTR: usize = 240;

#[inline]
unsafe fn at(vt: *const [*const u8; 0], off: usize) -> *const u8 {
    vt.cast::<u8>().add(off)
}

pub(crate) fn value_int_vptr() -> *const u8 {
    unsafe { at(&raw const VALUE_INT_VTABLE, 16) }
}
pub(crate) fn size_operator_vptr() -> *const u8 {
    unsafe { at(&raw const SIZE_OPERATOR_VTABLE, 16) }
}
pub(crate) fn link_count_vptr() -> *const u8 {
    unsafe { at(&raw const LINK_COUNT_VTABLE, 16) }
}
pub(crate) fn columns_link_vptr() -> *const u8 {
    unsafe { at(&raw const COLUMNS_LINK_VTABLE, 16) }
}
pub(crate) fn element_length_vptr() -> *const u8 {
    unsafe { at(&raw const ELEMENT_LENGTH_VTABLE, 16) }
}
pub(crate) fn dictionary_keys_vptr() -> *const u8 {
    unsafe { at(&raw const DICTIONARY_KEYS_VTABLE, 16) }
}

/// The aggregate operations of `CollectionColumnAggregate<Mixed, Op>`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum AggOp {
    Sum,
    Min,
    Max,
    Avg,
}
pub(crate) fn aggregate_vptr(op: AggOp) -> *const u8 {
    unsafe {
        match op {
            AggOp::Sum => at(&raw const AGG_SUM_VTABLE, 16),
            AggOp::Min => at(&raw const AGG_MIN_VTABLE, 16),
            AggOp::Max => at(&raw const AGG_MAX_VTABLE, 16),
            AggOp::Avg => at(&raw const AGG_AVG_VTABLE, 16),
        }
    }
}

/// The two vptrs of the `ColumnsCollection<Mixed>` family.
#[derive(Clone, Copy)]
pub(crate) enum CollKind {
    Collection,
    ListSize,
    Dictionary,
    DictionarySize,
}
pub(crate) fn collection_vptrs(kind: CollKind) -> (*const u8, *const u8) {
    unsafe {
        let vt = match kind {
            CollKind::Collection => &raw const COLUMNS_COLLECTION_VTABLE,
            CollKind::ListSize => &raw const COLUMN_LIST_SIZE_VTABLE,
            CollKind::Dictionary => &raw const COLUMNS_DICTIONARY_VTABLE,
            CollKind::DictionarySize => &raw const DICTIONARY_SIZE_VTABLE,
        };
        (at(vt, 16), at(vt, SECONDARY_VPTR))
    }
}

extern "C" {
    #[link_name = "_ZTVN5realm14ColumnListBaseE"]
    static COLUMN_LIST_BASE_VTABLE: [*const u8; 0];
}
pub(crate) fn column_list_base_vptr() -> *const u8 {
    unsafe { at(&raw const COLUMN_LIST_BASE_VTABLE, 16) }
}
