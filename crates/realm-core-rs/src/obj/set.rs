//! `Obj::set<T>`, `set_any`, `add_int`, the link setters, `set_null` and the
//! raw `set_int` / `set_ref` / collection-ref writers.
//!
//! Every setter follows the oracle's sequence: refresh, `check_column`, type
//! and null checks, the search index update, `bump_content_version`, the field
//! accessor and the leaf write, `sync`, then the replication instruction.

use super::*;
use crate::cluster::leaf::Leaf;
pub(crate) use crate::collection_parent::generate_key as collection_parent_generate_key;

/// A value for one of the leaf kinds.
#[derive(Clone, Copy)]
pub(crate) enum Val {
    Int(i64),
    Bool(bool),
    Float(u32),
    Double(u64),
    Str(StringData),
    Bin(*const u8, usize),
    Ts(Timestamp),
    Dec(Dec),
    Oid(R2),
    Uuid(R2),
    Key(i64),
    Link(ObjLink),
}

impl Val {
    /// `Mixed(value)` as `repl->set` / `index->set` receive it.
    pub(crate) unsafe fn to_mixed(&self) -> Mixed {
        match *self {
            Val::Int(v) => mixed_int(v),
            Val::Bool(b) => Mixed { m_type: MT_BOOL, _pad: 0, w: [b as u64, 0] },
            Val::Float(b) => {
                if is_null_float_bits(b) {
                    mixed_null()
                } else {
                    Mixed { m_type: MT_FLOAT, _pad: 0, w: [b as u64, 0] }
                }
            }
            Val::Double(b) => {
                if is_null_double_bits(b) {
                    mixed_null()
                } else {
                    Mixed { m_type: MT_DOUBLE, _pad: 0, w: [b, 0] }
                }
            }
            Val::Str(s) => mixed_string(s),
            Val::Bin(d, n) => {
                if d.is_null() {
                    mixed_null()
                } else {
                    Mixed { m_type: MT_BINARY, _pad: 0, w: [d as u64, n as u64] }
                }
            }
            Val::Ts(t) => mixed_timestamp(t),
            Val::Dec(d) => mixed_decimal(d),
            Val::Oid(r) => Mixed { m_type: MT_OBJECTID, _pad: 0, w: [r.lo, r.hi & 0xffff_ffff] },
            Val::Uuid(r) => Mixed { m_type: MT_UUID, _pad: 0, w: [r.lo, r.hi] },
            Val::Key(k) => mixed_key(k),
            Val::Link(l) => mixed_link(l),
        }
    }
    /// `value_is_null(value)`
    unsafe fn is_null(&self) -> bool {
        match *self {
            Val::Float(b) => is_null_float_bits(b),
            Val::Double(b) => is_null_double_bits(b),
            Val::Str(s) => s.data.is_null(),
            Val::Bin(d, _) => d.is_null(),
            Val::Ts(t) => t.is_null,
            Val::Dec(d) => {
                let dd: Decimal128 = core::mem::transmute(d);
                crate::decimal128::is_null(&raw const dd)
            }
            Val::Key(k) => k == NULL_KEY,
            _ => false,
        }
    }
}

/// `BasicArray<T>::set(ndx, value)` (inline): skip an equal value (a float
/// compare), else copy-on-write and store.
unsafe fn basic_set(leaf: Leaf, ndx: usize, bits: u64, w: usize) {
    let a = leaf.base();
    let d = a.data();
    let same = if w == 4 {
        f32::from_bits(*d.cast::<u32>().add(ndx)) == f32::from_bits(bits as u32)
    } else {
        f64::from_bits(*d.cast::<u64>().add(ndx)) == f64::from_bits(bits)
    };
    if same {
        return;
    }
    a.copy_on_write();
    let d = a.data();
    if w == 4 {
        *d.cast::<u32>().add(ndx) = bits as u32;
    } else {
        *d.cast::<u64>().add(ndx) = bits;
    }
}

/// `values.set(ndx, value)` for the leaf the column's type selects.
pub(crate) unsafe fn leaf_set(leaf: Leaf, ndx: usize, v: &Val) {
    let a = leaf.base();
    match (leaf.kind, *v) {
        (Kind::Int, Val::Int(x)) => a.set(ndx, x),
        (Kind::Ref, Val::Int(x)) => a.set(ndx, x),
        (Kind::IntNull, Val::Int(x)) => {
            crate::array_integer::avoid_null_collision(leaf.p, x);
            a.set(ndx + 1, x);
        }
        (Kind::BoolNull, Val::Bool(b)) => a.set(ndx, b as i64),
        (Kind::Float, Val::Float(b)) => basic_set(leaf, ndx, b as u64, 4),
        (Kind::Double, Val::Double(b)) => basic_set(leaf, ndx, b, 8),
        (Kind::String, Val::Str(s)) => crate::array_string::set(leaf.p, ndx, s),
        (Kind::Binary, Val::Bin(d, n)) => crate::array_binary::set(leaf.p, ndx, BinaryData { data: d, size: n }),
        (Kind::Timestamp, Val::Ts(t)) => crate::array_timestamp::set(leaf.p, ndx, t),
        (Kind::Decimal, Val::Dec(d)) => crate::array_decimal128::set(leaf.p, ndx, core::mem::transmute::<Dec, Decimal128>(d)),
        (Kind::ObjectIdNull, Val::Oid(r)) => crate::array_fixed_bytes::object_id::set(leaf.p, ndx, (&raw const r).cast()),
        (Kind::UuidNull, Val::Uuid(r)) => crate::array_fixed_bytes::uuid::set(leaf.p, ndx, (&raw const r).cast()),
        (Kind::Key, Val::Key(k)) => a.set(ndx, k.wrapping_add(1)),
        (Kind::TypedLink, Val::Link(l)) => {
            let n = ndx << 1;
            let tk = ((l.table_key() as i64) + 1) & 0x7fff_ffff;
            a.set(n, tk);
            a.set(n + 1, l.key.wrapping_add(1));
        }
        _ => unreachable_code(0),
    }
}

/// `values.set_null(ndx)`
pub(crate) unsafe fn leaf_set_null(leaf: Leaf, ndx: usize) {
    let a = leaf.base();
    match leaf.kind {
        Kind::IntNull => {
            let null = a.get(0);
            a.set(ndx + 1, null);
        }
        Kind::BoolNull => a.set(ndx, 3),
        Kind::Float => basic_set(leaf, ndx, NULL_FLOAT as u64, 4),
        Kind::Double => basic_set(leaf, ndx, NULL_DOUBLE, 8),
        Kind::String => crate::array_string::set(leaf.p, ndx, StringData { data: core::ptr::null(), size: 0 }),
        Kind::Binary => crate::array_binary::set(leaf.p, ndx, BinaryData { data: core::ptr::null(), size: 0 }),
        Kind::Timestamp => {
            // m_seconds.set_null(ndx)
            let secs = ArrayPtr(leaf.p.add(L::ArrayTimestamp_m_seconds));
            let null = secs.get(0);
            secs.set(ndx + 1, null);
        }
        Kind::Decimal => {
            let mut d = core::mem::MaybeUninit::<Decimal128>::uninit();
            crate::decimal128::ctor_null_c1(d.as_mut_ptr());
            crate::array_decimal128::set(leaf.p, ndx, d.assume_init());
        }
        Kind::ObjectIdNull => crate::array_fixed_bytes::object_id::null_set_null(leaf.p, ndx),
        Kind::UuidNull => crate::array_fixed_bytes::uuid::null_set_null(leaf.p, ndx),
        _ => unreachable_code(0),
    }
}

/// The leaf kind `ColumnTypeTraits<T>::cluster_leaf_type` names for a value.
fn val_kind(v: &Val, nullable: bool) -> Kind {
    match v {
        Val::Int(_) => {
            if nullable {
                Kind::IntNull
            } else {
                Kind::Int
            }
        }
        Val::Bool(_) => Kind::BoolNull,
        Val::Float(_) => Kind::Float,
        Val::Double(_) => Kind::Double,
        Val::Str(_) => Kind::String,
        Val::Bin(..) => Kind::Binary,
        Val::Ts(_) => Kind::Timestamp,
        Val::Dec(_) => Kind::Decimal,
        Val::Oid(_) => Kind::ObjectIdNull,
        Val::Uuid(_) => Kind::UuidNull,
        Val::Key(_) => Kind::Key,
        Val::Link(_) => Kind::TypedLink,
    }
}

/// Open the field accessor, write `v` into column `col`'s leaf at the
/// object's row (string leaves get the spec, via the checked `m_table->`),
/// and `sync`. `alloc` is the caller's `get_alloc()`, already bumped.
pub(crate) unsafe fn write_leaf(o: *mut Obj, alloc: *mut u8, col: i64, kind: Kind, v: Option<&Val>) {
    let mut f = Fields::new(alloc);
    let fields = f.get(o);
    let mut buf = LeafBuf::new();
    let leaf = buf.construct(kind, alloc);
    leaf.set_parent(fields.add(L::Array_ARRAYPARENT_BASE), col_idx(col) as usize + 1);
    if kind == Kind::String {
        // set_spec<ArrayString>: m_table->colkey2spec_ndx(col_key), get_spec()
        let spec_ndx = leaf_ndx2spec_ndx(tarrow(o), col_idx(col));
        *fld::<*mut u8>(leaf.p, L::ArrayString_m_spec) = table_spec(tp(o));
        *fld::<usize>(leaf.p, L::ArrayString_m_col_ndx) = spec_ndx;
    }
    leaf.init_from_parent();
    match v {
        Some(v) => leaf_set(leaf, (*o).row, v),
        None => leaf_set_null(leaf, (*o).row),
    }
    sync(o, fields);
}

/// `ColumnTypeTraits<T>::column_id` and its printed name.
fn val_column(v: &Val) -> (u64, &'static [u8]) {
    match v {
        Val::Int(_) => (CT_INT, b"col_type_Int"),
        Val::Bool(_) => (CT_BOOL, b"col_type_Bool"),
        Val::Float(_) => (CT_FLOAT, b"col_type_Float"),
        Val::Double(_) => (CT_DOUBLE, b"col_type_Double"),
        Val::Str(_) => (CT_STRING, b"col_type_String"),
        Val::Bin(..) => (CT_BINARY, b"col_type_Binary"),
        Val::Ts(_) => (CT_TIMESTAMP, b"col_type_Timestamp"),
        Val::Dec(_) => (CT_DECIMAL, b"col_type_Decimal"),
        Val::Oid(_) => (CT_OBJECTID, b"col_type_ObjectId"),
        Val::Uuid(_) => (CT_UUID, b"col_type_UUID"),
        Val::Key(_) => (CT_LINK, b"col_type_Link"),
        Val::Link(_) => (CT_TYPEDLINK, b"col_type_TypedLink"),
    }
}

/// `template <class T> Obj& Obj::set(ColKey, T value, bool is_default)`
/// (the generic template and the `int64_t` specialization).
unsafe fn set_generic(o: *mut Obj, col: i64, v: Val, is_default: bool) -> *mut Obj {
    checked_update_if_needed(o);
    table_check_column(get_table_arrow(o), col);
    let (ct, name) = val_column(&v);
    if col_type(col) != ct {
        throw_invalid_argument_fmt(crate::error_codes::code::TypeMismatch, c"Property not a %1", &[pb(name)]);
    }
    let is_int = matches!(v, Val::Int(_));
    if !is_int {
        if v.is_null() && !col_has(col, ATTR_NULLABLE) {
            throw_not_nullable(o, col);
        }
        // check_range
        match v {
            Val::Str(s) if s.size > 0xFF_FFEF => {
                throw_logic_error(crate::error_codes::code::LimitExceeded, b"String too big")
            }
            Val::Bin(_, n) if n > 0xFF_FFF0 => throw_logic_error(crate::error_codes::code::LimitExceeded, b"Binary too big"),
            _ => {}
        }
    }
    let index = table_get_search_index(tarrow(o), col);
    if !index.is_null() && !key_unresolved((*o).key) {
        let m = v.to_mixed();
        index_set(index, (*o).key, &m);
    }
    let alloc = get_alloc(o);
    bump_content_version(alloc);
    let kind = val_kind(&v, col_has(col, ATTR_NULLABLE));
    write_leaf(o, alloc, col, kind, Some(&v));
    let repl = get_replication(o);
    if !repl.is_null() {
        repl_set(repl, tp(o), col, (*o).key, v.to_mixed(), is_default);
    }
    o
}

#[export_name = "_ZN5realm3Obj3setIlEERS0_NS_6ColKeyET_b"]
pub unsafe extern "C-unwind" fn set_int64(this: *mut Obj, col: i64, v: i64, is_default: u32) -> *mut Obj {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_default: bool = is_default as u8 != 0;
    set_generic(this, col, Val::Int(v), is_default)
}
#[export_name = "_ZN5realm3Obj3setIbEERS0_NS_6ColKeyET_b"]
pub unsafe extern "C-unwind" fn set_bool(this: *mut Obj, col: i64, v: u32, is_default: u32) -> *mut Obj {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let v: bool = v as u8 != 0;
    let is_default: bool = is_default as u8 != 0;
    set_generic(this, col, Val::Bool(v), is_default)
}
#[export_name = "_ZN5realm3Obj3setIfEERS0_NS_6ColKeyET_b"]
pub unsafe extern "C-unwind" fn set_float(this: *mut Obj, col: i64, v: f32, is_default: u32) -> *mut Obj {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_default: bool = is_default as u8 != 0;
    set_generic(this, col, Val::Float(v.to_bits()), is_default)
}
#[export_name = "_ZN5realm3Obj3setIdEERS0_NS_6ColKeyET_b"]
pub unsafe extern "C-unwind" fn set_double(this: *mut Obj, col: i64, v: f64, is_default: u32) -> *mut Obj {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_default: bool = is_default as u8 != 0;
    set_generic(this, col, Val::Double(v.to_bits()), is_default)
}
#[export_name = "_ZN5realm3Obj3setINS_10StringDataEEERS0_NS_6ColKeyET_b"]
pub unsafe extern "C-unwind" fn set_string(this: *mut Obj, col: i64, v: StringData, is_default: u32) -> *mut Obj {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_default: bool = is_default as u8 != 0;
    set_generic(this, col, Val::Str(v), is_default)
}
#[export_name = "_ZN5realm3Obj3setINS_10BinaryDataEEERS0_NS_6ColKeyET_b"]
pub unsafe extern "C-unwind" fn set_binary(this: *mut Obj, col: i64, data: *const u8, size: usize, is_default: u32) -> *mut Obj {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_default: bool = is_default as u8 != 0;
    set_generic(this, col, Val::Bin(data, size), is_default)
}
#[export_name = "_ZN5realm3Obj3setINS_9TimestampEEERS0_NS_6ColKeyET_b"]
pub unsafe extern "C-unwind" fn set_timestamp(this: *mut Obj, col: i64, v: Timestamp, is_default: u32) -> *mut Obj {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_default: bool = is_default as u8 != 0;
    set_generic(this, col, Val::Ts(v), is_default)
}
#[export_name = "_ZN5realm3Obj3setINS_10Decimal128EEERS0_NS_6ColKeyET_b"]
pub unsafe extern "C-unwind" fn set_decimal(this: *mut Obj, col: i64, v: Dec, is_default: u32) -> *mut Obj {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_default: bool = is_default as u8 != 0;
    set_generic(this, col, Val::Dec(v), is_default)
}
#[export_name = "_ZN5realm3Obj3setINS_8ObjectIdEEERS0_NS_6ColKeyET_b"]
pub unsafe extern "C-unwind" fn set_object_id(this: *mut Obj, col: i64, v: R2, is_default: u32) -> *mut Obj {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_default: bool = is_default as u8 != 0;
    set_generic(this, col, Val::Oid(v), is_default)
}
#[export_name = "_ZN5realm3Obj3setINS_4UUIDEEERS0_NS_6ColKeyET_b"]
pub unsafe extern "C-unwind" fn set_uuid(this: *mut Obj, col: i64, v: R2, is_default: u32) -> *mut Obj {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_default: bool = is_default as u8 != 0;
    set_generic(this, col, Val::Uuid(v), is_default)
}

/// `template <> Obj& Obj::set<Mixed>(ColKey, Mixed, bool)`
#[export_name = "_ZN5realm3Obj3setINS_5MixedEEERS0_NS_6ColKeyET_b"]
pub unsafe extern "C-unwind" fn set_mixed(this: *mut Obj, col: i64, value: Mixed, is_default: u32) -> *mut Obj {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_default: bool = is_default as u8 != 0;
    let o = this;
    checked_update_if_needed(o);
    table_check_column(get_table_arrow(o), col);
    let idx = col_idx(col);
    let mut recurse = false;
    let mut state = CascadeState::new(MODE_STRONG);
    if col_type(col) != CT_MIXED {
        throw_invalid_argument(crate::error_codes::code::TypeMismatch, b"Property not a Mixed");
    }
    // value_is_null(Mixed): is_null()
    if value.m_type == MT_NULL && !col_has(col, ATTR_NULLABLE) {
        throw_not_nullable(o, col);
    }
    if m_is(&value, MT_LINK) {
        throw_invalid_argument(crate::error_codes::code::TypeMismatch, b"Link must be fully qualified");
    }
    let old = unfiltered_mixed(o, idx);
    if value.m_type != old.m_type || crate::mixed::compare(&value, &old) != 0 {
        if m_is(&old, MT_TYPEDLINK) {
            recurse = backlinks::remove_backlink(o, col, m_link(&old), state.ptr());
        } else if m_is(&old, MT_DICTIONARY) {
            let mut d = collections::DictionaryBuf::new();
            collections::dictionary_c1(d.ptr(), o, col);
            d.armed = true;
            recurse = crate::cluster::dictionary_remove_backlinks(d.ptr(), state.ptr());
        } else if m_is(&old, MT_LIST) {
            let mut l = collections::LstMixedBuf::new();
            collections::lst_mixed_c1(l.ptr(), o, col);
            l.armed = true;
            recurse = crate::cluster::lst_mixed_remove_backlinks(l.ptr(), state.ptr());
        }
        if m_is(&value, MT_TYPEDLINK) {
            if table_is_asymmetric(tarrow(o)) {
                throw_illegal_operation(b"Links not allowed in asymmetric tables");
            }
            let new_link = m_link(&value);
            group_validate(table_get_parent_group(tarrow(o)), new_link.key, new_link.table as u32);
            backlinks::set_backlink(o, col, new_link);
        }
        let index = table_get_search_index(tarrow(o), col);
        if !index.is_null() && !key_unresolved((*o).key) {
            let m = if m_is_unresolved_link(&value) { mixed_null() } else { value };
            index_set(index, (*o).key, &m);
        }
        let alloc = get_alloc(o);
        bump_content_version(alloc);
        let mut f = Fields::new(alloc);
        let fields = f.get(o);
        let mut buf = LeafBuf::new();
        let leaf = buf.construct(Kind::Mixed, alloc);
        leaf.set_parent(fields.add(L::Array_ARRAYPARENT_BASE), idx as usize + 1);
        leaf.init_from_parent();
        crate::array_mixed::set(leaf.p, (*o).row, value);
        if m_is(&value, MT_DICTIONARY) || m_is(&value, MT_LIST) {
            let k = collection_parent_generate_key(0x10);
            crate::array_mixed::set_key(leaf.p, (*o).row, k);
        }
        sync(o, fields);
    }
    let repl = get_replication(o);
    if !repl.is_null() {
        repl_set(repl, tp(o), col, (*o).key, value, is_default);
    }
    if recurse {
        table_remove_recursive(tp(o), state.ptr());
    }
    o
}

/// `Obj& Obj::set_any(ColKey, Mixed, bool)`
#[export_name = "_ZN5realm3Obj7set_anyENS_6ColKeyENS_5MixedEb"]
pub unsafe extern "C-unwind" fn set_any(this: *mut Obj, col: i64, value: Mixed, is_default: u32) -> *mut Obj {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_default: bool = is_default as u8 != 0;
    if value.m_type == MT_NULL {
        set_null(this, col, (is_default) as u32);
        return this;
    }
    let w = value.w;
    match col_type(col) {
        CT_INT => {
            set_int64(this, col, w[0] as i64, (is_default) as u32);
        }
        CT_BOOL => {
            set_bool(this, col, (w[0] as u8 != 0) as u32, (is_default) as u32);
        }
        CT_FLOAT => {
            set_float(this, col, f32::from_bits(w[0] as u32), (is_default) as u32);
        }
        CT_DOUBLE => {
            set_double(this, col, f64::from_bits(w[0]), (is_default) as u32);
        }
        CT_STRING => {
            set_string(this, col, StringData { data: w[0] as *const u8, size: w[1] as usize }, (is_default) as u32);
        }
        CT_BINARY => {
            set_binary(this, col, w[0] as *const u8, w[1] as usize, (is_default) as u32);
        }
        CT_MIXED => {
            set_mixed(this, col, value, (is_default) as u32);
        }
        CT_TIMESTAMP => {
            set_timestamp(this, col, core::ptr::read(w.as_ptr().cast::<Timestamp>()), (is_default) as u32);
        }
        CT_OBJECTID => {
            set_object_id(this, col, R2 { lo: w[0], hi: w[1] & 0xffff_ffff }, (is_default) as u32);
        }
        CT_DECIMAL => {
            set_decimal(this, col, Dec { lo: w[0], hi: w[1] }, (is_default) as u32);
        }
        CT_UUID => {
            set_uuid(this, col, R2 { lo: w[0], hi: w[1] }, (is_default) as u32);
        }
        CT_LINK => {
            set_key(this, col, w[0] as i64, (is_default) as u32);
        }
        CT_TYPEDLINK => {
            set_obj_link(this, col, w[0] as i64, w[1], (is_default) as u32);
        }
        _ => {}
    }
    this
}

/// `Obj& Obj::add_int(ColKey, int64_t)`
#[export_name = "_ZN5realm3Obj7add_intENS_6ColKeyEl"]
pub unsafe extern "C-unwind" fn add_int(this: *mut Obj, col: i64, value: i64) -> *mut Obj {
    let o = this;
    checked_update_if_needed(o);
    table_check_column(get_table_arrow(o), col);
    let idx = col_idx(col);
    let alloc = get_alloc(o);
    bump_content_version(alloc);
    let mut f = Fields::new(alloc);
    let fields = f.get(o);
    let row = (*o).row;
    let mut buf = LeafBuf::new();
    if col_type(col) == CT_MIXED {
        let leaf = buf.construct(Kind::Mixed, alloc);
        leaf.set_parent(fields.add(L::Array_ARRAYPARENT_BASE), idx as usize + 1);
        leaf.init_from_parent();
        let mut old = mixed_null();
        crate::array_mixed::get(&mut old, leaf.p, row);
        if m_is(&old, MT_INT) {
            let new_val = mixed_int((old.w[0] as i64).wrapping_add(value));
            let index = table_get_search_index(tarrow(o), col);
            if !index.is_null() {
                index_set(index, (*o).key, &new_val);
            }
            crate::array_mixed::set(leaf.p, row, new_val);
        } else {
            throw_illegal_operation(b"Value not an int");
        }
    } else {
        if col_type(col) != CT_INT {
            throw_illegal_operation(b"Property not an int");
        }
        if col_has(col, ATTR_NULLABLE) {
            let leaf = buf.construct(Kind::IntNull, alloc);
            leaf.set_parent(fields.add(L::Array_ARRAYPARENT_BASE), idx as usize + 1);
            leaf.init_from_parent();
            match int_null_get(leaf.base(), row) {
                Some(old) => {
                    let new_val = old.wrapping_add(value);
                    let index = table_get_search_index(tarrow(o), col);
                    if !index.is_null() {
                        index_set(index, (*o).key, &mixed_int(new_val));
                    }
                    leaf_set(leaf, row, &Val::Int(new_val));
                }
                None => throw_illegal_operation(b"No prior value"),
            }
        } else {
            let leaf = buf.construct(Kind::Int, alloc);
            leaf.set_parent(fields.add(L::Array_ARRAYPARENT_BASE), idx as usize + 1);
            leaf.init_from_parent();
            let old = leaf.base().get(row);
            let new_val = old.wrapping_add(value);
            let index = table_get_search_index(tarrow(o), col);
            if !index.is_null() {
                index_set(index, (*o).key, &mixed_int(new_val));
            }
            leaf.base().set(row, new_val);
        }
    }
    sync(o, fields);
    let repl = get_replication(o);
    if !repl.is_null() {
        // Replication::add_int(const Table*, ColKey, ObjKey, int64_t) (vslot 0x48)
        let fnp: unsafe extern "C-unwind" fn(*mut u8, *const u8, i64, i64, i64) =
            core::mem::transmute(*(*(repl as *const *const usize)).add(0x48 / 8));
        fnp(repl, tp(o), col, (*o).key, value);
    }
    o
}

/// The link write shared by `set<ObjKey>`, `set<ObjLink>` and
/// `create_and_set_linked_object`.
unsafe fn write_link(o: *mut Obj, col: i64, kind: Kind, v: Val) {
    let alloc = get_alloc(o);
    bump_content_version(alloc);
    write_leaf(o, alloc, col, kind, Some(&v));
}

/// `template <> Obj& Obj::set<ObjKey>(ColKey, ObjKey, bool)`
#[export_name = "_ZN5realm3Obj3setINS_6ObjKeyEEERS0_NS_6ColKeyET_b"]
pub unsafe extern "C-unwind" fn set_key(this: *mut Obj, col: i64, target_key: i64, is_default: u32) -> *mut Obj {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_default: bool = is_default as u8 != 0;
    let o = this;
    checked_update_if_needed(o);
    table_check_column(get_table_arrow(o), col);
    if col_type(col) != CT_LINK {
        throw_invalid_argument(crate::error_codes::code::TypeMismatch, b"Property not a link");
    }
    let target_table = get_target_table(o, col);
    let tt = tref_arrow((&raw const target_table).cast());
    let target_table_key = table_key(tt);
    if target_key != NULL_KEY {
        let ct = if key_unresolved(target_key) { table_tombstones(tref_arrow((&raw const target_table).cast())) } else { table_clusters(tref_arrow((&raw const target_table).cast())) };
        // `if (!ct->is_valid(target_key)) InvalidArgument(...)`: a temporary,
        // constructed and destroyed, never thrown.
        if !cluster_tree_is_valid(ct, target_key) {
            let mut tmp = [0u64; L::Exception_SIZE / 8];
            let msg = b"Invalid object key";
            let e = tmp.as_mut_ptr().cast::<u8>();
            crate::exceptions::invalid_argument_c1(e, crate::error_codes::code::KeyNotFound, msg.len(), msg.as_ptr());
            crate::exceptions::InvalidArgument::d1(e);
        }
        if table_is_embedded(tref_arrow((&raw const target_table).cast())) {
            let name = table_column_name(tarrow(o), col);
            throw_illegal_operation_fmt(c"Setting not allowed on embedded object: %1", &[string_printable(name)]);
        }
    }
    let old_key = get_unfiltered_link(o, col);
    let mut state = CascadeState::new(MODE_STRONG);
    let mut recurse = false;
    if target_key != old_key {
        recurse = backlinks::replace_backlink(
            o,
            col,
            ObjLink { key: old_key, table: target_table_key as u64 },
            ObjLink { key: target_key, table: target_table_key as u64 },
            state.ptr(),
        );
        _update_if_needed(o);
        write_link(o, col, Kind::Key, Val::Key(target_key));
    }
    let repl = get_replication(o);
    if !repl.is_null() {
        repl_set(repl, tp(o), col, (*o).key, mixed_key(target_key), is_default);
    }
    if recurse {
        table_remove_recursive(tref_arrow((&raw const target_table).cast()), state.ptr());
    }
    o
}

/// A `Printable(StringData)`.
pub(crate) unsafe fn string_printable(s: StringData) -> Printable {
    let mut p = core::mem::zeroed::<Printable>();
    printable_c1_string_data(&mut p, s);
    p
}
// ABI-identical redeclarations of symbols other modules declare with other
// pointee types.
#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZN5realm4util9PrintableC1ENS_10StringDataE"]
    fn printable_c1_string_data(this: *mut Printable, s: StringData);
}

/// `template <> Obj& Obj::set<ObjLink>(ColKey, ObjLink, bool)`
#[export_name = "_ZN5realm3Obj3setINS_7ObjLinkEEERS0_NS_6ColKeyET_b"]
pub unsafe extern "C-unwind" fn set_obj_link(this: *mut Obj, col: i64, key: i64, table: u64, is_default: u32) -> *mut Obj {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_default: bool = is_default as u8 != 0;
    let o = this;
    let target_link = ObjLink { key, table };
    checked_update_if_needed(o);
    table_check_column(get_table_arrow(o), col);
    if col_type(col) != CT_TYPEDLINK {
        throw_invalid_argument(crate::error_codes::code::TypeMismatch, b"Property not a typed link");
    }
    group_validate(table_get_parent_group(tarrow(o)), key, table as u32);
    let old_link = get_t_obj_link(o, col);
    let mode = if key_unresolved(old_link.key) { MODE_ALL } else { MODE_STRONG };
    let mut state = CascadeState::new(mode);
    let mut recurse = false;
    if target_link != old_link {
        recurse = backlinks::replace_backlink(o, col, old_link, target_link, state.ptr());
        _update_if_needed(o);
        write_link(o, col, Kind::TypedLink, Val::Link(target_link));
    }
    let repl = get_replication(o);
    if !repl.is_null() {
        repl_set(repl, tp(o), col, (*o).key, mixed_link(target_link), is_default);
    }
    if recurse {
        table_remove_recursive(tp(o), state.ptr());
    }
    o
}

/// `Obj Obj::create_and_set_linked_object(ColKey, bool)`
#[export_name = "_ZN5realm3Obj28create_and_set_linked_objectENS_6ColKeyEb"]
pub unsafe extern "C-unwind" fn create_and_set_linked_object(ret: *mut Obj, this: *mut Obj, col: i64, is_default: u32) -> *mut Obj {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_default: bool = is_default as u8 != 0;
    let o = this;
    checked_update_if_needed(o);
    table_check_column(get_table_arrow(o), col);
    if col_type(col) != CT_LINK {
        throw_invalid_argument(crate::error_codes::code::TypeMismatch, b"Property not a link type");
    }
    let target_table = get_target_table(o, col);
    let t = tref_arrow((&raw const target_table).cast());
    let target_table_key = table_key(t);
    let mut result = Obj::null();
    if table_is_embedded(t) {
        table_create_linked_object(&mut result, t);
    } else {
        let fv = [0usize; 3]; // FieldValues{}
        table_create_object(&mut result, t, NULL_KEY, fv.as_ptr().cast());
    }
    let target_key = result.key;
    let old_key = get_t_key(o, col);
    if old_key != NULL_KEY && table_is_embedded(t) {
        let repl = get_replication(o);
        if !repl.is_null() {
            repl_set(repl, tp(o), col, (*o).key, mixed_null(), is_default);
        }
    }
    let mut state = CascadeState::new(MODE_STRONG);
    let recurse = backlinks::replace_backlink(
        o,
        col,
        ObjLink { key: old_key, table: target_table_key as u64 },
        ObjLink { key: target_key, table: target_table_key as u64 },
        state.ptr(),
    );
    _update_if_needed(o);
    write_link(o, col, Kind::Key, Val::Key(target_key));
    let repl = get_replication(o);
    if !repl.is_null() {
        repl_set(repl, tp(o), col, (*o).key, mixed_key(target_key), is_default);
    }
    if recurse {
        table_remove_recursive(tref_arrow((&raw const target_table).cast()), state.ptr());
    }
    *ret = result;
    ret
}

/// `void Obj::set_int(ColKey::Idx, int64_t)`
#[export_name = "_ZN5realm3Obj7set_intENS_6ColKey3IdxEl"]
pub unsafe extern "C-unwind" fn set_int(this: *mut Obj, idx: u32, value: i64) {
    checked_update_if_needed(this);
    let alloc = get_alloc(this);
    bump_content_version(alloc);
    let mut f = Fields::new(alloc);
    let fields = f.get(this);
    let mut values = crate::abi::array::stack_array(alloc);
    let a = values.ptr();
    a.set_parent(fields.add(L::Array_ARRAYPARENT_BASE), idx as usize + 1);
    a.init_from_parent();
    a.set((*this).row, value);
    sync(this, fields);
}

/// `void Obj::set_ref(ColKey::Idx, ref_type, CollectionType)`
#[export_name = "_ZN5realm3Obj7set_refENS_6ColKey3IdxEmNS_14CollectionTypeE"]
pub unsafe extern "C-unwind" fn set_ref(this: *mut Obj, idx: u32, r: usize, t: i32) {
    checked_update_if_needed(this);
    let alloc = get_alloc(this);
    bump_content_version(alloc);
    let mut f = Fields::new(alloc);
    let fields = f.get(this);
    let mut buf = LeafBuf::new();
    let leaf = buf.construct(Kind::Mixed, alloc);
    leaf.set_parent(fields.add(L::Array_ARRAYPARENT_BASE), idx as usize + 1);
    leaf.init_from_parent();
    crate::array_mixed::set(leaf.p, (*this).row, mixed_ref(r, t));
    sync(this, fields);
}

/// `do_set_null<T>(ColKey)`
unsafe fn do_set_null(o: *mut Obj, col: i64, kind: Kind) {
    let idx = col_idx(col);
    let spec_ndx = if kind == Kind::String { leaf_ndx2spec_ndx(tarrow(o), idx) } else { 0 };
    let alloc = get_alloc(o);
    bump_content_version(alloc);
    let mut f = Fields::new(alloc);
    let fields = f.get(o);
    let mut buf = LeafBuf::new();
    let leaf = buf.construct(kind, alloc);
    leaf.set_parent(fields.add(L::Array_ARRAYPARENT_BASE), idx as usize + 1);
    if kind == Kind::String {
        *fld::<*mut u8>(leaf.p, L::ArrayString_m_spec) = table_spec(tp(o));
        *fld::<usize>(leaf.p, L::ArrayString_m_col_ndx) = spec_ndx;
    }
    leaf.init_from_parent();
    leaf_set_null(leaf, (*o).row);
    sync(o, fields);
}

macro_rules! do_set_null_export {
    ($name:ident, $sym:literal, $kind:expr) => {
        #[export_name = $sym]
        pub unsafe extern "C-unwind" fn $name(this: *mut Obj, col: i64) {
            do_set_null(this, col, $kind)
        }
    };
}
do_set_null_export!(do_set_null_int, "_ZN5realm3Obj11do_set_nullINS_12ArrayIntNullEEEvNS_6ColKeyE", Kind::IntNull);
do_set_null_export!(do_set_null_bool, "_ZN5realm3Obj11do_set_nullINS_13ArrayBoolNullEEEvNS_6ColKeyE", Kind::BoolNull);
do_set_null_export!(do_set_null_timestamp, "_ZN5realm3Obj11do_set_nullINS_14ArrayTimestampEEEvNS_6ColKeyE", Kind::Timestamp);
do_set_null_export!(do_set_null_double, "_ZN5realm3Obj11do_set_nullINS_14BasicArrayNullIdEEEEvNS_6ColKeyE", Kind::Double);
do_set_null_export!(do_set_null_float, "_ZN5realm3Obj11do_set_nullINS_14BasicArrayNullIfEEEEvNS_6ColKeyE", Kind::Float);
do_set_null_export!(do_set_null_decimal, "_ZN5realm3Obj11do_set_nullINS_15ArrayDecimal128EEEvNS_6ColKeyE", Kind::Decimal);

/// `Obj& Obj::set_null(ColKey, bool)`
#[export_name = "_ZN5realm3Obj8set_nullENS_6ColKeyEb"]
pub unsafe extern "C-unwind" fn set_null(this: *mut Obj, col: i64, is_default: u32) -> *mut Obj {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_default: bool = is_default as u8 != 0;
    let o = this;
    let t = col_type(col);
    if t == CT_LINK {
        return set_key(o, col, NULL_KEY, (is_default) as u32);
    }
    if t == CT_MIXED {
        return set_mixed(o, col, mixed_null(), (is_default) as u32);
    }
    if !col_has(col, ATTR_NULLABLE) {
        throw_not_nullable(o, col);
    }
    checked_update_if_needed(o);
    let index = table_get_search_index(tarrow(o), col);
    if !index.is_null() && !key_unresolved((*o).key) {
        index_set(index, (*o).key, &mixed_null());
    }
    match t {
        CT_INT => do_set_null_int(o, col),
        CT_BOOL => do_set_null_bool(o, col),
        CT_FLOAT => do_set_null_float(o, col),
        CT_DOUBLE => do_set_null_double(o, col),
        CT_OBJECTID => do_set_null(o, col, Kind::ObjectIdNull),
        CT_STRING => do_set_null(o, col, Kind::String),
        CT_BINARY => do_set_null(o, col, Kind::Binary),
        CT_TIMESTAMP => do_set_null_timestamp(o, col),
        CT_DECIMAL => do_set_null_decimal(o, col),
        CT_UUID => do_set_null(o, col, Kind::UuidNull),
        CT_MIXED | CT_LINK | CT_BACKLINK | CT_TYPEDLINK => unreachable_code(2366),
        _ => {}
    }
    let repl = get_replication(o);
    if !repl.is_null() {
        repl_set(repl, tp(o), col, (*o).key, mixed_null(), is_default);
    }
    o
}

/// `Obj& Obj::set_collection(ColKey, CollectionType)`
#[export_name = "_ZN5realm3Obj14set_collectionENS_6ColKeyENS_14CollectionTypeE"]
pub unsafe extern "C-unwind" fn set_collection(this: *mut Obj, col: i64, t: i32) -> *mut Obj {
    if (col_has(col, ATTR_DICTIONARY) && t == COLL_DICTIONARY) || (col_has(col, ATTR_LIST) && t == COLL_LIST) {
        return this;
    }
    if t == COLL_SET {
        throw_illegal_operation(b"Set nested in Mixed is not supported");
    }
    set_mixed(this, col, mixed_ref(0, t), (false) as u32);
    this
}

/// `ref_type Obj::get_collection_ref(StableIndex, CollectionType) const`
#[export_name = "_ZNK5realm3Obj18get_collection_refENS_11StableIndexENS_14CollectionTypeE"]
pub unsafe extern "C-unwind" fn get_collection_ref(this: *const Obj, si: u64, t: i32) -> usize {
    if si_is_collection(si) {
        return get_int(this, si_index(si)) as usize;
    }
    if check_index(this, si) {
        let val = mixed_at(this, si_index(si));
        if val.m_type == t as u32 + 1 {
            return val.w[0] as usize;
        }
        throw_illegal_operation_fmt(c"Not a %1", &[collection_type_printable(t)]);
    }
    throw_stale_accessor(b"This collection is no more")
}

/// `Printable(CollectionType)`: streamed through `operator<<`, which prints
/// the type's name.
unsafe fn collection_type_printable(t: i32) -> Printable {
    match t {
        COLL_LIST => pb(b"list"),
        COLL_SET => pb(b"set"),
        COLL_DICTIONARY => pb(b"dictionary"),
        _ => pb(b""),
    }
}

/// `bool Obj::check_collection_ref(StableIndex, CollectionType) const noexcept`
#[export_name = "_ZNK5realm3Obj20check_collection_refENS_11StableIndexENS_14CollectionTypeE"]
pub unsafe extern "C-unwind" fn check_collection_ref(this: *const Obj, si: u64, t: i32) -> bool {
    if si_is_collection(si) {
        return true;
    }
    if check_index(this, si) {
        return mixed_at(this, si_index(si)).m_type == t as u32 + 1;
    }
    false
}

/// `void Obj::set_collection_ref(StableIndex, ref_type, CollectionType)`
#[export_name = "_ZN5realm3Obj18set_collection_refENS_11StableIndexEmNS_14CollectionTypeE"]
pub unsafe extern "C-unwind" fn set_collection_ref(this: *mut Obj, si: u64, r: usize, t: i32) {
    if si_is_collection(si) {
        set_int(this, si_index(si), r as i64);
        return;
    }
    set_ref(this, si_index(si), r, t);
}
