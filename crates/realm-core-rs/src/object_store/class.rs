//! `object-store/class.cpp`: `realm::Class`, a thin handle over one table of
//! a `Realm`.
//!
//! Layout: `{ shared_ptr<Realm> m_realm; const ObjectSchema* m_object_schema;
//! TableRef m_table; }`, 40 bytes. `FieldValues` is a `std::vector<FieldValue>`
//! whose elements are trivially destructible, so its destructor only frees
//! the buffer.

use crate::cluster_tree::handle::FieldValue;
use crate::libstdcxx::{LocalVec, StdVec};
use crate::table::Table;
use crate::array_mixed::Mixed;
use crate::obj::Obj;
use crate::transaction::{group_get_table, TableRef};
use crate::object_store::shared_realm::read_group as realm_read_group;
use crate::table::objects::{
    create_object as table_create_object,
    create_object_with_primary_key as table_create_object_with_primary_key,
    get_object_with_primary_key as table_get_object_with_primary_key,
};
use crate::table_ref::table_ref_arrow;

const M_REALM: usize = 0;
const M_OBJECT_SCHEMA: usize = 0x10;
const M_TABLE: usize = 0x18;
/// `ObjectSchema::table_key`.
const OBJECT_SCHEMA_TABLE_KEY: usize = 0x70;
/// `Table::UpdateMode::all`.
const UPDATE_MODE_ALL: i32 = 2;

/// `std::pair<Obj, bool>`
#[repr(C)]
pub struct ObjBool {
    obj: Obj,
    created: bool,
}
const _: () = assert!(core::mem::size_of::<ObjBool>() == 72);
const _: () = assert!(core::mem::size_of::<Obj>() == 64);

/// Releases `m_realm` if the constructor throws after taking it.
struct RealmGuard(*mut u8);
impl Drop for RealmGuard {
    fn drop(&mut self) {
        unsafe {
            let cb = *(self.0.add(M_REALM + 8) as *const *mut u8);
            if !cb.is_null() {
                crate::db::sp_release(cb);
            }
        }
    }
}

/// `Class(std::shared_ptr<Realm> r, const ObjectSchema*)`: moves `r` (passed
/// by address), then `m_table = m_realm->read_group().get_table(table_key)`.
#[export_name = "_ZN5realm5ClassC2ESt10shared_ptrINS_5RealmEEPKNS_12ObjectSchemaE"]
pub unsafe extern "C-unwind" fn class_ctor2(this: *mut u8, r: *mut [*mut u8; 2], object_schema: *const u8) {
    let w = core::mem::replace(&mut *r, [core::ptr::null_mut(); 2]);
    *(this.add(M_REALM) as *mut [*mut u8; 2]) = w;
    *(this.add(M_OBJECT_SCHEMA) as *mut *const u8) = object_schema;
    let guard = RealmGuard(this);
    let g = realm_read_group(w[0]);
    let key = *(object_schema.add(OBJECT_SCHEMA_TABLE_KEY) as *const u32);
    *(this.add(M_TABLE) as *mut TableRef) = group_get_table(g, key);
    core::mem::forget(guard);
}
#[export_name = "_ZN5realm5ClassC1ESt10shared_ptrINS_5RealmEEPKNS_12ObjectSchemaE"]
pub unsafe extern "C-unwind" fn class_ctor1(this: *mut u8, r: *mut [*mut u8; 2], object_schema: *const u8) {
    class_ctor2(this, r, object_schema)
}

/// `std::pair<Obj, bool> Class::create_object(Mixed pk)`:
/// `m_table->create_object_with_primary_key(pk, &did_create)`.
#[export_name = "_ZN5realm5Class13create_objectENS_5MixedE"]
pub unsafe extern "C-unwind" fn class_create_object_pk(ret: *mut ObjBool, this: *mut u8, pk: Mixed) -> *mut ObjBool {
    let t = table_ref_arrow(this.add(M_TABLE).cast());
    let mut fv = LocalVec::<FieldValue>::new();
    let mut did_create = false;
    let obj = table_create_object_with_primary_key(
        Table::from_ptr(t),
        &pk,
        &mut fv.0,
        UPDATE_MODE_ALL,
        Some(&mut did_create),
    );
    drop(fv);
    ret.write(ObjBool { obj, created: did_create });
    ret
}

/// `Obj Class::create_object()`: `m_table->create_object()`.
#[export_name = "_ZN5realm5Class13create_objectEv"]
pub unsafe extern "C-unwind" fn class_create_object(ret: *mut Obj, this: *mut u8) -> *mut Obj {
    let t = table_ref_arrow(this.add(M_TABLE).cast());
    ret.write(table_create_object(Table::from_ptr(t), -1, &StdVec::EMPTY));
    ret
}

/// `Obj Class::get_object(Mixed pk)`: `m_table->get_object_with_primary_key(pk)`.
#[export_name = "_ZN5realm5Class10get_objectENS_5MixedE"]
pub unsafe extern "C-unwind" fn class_get_object(ret: *mut Obj, this: *mut u8, pk: Mixed) -> *mut Obj {
    let t = table_ref_arrow(this.add(M_TABLE).cast());
    ret.write(table_get_object_with_primary_key(Table::from_ptr(t), pk));
    ret
}
