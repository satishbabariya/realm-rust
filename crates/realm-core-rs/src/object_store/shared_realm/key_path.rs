//! The anonymous `PropId` tree and `KeyPathResolver` behind
//! `Realm::create_key_path_array`.
//!
//! `PropId` is 0x40 bytes: `TableKey` (0), `ColKey` (8), `origin_prop`
//! (0x10), `target_schema` (0x18), `std::vector<PropId> children` (0x20)
//! and `bool mandatory` (0x38). A `KeyPath` is a
//! `std::vector<std::pair<TableKey, ColKey>>` (16-byte elements) and a
//! `KeyPathArray` a `std::vector<KeyPath>`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::table::Table;
use super::*;
use crate::table_ref::table_ref_arrow;
use crate::object_store::object_store::table_for_object_type as os_table_for_object_type;


// --- layouts ---------------------------------------------------------------

const P_PUBLIC_NAME: usize = 0x20;
const P_TYPE: usize = 0x40;
const P_OBJECT_TYPE: usize = 0x48;
const P_LINK_ORIGIN: usize = 0x68;
const P_COLUMN_KEY: usize = 0x90;
const PROPERTY_SIZE: usize = 0x98;

const OS_NAME: usize = 0x00;
const OS_PERSISTED: usize = 0x20;
const OS_COMPUTED: usize = 0x38;
const OS_TABLE_KEY: usize = 0x70;

/// `PropertyType::Object` / `LinkingObjects`, compared with the flag bits
/// masked off.
const PT_OBJECT: u16 = 7;
const PT_LINKING_OBJECTS: u16 = 8;
const PT_MASK: u16 = 0xfc3f;

const PI_TABLE_KEY: usize = 0x00;
const PI_COL_KEY: usize = 0x08;
const PI_ORIGIN_PROP: usize = 0x10;
const PI_TARGET_SCHEMA: usize = 0x18;
const PI_CHILDREN: usize = 0x20;
const PI_MANDATORY: usize = 0x38;
const PROP_ID_SIZE: usize = 0x40;
const PROP_ID_MAX: usize = usize::MAX / 2 / PROP_ID_SIZE;

const KP_ELEM: usize = 16;
const KP_MAX: usize = usize::MAX / 2 / KP_ELEM;
const KPA_ELEM: usize = 24;
const KPA_MAX: usize = usize::MAX / 2 / KPA_ELEM;

type Vec3 = [*mut u8; 3];

/// # Safety
///
/// `s` points to a live `std::string`.
#[inline]
unsafe fn string_data(s: *const u8) -> StringData {
    // SAFETY: the caller guarantees a live string: data pointer at 0, size at 8.
    unsafe {
        StringData { data: rd(s, 0), size: rd(s, 8) }
    }
}
#[inline]
fn vlen(v: &Vec3, elem: usize) -> usize {
    (v[1] as usize - v[0] as usize) / elem
}
#[inline]
fn vcap(v: &Vec3, elem: usize) -> usize {
    (v[2] as usize - v[0] as usize) / elem
}
/// `_M_check_len(1)` growth.
#[inline]
fn grown(n: usize, max: usize) -> usize {
    let c = n + n.max(1);
    if c < n || c > max {
        max
    } else {
        c
    }
}

// --- std::vector<PropId> ----------------------------------------------------------

/// `~vector<PropId>()`: each element's children, then the buffer.
///
/// # Safety
///
/// `v` points to a live `std::vector<PropId>` that is not used again.
unsafe fn prop_vec_destroy(v: *mut Vec3) {
    // SAFETY: the caller guarantees the vector; each element's children are vectors too.
    unsafe {
        let v = *v;
        let mut p = v[0];
        while p != v[1] {
            prop_vec_destroy(p.add(PI_CHILDREN).cast());
            p = p.add(PROP_ID_SIZE);
        }
        if !v[0].is_null() {
            operator_delete(v[0], v[2] as usize - v[0] as usize);
        }
    }
}

/// Moves the elements of `v` into `buf` (a moved-from `PropId` owns
/// nothing, so there is nothing to destroy) and frees the old buffer.
///
/// # Safety
///
/// `v` points to a live `std::vector<PropId>`; `buf` is a fresh buffer with room for its
/// elements (plus one slot at `skip_at`).
unsafe fn prop_vec_relocate(v: *mut Vec3, buf: *mut u8, skip_at: Option<usize>) {
    // SAFETY: the caller guarantees the vector and the buffer; PropIds relocate bytewise.
    unsafe {
        let old = *v;
        let n = vlen(&old, PROP_ID_SIZE);
        let mut dst = buf;
        for i in 0..n {
            if skip_at == Some(i) {
                dst = dst.add(PROP_ID_SIZE);
            }
            core::ptr::copy_nonoverlapping(old[0].add(i * PROP_ID_SIZE), dst, PROP_ID_SIZE);
            dst = dst.add(PROP_ID_SIZE);
        }
        if !old[0].is_null() {
            operator_delete(old[0], old[2] as usize - old[0] as usize);
        }
    }
}

/// `props.reserve(n)`
///
/// # Safety
///
/// `v` points to a live `std::vector<PropId>`.
unsafe fn prop_vec_reserve(v: *mut Vec3, n: usize) {
    // SAFETY: the caller guarantees the vector.
    unsafe {
        if n > PROP_ID_MAX {
            crate::query_engine::throw_length_error(c"vector::reserve".as_ptr().cast());
        }
        if vcap(&*v, PROP_ID_SIZE) >= n {
            return;
        }
        let len = vlen(&*v, PROP_ID_SIZE);
        let buf = operator_new(n * PROP_ID_SIZE);
        prop_vec_relocate(v, buf, None);
        *v = [buf, buf.add(len * PROP_ID_SIZE), buf.add(n * PROP_ID_SIZE)];
    }
}

/// `PropId(tk, ck, prop, os, b)` built in place.
///
/// # Safety
///
/// `p` points to 0x40 writable bytes; `prop` and `os` stay valid while the
/// PropId is used.
unsafe fn prop_id_init(p: *mut u8, tk: u32, ck: u64, prop: *const u8, os: *const u8, mandatory: bool) {
    // SAFETY: the caller guarantees the storage.
    unsafe {
        wr(p, PI_TABLE_KEY, tk);
        wr(p, PI_COL_KEY, ck);
        wr(p, PI_ORIGIN_PROP, prop);
        wr(p, PI_TARGET_SCHEMA, os);
        wr(p, PI_CHILDREN, [null_mut::<u8>(); 3]);
        wr(p, PI_MANDATORY, mandatory as u8);
    }
}

/// `props.emplace_back(tk, ck, prop, os, b)`
///
/// # Safety
///
/// `v` points to a live `std::vector<PropId>`; `prop` and `os` stay valid while it is used.
unsafe fn prop_vec_emplace_back(v: *mut Vec3, tk: u32, ck: u64, prop: *const u8, os: *const u8, mandatory: bool) {
    // SAFETY: the caller guarantees the vector.
    unsafe {
        let cur = *v;
        if cur[1] != cur[2] {
            prop_id_init(cur[1], tk, ck, prop, os, mandatory);
            (*v)[1] = cur[1].add(PROP_ID_SIZE);
            return;
        }
        let n = vlen(&cur, PROP_ID_SIZE);
        if n == PROP_ID_MAX {
            crate::query_engine::throw_length_error(c"vector::_M_realloc_insert".as_ptr().cast());
        }
        let cap = grown(n, PROP_ID_MAX);
        let buf = operator_new(cap * PROP_ID_SIZE);
        prop_id_init(buf.add(n * PROP_ID_SIZE), tk, ck, prop, os, mandatory);
        prop_vec_relocate(v, buf, None);
        *v = [buf, buf.add((n + 1) * PROP_ID_SIZE), buf.add(cap * PROP_ID_SIZE)];
    }
}

/// `props.erase(it)`: the later elements are move-assigned down one slot
/// (the destination's old children are destroyed), then the last is
/// destroyed.
///
/// # Safety
///
/// `v` points to a live `std::vector<PropId>`; `it` points to one of its elements.
unsafe fn prop_vec_erase(v: *mut Vec3, it: *mut u8) {
    // SAFETY: the caller guarantees the vector and that `it` is in `b..e`.
    unsafe {
        let end = (*v)[1];
        let mut dst = it;
        let mut src = it.add(PROP_ID_SIZE);
        while src != end {
            wr(dst, PI_TABLE_KEY, rd::<u32>(src, PI_TABLE_KEY));
            wr(dst, PI_COL_KEY, rd::<u64>(src, PI_COL_KEY));
            wr(dst, PI_ORIGIN_PROP, rd::<*const u8>(src, PI_ORIGIN_PROP));
            wr(dst, PI_TARGET_SCHEMA, rd::<*const u8>(src, PI_TARGET_SCHEMA));
            let mut old: Vec3 = rd(dst, PI_CHILDREN);
            wr(dst, PI_CHILDREN, rd::<Vec3>(src, PI_CHILDREN));
            wr(src, PI_CHILDREN, [null_mut::<u8>(); 3]);
            prop_vec_destroy(&mut old);
            wr(dst, PI_MANDATORY, rd::<u8>(src, PI_MANDATORY));
            dst = src;
            src = src.add(PROP_ID_SIZE);
        }
        let last = end.sub(PROP_ID_SIZE);
        (*v)[1] = last;
        prop_vec_destroy(last.add(PI_CHILDREN).cast());
    }
}

/// A local `std::vector<PropId>`.
struct PropVec(Vec3);
impl Drop for PropVec {
    fn drop(&mut self) {
        // SAFETY: the local vector is empty or holds PropIds it owns.
        unsafe { prop_vec_destroy(&mut self.0) }
    }
}

// --- KeyPath / KeyPathArray -------------------------------------------------------

/// `key_path.emplace_back(table_key, col_key)`
///
/// # Safety
///
/// `v` points to a live `KeyPath` vector.
unsafe fn kp_emplace_back(v: *mut Vec3, tk: u32, ck: u64) {
    // SAFETY: the caller guarantees the vector.
    unsafe {
        let cur = *v;
        let write = |p: *mut u8| {
            wr(p, 0, tk);
            wr(p, 8, ck);
        };
        if cur[1] != cur[2] {
            write(cur[1]);
            (*v)[1] = cur[1].add(KP_ELEM);
            return;
        }
        let n = vlen(&cur, KP_ELEM);
        if n == KP_MAX {
            crate::query_engine::throw_length_error(c"vector::_M_realloc_insert".as_ptr().cast());
        }
        let cap = grown(n, KP_MAX);
        let buf = operator_new(cap * KP_ELEM);
        write(buf.add(n * KP_ELEM));
        if n != 0 {
            core::ptr::copy_nonoverlapping(cur[0], buf, n * KP_ELEM);
        }
        if !cur[0].is_null() {
            operator_delete(cur[0], cur[2] as usize - cur[0] as usize);
        }
        *v = [buf, buf.add((n + 1) * KP_ELEM), buf.add(cap * KP_ELEM)];
    }
}

/// `KeyPath(const KeyPath&)` into `dst`: exactly `size()` elements.
///
/// # Safety
///
/// `dst` points to 24 writable bytes; `src` is a live `KeyPath` vector.
unsafe fn kp_copy(dst: *mut u8, src: &Vec3) {
    // SAFETY: the caller guarantees both.
    unsafe {
        wr(dst, 0, [null_mut::<u8>(); 3]);
        let bytes = src[1] as usize - src[0] as usize;
        let buf = if bytes != 0 { operator_new(bytes) } else { null_mut() };
        if bytes != 0 {
            core::ptr::copy_nonoverlapping(src[0], buf, bytes);
        }
        wr(dst, 0, [buf, buf.add(bytes), buf.add(bytes)]);
    }
}

/// `key_path_array.push_back(key_path)`
///
/// # Safety
///
/// `v` points to a live `KeyPathArray`; `kp` is a live `KeyPath` vector.
unsafe fn kpa_push_back(v: *mut Vec3, kp: &Vec3) {
    // SAFETY: the caller guarantees both.
    unsafe {
        let cur = *v;
        if cur[1] != cur[2] {
            kp_copy(cur[1], kp);
            (*v)[1] = cur[1].add(KPA_ELEM);
            return;
        }
        let n = vlen(&cur, KPA_ELEM);
        if n == KPA_MAX {
            crate::query_engine::throw_length_error(c"vector::_M_realloc_insert".as_ptr().cast());
        }
        let cap = grown(n, KPA_MAX);
        let buf = operator_new(cap * KPA_ELEM);
        {
            struct Guard(*mut u8, usize);
            impl Drop for Guard {
                fn drop(&mut self) {
                    // SAFETY: the guard holds the new `operator new` buffer of
                    // `self.1` bytes; it runs only on unwind (forgotten otherwise).
                    unsafe { operator_delete(self.0, self.1) }
                }
            }
            let g = Guard(buf, cap * KPA_ELEM);
            kp_copy(buf.add(n * KPA_ELEM), kp);
            core::mem::forget(g);
        }
        if n != 0 {
            core::ptr::copy_nonoverlapping(cur[0], buf, n * KPA_ELEM);
        }
        if !cur[0].is_null() {
            operator_delete(cur[0], cur[2] as usize - cur[0] as usize);
        }
        *v = [buf, buf.add((n + 1) * KPA_ELEM), buf.add(cap * KPA_ELEM)];
    }
}

/// `~KeyPathArray()`
///
/// # Safety
///
/// `v` points to a live `KeyPathArray` that is not used again.
pub(crate) unsafe fn kpa_destroy(v: *mut Vec3) {
    // SAFETY: the caller guarantees the array.
    unsafe {
        let v = *v;
        let mut p = v[0];
        while p != v[1] {
            let kp: Vec3 = rd(p, 0);
            if !kp[0].is_null() {
                operator_delete(kp[0], kp[2] as usize - kp[0] as usize);
            }
            p = p.add(KPA_ELEM);
        }
        if !v[0].is_null() {
            operator_delete(v[0], v[2] as usize - v[0] as usize);
        }
    }
}

/// `void PropId::expand(KeyPath& key_path, KeyPathArray& key_path_array) const`
///
/// # Safety
///
/// `p` points to a live `PropId`; `key_path` and `key_path_array` point to
/// live vectors, and `key_path` has room for the walk's depth or can grow.
unsafe fn prop_id_expand(p: *const u8, key_path: *mut Vec3, key_path_array: *mut Vec3) {
    // SAFETY: the caller guarantees all three; the element pushed here is popped at the end.
    unsafe {
        kp_emplace_back(key_path, rd(p, PI_TABLE_KEY), rd(p, PI_COL_KEY));
        let children: Vec3 = rd(p, PI_CHILDREN);
        if children[0] == children[1] {
            kpa_push_back(key_path_array, &*key_path);
        } else {
            let mut c = children[0];
            while c != children[1] {
                prop_id_expand(c, key_path, key_path_array);
                c = c.add(PROP_ID_SIZE);
            }
        }
        (*key_path)[1] = (*key_path)[1].sub(KP_ELEM);
    }
}

// --- KeyPathResolver --------------------------------------------------------------

struct KeyPathResolver {
    group: *mut u8,
    full_path: *const u8,
    schema: *const u8,
    root_props: PropVec,
}

/// `find_chr(p, '.')`: the first `'.'` or the terminating NUL.
///
/// # Safety
///
/// `p` points to a NUL-terminated string.
unsafe fn find_dot(mut p: *const u8) -> *const u8 {
    // SAFETY: the caller guarantees a terminator, so the walk stays in bounds.
    unsafe {
        while *p != 0 && *p != b'.' {
            p = p.add(1);
        }
        p
    }
}

impl KeyPathResolver {
    /// # Safety
    ///
    /// `self.full_path` points to a NUL-terminated string.
    unsafe fn full_path(&self) -> Printable<'_> {
        // SAFETY: the caller guarantees the terminator.
        unsafe {
            crate::db::p_bytes(core::ffi::CStr::from_ptr(self.full_path.cast()).to_bytes())
        }
    }

    /// `std::pair<ColKey, const ObjectSchema*> get_col_key(const Property* prop)`
    ///
    /// # Safety
    ///
    /// `prop` points to a live `Property`; `self.schema` and `self.group` are live.
    unsafe fn get_col_key(&self, prop: *const u8) -> (u64, *const u8) {
        // SAFETY: the caller guarantees the property, the schema and the group.
        unsafe {
            let mut col_key: u64 = rd(prop, P_COLUMN_KEY);
            let mut target_schema: *const u8 = core::ptr::null();
            let ty: u16 = rd(prop, P_TYPE);
            if (ty ^ PT_OBJECT) & PT_MASK == 0 || (ty ^ PT_LINKING_OBJECTS) & PT_MASK == 0 {
                let found = { let n = string_data(prop.add(P_OBJECT_TYPE)); crate::object_store::schema::schema_find_name_const(self.schema, n.data, n.size) };
                if found != rd::<*const u8>(self.schema, 8) {
                    target_schema = found;
                    if (rd::<u16>(prop, P_TYPE) ^ PT_LINKING_OBJECTS) & PT_MASK == 0 {
                        let origin_prop = { let n = string_data(prop.add(P_LINK_ORIGIN)); crate::object_store::object_schema::property_for_name_const(target_schema, n.data, n.size) };
                        let origin_table = os_table_for_object_type(self.group, string_data(target_schema.add(OS_NAME)));
                        let t = table_ref_arrow((&raw const origin_table).cast());
                        col_key = crate::table::columns::get_opposite_column(Table::from_ptr(t), rd(origin_prop, P_COLUMN_KEY)) as u64;
                    }
                }
            }
            (col_key, target_schema)
        }
    }

    /// `bool _resolve(std::vector<PropId>& props, const ObjectSchema* object_schema,
    /// const char* path, bool mandatory)`
    ///
    /// # Safety
    ///
    /// `props` points to a live `std::vector<PropId>`; `object_schema` to a live
    /// `ObjectSchema`; `path` to a NUL-terminated string; `self`'s pointers are live.
    unsafe fn resolve_props(&self, props: *mut Vec3, object_schema: *const u8, mut path: *const u8, mandatory: bool) -> bool {
        // SAFETY: the caller guarantees all pointers.
        unsafe {
            let tk: u32 = rd(object_schema, OS_TABLE_KEY);
            if *path == b'*' {
                path = path.add(1);
                // Add all properties
                let persisted: Vec3 = rd(object_schema, OS_PERSISTED);
                let computed: Vec3 = rd(object_schema, OS_COMPUTED);
                prop_vec_reserve(props, vlen(&persisted, PROPERTY_SIZE) + vlen(&computed, PROPERTY_SIZE));
                for list in [OS_PERSISTED, OS_COMPUTED] {
                    let v: Vec3 = rd(object_schema, list);
                    let mut p = v[0] as *const u8;
                    while p != v[1] {
                        let (col_key, target_schema) = self.get_col_key(p);
                        prop_vec_emplace_back(props, tk, col_key, p, target_schema, false);
                        p = p.add(PROPERTY_SIZE);
                    }
                }
            } else {
                let p = find_dot(path);
                let property = StringData { data: path, size: p as usize - path as usize };
                path = p;
                let prop = crate::object_store::object_schema::property_for_public_name_const(object_schema, property.data, property.size);
                if !prop.is_null() {
                    let (col_key, target_schema) = self.get_col_key(prop);
                    prop_vec_emplace_back(props, tk, col_key, prop, target_schema, true);
                } else if mandatory {
                    throw_invalid_argument_fmt(
                        c"Property '%1' in KeyPath '%2' is not a valid property in %3.",
                        &[p_sd(property), self.full_path(), crate::db::p_bytes(string_bytes(object_schema.add(OS_NAME)))],
                    );
                } else {
                    return false;
                }
            }

            let c = *path;
            path = path.add(1);
            if c == b'.' {
                let mut it = (*props)[0];
                while it != (*props)[1] {
                    if self.resolve_prop(it, path) {
                        it = it.add(PROP_ID_SIZE);
                    } else {
                        prop_vec_erase(props, it);
                    }
                }
            }
            (*props)[0] != (*props)[1]
        }
    }

    /// `bool _resolve(PropId& current, const char* path)`
    ///
    /// # Safety
    ///
    /// `current` points to a live `PropId`; `path` to a NUL-terminated string;
    /// `self`'s pointers are live.
    unsafe fn resolve_prop(&self, current: *mut u8, path: *const u8) -> bool {
        // SAFETY: the caller guarantees all pointers.
        unsafe {
            let object_schema: *const u8 = rd(current, PI_TARGET_SCHEMA);
            let mandatory = rd::<u8>(current, PI_MANDATORY) != 0;
            if object_schema.is_null() {
                if mandatory {
                    let origin: *const u8 = rd(current, PI_ORIGIN_PROP);
                    throw_invalid_argument_fmt(
                        c"Property '%1' in KeyPath '%2' is not a collection of objects or an object reference, so it cannot be used as an intermediate keypath element.",
                        &[crate::db::p_bytes(string_bytes(origin.add(P_PUBLIC_NAME))), self.full_path()],
                    );
                }
                // Check if the rest of the path is stars. If not, we should exclude this property
                let mut tmp = path;
                loop {
                    let p = find_dot(tmp);
                    let len = p as usize - tmp as usize;
                    let is_star = len == 1 && *tmp == b'*';
                    tmp = p;
                    if !is_star {
                        return false;
                    }
                    let c = *tmp;
                    tmp = tmp.add(1);
                    if c != b'.' {
                        break;
                    }
                }
                return true;
            }
            // Target schema exists - proceed
            self.resolve_props(current.add(PI_CHILDREN).cast(), object_schema, path, mandatory)
        }
    }

    /// `void resolve(const ObjectSchema* object_schema, const char* path)`
    ///
    /// # Safety
    ///
    /// `object_schema` points to a live `ObjectSchema`; `path` to a NUL-terminated
    /// string that outlives `self`; `self`'s pointers are live.
    unsafe fn resolve(&mut self, object_schema: *const u8, path: *const u8) {
        // SAFETY: the caller guarantees all pointers.
        unsafe {
            self.full_path = path;
            let root = &raw mut self.root_props.0;
            if !self.resolve_props(root, object_schema, path, true) {
                throw_invalid_argument_fmt(c"'%1' does not resolve in any valid key paths.", &[self.full_path()]);
            }
        }
    }

    /// `void expand(KeyPathArray& key_path_array) const`
    ///
    /// # Safety
    ///
    /// `key_path_array` points to a live `KeyPathArray`; `self` was resolved.
    unsafe fn expand(&self, key_path_array: *mut Vec3) {
        // SAFETY: the caller guarantees the array; `root_props` is the resolved tree.
        unsafe {
            let root = self.root_props.0;
            let mut e = root[0];
            while e != root[1] {
                struct KeyPath(Vec3);
                impl Drop for KeyPath {
                    fn drop(&mut self) {
                        if !self.0[0].is_null() {
                            // SAFETY: a non-null buffer is this key path's own
                            // `operator new` block of capacity `c - b`.
                            unsafe { operator_delete(self.0[0], self.0[2] as usize - self.0[0] as usize) }
                        }
                    }
                }
                let mut key_path = KeyPath([null_mut(); 3]);
                // key_path.reserve(4)
                let buf = operator_new(4 * KP_ELEM);
                key_path.0 = [buf, buf, buf.add(4 * KP_ELEM)];
                prop_id_expand(e, &mut key_path.0, key_path_array);
                drop(key_path);
                e = e.add(PROP_ID_SIZE);
            }
        }
    }
}

/// `KeyPathArray create_key_path_array(TableKey table_key, size_t num_key_paths,
/// const char** all_key_paths)`
///
/// # Safety
///
/// `ret` points to uninitialised `KeyPathArray` storage; `this` to a live
/// `Realm`; `all_key_paths` to `num_key_paths` NUL-terminated strings.
#[export_name = "_ZN5realm5Realm21create_key_path_arrayENS_8TableKeyEmPPKc"]
pub unsafe extern "C-unwind" fn create_key_path_array_key(
    ret: *mut Vec3,
    this: *mut u8,
    table_key: u32,
    num_key_paths: usize,
    all_key_paths: *const *const u8,
) -> *mut Vec3 {
    // SAFETY: the caller guarantees all pointers.
    unsafe {
        let object_schema = schema_find_key(schema(this), table_key);
        // The result is built in the caller's slot and destroyed if a key path
        // fails to resolve.
        *ret = [null_mut(); 3];
        struct Result(*mut Vec3);
        impl Drop for Result {
            fn drop(&mut self) {
                // SAFETY: the result slot holds a constructed KeyPathArray; the
                // guard runs only on unwind (forgotten on success).
                unsafe { kpa_destroy(self.0) }
            }
        }
        let result = Result(ret);
        for n in 0..num_key_paths {
            let mut resolver = KeyPathResolver {
                group: transaction(this),
                full_path: core::ptr::null(),
                schema: schema(this),
                root_props: PropVec([null_mut(); 3]),
            };
            // Build property tree
            resolver.resolve(object_schema, *all_key_paths.add(n));
            // Expand tree into separate lines
            resolver.expand(ret);
            drop(resolver);
        }
        core::mem::forget(result);
        ret
    }
}

/// `KeyPathArray create_key_path_array(StringData table_name,
/// const std::vector<std::string>& key_paths)`
///
/// # Safety
///
/// `ret` points to uninitialised `KeyPathArray` storage; `this` to a live
/// `Realm`; `table_name` names a table in its schema; `key_paths` to a live
/// `std::vector<std::string>`.
#[export_name = "_ZN5realm5Realm21create_key_path_arrayENS_10StringDataERKSt6vectorINSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEESaIS8_EE"]
pub unsafe extern "C-unwind" fn create_key_path_array_name(
    ret: *mut Vec3,
    this: *mut u8,
    table_name: StringData,
    key_paths: *const Vec3,
) -> *mut Vec3 {
    // SAFETY: the caller guarantees all pointers; each std::string's data pointer is at offset 0.
    unsafe {
        const STRING_SIZE: usize = 32;
        let kp = *key_paths;
        let n = vlen(&kp, STRING_SIZE);
        // std::vector<const char*> vec; vec.reserve(key_paths.size());
        struct Ptrs(*mut u8, usize);
        impl Drop for Ptrs {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    // SAFETY: a non-null pointer is this local's `operator new`
                    // block of `self.1` bytes.
                    unsafe { operator_delete(self.0, self.1) }
                }
            }
        }
        if n > usize::MAX / 2 / 8 {
            crate::query_engine::throw_length_error(c"vector::reserve".as_ptr().cast());
        }
        let vec = Ptrs(if n != 0 { operator_new(n * 8) } else { null_mut() }, n * 8);
        for i in 0..n {
            *(vec.0 as *mut *const u8).add(i) = rd(kp[0], i * STRING_SIZE);
        }
        let it = crate::object_store::schema::schema_find_name(schema(this), table_name.data, table_name.size);
        let table_key: u32 = rd(it, OS_TABLE_KEY);
        create_key_path_array_key(ret, this, table_key, n, vec.0 as *const *const u8);
        drop(vec);
        ret
    }
}
