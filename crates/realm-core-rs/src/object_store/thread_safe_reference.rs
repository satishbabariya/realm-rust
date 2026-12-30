//! `ThreadSafeReference` (`thread_safe_reference.cpp`): references to an object, a collection or results, which another
//! thread can find in its own realm. A realm has one too, which moves it to another thread.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::Cell;
use std::sync::Arc;

use super::collection::{Accessor, Collection, Kind};
use super::object::Object;
use super::results::access::results_get_type;
use super::results::core_impl::{results_collection_c1, results_default_c1, results_query_c1};
use super::results::{R_COLLECTION, R_ORDERING, R_REALM};
use super::results_notifier::{Ordering, QueryBox};
use super::shared_realm::coordinator::RealmCoordinator;
use super::shared_realm::{Realm, RealmRef, VersionId};
use crate::catch::{catch, catchable};
use crate::collection::base::CollectionBase;
use crate::db::throw_wrong_transaction_state;
use crate::db::txn::TransactionRef;
use crate::obj::Obj;
use crate::shared_ptr::SharedPtr;
use crate::table::Table;
use crate::table_view::DescriptorOrdering;

catchable! {
    /// `realm::KeyNotFound`.
    struct KeyNotFound: Exception => realm_rs_tsr_catch_key_not_found, "_ZTIN5realm11KeyNotFoundE"
}
catchable! {
    /// `realm::DB::BadVersion`.
    struct BadVersion => realm_rs_tsr_catch_bad_version, "_ZTIN5realm2DB10BadVersionE"
}

/// `PropertyType::Object`, and the flags that `Results::get_type() != PropertyType::Object` ignores.
const PROPERTY_TYPE_OBJECT: u32 = 7;
const PROPERTY_TYPE_FLAGS: u32 = 0x3c0;
/// `PayloadPolicy::Stay`
const PAYLOAD_POLICY_STAY: i32 = 1;

/// `ThreadSafeReference::Payload`: the version in which the object of a reference exists.
struct Source {
    version: Option<VersionId>,
    created_in_write_transaction: bool,
}

impl Source {
    fn new(realm: &Realm) -> Self {
        Source {
            version: realm.current_transaction_version(),
            created_in_write_transaction: realm.is_in_transaction(),
        }
    }

    /// `refresh_target_realm(realm)`: has the realm read this version, or a later one.
    fn refresh_target_realm(&self, realm: &Realm) {
        realm.verify_thread(); // Throws
        let Some(source) = self.version else { return };
        if realm.has_transaction() {
            let version = realm.read_transaction_version().version; // Throws
            if version < source.version || (version == source.version && self.created_in_write_transaction) {
                realm.refresh(); // Throws
            }
            return;
        }
        // If the reference was made in a write transaction, the version that has the object is that of the commit, which
        // is not known: use the latest. Do the same if the version does not exist any more.
        if !self.created_in_write_transaction {
            catch::<BadVersion>(|| realm.begin_read(source), |_| ()); // Throws
        }
        realm.transaction(); // Throws
    }
}

/// Calls `find`, which throws if the object was deleted after the reference was made.
fn find_object<T>(find: impl FnOnce() -> T) -> Option<T> {
    let mut found = None;
    catch::<KeyNotFound>(|| found = Some(find()), |_| ()); // Throws
    found
}

/// `realm.read_group().get_table(table_key)->get_object(key)`
fn get_object(realm: &Realm, table_key: u32, key: i64) -> Obj {
    let transaction = realm.transaction(); // Throws
    let table = transaction.group().table_ref(table_key); // Throws
    // SAFETY: the table is one of the transaction.
    unsafe { Table::from_ref(&table) }.clusters.get(key) // Throws
}

/// A reference to a list, a set or a dictionary.
pub(crate) struct CollectionReference {
    source: Source,
    kind: Kind,
    property: PropertyOfObject,
}

struct PropertyOfObject {
    table_key: u32,
    key: i64,
    col_key: i64,
}

impl CollectionReference {
    pub(crate) fn new(collection: &Collection) -> Self {
        let realm = collection.realm(); // Throws
        realm.verify_thread(); // Throws
        CollectionReference {
            source: Source::new(realm),
            kind: collection.kind(),
            property: PropertyOfObject {
                key: collection.parent_object_key(),     // Throws
                table_key: collection.parent_table_key(), // Throws
                col_key: collection.parent_column_key(), // Throws
            },
        }
    }

    pub(crate) fn kind(&self) -> Kind {
        self.kind
    }

    /// `resolve<T>(realm)`: detached if the object is gone. `T` must be for the kind of this.
    pub(crate) fn resolve<T: Accessor>(&self, realm: &RealmRef) -> T {
        assert!(self.kind == T::KIND);
        self.source.refresh_target_realm(realm); // Throws
        let PropertyOfObject { table_key, key, col_key } = self.property;
        let resolved = find_object(|| {
            let obj = get_object(realm, table_key, key); // Throws
            // SAFETY: the object is one of this realm.
            unsafe { Collection::of_object(realm, &obj, col_key) } // Throws
        });
        resolved.unwrap_or_else(Collection::detached)
    }
}

/// A reference to an object.
pub(crate) struct ObjectReference {
    source: Source,
    class_name: Vec<u8>,
    key: i64,
}

impl ObjectReference {
    pub(crate) fn new(object: &Object) -> Self {
        let realm = object.realm();
        realm.verify_thread(); // Throws
        ObjectReference { source: Source::new(realm), class_name: object.class_name(), key: object.obj().key }
    }

    /// `resolve<Object>(realm)`: detached if the object is gone.
    pub(crate) fn resolve(&self, realm: &RealmRef) -> Object {
        self.source.refresh_target_realm(realm); // Throws
        let resolved = find_object(|| Object::of_class(realm, &self.class_name, self.key)); // Throws
        resolved.unwrap_or_else(Object::detached)
    }
}

/// A reference to `Results`.
pub(crate) struct ResultsReference {
    source: Source,
    elements: Elements,
    ordering: Ordering,
    /// The transaction needs the database, which this keeps open.
    _coordinator: Arc<RealmCoordinator>,
}

enum Elements {
    /// Those of a collection.
    OfCollection(PropertyOfObject),
    /// The objects of a query, which is one of the transaction. The fields are dropped in this order.
    OfQuery { query: QueryBox, _transaction: TransactionRef },
}

impl ResultsReference {
    /// # Safety
    /// `results` must be `Results` with a realm.
    pub(crate) unsafe fn new(results: *mut u8) -> Self {
        // SAFETY: same contract. The realm is not changed during this.
        let realm = unsafe { RealmRef::of(&*results.add(R_REALM).cast()) };
        realm.verify_thread(); // Throws
        let (source, coordinator) = (Source::new(realm), realm.coordinator());
        // SAFETY: same contract.
        let ordering = Ordering::copy_of(unsafe { &*results.add(R_ORDERING).cast::<DescriptorOrdering>() }); // Throws
        // SAFETY: same contract.
        let has_values = unsafe { results_get_type(results) } & !PROPERTY_TYPE_FLAGS != PROPERTY_TYPE_OBJECT; // Throws
        let elements = if has_values {
            // SAFETY: results with such elements have a collection.
            let collection = unsafe { CollectionBase::from_ptr((*results.add(R_COLLECTION).cast::<SharedPtr>()).get()) };
            // FIXME (upstream): use the path for nested collections.
            Elements::OfCollection(PropertyOfObject {
                key: collection.owner_key(),
                table_key: collection.table().key(), // Throws
                col_key: collection.col_key(),
            })
        } else {
            // SAFETY: same contract.
            let query = unsafe { QueryBox::of_results(results) }; // Throws
            let transaction = realm.duplicate_transaction(); // Throws
            let copy = query.import(&transaction, PAYLOAD_POLICY_STAY); // Throws
            // A query on a collection that this write transaction made cannot be handed over: it would be empty when
            // resolved.
            if query.view_owner_key() != copy.view_owner_key() {
                throw_wrong_transaction_state(
                    b"Cannot create a ThreadSafeReference to Results backed by a collection of objects \
                      inside the write transaction which created the collection.",
                );
            }
            Elements::OfQuery { query: copy, _transaction: transaction }
        };
        ResultsReference { source, elements, ordering, _coordinator: coordinator }
    }

    /// `resolve<Results>(realm)`: invalid results if the object is gone.
    ///
    /// # Safety
    /// `results` must be memory for `Results`.
    pub(crate) unsafe fn resolve(&self, realm: &RealmRef, results: *mut u8) {
        self.source.refresh_target_realm(realm); // Throws
        // SAFETY: same contract.
        if find_object(|| unsafe { self.import_into(realm, results) }).is_none() {
            // SAFETY: same contract.
            unsafe { results_default_c1(results) }
        }
    }

    /// `import_into(realm)`
    ///
    /// # Safety
    /// `results` must be memory for `Results`.
    unsafe fn import_into(&self, realm: &RealmRef, results: *mut u8) {
        let mut ordering = Ordering::copy_of(&self.ordering); // Throws
        let mut realm_arg = realm.shared().clone();
        let realm_arg = (&raw mut realm_arg).cast();
        match &self.elements {
            Elements::OfCollection(PropertyOfObject { table_key, key, col_key }) => {
                let transaction = realm.transaction(); // Throws
                let table = transaction.group().table_ref(*table_key); // Throws
                // SAFETY: the table is one of the transaction.
                let objects = unsafe { &Table::from_ref(&table).clusters };
                // Without the object, a detached collection of the type of the column makes the results invalid rather
                // than empty, as for the other kinds of reference.
                let mut collection = find_object(|| objects.get(*key).collection(*col_key)) // Throws
                    .unwrap_or_else(|| crate::collection_parent::new_empty_collection(*col_key));
                // SAFETY: same contract. The arguments are moved from.
                unsafe { results_collection_c1(results, realm_arg, (&raw mut collection).cast(), ordering.as_mut_ptr()) } // Throws
            }
            Elements::OfQuery { query, .. } => {
                let query = query.import(&realm.transaction(), PAYLOAD_POLICY_STAY); // Throws
                // SAFETY: same contract. The arguments are moved from.
                unsafe { results_query_c1(results, realm_arg, query.as_ptr(), ordering.as_mut_ptr()) } // Throws
            }
        }
    }
}

/// A reference that moves a realm to another thread.
pub(crate) struct RealmReference(Cell<Option<RealmRef>>);

impl RealmReference {
    pub(crate) fn new(realm: &RealmRef) -> Self {
        RealmReference(Cell::new(Some(realm.clone())))
    }

    /// `resolve<std::shared_ptr<Realm>>(realm)`: the realm, the first time.
    pub(crate) fn take(&self) -> Option<RealmRef> {
        self.0.take()
    }
}
