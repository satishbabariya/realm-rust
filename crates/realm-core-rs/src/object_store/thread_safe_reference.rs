//! `ThreadSafeReference` (`thread_safe_reference.cpp`): a handle to a `List`, `Set`,
//! `Dictionary`, `Object`, `Results` or `Realm` that another thread can resolve in its own realm.
//!
//! The C++ class is one `std::unique_ptr<Payload>`. Only this module creates, reads and destroys
//! payloads, so a payload is a Rust struct: its first word points to the [`Kind`] it is, where the
//! C++ class has its vptr. Each payload has the size of its C++ class, so the heap sees the same
//! blocks in the same order as the oracle's, and every member is built and destroyed in the
//! order of the C++.
//!
//! `REALM_ASSERT` is compiled out in this build, so the asserts of `resolve` are not here.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::{offset_of, size_of, MaybeUninit};
use core::ptr::{addr_of_mut, null_mut};

use crate::abi::layout as L;
use crate::catch::{catch, catchable};
use crate::collection::base::CollectionBase;
use crate::cxx::operator_delete;
use crate::libstdcxx::{CxxBox, StdString};
use crate::obj::Obj;
use crate::object_store::collection::{collection_c2_obj, collection_c2_type};
use crate::object_store::object::{object_c2_default, object_c2_type_key};
use crate::object_store::results::access::results_get_type;
use crate::object_store::results::core_impl::{results_collection_c1, results_default_c1, results_query_c1};
use crate::object_store::results::ops::results_get_query;
use crate::object_store::results::{R_COLLECTION, R_ORDERING, R_REALM};
use crate::object_store::shared_realm::coordinator::shared_from_this as coordinator_shared_from_this;
use crate::object_store::shared_realm::{
    current_transaction_version, duplicate, internal_begin_read, is_in_transaction, read_group,
    read_transaction_version, transaction, verify_thread, OptVersionId, R_COORD, R_TR,
};
use crate::object_store::shared_realm::writes::refresh;
use crate::query::inline::{ordering_d1, rd};
use crate::query::q::{query_destroy, query_move, Q_SIZE, Q_VIEW};
use crate::shared_ptr::SharedPtr;
use crate::sort_descriptor::ordering_copy_c1;
use crate::table::Table;
use crate::table_ref::{table_ref_arrow, TableRef};
use crate::transaction::group_get_table;
use crate::transaction::import::import_copy_of_query;

catchable! {
    /// `realm::KeyNotFound`.
    struct KeyNotFound: Exception => realm_rs_tsr_catch_key_not_found, "_ZTIN5realm11KeyNotFoundE"
}
catchable! {
    /// `realm::DB::BadVersion`.
    struct BadVersion => realm_rs_tsr_catch_bad_version, "_ZTIN5realm2DB10BadVersionE"
}

extern "C" {
    #[link_name = "_ZTVN5realm4ListE"]
    static VT_LIST: [*const u8; 0];
    #[link_name = "_ZTVN5realm12object_store3SetE"]
    static VT_SET: [*const u8; 0];
    #[link_name = "_ZTVN5realm12object_store10DictionaryE"]
    static VT_DICTIONARY: [*const u8; 0];
}

/// `PropertyType::Object`, and the flags that `Results::get_type() != PropertyType::Object` ignores.
const PROPERTY_TYPE_OBJECT: u32 = 7;
const PROPERTY_TYPE_FLAGS: u32 = 0x3c0;
/// The `PropertyType` that the default constructors of `List`, `Set` and `Dictionary` pass.
const PROPERTY_TYPE_ARRAY: u32 = 0x80;
const PROPERTY_TYPE_SET: u32 = 0x100;
const PROPERTY_TYPE_DICTIONARY: u32 = 0x200;
/// `PayloadPolicy::Stay`
const PAYLOAD_POLICY_STAY: i32 = 1;
/// The null `ObjKey`, `TableKey` and `ColKey`.
const NULL_OBJ_KEY: i64 = -1;
const NULL_TABLE_KEY: u32 = 0x7fff_ffff;
const NULL_COL_KEY: i64 = i64::MAX;
/// `Realm` and `RealmCoordinator` members: `m_coordinator` (a `shared_ptr`), `m_transaction`
/// and the `weak_ptr` of `enable_shared_from_this`.
const _: () = assert!(R_COORD == 0x10 && R_TR == 0x198);
/// `object_store::Collection::m_realm`; `Object::m_realm`, `m_obj` and `m_object_schema`.
const COLLECTION_REALM: usize = 8;
const OBJECT_REALM: usize = 0;
const OBJECT_OBJ: usize = 0x10;
const OBJECT_SCHEMA: usize = 0x50;
/// `ObjectSchema::name` is its first member.
const OBJECT_SCHEMA_NAME: usize = 0;

// ---------------------------------------------------------------------------
// Payloads
// ---------------------------------------------------------------------------

/// Which `PayloadImpl<T>` a payload is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    List,
    Set,
    Dictionary,
    Object,
    Results,
    Realm,
}

/// `ThreadSafeReference::Payload`: the version of the source realm when the reference was made.
#[repr(C)]
struct Payload {
    /// Where the C++ class has its vptr.
    kind: &'static Kind,
    source_version: OptVersionId,
    created_in_write_transaction: bool,
}

/// `CollectionPayload<T>`, which `PayloadImpl<List>`, `<Set>` and `<Dictionary>` are.
#[repr(C)]
struct CollectionPayload {
    head: Payload,
    key: i64,
    table_key: u32,
    col_key: i64,
}

/// `PayloadImpl<Object>`
#[repr(C)]
struct ObjectPayload {
    head: Payload,
    key: i64,
    object_schema_name: StdString,
}

/// `PayloadImpl<Results>`. `ordering` is a `DescriptorOrdering` and `query` a
/// `std::unique_ptr<Query>`.
#[repr(C)]
struct ResultsPayload {
    head: Payload,
    coordinator: SharedPtr,
    transaction: SharedPtr,
    ordering: [u64; L::DescriptorOrdering_SIZE / 8],
    query: QueryBox,
    key: i64,
    table_key: u32,
    col_key: i64,
}

/// `PayloadImpl<std::shared_ptr<Realm>>`
#[repr(C)]
struct RealmPayload {
    head: Payload,
    realm: SharedPtr,
}

const _: () = {
    assert!(size_of::<Payload>() == 40 && offset_of!(Payload, source_version) == 8);
    assert!(offset_of!(Payload, created_in_write_transaction) == 32);
    assert!(size_of::<CollectionPayload>() == 64 && offset_of!(CollectionPayload, key) == 40);
    assert!(offset_of!(CollectionPayload, table_key) == 48 && offset_of!(CollectionPayload, col_key) == 56);
    assert!(size_of::<ObjectPayload>() == 80 && offset_of!(ObjectPayload, key) == 40);
    assert!(offset_of!(ObjectPayload, object_schema_name) == 48);
    assert!(size_of::<ResultsPayload>() == 168 && offset_of!(ResultsPayload, coordinator) == 40);
    assert!(offset_of!(ResultsPayload, transaction) == 56 && offset_of!(ResultsPayload, ordering) == 72);
    assert!(offset_of!(ResultsPayload, query) == 136 && offset_of!(ResultsPayload, key) == 144);
    assert!(offset_of!(ResultsPayload, table_key) == 152 && offset_of!(ResultsPayload, col_key) == 160);
    assert!(size_of::<RealmPayload>() == 56 && offset_of!(RealmPayload, realm) == 40);
    assert!(L::DescriptorOrdering_SIZE == 64);
};

static LIST: Kind = Kind::List;
static SET: Kind = Kind::Set;
static DICTIONARY: Kind = Kind::Dictionary;
static OBJECT: Kind = Kind::Object;
static RESULTS: Kind = Kind::Results;
static REALM: Kind = Kind::Realm;

impl Payload {
    /// `Payload(Realm& realm)`
    ///
    /// # Safety
    /// `realm` must point to a live `Realm`.
    unsafe fn new(kind: &'static Kind, realm: *const u8) -> Self {
        let mut source_version = MaybeUninit::<OptVersionId>::uninit();
        // SAFETY: same contract. The function writes the result.
        unsafe {
            current_transaction_version(source_version.as_mut_ptr(), realm);
            let created_in_write_transaction = is_in_transaction(realm);
            Payload { kind, source_version: source_version.assume_init(), created_in_write_transaction }
        }
    }

    /// `void refresh_target_realm(Realm&)`
    ///
    /// # Safety
    /// `realm` must point to a live `Realm`.
    unsafe fn refresh_target_realm(&self, realm: *mut u8) {
        let source = &self.source_version;
        if source.engaged & 0xff == 0 {
            return;
        }
        // SAFETY: same contract. `is_in_read_transaction()` reads `m_transaction`.
        unsafe {
            if rd::<*mut u8>(realm, R_TR).is_null() {
                let mut begun = false;
                // If the reference was made in a write transaction, the version it would resolve
                // at is that of the commit, which there is no way to read: use the latest.
                catch::<BadVersion>(
                    || {
                        if !self.created_in_write_transaction {
                            internal_begin_read(realm, source.version, source.index); // Throws
                            begun = true;
                        }
                    },
                    // The source version was cleaned up: use the latest.
                    |_| {},
                );
                if !begun {
                    read_group(realm); // Throws
                }
            } else {
                let version = read_transaction_version(realm).version;
                if version < source.version || (version == source.version && self.created_in_write_transaction) {
                    refresh(realm); // Throws
                }
            }
        }
    }
}

/// A new payload, built by `init`: `new PayloadImpl<T>(value)`. The block is freed if `init`
/// throws.
///
/// # Safety
/// `init` must construct a `T` at its argument, or throw having destroyed what it built.
unsafe fn new_payload<T>(init: impl FnOnce(*mut T)) -> *mut Payload {
    // SAFETY: same contract.
    unsafe { CxxBox::construct(init).into_raw().cast() } // Throws
}

/// `delete payload` (the virtual deleting destructor of its `PayloadImpl<T>`).
///
/// # Safety
/// `p` must be a payload made by [`new_payload`], not used again.
unsafe fn delete_payload(p: *mut Payload) {
    // SAFETY: same contract. The kind says which struct the block has, and the members are
    // destroyed in the reverse order of their declaration.
    unsafe {
        let size = match *(*p).kind {
            Kind::List | Kind::Set | Kind::Dictionary => size_of::<CollectionPayload>(),
            Kind::Object => {
                StdString::destroy(addr_of_mut!((*p.cast::<ObjectPayload>()).object_schema_name));
                size_of::<ObjectPayload>()
            }
            Kind::Results => {
                let r = p.cast::<ResultsPayload>();
                core::ptr::drop_in_place(addr_of_mut!((*r).query));
                ordering_d1(addr_of_mut!((*r).ordering).cast());
                core::ptr::drop_in_place(addr_of_mut!((*r).transaction));
                core::ptr::drop_in_place(addr_of_mut!((*r).coordinator));
                size_of::<ResultsPayload>()
            }
            Kind::Realm => {
                core::ptr::drop_in_place(addr_of_mut!((*p.cast::<RealmPayload>()).realm));
                size_of::<RealmPayload>()
            }
        };
        operator_delete(p.cast(), size);
    }
}

/// A `std::unique_ptr<Query>`: null, or a query made with `operator new` that only this owns.
#[repr(transparent)]
struct QueryBox(*mut u8);

impl QueryBox {
    fn get(&self) -> *mut u8 {
        self.0
    }
}

impl Drop for QueryBox {
    /// `delete query`
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the query is one that only this owns (see the type).
            unsafe {
                query_destroy(self.0);
                operator_delete(self.0, Q_SIZE);
            }
        }
    }
}

/// `Query::view_owner_obj_key()`: the key of the object that owns the view the query is
/// restricted to, or null.
///
/// # Safety
/// `query` must point to a live `Query`.
unsafe fn view_owner_obj_key(query: *const u8) -> i64 {
    type GetOwningObj = unsafe extern "C-unwind" fn(*mut Obj, *const u8) -> *mut Obj;
    // SAFETY: same contract. `m_view` is null or a live `ObjList`, whose slot has this
    // signature and writes an `Obj`.
    unsafe {
        let view: *const u8 = rd(query, Q_VIEW);
        if view.is_null() {
            return NULL_OBJ_KEY;
        }
        let mut obj = MaybeUninit::<Obj>::uninit();
        crate::abi::array::vtable_fn::<GetOwningObj>(view.cast_mut(), L::ObjList_get_owning_obj_VSLOT)(
            obj.as_mut_ptr(),
            view,
        );
        obj.assume_init().key
    }
}

/// `r->read_group().get_table(table_key)->get_object(key)`
///
/// # Safety
/// `realm` must point to a live `Realm`.
unsafe fn get_object(realm: *mut u8, table_key: u32, key: i64) -> Obj {
    // SAFETY: same contract. The group holds the table accessor.
    unsafe {
        let table = group_get_table(read_group(realm), table_key); // Throws
        Table::from_ptr(table_ref_arrow(&table)).clusters.get(key) // Throws
    }
}

// ---------------------------------------------------------------------------
// Making payloads
// ---------------------------------------------------------------------------

/// `PayloadImpl<Object>(Object const&)`
///
/// # Safety
/// `this` must be writable, and `object` a live `Object`.
unsafe fn construct_object_payload(this: *mut ObjectPayload, object: *const u8) {
    // SAFETY: same contract. The name is the last member: if copying it throws, the others are
    // plain values.
    unsafe {
        addr_of_mut!((*this).head).write(Payload::new(&OBJECT, rd(object, OBJECT_REALM)));
        (*this).key = (*object.add(OBJECT_OBJ).cast::<Obj>()).key;
        let schema = rd::<*const u8>(object, OBJECT_SCHEMA);
        let name = &*schema.add(OBJECT_SCHEMA_NAME).cast::<StdString>();
        StdString::construct_from(addr_of_mut!((*this).object_schema_name), name.as_bytes()); // Throws
    }
}

/// Destroys the members of a `PayloadImpl<Results>` that its constructor has built so far, if
/// the constructor throws.
struct ResultsPayloadGuard {
    payload: *mut ResultsPayload,
}

impl Drop for ResultsPayloadGuard {
    fn drop(&mut self) {
        // SAFETY: the guard is armed once every member is constructed, and only until the
        // constructor returns.
        unsafe {
            let r = self.payload;
            core::ptr::drop_in_place(addr_of_mut!((*r).query));
            ordering_d1(addr_of_mut!((*r).ordering).cast());
            core::ptr::drop_in_place(addr_of_mut!((*r).transaction));
            core::ptr::drop_in_place(addr_of_mut!((*r).coordinator));
        }
    }
}

/// The memory of a `Query` on the stack. A query points into itself, so it is never moved.
type QueryMem = MaybeUninit<[u64; Q_SIZE / 8]>;

/// Destroys the query in a [`QueryMem`] at the end of its scope.
struct LocalQuery(*mut u8);

impl LocalQuery {
    fn as_mut_ptr(&self) -> *mut u8 {
        self.0
    }
}

impl Drop for LocalQuery {
    fn drop(&mut self) {
        // SAFETY: a `LocalQuery` is made once its query is constructed, and its memory lives
        // longer than it.
        unsafe { query_destroy(self.0) }
    }
}

/// `PayloadImpl<Results>(Results const&)`
///
/// # Safety
/// `this` must be writable, and `results` a live `Results`.
unsafe fn construct_results_payload(this: *mut ResultsPayload, results: *const u8) {
    // SAFETY: same contract. Each member is built before the guard that destroys it is armed.
    unsafe {
        let realm = rd::<*mut u8>(results, R_REALM);
        addr_of_mut!((*this).head).write(Payload::new(&RESULTS, realm));
        let coordinator = coordinator_shared_from_this(rd(realm, R_COORD)); // Throws
        addr_of_mut!((*this).coordinator).write(coordinator);
        addr_of_mut!((*this).transaction).write(SharedPtr::null());
        {
            // If the copy throws, only the shared pointers need releasing.
            struct Pointers(*mut ResultsPayload);
            impl Drop for Pointers {
                fn drop(&mut self) {
                    // SAFETY: both pointers are constructed while this is armed.
                    unsafe {
                        core::ptr::drop_in_place(addr_of_mut!((*self.0).transaction));
                        core::ptr::drop_in_place(addr_of_mut!((*self.0).coordinator));
                    }
                }
            }
            let pointers = Pointers(this);
            ordering_copy_c1(addr_of_mut!((*this).ordering).cast(), results.add(R_ORDERING)); // Throws
            core::mem::forget(pointers);
        }
        addr_of_mut!((*this).query).write(QueryBox(null_mut()));
        (*this).key = NULL_OBJ_KEY;
        (*this).table_key = NULL_TABLE_KEY;
        (*this).col_key = NULL_COL_KEY;
        let guard = ResultsPayloadGuard { payload: this };

        if results_get_type(results) & !PROPERTY_TYPE_FLAGS != PROPERTY_TYPE_OBJECT {
            let list = (*results.add(R_COLLECTION).cast::<SharedPtr>()).clone();
            let collection = CollectionBase::from_ptr(list.get());
            (*this).key = (*collection.obj_ptr()).key;
            let table: TableRef = (*collection.obj_ptr()).table.get();
            (*this).table_key = rd(table_ref_arrow(&table), L::Table_m_key); // Throws
            // FIXME (upstream): use the path for nested collections.
            (*this).col_key = collection.col_key();
        } else {
            let mut mem = QueryMem::uninit();
            results_get_query(mem.as_mut_ptr().cast(), results); // Throws
            let query = LocalQuery(mem.as_mut_ptr().cast());
            let mut duplicated = MaybeUninit::<SharedPtr>::uninit();
            duplicate(duplicated.as_mut_ptr().cast(), realm); // Throws
            (*this).transaction = duplicated.assume_init();
            let mut imported = null_mut();
            import_copy_of_query(&mut imported, (*this).transaction.get(), query.as_mut_ptr(), PAYLOAD_POLICY_STAY); // Throws
            // The old value is null.
            core::mem::forget(core::mem::replace(&mut (*this).query, QueryBox(imported)));
            // A query on a collection that this write transaction made cannot be handed over:
            // it would be empty when resolved.
            if view_owner_obj_key(query.as_mut_ptr()) != view_owner_obj_key((*this).query.get()) {
                crate::db::throw_wrong_transaction_state(
                    b"Cannot create a ThreadSafeReference to Results backed by a collection of objects \
                      inside the write transaction which created the collection.",
                );
            }
        }
        core::mem::forget(guard);
    }
}

// ---------------------------------------------------------------------------
// ThreadSafeReference
// ---------------------------------------------------------------------------

/// `class ThreadSafeReference`: `std::unique_ptr<Payload> m_payload`.
#[repr(C)]
pub(crate) struct ThreadSafeReference {
    payload: *mut Payload,
}
const _: () = assert!(size_of::<ThreadSafeReference>() == 8);

impl ThreadSafeReference {
    /// `m_payload.reset(p)`: the new payload first, then the old one is deleted.
    ///
    /// # Safety
    /// `p` must be null or a payload made by [`new_payload`] that nothing else owns.
    unsafe fn reset(&mut self, p: *mut Payload) {
        let old = core::mem::replace(&mut self.payload, p);
        if !old.is_null() {
            // SAFETY: this owned the old payload.
            unsafe { delete_payload(old) }
        }
    }

    fn kind(&self) -> Option<Kind> {
        // SAFETY: a non-null payload is one that this owns.
        (!self.payload.is_null()).then(|| unsafe { *(*self.payload).kind })
    }

    /// `ThreadSafeReference(T const& value)`: `value.get_realm()->verify_thread()`, then the payload.
    ///
    /// # Safety
    /// `this` must be writable. `realm` must be the realm of the value, which `make` constructs
    /// a payload of.
    unsafe fn construct_with(this: *mut Self, realm: &SharedPtr, make: impl FnOnce() -> *mut Payload) {
        // SAFETY: same contract.
        unsafe {
            this.write(ThreadSafeReference { payload: null_mut() });
            let realm = realm.clone();
            verify_thread(realm.get()); // Throws
            (*this).reset(make()); // Throws
        }
    }

    /// `resolve<T>`'s common start: `realm->verify_thread()`, then `refresh_target_realm`.
    ///
    /// # Safety
    /// `realm` must be a `shared_ptr` to a live `Realm`, and the payload of this reference that
    /// of the type it is resolved as.
    unsafe fn begin_resolve(&self, realm: &SharedPtr) -> *mut Payload {
        // SAFETY: same contract.
        unsafe {
            verify_thread(realm.get()); // Throws
            (*self.payload).refresh_target_realm(realm.get()); // Throws
        }
        self.payload
    }
}

/// `ThreadSafeReference() noexcept`
#[export_name = "_ZN5realm19ThreadSafeReferenceC2Ev"]
pub(crate) extern "C" fn tsr_c2_default(this: &mut MaybeUninit<ThreadSafeReference>) {
    this.write(ThreadSafeReference { payload: null_mut() });
}
/// The C1 name of [`tsr_c2_default`].
#[export_name = "_ZN5realm19ThreadSafeReferenceC1Ev"]
pub(crate) extern "C" fn tsr_c1_default(this: &mut MaybeUninit<ThreadSafeReference>) {
    tsr_c2_default(this);
}

/// `ThreadSafeReference(ThreadSafeReference&&) noexcept`
#[export_name = "_ZN5realm19ThreadSafeReferenceC2EOS0_"]
pub(crate) extern "C" fn tsr_c2_move(this: &mut MaybeUninit<ThreadSafeReference>, other: &mut ThreadSafeReference) {
    this.write(ThreadSafeReference { payload: core::mem::replace(&mut other.payload, null_mut()) });
}
/// The C1 name of [`tsr_c2_move`].
#[export_name = "_ZN5realm19ThreadSafeReferenceC1EOS0_"]
pub(crate) extern "C" fn tsr_c1_move(this: &mut MaybeUninit<ThreadSafeReference>, other: &mut ThreadSafeReference) {
    tsr_c2_move(this, other);
}

/// `ThreadSafeReference& operator=(ThreadSafeReference&&) noexcept`
#[export_name = "_ZN5realm19ThreadSafeReferenceaSEOS0_"]
pub(crate) extern "C" fn tsr_move_assign<'a>(
    this: &'a mut ThreadSafeReference,
    other: &mut ThreadSafeReference,
) -> &'a mut ThreadSafeReference {
    let p = core::mem::replace(&mut other.payload, null_mut());
    // SAFETY: the payload was that of `other`, and is now only that of `this`.
    unsafe { this.reset(p) };
    this
}

/// `~ThreadSafeReference()`. The reference is left without a payload, so a second call does
/// nothing.
#[export_name = "_ZN5realm19ThreadSafeReferenceD2Ev"]
pub(crate) extern "C" fn tsr_d2(this: &mut ThreadSafeReference) {
    // SAFETY: a payload that is not null is one that only this reference owns.
    unsafe { this.reset(null_mut()) }
}
/// The D1 name of [`tsr_d2`].
#[export_name = "_ZN5realm19ThreadSafeReferenceD1Ev"]
pub(crate) extern "C" fn tsr_d1(this: &mut ThreadSafeReference) {
    tsr_d2(this);
}

/// Exports the C1 and C2 names of a `ThreadSafeReference(T const&)` constructor.
macro_rules! tsr_ctor {
    ($c2:ident, $c2_sym:literal, $c1:ident, $c1_sym:literal, $value:literal, $body:expr) => {
        #[doc = concat!("`ThreadSafeReference(", $value, " const&)`")]
        ///
        /// # Safety
        #[doc = concat!("`this` must be writable, and `value` a live `", $value, "`.")]
        #[export_name = $c2_sym]
        pub(crate) unsafe extern "C-unwind" fn $c2(this: *mut ThreadSafeReference, value: *const u8) {
            // SAFETY: same contract.
            unsafe { $body(this, value) }
        }
        /// # Safety
        #[doc = concat!("As for [`", stringify!($c2), "`].")]
        #[export_name = $c1_sym]
        pub(crate) unsafe extern "C-unwind" fn $c1(this: *mut ThreadSafeReference, value: *const u8) {
            // SAFETY: same contract.
            unsafe { $c2(this, value) }
        }
    };
}

/// `ThreadSafeReference(List|Set|Dictionary const&)`
///
/// # Safety
/// `this` must be writable, and `value` a live `object_store::Collection` of this kind.
unsafe fn construct_from_collection(this: *mut ThreadSafeReference, kind: &'static Kind, value: *const u8) {
    // SAFETY: same contract.
    unsafe {
        let realm = &*value.add(COLLECTION_REALM).cast::<SharedPtr>();
        ThreadSafeReference::construct_with(this, realm, || {
            use crate::object_store::collection::{
                collection_get_parent_column_key as column_key, collection_get_parent_object_key as object_key,
                collection_get_parent_table_key as table_key,
            };
            // The members are plain values, so nothing needs destruction if a getter throws.
            new_payload(|p: *mut CollectionPayload| {
                p.write(CollectionPayload {
                    head: Payload::new(kind, rd(value, COLLECTION_REALM)),
                    key: object_key(value),
                    table_key: table_key(value),
                    col_key: column_key(value),
                })
            })
        });
    }
}

tsr_ctor!(
    tsr_c2_list,
    "_ZN5realm19ThreadSafeReferenceC2INS_4ListEEERKT_",
    tsr_c1_list,
    "_ZN5realm19ThreadSafeReferenceC1INS_4ListEEERKT_",
    "List",
    |this, value| construct_from_collection(this, &LIST, value)
);
tsr_ctor!(
    tsr_c2_set,
    "_ZN5realm19ThreadSafeReferenceC2INS_12object_store3SetEEERKT_",
    tsr_c1_set,
    "_ZN5realm19ThreadSafeReferenceC1INS_12object_store3SetEEERKT_",
    "object_store::Set",
    |this, value| construct_from_collection(this, &SET, value)
);
tsr_ctor!(
    tsr_c2_dictionary,
    "_ZN5realm19ThreadSafeReferenceC2INS_12object_store10DictionaryEEERKT_",
    tsr_c1_dictionary,
    "_ZN5realm19ThreadSafeReferenceC1INS_12object_store10DictionaryEEERKT_",
    "object_store::Dictionary",
    |this, value| construct_from_collection(this, &DICTIONARY, value)
);
tsr_ctor!(
    tsr_c2_object,
    "_ZN5realm19ThreadSafeReferenceC2INS_6ObjectEEERKT_",
    tsr_c1_object,
    "_ZN5realm19ThreadSafeReferenceC1INS_6ObjectEEERKT_",
    "Object",
    |this, value: *const u8| {
        let realm = &*value.add(OBJECT_REALM).cast::<SharedPtr>();
        ThreadSafeReference::construct_with(this, realm, || {
            new_payload(|p: *mut ObjectPayload| construct_object_payload(p, value))
        });
    }
);
tsr_ctor!(
    tsr_c2_results,
    "_ZN5realm19ThreadSafeReferenceC2INS_7ResultsEEERKT_",
    tsr_c1_results,
    "_ZN5realm19ThreadSafeReferenceC1INS_7ResultsEEERKT_",
    "Results",
    |this, value: *const u8| {
        let realm = &*value.add(R_REALM).cast::<SharedPtr>();
        ThreadSafeReference::construct_with(this, realm, || {
            new_payload(|p: *mut ResultsPayload| construct_results_payload(p, value))
        });
    }
);
tsr_ctor!(
    tsr_c2_realm,
    "_ZN5realm19ThreadSafeReferenceC2ISt10shared_ptrINS_5RealmEEEERKT_",
    tsr_c1_realm,
    "_ZN5realm19ThreadSafeReferenceC1ISt10shared_ptrINS_5RealmEEEERKT_",
    "std::shared_ptr<Realm>",
    |this: *mut ThreadSafeReference, value: *const u8| {
        // The realm's thread is not verified for this one.
        let realm = &*value.cast::<SharedPtr>();
        this.write(ThreadSafeReference { payload: null_mut() });
        // `PayloadImpl<std::shared_ptr<Realm>>(realm)`
        let make = |p: *mut RealmPayload| p.write(RealmPayload { head: Payload::new(&REALM, realm.get()), realm: realm.clone() });
        (*this).reset(new_payload(make)); // Throws
    }
);

// ---------------------------------------------------------------------------
// resolve<T>
// ---------------------------------------------------------------------------

/// `resolve<List|Set|Dictionary>`: `Collection(r, obj, col)`, or the default collection if the
/// object is gone.
///
/// # Safety
/// `ret` must be writable. `this` must have a payload of this kind, and `realm` be a
/// `shared_ptr` to a live `Realm`.
unsafe fn resolve_collection(
    ret: *mut u8,
    this: &ThreadSafeReference,
    realm: &SharedPtr,
    vtable: *const [*const u8; 0],
    property_type: u32,
) -> *mut u8 {
    // SAFETY: same contract. The vtable is that of the class whose constructor this inlines.
    unsafe {
        let payload = &*this.begin_resolve(realm).cast::<CollectionPayload>();
        let deleted = catch::<KeyNotFound>(
            || {
                let obj = get_object(realm.get(), payload.table_key, payload.key); // Throws
                let mut realm_arg = realm.clone();
                collection_c2_obj(ret, (&raw mut realm_arg).cast(), (&raw const obj).cast(), payload.col_key); // Throws
                ret.cast::<*const u8>().write(vtable.cast::<u8>().add(16));
            },
            // The object was deleted after the reference was made.
            |_| {
                collection_c2_type(ret, property_type);
                ret.cast::<*const u8>().write(vtable.cast::<u8>().add(16));
            },
        );
        let _ = deleted;
        ret
    }
}

/// Exports one `resolve<T>`.
macro_rules! tsr_resolve {
    ($name:ident, $sym:literal, $value:literal, $body:expr) => {
        #[doc = concat!("`", $value, " resolve<", $value, ">(std::shared_ptr<Realm> const&)`")]
        ///
        /// # Safety
        #[doc = concat!("`ret` must be writable. `this` must have a payload of a `", $value, "`, and")]
        /// `realm` be a `shared_ptr` to a live `Realm`.
        #[export_name = $sym]
        pub(crate) unsafe extern "C-unwind" fn $name(ret: *mut u8, this: &mut ThreadSafeReference, realm: &SharedPtr) -> *mut u8 {
            // SAFETY: same contract.
            unsafe { $body(ret, this, realm) }
        }
    };
}

tsr_resolve!(
    tsr_resolve_list,
    "_ZN5realm19ThreadSafeReference7resolveINS_4ListEEET_RKSt10shared_ptrINS_5RealmEE",
    "List",
    |ret, this: &mut ThreadSafeReference, realm| resolve_collection(ret, this, realm, &raw const VT_LIST, PROPERTY_TYPE_ARRAY)
);
tsr_resolve!(
    tsr_resolve_set,
    "_ZN5realm19ThreadSafeReference7resolveINS_12object_store3SetEEET_RKSt10shared_ptrINS_5RealmEE",
    "object_store::Set",
    |ret, this: &mut ThreadSafeReference, realm| resolve_collection(ret, this, realm, &raw const VT_SET, PROPERTY_TYPE_SET)
);
tsr_resolve!(
    tsr_resolve_dictionary,
    "_ZN5realm19ThreadSafeReference7resolveINS_12object_store10DictionaryEEET_RKSt10shared_ptrINS_5RealmEE",
    "object_store::Dictionary",
    |ret, this: &mut ThreadSafeReference, realm| {
        resolve_collection(ret, this, realm, &raw const VT_DICTIONARY, PROPERTY_TYPE_DICTIONARY)
    }
);
tsr_resolve!(
    tsr_resolve_object,
    "_ZN5realm19ThreadSafeReference7resolveINS_6ObjectEEET_RKSt10shared_ptrINS_5RealmEE",
    "Object",
    |ret: *mut u8, this: &mut ThreadSafeReference, realm: &SharedPtr| {
        let payload = &*this.begin_resolve(realm).cast::<ObjectPayload>();
        catch::<KeyNotFound>(
            || {
                let name = payload.object_schema_name.as_bytes();
                object_c2_type_key(ret, (&raw const *realm).cast(), name.as_ptr(), name.len(), payload.key); // Throws
            },
            // The object was deleted after the reference was made.
            |_| object_c2_default(ret),
        );
        ret
    }
);
tsr_resolve!(
    tsr_resolve_results,
    "_ZN5realm19ThreadSafeReference7resolveINS_7ResultsEEET_RKSt10shared_ptrINS_5RealmEE",
    "Results",
    |ret: *mut u8, this: &mut ThreadSafeReference, realm: &SharedPtr| {
        let payload = this.begin_resolve(realm).cast::<ResultsPayload>();
        catch::<KeyNotFound>(
            || results_import_into(ret, payload, realm), // Throws
            // The object was deleted after the reference was made.
            |_| results_default_c1(ret),
        );
        ret
    }
);

/// `std::shared_ptr<Realm> resolve<std::shared_ptr<Realm>>(std::shared_ptr<Realm> const&)`:
/// the realm is moved out of the payload.
///
/// # Safety
/// `ret` must be writable, and `this` have a payload of a realm.
#[export_name = "_ZN5realm19ThreadSafeReference7resolveISt10shared_ptrINS_5RealmEEEET_RKS4_"]
pub(crate) unsafe extern "C" fn tsr_resolve_realm(
    ret: *mut SharedPtr,
    this: &mut ThreadSafeReference,
    _realm: *const SharedPtr,
) -> *mut SharedPtr {
    // SAFETY: same contract.
    unsafe {
        let payload = this.payload.cast::<RealmPayload>();
        ret.write(core::mem::replace(&mut (*payload).realm, SharedPtr::null()));
    }
    ret
}

/// Releases a `shared_ptr` argument temporary and destroys a `DescriptorOrdering` one, after a
/// call that may have moved from them.
struct ResultsArgs {
    realm: SharedPtr,
    ordering: [u64; L::DescriptorOrdering_SIZE / 8],
}

impl Drop for ResultsArgs {
    fn drop(&mut self) {
        self.realm.reset();
        // SAFETY: the ordering is constructed before the arguments are made into this.
        unsafe { ordering_d1(self.ordering.as_mut_ptr().cast()) }
    }
}

/// `Results import_into(std::shared_ptr<Realm> const& r)`
///
/// # Safety
/// `ret` must be writable, `payload` a live `PayloadImpl<Results>`, and `realm` a `shared_ptr`
/// to a live `Realm`.
unsafe fn results_import_into(ret: *mut u8, payload: *mut ResultsPayload, realm: &SharedPtr) {
    // SAFETY: same contract. Each argument temporary is made in the order of the C++, and
    // released after the call as C++ does.
    unsafe {
        if (*payload).key != NULL_OBJ_KEY {
            // Set by the `try` or by the handler.
            let collection = core::cell::Cell::new(SharedPtr::null());
            let table = group_get_table(read_group(realm.get()), (*payload).table_key); // Throws
            catch::<KeyNotFound>(
                || {
                    let obj = Table::from_ptr(table_ref_arrow(&table)).clusters.get((*payload).key); // Throws
                    collection.set(obj.collection((*payload).col_key)); // Throws
                },
                // Make a detached collection of the type of the column, so that the results are
                // invalid rather than empty, as for the other kinds of handover when the object
                // does not exist.
                |_| collection.set(crate::collection_parent::new_empty_collection((*payload).col_key)), // Throws
            );
            let mut coll_arg = collection.replace(SharedPtr::null());
            let mut args = ResultsArgs { realm: SharedPtr::null(), ordering: [0; L::DescriptorOrdering_SIZE / 8] };
            ordering_copy_c1(args.ordering.as_mut_ptr().cast(), addr_of_mut!((*payload).ordering).cast()); // Throws
            args.realm = realm.clone();
            results_collection_c1(
                ret,
                (&raw mut args.realm).cast(),
                (&raw mut coll_arg).cast(),
                args.ordering.as_mut_ptr().cast(),
            ); // Throws
            args.realm.reset();
            drop(coll_arg);
            drop(args);
            return;
        }
        let mut imported: *mut u8 = null_mut();
        import_copy_of_query(&mut imported, transaction(realm.get()), (*payload).query.get(), PAYLOAD_POLICY_STAY); // Throws
        // The query of `import_copy_of`, which only this owns.
        let imported = QueryBox(imported);
        let mut args = ResultsArgs { realm: SharedPtr::null(), ordering: [0; L::DescriptorOrdering_SIZE / 8] };
        ordering_copy_c1(args.ordering.as_mut_ptr().cast(), addr_of_mut!((*payload).ordering).cast()); // Throws
        let mut mem = QueryMem::uninit();
        query_move(mem.as_mut_ptr().cast(), imported.get());
        let query_arg = LocalQuery(mem.as_mut_ptr().cast());
        args.realm = realm.clone();
        results_query_c1(ret, (&raw mut args.realm).cast(), query_arg.as_mut_ptr(), args.ordering.as_mut_ptr().cast()); // Throws
        args.realm.reset();
        drop(query_arg);
        drop(args);
        drop(imported);
    }
}

// ---------------------------------------------------------------------------
// is<T>
// ---------------------------------------------------------------------------

/// Exports one `is<T>`.
macro_rules! tsr_is {
    ($name:ident, $sym:literal, $value:literal, $kind:expr) => {
        #[doc = concat!("`bool is<", $value, ">() const`: whether the payload is of a `", $value, "`.")]
        #[export_name = $sym]
        pub(crate) extern "C" fn $name(this: &ThreadSafeReference) -> bool {
            this.kind() == Some($kind)
        }
    };
}

tsr_is!(tsr_is_realm, "_ZNK5realm19ThreadSafeReference2isISt10shared_ptrINS_5RealmEEEEbv", "std::shared_ptr<Realm>", Kind::Realm);
tsr_is!(tsr_is_results, "_ZNK5realm19ThreadSafeReference2isINS_7ResultsEEEbv", "Results", Kind::Results);
tsr_is!(tsr_is_list, "_ZNK5realm19ThreadSafeReference2isINS_4ListEEEbv", "List", Kind::List);
tsr_is!(tsr_is_set, "_ZNK5realm19ThreadSafeReference2isINS_12object_store3SetEEEbv", "object_store::Set", Kind::Set);
tsr_is!(
    tsr_is_dictionary,
    "_ZNK5realm19ThreadSafeReference2isINS_12object_store10DictionaryEEEbv",
    "object_store::Dictionary",
    Kind::Dictionary
);
tsr_is!(tsr_is_object, "_ZNK5realm19ThreadSafeReference2isINS_6ObjectEEEbv", "Object", Kind::Object);
