//! `object-store/c_api/query.cpp`: the `realm_query_*` and `realm_results_*` functions.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::LazyCell;
use core::ffi::{c_char, CStr};
use core::mem::MaybeUninit;
use core::ptr::null;

use super::collection::{put, throw_tsr_mismatch, CollectionHandle};
use super::conversion::{from_capi, to_capi, RealmValue};
use super::handle::{AnyHandle, Content, Handle};
use super::handles::{QueryContent, QueryHandle, RealmHandle, ResultsHandle};
use super::object::ObjectHandle;
use super::wrap_err;
use crate::error_codes::code;
use crate::obj::{ObjLink, NULL_KEY};
use crate::object_store::collection::{Accessor, Collection, Dictionary, List, Set};
use crate::object_store::object_schema::PropertyType;
use crate::object_store::results::Results;
use crate::object_store::shared_realm::{Realm, RealmRef, WeakRealmRef};
use crate::object_store::thread_safe_reference::ResultsReference;
use crate::parser::driver::{table_query, Arguments, QueryArg};
use crate::parser::keypath_mapping::KeyPathMapping;
use crate::query::q::Query;
use crate::query::query_box::SharedOrdering;
use crate::sort_descriptor::DescriptorOrdering;
use crate::table::Table;
use crate::table_view::TableView;
use crate::throw::{throw, throw_foreign, Class};
use crate::types::{Mixed, TableRef};

const QUERY_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/c_api/query.cpp");
/// `REALM_ASSERT_RELEASE` in `realm_query_find_all`.
const LINE_FIND_ALL: i64 = 305;

extern "C" {
    fn __dynamic_cast(src: *const u8, src_ti: *const u8, dst_ti: *const u8, hint: isize) -> *mut u8;
}

/// The text of a C string. Throws for null, as `std::string` does.
///
/// # Safety
/// `string` must be null or a C string, which stays as it is for as long as the result is used.
unsafe fn bytes_of<'a>(string: *const c_char) -> &'a [u8] {
    if string.is_null() {
        throw_foreign(Class::StdLogicError, b"basic_string: construction from null is not valid")
    }
    // SAFETY: same contract.
    unsafe { CStr::from_ptr(string) }.to_bytes()
}

/// `REALM_TERMINATE(msg)` / `REALM_ASSERT_RELEASE` at `query.cpp:line`.
#[cold]
fn query_terminate(msg: &core::ffi::CStr, line: i64) -> ! {
    crate::terminate::terminate(msg, QUERY_CPP, line)
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// `populate_keypath_mapping(mapping, realm)` (keypath_helpers.hpp): table
/// aliases, public property names and the `@links` names of linking-object
/// properties. Each class's table is looked up once, on first use.
fn keypath_mapping(realm: &Realm) -> KeyPathMapping {
    let mut mapping = KeyPathMapping::default();
    for class in realm.schema().iter() {
        // SAFETY: the group of the realm keeps the table while the realm is not used for something else.
        let table = LazyCell::new(|| unsafe {
            Table::from_ref(&realm.transaction().group().table_ref(class.table_key)) // Throws
        });
        if !class.alias.is_empty() {
            mapping.add_table(&table, &class.alias);
        }
        for property in &class.persisted_properties {
            if !property.public_name.is_empty() && property.public_name != property.name {
                mapping.add_property(&table, &property.public_name, &property.name);
            }
        }
        for property in &class.computed_properties {
            if property.property_type.is(PropertyType::LINKING_OBJECTS) {
                let native = [&b"@links"[..], &property.object_type[..], &property.link_origin_property_name].join(&b'.');
                mapping.add_property(&table, &property.name, &native);
            }
        }
    }
    mapping
}

/// `parse_and_apply_query(realm, table, query_string, num_args, args)`
///
/// # Safety
/// `query_string` must be null or a C string, and `args` must have `num_args` arguments.
unsafe fn parse_and_apply_query(
    realm: &Realm,
    table: TableRef,
    query_string: *const c_char,
    num_args: usize,
    args: *const QueryArg,
) -> Query {
    let mapping = keypath_mapping(realm); // Throws
    // SAFETY: `table` is a table of the realm. This throws if it is stale.
    let table = unsafe { Table::from_ref(&table) };
    // SAFETY: same contract.
    let (text, args) = unsafe { (bytes_of(query_string), Arguments::from_raw(args, num_args)) }; // Throws
    table_query(table, text, &args, mapping) // Throws
}

/// `realm_query_parse_for_list/set/results`: what the string says, for the elements of a collection that `existing`
/// finds. Only the ordering in the string is kept.
///
/// # Safety
/// As for [`parse_and_apply_query`].
unsafe fn parse_for(
    existing: Query,
    realm: &RealmRef,
    table: TableRef,
    query_string: *const c_char,
    num_args: usize,
    args: *const QueryArg,
) -> Option<Box<QueryHandle>> {
    // SAFETY: same contract.
    let mut query = unsafe { parse_and_apply_query(realm, table, query_string, num_args, args) }; // Throws
    let combined = existing.and(&query); // Throws
    let ordering = SharedOrdering::new(DescriptorOrdering::new());
    append_parsed_ordering(&mut query, &ordering);
    Some(new_query_handle(combined, Some(ordering), realm.downgrade()))
}

fn new_query_handle(query: Query, ordering: Option<SharedOrdering>, realm: WeakRealmRef) -> Box<QueryHandle> {
    Handle::new(QueryContent::new(query, ordering, realm))
}

fn append_parsed_ordering(query: &mut Query, ordering: &DescriptorOrdering) {
    if let Some(parsed) = query.ordering.take() {
        ordering.append_copy(&parsed);
    }
}

// ---------------------------------------------------------------------------
// realm_query_*
// ---------------------------------------------------------------------------

impl QueryContent {
    /// Calls `function` with the ordering, or with an empty one.
    fn with_ordering<R>(&self, function: impl FnOnce(&DescriptorOrdering) -> R) -> R {
        match &self.ordering {
            Some(ordering) => function(ordering),
            None => function(&DescriptorOrdering::new()),
        }
    }
}

/// `realm_query_t* realm_query_parse(const realm_t*, realm_class_key_t, const char*, size_t, const realm_query_arg_t*)`
///
/// # Safety
/// `query_string` must be null or a C string, and `args` must have `num_args` arguments.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_query_parse(
    realm: &RealmHandle,
    target_table_key: u32,
    query_string: *const c_char,
    num_args: usize,
    args: *const QueryArg,
) -> Option<Box<QueryHandle>> {
    wrap_err(|| {
        let realm = realm.realm();
        let table = realm.transaction().group().table_ref(target_table_key); // Throws
        // SAFETY: same contract.
        let mut query = unsafe { parse_and_apply_query(realm, table, query_string, num_args, args) }; // Throws
        let ordering = query.ordering.take();
        Some(new_query_handle(query, ordering, realm.downgrade()))
    })
}

/// `const char* realm_query_get_description(realm_query_t*)`: the result is valid until the next call for this query.
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_query_get_description(query: &QueryHandle) -> *const c_char {
    let description = wrap_err(|| {
        let query_ref = query.query();
        let mut text = query_ref.description(); // Throws
        if let Some(ordering) = &query.ordering {
            let table = query_ref.table(); // Throws
            text.push(b' ');
            text.extend(ordering.description(table)); // Throws
        }
        text.push(0);
        Some(text)
    });
    let Some(description) = description else { return null() };
    query.description.replace(description);
    query.description.borrow().as_ptr().cast()
}

/// `realm_query_t* realm_query_append_query(const realm_query_t*, const char*, size_t, const realm_query_arg_t*)`
///
/// # Safety
/// As for [`realm_query_parse`].
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_query_append_query(
    existing_query: &QueryHandle,
    query_string: *const c_char,
    num_args: usize,
    args: *const QueryArg,
) -> Option<Box<QueryHandle>> {
    wrap_err(|| {
        // C++ does not check this, and stops the process.
        let realm = existing_query.realm.upgrade().expect("the realm of the query is open");
        let table = existing_query.query().table;
        // SAFETY: same contract.
        let mut query = unsafe { parse_and_apply_query(&realm, table, query_string, num_args, args) }; // Throws
        let combined = existing_query.query().clone().and(&query); // Throws
        let ordering = SharedOrdering::new(existing_query.with_ordering(DescriptorOrdering::clone));
        append_parsed_ordering(&mut query, &ordering);
        Some(new_query_handle(combined, Some(ordering), realm.downgrade()))
    })
}

/// `realm_query_t* realm_query_parse_for_list(const realm_list_t*, ...)`
///
/// # Safety
/// As for [`realm_query_parse`].
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_query_parse_for_list(
    list: &CollectionHandle<List>,
    query_string: *const c_char,
    num_args: usize,
    args: *const QueryArg,
) -> Option<Box<QueryHandle>> {
    wrap_err(|| {
        // SAFETY: same contract.
        unsafe {
            let query = list.value.query(); // Throws
            parse_for(query, list.realm(), list.table(), query_string, num_args, args) // Throws
        }
    })
}

/// `realm_query_t* realm_query_parse_for_set(const realm_set_t*, ...)`
///
/// # Safety
/// As for [`realm_query_parse`].
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_query_parse_for_set(
    set: &CollectionHandle<Set>,
    query_string: *const c_char,
    num_args: usize,
    args: *const QueryArg,
) -> Option<Box<QueryHandle>> {
    wrap_err(|| {
        // SAFETY: same contract.
        unsafe {
            let query = set.value.query(); // Throws
            parse_for(query, set.realm(), set.table(), query_string, num_args, args) // Throws
        }
    })
}

/// `realm_query_t* realm_query_parse_for_results(const realm_results_t*, ...)`
///
/// # Safety
/// As for [`realm_query_parse`].
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_query_parse_for_results(
    results: &ResultsHandle,
    query_string: *const c_char,
    num_args: usize,
    args: *const QueryArg,
) -> Option<Box<QueryHandle>> {
    wrap_err(|| {
        let query = results.query(); // Throws
        // SAFETY: same contract.
        unsafe { parse_for(query, realm_of(results), results.table(), query_string, num_args, args) } // Throws
    })
}

/// The realm of results from the user.
fn realm_of(results: &Results) -> &RealmRef {
    results.realm().unwrap_or_else(|| throw(Class::LogicError, code::InvalidatedObject, b"The Results have no Realm"))
}

/// `bool realm_query_count(const realm_query_t*, size_t* out_count)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_query_count(query: &QueryHandle, out_count: &mut MaybeUninit<usize>) -> bool {
    wrap_err(|| {
        // The copy finds the elements of its collection again.
        let copy = query.query().clone(); // Throws
        out_count.write(query.with_ordering(|ordering| copy.count(ordering))); // Throws
        true
    })
}

/// `bool realm_query_find_first(realm_query_t*, realm_value_t* out_value, bool* out_found)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_query_find_first(
    query: &QueryHandle,
    out_value: Option<&mut MaybeUninit<RealmValue>>,
    out_found: Option<&mut MaybeUninit<bool>>,
) -> bool {
    wrap_err(|| {
        if let Some(ordering) = query.ordering.as_ref().filter(|ordering| !ordering.is_empty()) {
            query.query_mut().ordering = Some(SharedOrdering::new(DescriptorOrdering::clone(ordering)));
        }
        let query = query.query();
        let key = query.find(); // Throws
        let found = key != NULL_KEY;
        put(out_found, found);
        if let Some(out_value) = out_value.filter(|_| found) {
            out_value.write(to_capi(&Mixed::from_link(ObjLink::new(key, query.table().key())))); // Throws
        }
        true
    })
}

/// `realm_results_t* realm_query_find_all(realm_query_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_query_find_all(query: &QueryHandle) -> Option<Box<ResultsHandle>> {
    wrap_err(|| {
        let realm = query.realm.upgrade();
        let realm = realm.unwrap_or_else(|| query_terminate(c"Assertion failed: shared_realm", LINE_FIND_ALL));
        let results = Results::of_query(&realm, query.query().clone(), query.with_ordering(DescriptorOrdering::clone)); // Throws
        Some(Handle::new(results))
    })
}

/// `new realm_results_t{collection->as_results()}`
fn collection_to_results(collection: &Collection) -> Option<Box<ResultsHandle>> {
    wrap_err(|| Some(Handle::new(collection.as_results()))) // Throws
}

/// `realm_results_t* realm_list_to_results(realm_list_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_list_to_results(list: &CollectionHandle<List>) -> Option<Box<ResultsHandle>> {
    collection_to_results(&list.value)
}

/// `realm_results_t* realm_set_to_results(realm_set_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_set_to_results(set: &CollectionHandle<Set>) -> Option<Box<ResultsHandle>> {
    collection_to_results(&set.value)
}

/// `realm_results_t* realm_dictionary_to_results(realm_dictionary_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_dictionary_to_results(
    dictionary: &CollectionHandle<Dictionary>,
) -> Option<Box<ResultsHandle>> {
    collection_to_results(&dictionary.value)
}

/// `realm_results_t* realm_get_backlinks(realm_object_t*, realm_class_key_t, realm_property_key_t)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_get_backlinks(
    object: &ObjectHandle,
    source_table_key: u32,
    property_key: i64,
) -> Option<Box<ResultsHandle>> {
    wrap_err(|| {
        object.value.verify_attached(); // Throws
        let realm = object.value.realm();
        let table = realm.transaction().group().table_ref(source_table_key); // Throws
        let view = TableView::of_backlinks(table, property_key, object.value.obj().clone()); // Throws
        Some(Handle::new(Results::of_view(realm, view, DescriptorOrdering::new())))
    })
}

// ---------------------------------------------------------------------------
// realm_results_*
// ---------------------------------------------------------------------------

/// `bool realm_results_is_valid(const realm_results_t*, bool*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_is_valid(
    results: &ResultsHandle,
    is_valid: Option<&mut MaybeUninit<bool>>,
) -> bool {
    wrap_err(|| {
        if let Some(is_valid) = is_valid {
            is_valid.write(results.is_valid()); // Throws
        }
        true
    })
}

/// `bool realm_results_count(realm_results_t*, size_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_count(
    results: &ResultsHandle,
    out_count: Option<&mut MaybeUninit<usize>>,
) -> bool {
    wrap_err(|| {
        put(out_count, results.len()); // Throws
        true
    })
}

/// `realm_results_t* realm_results_filter(realm_results_t*, realm_query_t*)`: the query has no conditions after this.
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_filter(
    results: &ResultsHandle,
    query: &QueryHandle,
) -> Option<Box<ResultsHandle>> {
    wrap_err(|| Some(Handle::new(results.filter(&mut query.query_mut())))) // Throws
}

/// `realm_results_ordering(results, op, ordering)`: with what `TRUEPREDICATE op(ordering)` says.
///
/// # Safety
/// `ordering` must be null or a C string.
unsafe fn results_ordering(results: &ResultsHandle, op: &str, ordering: *const c_char) -> Option<Box<ResultsHandle>> {
    wrap_err(|| {
        // SAFETY: same contract.
        let ordering = unsafe { bytes_of(ordering) }; // Throws
        let text = [b"TRUEPREDICATE ", op.as_bytes(), b"(", ordering, b")"].concat();
        let table = results.table(); // Throws
        // SAFETY: the table is that of the results. This throws if it is stale.
        let table = unsafe { Table::from_ref(&table) };
        let mut query = table_query(table, &text, &Arguments::Given(&[]), KeyPathMapping::default()); // Throws
        let ordering = query.ordering.take().expect("the string has an ordering");
        Some(Handle::new(results.apply_ordering(&ordering))) // Throws
    })
}

/// `realm_results_t* realm_results_sort(realm_results_t*, const char*)`
///
/// # Safety
/// `sort_string` must be null or a C string.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_results_sort(
    results: &ResultsHandle,
    sort_string: *const c_char,
) -> Option<Box<ResultsHandle>> {
    // SAFETY: same contract.
    unsafe { results_ordering(results, "SORT", sort_string) }
}

/// `realm_results_t* realm_results_distinct(realm_results_t*, const char*)`
///
/// # Safety
/// `distinct_string` must be null or a C string.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_results_distinct(
    results: &ResultsHandle,
    distinct_string: *const c_char,
) -> Option<Box<ResultsHandle>> {
    // SAFETY: same contract.
    unsafe { results_ordering(results, "DISTINCT", distinct_string) }
}

/// `realm_results_t* realm_results_limit(realm_results_t*, size_t)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_limit(results: &ResultsHandle, max_count: usize) -> Option<Box<ResultsHandle>> {
    wrap_err(|| Some(Handle::new(results.limit(max_count)))) // Throws
}

/// `bool realm_results_get(realm_results_t*, size_t, realm_value_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_get(
    results: &ResultsHandle,
    index: usize,
    out_value: Option<&mut MaybeUninit<RealmValue>>,
) -> bool {
    wrap_err(|| {
        put(out_value, to_capi(&results.get(index))); // Throws
        true
    })
}

/// `results->get_list(index)` or `get_dictionary(index)`: null if the nested collection is not valid.
fn nested_collection<T: Accessor + Content>(results: &ResultsHandle, index: usize) -> Option<Box<CollectionHandle<T>>> {
    wrap_err(|| {
        let nested: T = results.nested(index); // Throws
        nested.is_valid().then(|| CollectionHandle::new(nested)) // Throws
    })
}

/// `realm_list_t* realm_results_get_list(realm_results_t*, size_t)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_get_list(
    results: &ResultsHandle,
    index: usize,
) -> Option<Box<CollectionHandle<List>>> {
    nested_collection(results, index)
}

/// `realm_dictionary_t* realm_results_get_dictionary(realm_results_t*, size_t)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_get_dictionary(
    results: &ResultsHandle,
    index: usize,
) -> Option<Box<CollectionHandle<Dictionary>>> {
    nested_collection(results, index)
}

/// What `realm_results_find()` and `realm_results_find_object()` have in common. The output arguments are set before
/// `index_of`, which can throw.
fn find_with(out_index: Option<&mut MaybeUninit<usize>>, mut out_found: Option<&mut MaybeUninit<bool>>, index_of: impl FnOnce() -> usize) -> bool {
    if let Some(found) = &mut out_found {
        found.write(false);
    }
    let Some(out_index) = out_index else { return true };
    out_index.write(usize::MAX);
    wrap_err(|| {
        let index = index_of(); // Throws
        out_index.write(index);
        put(out_found, index != usize::MAX);
        true
    })
}

/// `bool realm_results_find(realm_results_t*, realm_value_t*, size_t*, bool*)`
///
/// # Safety
/// The data of a string or binary in `value` must be readable.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_results_find(
    results: &ResultsHandle,
    value: *const RealmValue,
    out_index: Option<&mut MaybeUninit<usize>>,
    out_found: Option<&mut MaybeUninit<bool>>,
) -> bool {
    // SAFETY: same contract.
    find_with(out_index, out_found, || results.index_of(&unsafe { from_capi(value.read()) })) // Throws
}

/// `realm_object_t* realm_results_get_object(realm_results_t*, size_t)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_get_object(results: &ResultsHandle, index: usize) -> Option<Box<ObjectHandle>> {
    wrap_err(|| {
        let realm = realm_of(results).clone();
        let object = results.object(index); // Throws
        // SAFETY: the object is one of the realm of the results.
        Some(unsafe { ObjectHandle::for_object(&realm, object) }) // Throws
    })
}

/// `realm_query_t* realm_results_get_query(realm_results_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_get_query(results: &ResultsHandle) -> Option<Box<QueryHandle>> {
    wrap_err(|| {
        let mut query = results.query(); // Throws
        let ordering = query.ordering.take();
        Some(new_query_handle(query, ordering, realm_of(results).downgrade()))
    })
}

/// `bool realm_results_find_object(realm_results_t*, realm_object_t*, size_t*, bool*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_find_object(
    results: &ResultsHandle,
    value: &ObjectHandle,
    out_index: Option<&mut MaybeUninit<usize>>,
    out_found: Option<&mut MaybeUninit<bool>>,
) -> bool {
    find_with(out_index, out_found, || results.index_of_object(value.value.obj())) // Throws
}

/// `bool realm_results_delete_all(realm_results_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_delete_all(results: &ResultsHandle) -> bool {
    wrap_err(|| {
        results.clear(); // Throws
        true
    })
}

/// `realm_results_t* realm_results_snapshot(const realm_results_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_snapshot(results: &ResultsHandle) -> Option<Box<ResultsHandle>> {
    wrap_err(|| Some(Handle::new(results.snapshot()))) // Throws
}

/// The result of an aggregate function, or the null value.
fn put_aggregate(out_value: Option<&mut MaybeUninit<RealmValue>>, value: Option<Mixed>) {
    put(out_value, to_capi(&value.unwrap_or(Mixed::NULL)));
}

/// `bool realm_results_min(realm_results_t*, realm_property_key_t, realm_value_t*, bool*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_min(
    results: &ResultsHandle,
    column: i64,
    out_value: Option<&mut MaybeUninit<RealmValue>>,
    out_found: Option<&mut MaybeUninit<bool>>,
) -> bool {
    wrap_err(|| {
        let value = results.min(column); // Throws
        put(out_found, value.is_some());
        put_aggregate(out_value, value);
        true
    })
}

/// `bool realm_results_max(realm_results_t*, realm_property_key_t, realm_value_t*, bool*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_max(
    results: &ResultsHandle,
    column: i64,
    out_value: Option<&mut MaybeUninit<RealmValue>>,
    out_found: Option<&mut MaybeUninit<bool>>,
) -> bool {
    wrap_err(|| {
        let value = results.max(column); // Throws
        put(out_found, value.is_some());
        put_aggregate(out_value, value);
        true
    })
}

/// `bool realm_results_sum(realm_results_t*, realm_property_key_t, realm_value_t*, bool*)`: `out_found` says whether
/// there are elements.
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_sum(
    results: &ResultsHandle,
    column: i64,
    out_value: Option<&mut MaybeUninit<RealmValue>>,
    out_found: Option<&mut MaybeUninit<bool>>,
) -> bool {
    wrap_err(|| {
        if let Some(out_found) = out_found {
            out_found.write(results.len() != 0); // Throws
        }
        put_aggregate(out_value, results.sum(column)); // Throws
        true
    })
}

/// `bool realm_results_average(realm_results_t*, realm_property_key_t, realm_value_t*, bool*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_average(
    results: &ResultsHandle,
    column: i64,
    out_value: Option<&mut MaybeUninit<RealmValue>>,
    out_found: Option<&mut MaybeUninit<bool>>,
) -> bool {
    wrap_err(|| {
        let value = results.average(column); // Throws
        put(out_found, value.is_some());
        put_aggregate(out_value, value);
        true
    })
}

/// `realm_results_t* realm_results_from_thread_safe_reference(const realm_t*, realm_thread_safe_reference_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_from_thread_safe_reference(
    realm: &RealmHandle,
    reference: Option<AnyHandle>,
) -> Option<Box<ResultsHandle>> {
    wrap_err(|| {
        let reference: &ResultsReference = reference.and_then(AnyHandle::get).unwrap_or_else(|| throw_tsr_mismatch());
        Some(Handle::new(reference.resolve(realm.realm()))) // Throws
    })
}

/// `realm_results_t* realm_results_resolve_in(realm_results_t*, const realm_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_resolve_in(
    from_results: &ResultsHandle,
    target_realm: &RealmHandle,
) -> Option<Box<ResultsHandle>> {
    wrap_err(|| Some(Handle::new(from_results.freeze(target_realm.realm())))) // Throws
}
