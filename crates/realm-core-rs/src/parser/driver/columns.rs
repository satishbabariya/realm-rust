//! Expressions for properties: `Columns<T>` and what is made of it.
//!
//! C++ makes these objects with inline constructors. Here the memory starts as zeros, and the functions write the fields
//! that the constructor sets to something else.

use core::mem::MaybeUninit;

use super::link_chain::{Link, LinkChain};
use super::subexpr::{comparison_type, vtable, ExprClass, Subexpr};
use super::*;
use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::col_key::{col_type, ATTR_NULLABLE};
use crate::parser::qe::coll::{vptrs, LM_PATH};
use crate::parser::qe::elem::{EDecimal, EDouble, EFloat, EInt, EMixed, ETimestamp};
use crate::parser::qe::obj_prop::{self, Col, CM_PATH, CM_UNARY_KEYS, OP_CMP, OP_COL, OP_LM};
use crate::parser::qe::sca::{sc_lm_off, ScaCol, SC_COL, SC_SECONDARY};
use crate::parser::syntax::Quantifier;
use crate::path_element::{Path, PathElement};
use crate::query_engine::strings::{
    eck_destroy, link_map_default, ECK_INDEX, ECK_SIZE, LM_KEYS, LM_TABLES,
};
use crate::query_engine::{rd, wr, CxxVec};
use crate::query_expression::columns::{
    columns_collection_index, columns_string_fulltext, value_int_construct, CC_CLB, CC_CMP, CC_COL, CC_LIST_REFS, CC_LM, CC_NULLABLE,
};
use crate::query_expression::dictionary::columns_dictionary_init_path;
use crate::query_expression::link_map::{lm_col, link_map_description};
use crate::query_expression::{link_map_copy_c1, link_map_set_base_table, lm_nb_hops, lm_target_table, NewGuard};
use crate::types::data_type;

const LINK_COLUMN_LINK_MAP: usize = L::ColumnsLink_m_link_map;

// --- Paths and link maps -----------------------------------------------------

/// The items as a `Path` of C++ layout.
pub(super) fn to_path(items: &[PathItem]) -> Path {
    let mut path = Path::EMPTY;
    extend_path(&mut path, items);
    path
}

fn extend_path(path: &mut Path, items: &[PathItem]) {
    for item in items {
        match item {
            PathItem::Key(key) => path.push_key(key),
            PathItem::Index(ndx) => path.push_index(*ndx),
            PathItem::All => path.push_all(),
        }
    }
}

/// `LinkMap(table, links)`
///
/// # Safety
/// `this` must be writable for a `LinkMap`.
unsafe fn construct_link_map(this: *mut u8, table: &Table, links: &[Link]) {
    // SAFETY: same contract. There is memory for a key for each link, and all of them are constructed.
    unsafe {
        link_map_default(this);
        if !links.is_empty() {
            let size = links.len() * ECK_SIZE;
            let begin = crate::cxx::operator_new(size);
            for (ndx, link) in links.iter().enumerate() {
                let key = begin.add(ndx * ECK_SIZE);
                wr(key, 0, link.column);
                let index = key.add(ECK_INDEX).cast::<PathElement>();
                match &link.index {
                    PathItem::Key(key) => PathElement::construct_key(index, key),
                    PathItem::Index(ndx) => index.write(PathElement::index(*ndx)),
                    PathItem::All => index.write(PathElement::ALL),
                }
            }
            let keys = &mut *this.add(LM_KEYS).cast::<CxxVec<ECK_SIZE>>();
            (keys.begin, keys.end, keys.cap) = (begin, begin.add(size), begin.add(size));
        }
        link_map_set_base_table(this, table.own_ref()); // Throws
    }
}

// --- Columns<T> --------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Family {
    /// `ObjPropertyExpr<T>`: a property that is one value.
    Property,
    /// `ColumnsCollection<T>`: a list or a set.
    Collection,
    /// `Columns<Dictionary>`
    Dictionary,
    /// `Columns<Link>`
    Link,
}

/// A class `Columns<T>`.
struct ColumnsClass {
    vptr: *const u8,
    size: usize,
    family: Family,
}

impl ColumnsClass {
    fn property(vptr: *const u8, size: usize) -> Self {
        ColumnsClass { vptr, size, family: Family::Property }
    }

    fn link() -> Self {
        ColumnsClass { vptr: vtable!("_ZTVN5realm7ColumnsINS_4LinkEEE"), size: 224, family: Family::Link }
    }

    fn dictionary() -> Self {
        let vptr = vtable!("_ZTVN5realm7ColumnsINS_10DictionaryEEE");
        ColumnsClass { vptr, size: 696, family: Family::Dictionary }
    }

    /// The class for a column that is not a dictionary and has no links.
    fn of_column(column: i64) -> Self {
        // The list, the set and the single value of a type.
        macro_rules! classes {
            ($list:literal, $list_size:literal, $set:literal, $single:literal, $size:literal) => {
                if is_set(column) {
                    ColumnsClass { vptr: vtable!($set), size: 616, family: Family::Collection }
                } else if is_list(column) {
                    ColumnsClass { vptr: vtable!($list), size: $list_size, family: Family::Collection }
                } else {
                    ColumnsClass::property(vtable!($single), $size)
                }
            };
        }
        match col_type(column) {
            data_type::INT => classes!(
                "_ZTVN5realm7ColumnsINS_3LstIlEEEE", 616, "_ZTVN5realm7ColumnsINS_3SetIlEEEE",
                "_ZTVN5realm7ColumnsIlEE", 368
            ),
            data_type::BOOL => classes!(
                "_ZTVN5realm7ColumnsINS_3LstIbEEEE", 616, "_ZTVN5realm7ColumnsINS_3SetIbEEEE",
                "_ZTVN5realm7ColumnsIbEE", 368
            ),
            data_type::STRING => classes!(
                "_ZTVN5realm7ColumnsINS_3LstINS_10StringDataEEEEE", 616,
                "_ZTVN5realm7ColumnsINS_3SetINS_10StringDataEEEEE",
                "_ZTVN5realm7ColumnsINS_10StringDataEEE", 760
            ),
            data_type::BINARY => classes!(
                "_ZTVN5realm7ColumnsINS_3LstINS_10BinaryDataEEEEE", 616,
                "_ZTVN5realm7ColumnsINS_3SetINS_10BinaryDataEEEEE",
                "_ZTVN5realm7ColumnsINS_10BinaryDataEEE", 728
            ),
            data_type::FLOAT => classes!(
                "_ZTVN5realm7ColumnsINS_3LstIfEEEE", 616, "_ZTVN5realm7ColumnsINS_3SetIfEEEE",
                "_ZTVN5realm7ColumnsIfEE", 312
            ),
            data_type::DOUBLE => classes!(
                "_ZTVN5realm7ColumnsINS_3LstIdEEEE", 616, "_ZTVN5realm7ColumnsINS_3SetIdEEEE",
                "_ZTVN5realm7ColumnsIdEE", 312
            ),
            data_type::TIMESTAMP => classes!(
                "_ZTVN5realm7ColumnsINS_3LstINS_9TimestampEEEEE", 616,
                "_ZTVN5realm7ColumnsINS_3SetINS_9TimestampEEEEE",
                "_ZTVN5realm7ColumnsINS_9TimestampEEE", 608
            ),
            data_type::DECIMAL => classes!(
                "_ZTVN5realm7ColumnsINS_3LstINS_10Decimal128EEEEE", 616,
                "_ZTVN5realm7ColumnsINS_3SetINS_10Decimal128EEEEE",
                "_ZTVN5realm7ColumnsINS_10Decimal128EEE", 368
            ),
            data_type::UUID => classes!(
                "_ZTVN5realm7ColumnsINS_3LstINS_4UUIDEEEEE", 616, "_ZTVN5realm7ColumnsINS_3SetINS_4UUIDEEEEE",
                "_ZTVN5realm7ColumnsINS_4UUIDEEE", 368
            ),
            data_type::OBJECT_ID => classes!(
                "_ZTVN5realm7ColumnsINS_3LstINS_8ObjectIdEEEEE", 616,
                "_ZTVN5realm7ColumnsINS_3SetINS_8ObjectIdEEEEE",
                "_ZTVN5realm7ColumnsINS_8ObjectIdEEE", 368
            ),
            TYPE_MIXED => classes!(
                "_ZTVN5realm7ColumnsINS_3LstINS_5MixedEEEEE", 712, "_ZTVN5realm7ColumnsINS_3SetINS_5MixedEEEEE",
                "_ZTVN5realm7ColumnsINS_5MixedEEE", 1400
            ),
            _ => crate::terminate::terminate(c"Unreachable code", DRIVER_CPP, 2172),
        }
    }

    /// `Columns<T>(column, table, links, quantifier)`
    ///
    /// # Safety
    /// `this` must be zeroed memory of the size of the class. The table must have the column at the end of the links.
    unsafe fn construct(&self, this: *mut u8, column: i64, base: &Table, links: &[Link], quantifier: Option<Quantifier>) {
        let quantifier = comparison_type(quantifier);
        // SAFETY: same contract. These are the fields of the classes of the family.
        unsafe {
            wr(this, 0, self.vptr);
            match self.family {
                Family::Property => {
                    // Both classes have the second table for `ObjPropertyBase`.
                    let offset = match col_type(column) {
                        TYPE_MIXED => <EMixed as Col>::SECONDARY_VPTR,
                        _ => <EInt as Col>::SECONDARY_VPTR,
                    };
                    wr(this, 8, self.vptr.add(offset));
                    construct_link_map(this.add(OP_LM), base, links); // Throws
                    wr(this, OP_COL, column);
                    wr(this, OP_CMP, quantifier);
                }
                Family::Collection | Family::Dictionary => {
                    wr(this, CC_CLB, vptrs(self.vptr).1);
                    construct_link_map(this.add(CC_LM), base, links); // Throws
                    wr(this, CC_COL, column);
                    wr(this, CC_CMP, quantifier);
                    wr(this, CC_NULLABLE, col_attrs(column) & ATTR_NULLABLE != 0);
                    value_int_construct(this.add(CC_LIST_REFS));
                    if self.family == Family::Dictionary {
                        let target = lm_target_table(this.add(CC_LM));
                        let key_type = Table::from_ref(&target).dictionary_key_type(column);
                        wr(this, L::ColumnsDictionary_m_key_type, key_type);
                        dictionary_path(this).push_all();
                    }
                }
                Family::Link => {
                    construct_link_map(this.add(LINK_COLUMN_LINK_MAP), base, links); // Throws
                    wr(this, L::ColumnsLink_m_comparison_type, quantifier);
                    wr(this, L::ColumnsLink_m_is_list, is_list(column));
                }
            }
        }
    }
}

/// The path in a `Columns<Dictionary>`.
///
/// # Safety
/// `dictionary` must be one, and nothing else must use its path during `'a`.
unsafe fn dictionary_path<'a>(dictionary: *mut u8) -> &'a mut Path {
    // SAFETY: same contract.
    unsafe { &mut *dictionary.add(L::ColumnsDictionary_m_ctrl + L::QueryCtrlBlock_path).cast() }
}

impl LinkChain<'_> {
    /// `create_subexpr<T>(column)`
    fn columns(&self, class: ColumnsClass, column: i64) -> Subexpr {
        // SAFETY: the memory is zeroed and has the size of the class. The last table of the chain has the column.
        unsafe {
            let this = NewGuard::new(class.size);
            this.p.write_bytes(0, class.size);
            class.construct(this.p, column, self.base_table, &self.links, self.quantifier); // Throws
            Subexpr::from_raw(this.release())
        }
    }

    /// `create_subexpr<Link>(column)` for the last link. There must be one.
    pub(super) fn last_link(&self) -> Subexpr {
        let last = self.links.last().expect("there is a link");
        self.columns(ColumnsClass::link(), last.column) // Throws
    }

    /// `column(name, has_path)`, or `None` if there is no such property. A property with links becomes part of the chain.
    pub(super) fn column(&mut self, name: &[u8], has_path: bool) -> Option<Subexpr> {
        let column = column_key(self.current_table, name)?;
        if is_dictionary(column) {
            return Some(self.columns(ColumnsClass::dictionary(), column)); // Throws
        }
        if col_type(column) == data_type::LINK {
            self.add(column); // Throws
            return Some(self.columns(ColumnsClass::link(), column)); // Throws
        }
        // A path in the property means that it is a collection.
        if let Some(quantifier) = self.quantifier.filter(|_| !has_path && !is_set(column) && !is_list(column)) {
            let is_many = |link: &Link| is_collection(link.column) || col_type(link.column) == TYPE_BACKLINK;
            if !self.links.iter().any(is_many) {
                let quantifier: &[u8] = match quantifier {
                    Quantifier::Any => b"ANY",
                    Quantifier::All => b"ALL",
                    Quantifier::None => b"NONE",
                };
                let fmt = c"The keypath following '%1' must contain a list";
                throw_fmt(QueryError::Query, fmt, &[Printable::bytes(quantifier)]);
            }
        }
        Some(self.columns(ColumnsClass::of_column(column), column)) // Throws
    }

    /// `subquery(query)`: the number of linked objects that the query finds.
    pub(super) fn subquery(&self, query: &Query) -> Subexpr {
        const QUERY: usize = 8;
        const LINK_MAP: usize = 0x90;
        const SIZE: usize = 0x168;
        // C++ copies the query for the argument, and then into the expression.
        let query = query.clone().clone(); // Throws
        // SAFETY: the memory is zeroed and has the size of `SubQueryCount`, whose fields these are.
        unsafe {
            let this = NewGuard::new(SIZE);
            this.p.write_bytes(0, SIZE);
            wr(this.p, 0, vtable!("_ZTVN5realm13SubQueryCountE"));
            construct_link_map(this.p.add(LINK_MAP), self.base_table, &self.links); // Throws
            this.p.add(QUERY).cast::<Query>().write(query);
            Subexpr::from_raw(this.release())
        }
    }

    /// `get_backlink_count<Int>().clone()`
    pub(super) fn backlink_count(&self) -> Subexpr {
        const LINK_MAP: usize = 0x10;
        // SAFETY: this constructs a `BacklinkCount<Int>`.
        unsafe {
            Subexpr::clone_of(|this| {
                wr(this, 0, vtable!("_ZTVN5realm13BacklinkCountIlEE"));
                construct_link_map(this.add(LINK_MAP), self.base_table, &self.links); // Throws
            })
        }
    }
}

// --- What is made of a property ----------------------------------------------

/// Selects the elements of the property that the items say. Gives the property back if it has none of them.
pub(super) fn select(property: Subexpr, items: &[PathItem]) -> Result<Subexpr, Subexpr> {
    let [first, rest @ ..] = items else { return Ok(property) };
    if let Some(mixed) = property.cast(ExprClass::ColumnsMixed) {
        // SAFETY: these are fields of a `Columns<Mixed>`.
        unsafe {
            if items.contains(&PathItem::All) {
                wr(mixed, CM_UNARY_KEYS, false);
            }
            extend_path(&mut *mixed.add(CM_PATH).cast(), items);
        }
        return Ok(property);
    }
    if let Some(dictionary) = property.cast(ExprClass::ColumnsDictionary) {
        match first {
            PathItem::Key(key) if key == b"@values" => {}
            PathItem::Key(key) if key == b"@keys" => return Ok(dictionary_keys(&property, dictionary)), // Throws
            PathItem::Index(_) => return Err(property),
            PathItem::Key(_) | PathItem::All => {
                let path = to_path(items);
                let range = path.as_slice().as_ptr_range();
                // SAFETY: this is a `Columns<Dictionary>`, and the elements are in the path.
                unsafe { columns_dictionary_init_path(dictionary, range.start.cast(), range.end.cast()) } // Throws
            }
        }
        return Ok(property);
    }
    let path = to_path(items);
    let element = (&raw const path.as_slice()[0]).cast::<u8>();
    if let Some(list) = property.cast(ExprClass::ColumnsListMixed) {
        // SAFETY: this is a `Columns<Lst<Mixed>>`, and the element is alive.
        unsafe {
            if !columns_collection_index(list, element) {
                return Err(property);
            }
            extend_path(&mut *list.add(LM_PATH).cast(), items);
        }
        return Ok(property);
    }
    let Some(list) = property.cast(ExprClass::ColumnListBase).filter(|_| rest.is_empty()) else {
        return Err(property);
    };
    type SetIndex = unsafe extern "C-unwind" fn(*mut u8, *const u8) -> bool;
    // SAFETY: the object is a `ColumnListBase` that has this function there.
    let is_selected = unsafe { vtable_fn::<SetIndex>(list, 0x30)(list, element) }; // Throws
    if is_selected { Ok(property) } else { Err(property) }
}

/// `std::make_unique<ColumnDictionaryKeys>(dictionary)`
fn dictionary_keys(property: &Subexpr, dictionary: *mut u8) -> Subexpr {
    const SIZE: usize = L::ColumnDictionaryKeys_SIZE;
    // SAFETY: the memory is zeroed and has the size of the class, whose fields these are. The callers give the
    // `Columns<Dictionary>` of the property.
    unsafe {
        let key_type: i32 = rd(dictionary, L::ColumnsDictionary_m_key_type);
        let this = NewGuard::new(SIZE);
        this.p.write_bytes(0, SIZE);
        wr(this.p, 0, vtable!("_ZTVN5realm20ColumnDictionaryKeysE"));
        wr(this.p, L::ColumnDictionaryKeys_m_key_type, key_type);
        wr::<i64>(this.p, L::ColumnDictionaryKeys_m_column_key, rd(dictionary, CC_COL));
        link_map_copy_c1(this.p.add(L::ColumnDictionaryKeys_m_link_map), dictionary.add(CC_LM)); // Throws
        wr(this.p, L::ColumnDictionaryKeys_m_comparison_type, comparison_type(property.quantifier()));
        Subexpr::from_raw(this.release())
    }
}

/// `size()` of linked objects: `LinkCount(link_map).clone()`
pub(super) fn link_count(links: &LinkColumn) -> Subexpr {
    // SAFETY: this constructs a `LinkCount`.
    unsafe {
        Subexpr::clone_of(|this| {
            let link_map = this.add(L::LinkCount_m_link_map);
            wr(this, 0, vtable!("_ZTVN5realm9LinkCountE"));
            link_map_copy_c1(link_map, links.link_map()); // Throws
            let mut column = crate::table::COLKEY_NULL;
            if lm_nb_hops(link_map) > 1 {
                // m_link_map.pop_last()
                let keys = &mut *link_map.add(LM_KEYS).cast::<CxxVec<ECK_SIZE>>();
                keys.end = keys.end.sub(ECK_SIZE);
                column = rd(keys.end, 0);
                eck_destroy(keys.end);
                let tables = &mut *link_map.add(LM_TABLES).cast::<CxxVec<16>>();
                tables.end = tables.end.sub(16);
            }
            wr(this, L::LinkCount_m_column_key, column);
        })
    }
}

impl Subexpr {
    /// `Columns<String>::fulltext(text)`
    pub(super) fn fulltext(&self, text: &Subexpr) -> Query {
        let Some(column) = self.cast(ExprClass::ColumnsString) else {
            // C++ does not check this.
            crate::obj::throw_illegal_operation(b"Column has no fulltext index")
        };
        let text = text.value().get_string();
        let mut query = MaybeUninit::<Query>::uninit();
        // SAFETY: this is a `Columns<String>`, and the text is in its expression. This constructs the query.
        unsafe {
            columns_string_fulltext(query.as_mut_ptr().cast(), column, text.data, text.size); // Throws
            query.assume_init()
        }
    }
}

/// An operator with one operand, like `SizeOperator<T>`.
///
/// # Safety
/// `vptr` must be that of such a class.
pub(super) unsafe fn unary(vptr: *const u8, operand: Subexpr) -> Subexpr {
    // SAFETY: same contract. The class has only the operand.
    unsafe {
        let this = NewGuard::new(0x10);
        wr(this.p, 0, vptr);
        wr(this.p, 8, operand.into_raw());
        Subexpr::from_raw(this.release())
    }
}

/// The links of a `Columns<Link>`.
pub(super) struct LinkColumn<'a>(pub(super) *mut u8, core::marker::PhantomData<&'a Subexpr>);

impl Subexpr {
    pub(super) fn link_column(&self) -> Option<LinkColumn<'_>> {
        self.cast(ExprClass::ColumnsLink).map(|column| LinkColumn(column, core::marker::PhantomData))
    }
}

impl LinkColumn<'_> {
    fn link_map(&self) -> *mut u8 {
        // SAFETY: a `Columns<Link>` has a link map there.
        unsafe { self.0.add(LINK_COLUMN_LINK_MAP) }
    }

    /// The table that the last link leads to.
    pub(super) fn target_table(&self) -> &Table {
        // SAFETY: the tables of a link map are alive while a query is made.
        unsafe { Table::from_ref(&lm_target_table(self.link_map())) } // Throws
    }

    /// The column, if there is only one link.
    pub(super) fn single_link(&self) -> Option<i64> {
        // SAFETY: the link map is alive.
        unsafe { (lm_nb_hops(self.link_map()) == 1).then(|| lm_col(self.link_map(), 0)) }
    }

    /// `link_map().description(state)`
    pub(super) fn description(&self) -> Vec<u8> {
        let mut state = crate::parser::qe::sca::StateGuard([0; _]);
        let mut text = crate::cxx::StdStringObj::new();
        // SAFETY: the link map is alive. This constructs the string, which stays in place.
        unsafe {
            text.construct(|text| {
                link_map_description(text, self.link_map(), state.0.as_mut_ptr().cast()); // Throws
            })
        };
        text.string().as_bytes().to_vec()
    }

    /// `column<T>(column).clone()`: a property of the linked objects, or `None` if it has no aggregates.
    pub(super) fn sub_column(&self, column: i64) -> Option<Subexpr> {
        macro_rules! sub {
            ($element:ty, $sub:literal, $columns:literal) => {
                // SAFETY: these are the tables of the classes for this element.
                unsafe { self.new_sub_column::<$element>(column, vtable!($sub), vtable!($columns)) } // Throws
            };
        }
        Some(match col_type(column) {
            data_type::INT => sub!(EInt, "_ZTVN5realm10SubColumnsIlEE", "_ZTVN5realm7ColumnsIlEE"),
            data_type::FLOAT => sub!(EFloat, "_ZTVN5realm10SubColumnsIfEE", "_ZTVN5realm7ColumnsIfEE"),
            data_type::DOUBLE => sub!(EDouble, "_ZTVN5realm10SubColumnsIdEE", "_ZTVN5realm7ColumnsIdEE"),
            data_type::DECIMAL => sub!(
                EDecimal,
                "_ZTVN5realm10SubColumnsINS_10Decimal128EEE",
                "_ZTVN5realm7ColumnsINS_10Decimal128EEE"
            ),
            data_type::TIMESTAMP => sub!(
                ETimestamp,
                "_ZTVN5realm10SubColumnsINS_9TimestampEEE",
                "_ZTVN5realm7ColumnsINS_9TimestampEEE"
            ),
            TYPE_MIXED => {
                sub!(EMixed, "_ZTVN5realm10SubColumnsINS_5MixedEEE", "_ZTVN5realm7ColumnsINS_5MixedEEE")
            }
            _ => return None,
        })
    }

    /// `SubColumns<T>(Columns<T>(column, target_table), link_map).clone()`
    ///
    /// # Safety
    /// `sub_vptr` and `vptr` must be those of `SubColumns<T>` and `Columns<T>`, and the column have this type.
    unsafe fn new_sub_column<C: ScaCol>(&self, column: i64, sub_vptr: *const u8, vptr: *const u8) -> Subexpr {
        // SAFETY: same contract. This constructs the expression. Its column is a copy of one that is made on the heap.
        unsafe {
            Subexpr::clone_of(|this| {
                let class = ColumnsClass::property(vptr, <C as Col>::SIZE);
                let chain = LinkChain::new(self.target_table(), None);
                let columns = chain.columns(class, column); // Throws
                obj_prop::copy_construct::<C>(this.add(SC_COL), columns.as_ptr(), vptr); // Throws
                link_map_copy_c1(this.add(sc_lm_off::<C>()), self.link_map()); // Throws
                wr(this, 0, sub_vptr);
                wr(this, 8, sub_vptr.add(SC_SECONDARY));
            })
        }
    }
}
