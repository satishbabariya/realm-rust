//! `object-store/class.cpp`: `realm::Class`, a thin handle over one table of
//! a `Realm`.
//!
//! Layout: `{ shared_ptr<Realm> m_realm; const ObjectSchema* m_object_schema;
//! TableRef m_table; }`, 40 bytes. `FieldValues` is a `std::vector<FieldValue>`
//! whose elements are trivially destructible, so its destructor only frees
//! the buffer.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::obj::Obj;


/// `std::pair<Obj, bool>`
#[repr(C)]
pub struct ObjBool {
    obj: Obj,
    created: bool,
}
const _: () = assert!(core::mem::size_of::<ObjBool>() == 72);
const _: () = assert!(core::mem::size_of::<Obj>() == 64);

