//! `ThreadSafeReference` (`thread_safe_reference.cpp`): references to an object, a collection or results, which another
//! thread can find in its own database. A database has one too, which moves it to another thread.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::Cell;
use std::sync::Arc;

use super::collection::{Accessor, Collection, Kind};
use super::object::Object;
use super::results::Results;
use super::shared_database::coordinator::Coordinator;
use super::shared_database::{Database, DatabaseRef, VersionId};
use crate::db::throw_wrong_transaction_state;
use crate::db::txn::TransactionRef;
use crate::error::{catch, Class, OrThrow};
use crate::obj::Obj;
use crate::query::q::Query;
use crate::sort_descriptor::DescriptorOrdering;

/// `PayloadPolicy::Stay`
const PAYLOAD_POLICY_STAY: i32 = 1;

/// `ThreadSafeReference::Payload`: the version in which the object of a reference exists.
struct Source {
    version: Option<VersionId>,
    created_in_write_transaction: bool,
}

impl Source {
    fn new(database: &Database) -> Self {
        Source {
            version: database.current_transaction_version(),
            created_in_write_transaction: database.is_in_transaction(),
        }
    }

    /// `refresh_target_database(database)`: has the database read this version, or a later one.
    fn refresh_target_database(&self, database: &Database) {
        database.verify_thread(); // Throws
        let Some(source) = self.version else { return };
        if database.has_transaction() {
            let version = database.read_transaction_version().version; // Throws
            if version < source.version || (version == source.version && self.created_in_write_transaction) {
                database.refresh().or_throw(); // Throws
            }
            return;
        }
        // If the reference was made in a write transaction, the version that has the object is that of the commit, which
        // is not known: use the latest. Do the same if the version does not exist any more.
        if !self.created_in_write_transaction {
            _ = catch(Class::BadVersion, || database.begin_read(source)); // Throws
        }
        database.transaction(); // Throws
    }
}

/// Calls `find`, which throws if the object was deleted after the reference was made.
fn find_object<T>(find: impl FnOnce() -> T) -> Option<T> {
    catch(Class::KeyNotFound, find).ok() // Throws
}

/// `database.read_group().get_table(table_key)->get_object(key)`
fn get_object(database: &Database, table_key: u32, key: i64) -> Obj {
    let transaction = database.transaction(); // Throws
    let table = transaction.group().table_ref(table_key); // Throws
    table.table().clusters.get(key) // Throws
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
        let database = collection.database(); // Throws
        database.verify_thread(); // Throws
        CollectionReference {
            source: Source::new(database),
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

    /// `resolve<T>(database)`: detached if the object is gone. `T` must be for the kind of this.
    pub(crate) fn resolve<T: Accessor>(&self, database: &DatabaseRef) -> T {
        assert!(self.kind == T::KIND);
        self.source.refresh_target_database(database); // Throws
        let PropertyOfObject { table_key, key, col_key } = self.property;
        let resolved = find_object(|| {
            let obj = get_object(database, table_key, key); // Throws
            Collection::of_object(database, &obj, col_key) // Throws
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
        let database = object.database();
        database.verify_thread(); // Throws
        ObjectReference { source: Source::new(database), class_name: object.class_name(), key: object.obj().key }
    }

    /// `resolve<Object>(database)`: detached if the object is gone.
    pub(crate) fn resolve(&self, database: &DatabaseRef) -> Object {
        self.source.refresh_target_database(database); // Throws
        let resolved = find_object(|| Object::of_class(database, &self.class_name, self.key)); // Throws
        resolved.unwrap_or_else(Object::detached)
    }
}

/// A reference to `Results`.
pub(crate) struct ResultsReference {
    source: Source,
    elements: Elements,
    ordering: DescriptorOrdering,
    /// The transaction needs the database, which this keeps open.
    _coordinator: Arc<Coordinator>,
}

enum Elements {
    /// Those of a collection.
    OfCollection(PropertyOfObject),
    /// The objects of a query, which is one of the transaction. The fields are dropped in this order.
    OfQuery { query: Query, _transaction: TransactionRef },
}

impl ResultsReference {
    /// The results must have a database.
    pub(crate) fn new(results: &Results) -> Self {
        let database = results.database().expect("the results have a database");
        database.verify_thread(); // Throws
        let (source, coordinator) = (Source::new(database), database.coordinator());
        let ordering = results.ordering().clone(); // Throws
        // Throws
        let elements = if results.has_values() {
            let collection = results.collection().expect("the values are those of a collection");
            // FIXME (upstream): use the path for nested collections.
            Elements::OfCollection(PropertyOfObject {
                key: collection.owner_key(),
                table_key: collection.table().key(), // Throws
                col_key: collection.col_key(),
            })
        } else {
            let query = results.query(); // Throws
            let transaction = database.duplicate_transaction(); // Throws
            let copy = Query::import(&query, &transaction, PAYLOAD_POLICY_STAY); // Throws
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

    /// `resolve<Results>(database)`: invalid results if the object is gone.
    pub(crate) fn resolve(&self, database: &DatabaseRef) -> Results {
        self.source.refresh_target_database(database); // Throws
        find_object(|| self.import_into(database)).unwrap_or_default()
    }

    /// `import_into(database)`
    fn import_into(&self, database: &DatabaseRef) -> Results {
        match &self.elements {
            Elements::OfCollection(PropertyOfObject { table_key, key, col_key }) => {
                let transaction = database.transaction(); // Throws
                let table = transaction.group().table_ref(*table_key); // Throws
                let objects = &table.table().clusters;
                // Without the object, a detached collection of the type of the column makes the results invalid rather
                // than empty, as for the other kinds of reference.
                let collection =
                    find_object(|| objects.get(*key).collection(*col_key)) // Throws
                        .or_else(|| crate::collection_parent::new_empty_collection(*col_key))
                        .expect("the column has collections");
                Results::of_collection(database, collection, self.ordering.clone())
                // Throws
            }
            Elements::OfQuery { query, .. } => {
                let query = Query::import(query, &database.transaction(), PAYLOAD_POLICY_STAY); // Throws
                Results::of_query(database, query, self.ordering.clone()) // Throws
            }
        }
    }
}

/// A reference that moves a database to another thread.
pub(crate) struct DatabaseReference(Cell<Option<DatabaseRef>>);

impl DatabaseReference {
    pub(crate) fn new(database: &DatabaseRef) -> Self {
        DatabaseReference(Cell::new(Some(database.clone())))
    }

    /// `resolve<std::shared_ptr<Database>>(database)`: the database, the first time.
    pub(crate) fn take(&self) -> Option<DatabaseRef> {
        self.0.take()
    }
}
