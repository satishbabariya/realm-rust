//! The expressions of a query (`realm/query_expression.hpp`) as Rust types.
//!
//! A `Subexpr` gives values for the objects of a table: [`Subexpr::evaluate`] writes them into a [`Values`]. An
//! [`Expression`] is a condition that the expression node of a query asks for the first object that matches.

pub(crate) mod geo;
pub(crate) mod link_map;
pub(crate) mod nested;
pub(crate) mod path;
pub(crate) mod subquery;
pub(crate) mod property;
pub(crate) mod collection;
pub(crate) mod columns;
pub(crate) mod compare;
pub(crate) mod links;
pub(crate) mod operators;
pub(crate) mod text;
pub(crate) mod value;
pub(crate) mod values;

use crate::cluster::Cluster;
use crate::types::{Mixed, TableRef};

pub(crate) use link_map::LinkMap;
pub(crate) use path::{ColumnKey, Elem};
pub(crate) use text::State;
pub(crate) use values::Values;

pub(crate) const QUERY_EXPRESSION_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/query_expression.cpp");
pub(crate) const QUERY_EXPRESSION_HPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/query_expression.hpp");

pub(crate) const NPOS: usize = usize::MAX;
pub(crate) const NULL_KEY: i64 = -1;
pub(crate) const COLKEY_NULL: i64 = crate::table::COLKEY_NULL;
pub(crate) const VALUE_SEPARATOR: &[u8] = b".";

// --- Column keys ------------------------------------------------------------------------------------------------

pub(crate) const COL_TYPE_LINK: i64 = 12;
pub(crate) const COL_TYPE_BACKLINK: i64 = 14;

pub(crate) fn col_type(col: i64) -> i64 {
    crate::col_key::col_type(col) as i64
}

fn has_attr(col: i64, attr: u32) -> bool {
    crate::col_key::col_attrs(col) & attr != 0
}

pub(crate) fn is_list(col: i64) -> bool {
    has_attr(col, crate::col_key::ATTR_LIST)
}

pub(crate) fn is_dictionary(col: i64) -> bool {
    has_attr(col, crate::col_key::ATTR_DICTIONARY)
}

pub(crate) fn is_set(col: i64) -> bool {
    has_attr(col, crate::col_key::ATTR_SET)
}

pub(crate) fn is_collection(col: i64) -> bool {
    has_attr(col, crate::col_key::ATTR_COLLECTION)
}

pub(crate) fn is_nullable(col: i64) -> bool {
    has_attr(col, crate::col_key::ATTR_NULLABLE)
}

pub(crate) fn unreachable_code() -> ! {
    crate::terminate::terminate(c"Unreachable code", QUERY_EXPRESSION_HPP, 0)
}

// --- Mixed ------------------------------------------------------------------------------------------------------

/// `a < b` (`Mixed::compare`)
pub(crate) fn less(a: &Mixed, b: &Mixed) -> bool {
    // SAFETY: a text in a value is in the file or in the expression, which are alive.
    unsafe { crate::mixed::compare(a, b) < 0 }
}

/// `a == b` (`Mixed::compare`)
pub(crate) fn equal(a: &Mixed, b: &Mixed) -> bool {
    // SAFETY: as above.
    unsafe { crate::mixed::compare(a, b) == 0 }
}

// --- Expressions ------------------------------------------------------------------------------------------------

/// `ExpressionComparisonType`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Comparison {
    Any,
    All,
    None,
}

/// `Subexpr::Index`: an object of the cluster, and the element of it when one object gives several values in turn.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Index {
    pub(crate) row: usize,
    sub: usize,
    sub_size: usize,
}

impl Index {
    pub(crate) fn new(row: usize) -> Self {
        Index { row, sub: 0, sub_size: 0 }
    }

    pub(crate) fn initialize(&self) -> bool {
        self.sub == 0
    }

    pub(crate) fn more(&self) -> bool {
        self.sub < self.sub_size
    }

    pub(crate) fn set_size(&mut self, size: usize) -> bool {
        self.sub_size = size;
        size != 0
    }

    pub(crate) fn next_sub(&mut self) -> usize {
        self.sub += 1;
        self.sub - 1
    }
}

/// `Subexpr`: something that gives values for an object.
pub(crate) trait Subexpr: core::any::Any {
    fn clone_box(&self) -> Box<dyn Subexpr>;

    fn set_base_table(&mut self, _table: TableRef) {}

    fn description(&self, state: &mut State) -> Vec<u8>;

    /// The cluster that the objects are in, which stays alive until the next call.
    fn set_cluster(&mut self, _cluster: &Cluster) {}

    fn get_base_table(&self) -> TableRef {
        TableRef::NULL
    }

    fn collect_dependencies(&self, _tables: &mut Vec<u32>) {}

    fn has_constant_evaluation(&self) -> bool {
        false
    }

    fn has_single_value(&self) -> bool {
        false
    }

    fn has_multiple_values(&self) -> bool {
        false
    }

    fn has_search_index(&self) -> bool {
        false
    }

    fn has_indexes_in_link_map(&self) -> bool {
        false
    }

    fn find_all(&self, _value: Mixed) -> Vec<i64> {
        Vec::new()
    }

    fn get_target_table(&self) -> TableRef {
        TableRef::NULL
    }

    /// `get_type()`: a `DataType`.
    fn get_type(&self) -> i32;

    fn evaluate(&mut self, index: &mut Index, destination: &mut Values);

    fn get_mixed(&self) -> Mixed {
        Mixed::NULL
    }

    fn get_comparison_type(&self) -> Option<Comparison> {
        None
    }

    // --- In place of `dynamic_cast` ---

    /// The values of a constant (`ValueBase`).
    fn as_values(&self) -> Option<&Values> {
        None
    }

    /// The values of a constant, which a comparison sorts in place.
    fn as_values_mut(&mut self) -> Option<&mut Values> {
        None
    }

    /// The property, if this is a property of objects (`ObjPropertyBase`).
    fn as_property(&self) -> Option<&dyn Property> {
        None
    }

    /// The collection, if this is all the elements of a collection (`ColumnListBase`).
    fn as_column_list(&self) -> Option<&dyn ColumnList> {
        None
    }

    /// The aggregates, if this is a property of the objects of a list of links (`SubColumnBase`).
    fn as_sub_columns(&self) -> Option<&dyn SubColumnBase> {
        None
    }

    /// The class, for the casts to one class.
    fn class(&self) -> Class {
        Class::Other
    }
}

impl dyn Subexpr {
    pub(crate) fn downcast_ref<T: Subexpr>(&self) -> Option<&T> {
        (self as &dyn core::any::Any).downcast_ref()
    }

    pub(crate) fn downcast_mut<T: Subexpr>(&mut self) -> Option<&mut T> {
        (self as &mut dyn core::any::Any).downcast_mut()
    }
}

impl Clone for Box<dyn Subexpr> {
    fn clone(&self) -> Self {
        self.clone_box()
    }
}

/// The classes that the parser asks an expression whether it is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Class {
    /// `Value<TypeOfValue>`
    ValueOfType,
    ConstantMixedList,
    /// `Columns<T>`, with the data type of `T`, or `Link` and `Dictionary` and `Lst<Mixed>`.
    Columns(ColumnsOf),
    /// `ColumnsCollection<Mixed>`
    ColumnsCollectionMixed,
    /// `SubColumnBase`
    SubColumn,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ColumnsOf {
    Link,
    String,
    Binary,
    Mixed,
    Dictionary,
    ListMixed,
    Other,
}

/// `ObjPropertyBase`: a property of objects, maybe of linked objects.
pub(crate) trait Property {
    fn link_map(&self) -> &LinkMap;
    fn column_key(&self) -> i64;
    /// `has_path()`: whether it is an element of the property.
    fn has_path(&self) -> bool {
        false
    }

    fn links_exist(&self) -> bool {
        self.link_map().has_links()
    }

}

/// `ColumnListBase`: all the elements of a collection property.
pub(crate) trait ColumnList {
    /// `size()`
    fn size(&self) -> Box<dyn Subexpr>;
    /// `get_element_length()`, for strings and binaries only.
    fn element_length(&self) -> Option<Box<dyn Subexpr>>;
    fn max_of(&self) -> Option<Box<dyn Subexpr>>;
    fn min_of(&self) -> Option<Box<dyn Subexpr>>;
    fn sum_of(&self) -> Option<Box<dyn Subexpr>>;
    fn avg_of(&self) -> Option<Box<dyn Subexpr>>;
    /// `index(path_element)`: selects an element, and says whether the collection has one of that kind.
    fn index(&mut self, element: &Elem) -> bool;
}

/// `SubColumnBase`: the aggregates of a property of linked objects.
pub(crate) trait SubColumnBase {
    fn max_of(&self) -> Option<Box<dyn Subexpr>>;
    fn min_of(&self) -> Option<Box<dyn Subexpr>>;
    fn sum_of(&self) -> Option<Box<dyn Subexpr>>;
    fn avg_of(&self) -> Option<Box<dyn Subexpr>>;
}

/// `Expression`: a condition, as the expression node of a query has it.
pub(crate) trait Expression: core::any::Any {
    /// `init()`: the cost of a search, for the order of the conditions.
    fn init(&mut self) -> f64 {
        50.0
    }

    /// The first match from `start` to `end`, or `NPOS`.
    fn find_first(&mut self, start: usize, end: usize) -> usize;

    fn set_base_table(&mut self, table: TableRef);

    fn set_cluster(&mut self, cluster: &Cluster);

    fn collect_dependencies(&self, _tables: &mut Vec<u32>) {}

    fn get_base_table(&self) -> TableRef;

    fn description(&self, state: &mut State) -> Vec<u8>;

    fn clone_box(&self) -> Box<dyn Expression>;
}

impl Clone for Box<dyn Expression> {
    fn clone(&self) -> Self {
        self.clone_box()
    }
}
