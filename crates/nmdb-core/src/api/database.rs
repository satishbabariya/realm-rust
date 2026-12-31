//! Databases and transactions.

use core::marker::PhantomData;
use core::mem::ManuallyDrop;
use core::ops::{Deref, DerefMut};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::Arc;

use super::changed::{Changed, Signal};
use super::error::{attempt, run, Error, Result};
use super::object::{Object, ObjectKey, ObjectMut};
use super::results::Results;
use super::value::Value;
use crate::error_codes::code;
use crate::obj::Obj;
use crate::object_store::results::Results as CoreResults;
use crate::file::{file_sync, Access, Create, File};
use crate::group::HistoryPart;
use crate::object_store::shared_database::DatabaseRef;
use crate::object_store::values::keypath_mapping;
use crate::parser::driver::{table_query, Arguments, QueryArg};
use crate::sort_descriptor::DescriptorOrdering;
use crate::table::objects::{create_object, create_object_with_primary_key, find_primary_key, get_primary_key_column, remove_object};
use crate::table::{Table, COL_TYPE_MIXED};
use crate::types::{Mixed, TableRef};

/// The null `ColKey` and `ObjKey`.
const NULL_COL_KEY: i64 = i64::MAX;
const NULL_OBJ_KEY: i64 = -1;


/// What can be read from a database: one version of it. A [`Database`], a [`Transaction`] and a [`Frozen`] database all are this.
pub struct View {
    database: DatabaseRef,
    /// The database is for the thread that opened it.
    thread: PhantomData<*const ()>,
}

impl View {
    pub(super) fn new(database: DatabaseRef) -> Self {
        View { database, thread: PhantomData }
    }

    /// The version of the classes, as [`Config::schema_version`](super::Config::schema_version) set it.
    pub fn schema_version(&self) -> u64 {
        self.database.schema_version()
    }

    /// The table of a class. Can throw.
    fn table(&self, class: &str) -> Result<TableRef> {
        let schema = self.database.schema();
        let Some(class) = schema.find(class.as_bytes()) else {
            return Err(Error::new(code::NoSuchTable, format!("The database has no class {class:?}")));
        };
        Ok(self.database.transaction().group().table_ref(class.table_key)) // Throws
    }

    /// Runs `body` with the table of a class.
    fn with_table<T>(&self, class: &str, body: impl FnOnce(&Table) -> Result<T>) -> Result<T> {
        attempt(|| body(self.table(class)?.table()))? // Throws
    }

    fn object(&self, obj: Obj) -> Object<'_> {
        Object::new(&self.database, obj)
    }

    /// The names of the classes.
    pub fn classes(&self) -> Vec<String> {
        self.database.schema().iter().map(|class| String::from_utf8_lossy(&class.name).into_owned()).collect()
    }

    /// All objects of a class.
    pub fn all(&self, class: &str) -> Result<Results<'_>> {
        attempt(|| Ok(Results::new(&self.database, CoreResults::of_table(&self.database, self.table(class)?))))?
        // Throws
    }

    /// The objects that a query finds. `$0` in the text stands for the first of the arguments, and so on.
    pub fn query(&self, class: &str, text: &str, arguments: &[Value]) -> Result<Results<'_>> {
        let arguments: Vec<_> =
            arguments.iter().map(|value| value.to_mixed().map(QueryArg::of)).collect::<Result<_>>()?;
        self.with_table(class, |table| {
            let mapping = keypath_mapping(&self.database); // Throws
            let query =
                table_query(table, text.as_bytes(), &Arguments::Given(&arguments), mapping).map_err(Error::of)?;
            let ordering = query.ordering.as_deref().map_or_else(DescriptorOrdering::default, Clone::clone);
            Ok(Results::new(&self.database, CoreResults::of_query(&self.database, query, ordering)))
            // Throws
        })
    }

    /// The object with this value of the primary key.
    pub fn find<'v>(&self, class: &str, primary_key: impl Into<Value<'v>>) -> Result<Option<Object<'_>>> {
        let value = primary_key.into().to_mixed()?;
        self.with_table(class, |table| {
            let column = primary_key_of(table, class)?;
            // The key cannot be there if the property cannot have it.
            let is_possible = match crate::obj::col_type(column) as i32 {
                COL_TYPE_MIXED => true,
                _ if value.is_null() => crate::obj::col_has(column, crate::obj::ATTR_NULLABLE),
                column_type => value.is_type(column_type),
            };
            let key = if is_possible { find_primary_key(table, value) } else { NULL_OBJ_KEY }; // Throws
            Ok((key != NULL_OBJ_KEY).then(|| self.object(table.clusters.get(key)))) // Throws
        })
    }

    /// The object with this key, if it still exists.
    pub fn get(&self, key: ObjectKey) -> Result<Option<Object<'_>>> {
        run(|| {
            let transaction = self.database.transaction(); // Throws
            let objects = &transaction.group().find_attached_table(key.class)?.clusters;
            Ok(objects.contains(key.key).then(|| self.object(objects.get(key.key))))
            // Throws
        })
    }
}

/// The column of the primary key.
fn primary_key_of(table: &Table, class: &str) -> Result<i64> {
    match get_primary_key_column(table) {
        NULL_COL_KEY => Err(Error::new(code::MissingPrimaryKey, format!("The class {class:?} has no primary key"))),
        column => Ok(column),
    }
}

/// An open database. It shows one version of the data, which only [`write`](Self::write) and [`refresh`](Self::refresh) change.
pub struct Database {
    view: View,
    signal: Arc<Signal>,
}

impl Deref for Database {
    type Target = View;

    fn deref(&self) -> &View {
        &self.view
    }
}

impl Database {
    /// The signal must be the one of the scheduler of the database.
    pub(super) fn new(database: DatabaseRef, signal: Arc<Signal>) -> Self {
        Database { view: View::new(database), signal }
    }

    /// Waits until another thread or process has written a newer version than this one.
    pub fn changed(&self) -> Changed<'_> {
        Changed::new(&self.view.database, &self.signal)
    }

    /// Goes to the newest version. True if there was a newer one.
    pub fn refresh(&mut self) -> Result<bool> {
        run(|| self.view.database.refresh())
    }

    /// Writes this version of the database to a new file, which has no free space. It is encrypted with `key`, or not at all: the key of the
    /// database does not count. Fails if there is a file at `path`.
    pub fn write_copy(&self, path: impl AsRef<Path>, key: Option<[u8; 64]>) -> Result<()> {
        let path = path.as_ref();
        let bytes = path.as_os_str().as_bytes();
        if bytes.contains(&0) {
            return Err(Error::new(code::InvalidArgument, format!("The path {path:?} has a zero byte")));
        }
        let mut file = File::new();
        file.open(bytes, Access::ReadWrite, Create::Must).map_err(Error::of)?;
        let written = run(|| {
            let transaction = self.view.database.transaction(); // Throws
            transaction.group().write_file(&file, key.as_ref(), 0, HistoryPart::All)?;
            file_sync(&file)
        });
        if written.is_err() {
            // A part of a database, such as when the disk is full. A second try would fail because of it.
            let _ = std::fs::remove_file(path);
        }
        written
    }

    /// Makes the file as small as possible, by writing the newest version to a new file that takes its place. False if that is not
    /// possible now, because another process or thread has the database open, or because of a [`Frozen`] database or a
    /// [`Watch`](super::Watch). The database is at the newest version after this, as after [`refresh`](Self::refresh).
    pub fn compact(&mut self) -> Result<bool> {
        self.refresh()?;
        run(|| {
            let database = &self.view.database;
            // A `Watch` that was dropped must not count.
            database.coordinator().settle_notifiers();
            let is_done = database.compact()?;
            database.transaction(); // Throws
            Ok(is_done)
        })
    }

    /// This version of the database, for all threads. It never changes.
    pub fn freeze(&self) -> Result<Frozen> {
        run(|| {
            let database = self.view.database.freeze()?;
            database.transaction(); // Throws. Nothing begins one in another thread then.
            Ok(Frozen(View::new(database)))
        })
    }

    /// Runs `body` in a transaction, and saves what it did if it returns `Ok`. After an error or a panic, nothing has changed.
    pub fn write<T, E: From<Error>>(&mut self, body: impl FnOnce(&mut Transaction) -> core::result::Result<T, E>) -> core::result::Result<T, E> {
        let mut transaction = self.begin()?;
        let result = body(&mut transaction)?;
        transaction.commit()?;
        Ok(result)
    }

    /// Starts a transaction. It waits for one of another thread or process.
    pub fn begin(&mut self) -> Result<Transaction<'_>> {
        run(|| self.view.database.begin_transaction())?;
        Ok(Transaction { database: self })
    }
}

/// A version of a database that all threads can read at the same time.
///
/// The file cannot use the space of data that was deleted later as long as this exists.
pub struct Frozen(View);

// SAFETY: a database that is frozen never changes. Its fields that are set later are behind locks, as are those of its transaction and
// tables, because the C API lets several threads read it too. The objects and results that a thread gets stay in that thread.
unsafe impl Send for Frozen {}
// SAFETY: as above.
unsafe impl Sync for Frozen {}

impl Deref for Frozen {
    type Target = View;

    fn deref(&self) -> &View {
        &self.0
    }
}

/// The database during a migration: a transaction that has the new classes. It is saved after the function of
/// [`Config::migration`](super::Config::migration).
pub struct Migration<'a>(ManuallyDrop<Transaction<'a>>);

impl<'a> Deref for Migration<'a> {
    type Target = Transaction<'a>;

    fn deref(&self) -> &Transaction<'a> {
        &self.0
    }
}

impl DerefMut for Migration<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Migration<'_> {
    /// Runs `body` with `database`, which must be in a transaction that ends later.
    pub(super) fn run<T>(database: DatabaseRef, body: impl FnOnce(&mut Migration) -> T) -> T {
        let mut database = Database::new(database, Arc::default());
        // Dropping the transaction would cancel it.
        body(&mut Migration(ManuallyDrop::new(Transaction { database: &mut database })))
    }

    /// Gives the values of the old property to a new one with the same type.
    pub fn rename_property(&mut self, class: &str, old: &str, new: &str) -> Result<()> {
        attempt(|| {
            self.0.database.view.database.rename_property_in_migration(class.as_bytes(), old.as_bytes(), new.as_bytes())
        })?
        .map_err(Error::of)
    }
}

/// A transaction. Dropping it without [`commit`](Self::commit) takes back all changes.
pub struct Transaction<'a> {
    database: &'a mut Database,
}

impl Deref for Transaction<'_> {
    type Target = View;

    fn deref(&self) -> &View {
        &self.database.view
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        let database = &self.database.view.database;
        // There is nobody to tell about an error. The transaction ends with the database then.
        let _ = attempt(|| {
            if database.is_in_transaction() {
                database.cancel_transaction(); // Throws
            }
        });
    }
}

impl Transaction<'_> {
    /// Saves the changes in the file.
    pub fn commit(self) -> Result<()> {
        run(|| self.database.view.database.commit_transaction())
    }

    /// Creates an object of a class without a primary key.
    pub fn create(&mut self, class: &str) -> Result<ObjectMut<'_>> {
        let object = self.with_table(class, |table| {
            if get_primary_key_column(table) != NULL_COL_KEY {
                let message = format!("An object of the class {class:?} needs a primary key");
                return Err(Error::new(code::MissingPrimaryKey, message));
            }
            Ok(self.object(create_object(table, NULL_OBJ_KEY, &[]).map_err(Error::of)?))
        })?;
        Ok(ObjectMut::new(object))
    }

    /// Creates an object with this primary key. Fails if there is one already.
    pub fn create_with_key<'v>(&mut self, class: &str, primary_key: impl Into<Value<'v>>) -> Result<ObjectMut<'_>> {
        let key = primary_key.into();
        match self.find_or_create(class, key)? {
            (object, true) => Ok(object),
            _ => Err(Error::new(code::ObjectAlreadyExists, format!("There is already a {class:?} with the primary key {key:?}"))),
        }
    }

    /// The object with this primary key, which is a new one if there was none. The second value is true then.
    pub fn find_or_create<'v>(&mut self, class: &str, primary_key: impl Into<Value<'v>>) -> Result<(ObjectMut<'_>, bool)> {
        let value: Mixed = primary_key.into().to_mixed()?;
        let (object, is_new) = self.with_table(class, |table| {
            primary_key_of(table, class)?;
            let mut is_new = false;
            let obj = create_object_with_primary_key(table, &value, Some(&mut is_new)).map_err(Error::of)?;
            Ok((self.object(obj), is_new))
        })?;
        Ok((ObjectMut::new(object), is_new))
    }

    /// The object with this key for changes, if it still exists.
    pub fn get_mut(&mut self, key: ObjectKey) -> Result<Option<ObjectMut<'_>>> {
        Ok(self.get(key)?.map(ObjectMut::new))
    }

    /// The object with this value of the primary key, for changes.
    pub fn find_mut<'v>(&mut self, class: &str, primary_key: impl Into<Value<'v>>) -> Result<Option<ObjectMut<'_>>> {
        Ok(self.find(class, primary_key)?.map(ObjectMut::new))
    }

    /// Deletes the objects that a query finds, as [`query`](View::query) does. Returns how many there were.
    pub fn delete_where(&mut self, class: &str, text: &str, arguments: &[Value]) -> Result<usize> {
        let found = self.query(class, text, arguments)?;
        let count = found.len()?;
        found.clear()?;
        Ok(count)
    }

    /// Deletes an object. False if it did not exist any more.
    pub fn delete(&mut self, key: ObjectKey) -> Result<bool> {
        let exists = self.get(key)?.is_some();
        if exists {
            attempt(|| {
                let table = self.database.view.database.transaction().group().table_ref(key.class); // Throws
                remove_object(table.table(), key.key) // Throws
            })?;
        }
        Ok(exists)
    }

    /// Deletes all objects of a class.
    pub fn delete_all(&mut self, class: &str) -> Result<()> {
        let all = self.all(class)?;
        all.clear()
    }
}
