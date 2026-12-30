//! `Transaction::replicate` and `Transaction::copy_to`: they tell a `Replication` about everything in
//! the transaction, as if it had just been made there.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::{commit_and_continue_writing, Transaction};
use crate::cluster_tree::Step;
use crate::collection::base::CollectionType;
use crate::copy_replication::CopyReplication;
use crate::dictionary::{string_bytes, Dictionary};
use crate::error_codes::code::BrokenInvariant;
use crate::group::Group;
use crate::libstdcxx::LocalVec;
use crate::lst::mixed::LstMixed;
use crate::lst::ListBase;
use crate::obj::Obj;
use crate::path_element::PathElement;
use crate::shared_ptr::SharedPtr;
use crate::table::columns::get_opposite_table;
use crate::table::objects::{get_class_name, get_name};
use crate::table::{
    col_attrs, col_type, Table, ATTR_DICTIONARY, ATTR_LIST, ATTR_NULLABLE, ATTR_SET, COLKEY_NULL,
};
use crate::throw::{throw_format, Class};
use crate::types::{data_type, Mixed, Printable, StringData};

/// The release build's `number_of_objects_to_create_before_committing`.
const OBJECTS_PER_COMMIT: usize = 1000;

/// What is written for a value that is a collection: its elements come after it.
const LIST: Mixed = CollectionType::List.mixed(0);
const DICTIONARY: Mixed = CollectionType::Dictionary.mixed(0);

/// `get_opposite_table(col_key)`: the table that the links in a column are to.
fn target_table(table: &Table, col_key: i64) -> Option<&Table> {
    let target = get_opposite_table(table, col_key); // Throws
    // SAFETY: the table is null or in the same group, which keeps it as long as this one.
    unsafe { target.table.cast::<Table>().as_ref() }
}

/// An element of `ColInfo`: a column, and the table of its objects if they are embedded.
#[derive(Clone, Copy)]
struct Column<'a> {
    key: i64,
    embedded_table: Option<&'a Table>,
}
const _: () = assert!(size_of::<Column<'static>>() == 16);

/// `get_col_info(table)`: all columns, or none without a table.
fn column_info(table: Option<&Table>) -> LocalVec<Column<'_>> {
    let mut columns = LocalVec::new();
    let Some(table) = table else { return columns };
    for key in table.public_columns() {
        let embedded_table = target_table(table, key).filter(|target| target.is_embedded()); // Throws
        columns.push(Column { key, embedded_table }); // Throws
    }
    columns
}

/// Where the links in a property are to embedded objects: their table, and its columns.
#[derive(Clone, Copy)]
struct Embedded<'t, 'c> {
    table: &'t Table,
    columns: &'c [Column<'t>],
}

/// The lambda `update_embedded`: tells `repl` about the properties of the embedded object that `link` is to.
fn update<'a>(repl: &mut CopyReplication<'a>, embedded: Option<Embedded<'a, '_>>, link: &Mixed) {
    if let Some(Embedded { table, columns }) = embedded.filter(|_| !link.is_null()) {
        add_properties(repl, &table.clusters.get(link.int_val()), columns); // Throws
    }
}

/// `add_list_to_repl(list, repl, embedded)`: inserts all elements.
fn add_list<'a>(list: &ListBase, repl: &mut CopyReplication<'a>, embedded: Option<Embedded<'a, '_>>) {
    for ndx in 0..list.collection().len() {
        let value = list.collection().get_any(ndx); // Throws
        // SAFETY: the data of a value is in the list. A nested collection has the class that the type
        // of the value says, and is alive until the end of the statement.
        unsafe {
            if value.is_type(data_type::LIST) {
                repl.list_insert(list.collection(), ndx, LIST); // Throws
                let nested = list.collection().list_at(&PathElement::index(ndx)); // Throws
                add_list(ListBase::from_ptr(nested.get()), repl, None); // Throws
            } else if value.is_type(data_type::DICTIONARY) {
                repl.list_insert(list.collection(), ndx, DICTIONARY); // Throws
                let nested = list.collection().dictionary_at(&PathElement::index(ndx)); // Throws
                add_dictionary(Dictionary::from_ptr(nested.get()), repl, None); // Throws
            } else {
                repl.list_insert(list.collection(), ndx, value); // Throws
                update(repl, embedded, &value); // Throws
            }
        }
    }
}

/// `add_dictionary_to_repl(dict, repl, embedded)`: inserts all entries.
fn add_dictionary<'a>(dictionary: &Dictionary, repl: &mut CopyReplication<'a>, embedded: Option<Embedded<'a, '_>>) {
    let base = dictionary.dictionary_base().collection();
    for ndx in 0..dictionary.len() {
        let (key, value) = dictionary.get_pair(ndx); // Throws
        // SAFETY: as in `add_list`. The keys are strings if there are nested collections.
        unsafe {
            if value.is_type(data_type::LIST) {
                repl.dictionary_insert(base, key, LIST); // Throws
                let nested = PathElement::with_key(string_bytes(&key), |key| dictionary.list_at(key)); // Throws
                add_list(ListBase::from_ptr(nested.get()), repl, None); // Throws
            } else if value.is_type(data_type::DICTIONARY) {
                repl.dictionary_insert(base, key, DICTIONARY); // Throws
                let nested = PathElement::with_key(string_bytes(&key), |key| dictionary.dictionary_at(key)); // Throws
                add_dictionary(Dictionary::from_ptr(nested.get()), repl, None); // Throws
            } else {
                repl.dictionary_insert(base, key, value); // Throws
                update(repl, embedded, &value); // Throws
            }
        }
    }
}

/// `generate_properties_for_obj(repl, obj, cols)`: sets all properties of an object, and those of the
/// embedded objects in it.
fn add_properties<'a>(repl: &mut CopyReplication<'a>, object: &Obj, columns: &[Column<'a>]) {
    for &Column { key: col_key, embedded_table } in columns {
        let embedded_columns = column_info(embedded_table); // Throws
        let embedded = embedded_table.map(|table| Embedded { table, columns: &embedded_columns });
        let attrs = col_attrs(col_key);
        if attrs & ATTR_LIST != 0 {
            let list = object.list(col_key); // Throws
            repl.list_clear(list.collection()); // Throws
            add_list(&list, repl, embedded); // Throws
        } else if attrs & ATTR_SET != 0 {
            let set = object.set(col_key); // Throws
            for ndx in 0..set.collection.len() {
                let value = set.collection.get_any(ndx); // Throws
                repl.set_insert(&set.collection, value); // Throws
            }
        } else if attrs & ATTR_DICTIONARY != 0 {
            // SAFETY: the owner is an object.
            unsafe {
                Dictionary::with_updated_owner(object, col_key, |dictionary| {
                    add_dictionary(dictionary, repl, embedded); // Throws
                });
            }
        } else {
            add_value(repl, object, col_key, embedded); // Throws
        }
    }
}

/// Sets a property that is not a list, set or dictionary by its type.
fn add_value<'a>(repl: &mut CopyReplication<'a>, object: &Obj, col_key: i64, embedded: Option<Embedded<'a, '_>>) {
    let value = object.value(col_key); // Throws
    // SAFETY: the table of an object is alive. The data of the value is in the object.
    let mut set = |value| unsafe { repl.set(Table::from_ptr(object.table_ref().table), col_key, object.key, value) }; // Throws
    if value.is_type(data_type::LIST) {
        set(LIST);
        LstMixed::with_owner(object, col_key, |list| {
            // SAFETY: a list starts with this.
            add_list(unsafe { ListBase::from_ptr(list.as_ptr()) }, repl, embedded); // Throws
        });
    } else if value.is_type(data_type::DICTIONARY) {
        set(DICTIONARY);
        Dictionary::with_owner(object, col_key, |dictionary| add_dictionary(dictionary, repl, embedded));
    // Throws
    } else {
        set(value);
        update(repl, embedded, &value); // Throws
    }
}

/// Tells `repl` about a class. All but those of embedded objects must have the primary key `_id`.
fn add_class(repl: &mut CopyReplication<'_>, table: &Table) {
    let name = get_name(table); // Throws
    if table.is_embedded() {
        repl.add_class(name, table.table_type()); // Throws
        return;
    }
    // SAFETY: a name of a class or a column is in the file.
    let printable = |name: StringData| unsafe { Printable::text(name) };
    let pk_col = table.primary_key_col();
    if pk_col == COLKEY_NULL {
        let class_name = printable(get_class_name(table));
        throw_format(Class::RuntimeError, BrokenInvariant, c"Class '%1' must have a primary key", &[class_name]);
    }
    let pk_name = table.column_name(pk_col);
    // SAFETY: the name is in the file.
    if unsafe { pk_name.as_bytes() } != Some(b"_id") {
        throw_format(
            Class::RuntimeError,
            BrokenInvariant,
            c"Primary key of class '%1' must be named '_id'. Current is '%2'",
            &[printable(get_class_name(table)), printable(pk_name)],
        );
    }
    let nullable = col_attrs(pk_col) & ATTR_NULLABLE != 0;
    repl.add_class_with_primary_key(name, col_type(pk_col), pk_name, nullable, table.table_type());
    // Throws
}

/// `void Transaction::replicate(Transaction* dest, Replication& repl) const`
///
/// # Safety
/// `destination` must be a write transaction. It can be the same one as `source`.
unsafe fn replicate<'a>(source: &'a Group, destination: &Transaction, repl: &mut CopyReplication<'a>) {
    let commit = || commit_and_continue_writing(destination); // Throws
    // Only the public tables. SAFETY: the name is in the file.
    let is_public = |name: StringData| unsafe { name.as_bytes() }.is_some_and(|name| name.starts_with(b"class_"));
    let keys = source.table_keys(is_public); // Throws
    let tables = || keys.iter().map(|&key| source.attached_table(key)); // Throws

    for table in tables() {
        add_class(repl, table); // Throws
    }
    for table in tables() {
        for col_key in table.public_columns() {
            if col_key != table.primary_key_col() {
                let target = target_table(table, col_key); // Throws
                repl.insert_column(table, col_key, col_type(col_key), table.column_name(col_key), target); // Throws
            }
        }
    }
    commit();
    // Now the schema is in place, so the objects can be created.
    let mut left = OBJECTS_PER_COMMIT;
    for table in tables().filter(|table| !table.is_embedded()) {
        let columns = column_info(Some(table)); // Throws
        table.clusters.for_each_object(|object| {
            let primary_key = object.value(table.primary_key_col()); // Throws
            repl.create_object_with_primary_key(table, object.key, primary_key); // Throws
            add_properties(repl, &object, &columns); // Throws
            left -= 1;
            if left == 0 {
                commit();
                left = OBJECTS_PER_COMMIT;
            }
            Step::Next
        });
    }
}

/// `void Transaction::copy_to(TransactionRef dest) const`
///
/// # Safety
/// `destination` must have a `Transaction` that can write.
pub unsafe fn copy_to(source: &Group, destination: &SharedPtr) {
    // SAFETY: same contract. The caller keeps the transaction alive.
    unsafe {
        let destination = Transaction::from_ptr(destination.get());
        replicate(source, destination, &mut CopyReplication::new(destination)); // Throws
    }
}
