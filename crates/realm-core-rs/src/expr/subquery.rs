//! The expressions over the objects that links lead to: `SubColumns<T>`, `SubColumnAggregate<T, Operation>` and
//! `SubQueryCount`.

use super::collection::{sum_kind, Accumulator, AggOp};
use super::columns::Columns;
use super::property::table_of;
use super::*;
use crate::collection_parent::elem::Agg;
use crate::query::q::Query;
use crate::types::data_type as dt;

/// `SubColumns<T>`: a property of the objects that a link map leads to, for its aggregates.
#[derive(Clone)]
pub(crate) struct SubColumns {
    column: Columns,
    link_map: LinkMap,
}

impl SubColumns {
    /// `Columns<Link>::column<T>(column_key)`: `column` is a column of the target table of the link map.
    pub(crate) fn new(column: i64, link_map: LinkMap) -> Self {
        let column = Columns::new(column, link_map.target_table(), Vec::new(), None);
        SubColumns { column, link_map }
    }

    fn aggregate(&self, op: AggOp) -> Box<dyn Subexpr> {
        Box::new(SubColumnAggregate { column: self.column.clone(), link_map: self.link_map.clone(), op })
    }

    fn has_min_max(&self) -> bool {
        matches!(self.column.get_type(), dt::INT | dt::FLOAT | dt::DOUBLE | dt::DECIMAL | dt::TIMESTAMP | super::value::TYPE_MIXED)
    }
}

impl SubColumnBase for SubColumns {
    fn max_of(&self) -> Option<Box<dyn Subexpr>> {
        self.has_min_max().then(|| self.aggregate(AggOp::Max))
    }

    fn min_of(&self) -> Option<Box<dyn Subexpr>> {
        self.has_min_max().then(|| self.aggregate(AggOp::Min))
    }

    fn sum_of(&self) -> Option<Box<dyn Subexpr>> {
        sum_kind(self.column.get_type()).map(|_| self.aggregate(AggOp::Sum))
    }

    fn avg_of(&self) -> Option<Box<dyn Subexpr>> {
        sum_kind(self.column.get_type()).map(|_| self.aggregate(AggOp::Avg))
    }
}

impl Subexpr for SubColumns {
    fn clone_box(&self) -> Box<dyn Subexpr> {
        Box::new(self.clone())
    }

    fn set_base_table(&mut self, table: TableRef) {
        self.link_map.set_base_table(table);
        self.column.set_base_table(self.link_map.target_table());
    }

    /// By itself there are no conditions, see `SubColumnAggregate`.
    fn description(&self, _state: &mut State) -> Vec<u8> {
        Vec::new()
    }

    fn get_base_table(&self) -> TableRef {
        self.link_map.base_table()
    }

    fn collect_dependencies(&self, tables: &mut Vec<u32>) {
        self.link_map.collect_dependencies(tables);
    }

    fn get_type(&self) -> i32 {
        self.column.get_type()
    }

    fn evaluate(&mut self, _index: &mut Index, _destination: &mut Values) {
        // SubColumns can only be used in an expression in conjunction with its aggregate methods.
        unreachable_code()
    }

    fn as_sub_columns(&self) -> Option<&dyn SubColumnBase> {
        Some(self)
    }

    fn class(&self) -> Class {
        Class::SubColumn
    }
}

/// `value.get<T>()` after `valid_for_agg`, for a value of a column of `data_type` that is not null.
fn agg_of<'a>(value: &Mixed<'a>, data_type: i32) -> Option<Agg<'a>> {
    let [a, b] = value.payload();
    match data_type {
        dt::INT => Some(Agg::I(a as i64)),
        dt::FLOAT => Some(f32::from_bits(a as u32)).filter(|v| !v.is_nan()).map(Agg::F),
        dt::DOUBLE => Some(f64::from_bits(a)).filter(|v| !v.is_nan()).map(Agg::D),
        dt::DECIMAL => Some(value.decimal_val()).filter(|v| !v.is_nan()).map(Agg::Dec),
        dt::TIMESTAMP => {
            Some(Agg::T(crate::types::Timestamp { seconds: a as i64, nanoseconds: b as i32, is_null: false }))
        }
        super::value::TYPE_MIXED => {
            let is_nan = value.is_type(dt::DECIMAL) && value.decimal_val().is_nan();
            (!is_nan).then_some(Agg::M(*value))
        }
        _ => None,
    }
}

/// `SubColumnAggregate<T, Operation>`: `link.@min.property` and the like.
#[derive(Clone)]
pub(crate) struct SubColumnAggregate {
    column: Columns,
    link_map: LinkMap,
    op: AggOp,
}

impl Subexpr for SubColumnAggregate {
    fn clone_box(&self) -> Box<dyn Subexpr> {
        Box::new(self.clone())
    }

    fn set_base_table(&mut self, table: TableRef) {
        self.link_map.set_base_table(table);
        self.column.set_base_table(self.link_map.target_table());
    }

    fn description(&self, state: &mut State) -> Vec<u8> {
        // GCC evaluates the description of the column, the last operand, first.
        let column = text::with_empty_state(state.group(), |empty| self.column.description(empty)); // Throws
        let mut desc = state.describe_columns(&self.link_map, COLKEY_NULL); // Throws
        desc.extend_from_slice(VALUE_SEPARATOR);
        desc.extend_from_slice(self.op.text());
        desc.extend_from_slice(VALUE_SEPARATOR);
        desc.extend(column);
        desc
    }

    fn set_cluster(&mut self, cluster: &Cluster) {
        self.link_map.set_cluster(cluster);
    }

    fn get_base_table(&self) -> TableRef {
        self.link_map.base_table()
    }

    fn collect_dependencies(&self, tables: &mut Vec<u32>) {
        self.link_map.collect_dependencies(tables);
    }

    /// The type of `Operation().result()`.
    fn get_type(&self) -> i32 {
        let data_type = self.column.get_type();
        match (self.op, data_type) {
            (AggOp::Min | AggOp::Max, _) => data_type,
            (AggOp::Sum, dt::INT) => dt::INT,
            (_, dt::DECIMAL | super::value::TYPE_MIXED) => dt::DECIMAL,
            _ => dt::DOUBLE,
        }
    }

    fn evaluate(&mut self, index: &mut Index, destination: &mut Values) {
        let mut keys = self.link_map.links(index.row); // Throws
        crate::std_sort::sort(&mut keys, |a: &i64, b: &i64| a < b);
        let data_type = self.column.get_type();
        let mut op = Accumulator::new(self.op, sum_kind(data_type));
        for key in keys {
            let mut value = Values::default();
            self.column.evaluate_key(key, &mut value); // Throws
            let value = value.get(0);
            if !value.is_null() {
                op.add(agg_of(&value, data_type), || value);
            }
        }
        if op.is_null() {
            destination.set_null(0);
        } else {
            destination.set(0, op.result());
        }
    }
}

/// `m_query.init()`
fn query_init(query: &Query) {
    drop(query.init()); // Throws
}

/// `m_query.eval_object(obj)`
fn query_matches(query: &Query, obj: &crate::obj::Obj) -> bool {
    query.matches(obj) // Throws
}

/// `m_query.get_description(state)`
fn query_description(query: &Query, state: &mut State) -> Vec<u8> {
    // SAFETY: the state is a live `SerialisationState`, which only this uses while it describes.
    let state = unsafe { &mut *state.as_ptr().cast::<crate::serializer::SerialisationState>() };
    query.describe(state) // Throws
}

/// `SubQueryCount`: `SUBQUERY(link, $x, condition).@count`, the number of linked objects that match a query.
pub(crate) struct SubQueryCount {
    query: Query,
    link_map: LinkMap,
    initialized: bool,
}

impl Clone for SubQueryCount {
    fn clone(&self) -> Self {
        SubQueryCount { query: self.query.clone(), link_map: self.link_map.clone(), initialized: false }
    }
}

impl SubQueryCount {
    /// `SubQuery(link_column, query).count()`: the query is of the target table of the link map.
    pub(crate) fn new(query: Query, link_map: LinkMap) -> Self {
        SubQueryCount { query, link_map, initialized: false }
    }
}

impl Subexpr for SubQueryCount {
    fn clone_box(&self) -> Box<dyn Subexpr> {
        Box::new(self.clone())
    }

    fn set_base_table(&mut self, table: TableRef) {
        self.link_map.set_base_table(table);
        self.query.set_table(self.link_map.target_table());
    }

    fn description(&self, state: &mut State) -> Vec<u8> {
        let base = self.link_map.base_table();
        assert!(!base.table.is_null());
        let target = state.describe_columns(&self.link_map, COLKEY_NULL); // Throws
        let var_name = state.variable_name(base); // Throws
        state.push_prefix(&var_name); // Throws
        let query = query_description(&self.query, state); // Throws
        let desc = [&b"SUBQUERY("[..], &target, b", ", &var_name, b", ", &query, b")", VALUE_SEPARATOR, b"@count"].concat();
        state.pop_prefix();
        desc
    }

    fn set_cluster(&mut self, cluster: &Cluster) {
        self.link_map.set_cluster(cluster);
    }

    fn get_base_table(&self) -> TableRef {
        self.link_map.base_table()
    }

    fn collect_dependencies(&self, tables: &mut Vec<u32>) {
        self.link_map.collect_dependencies(tables);
    }

    fn get_type(&self) -> i32 {
        dt::INT
    }

    fn evaluate(&mut self, index: &mut Index, destination: &mut Values) {
        let links = self.link_map.links(index.row); // Throws
        if !self.initialized {
            query_init(&self.query); // Throws
            self.initialized = true;
        }
        let target = self.link_map.target_table();
        let table = table_of(&target);
        let mut count = 0usize;
        for key in links {
            let obj = table.clusters.get(key); // Throws
            count += usize::from(query_matches(&self.query, &obj)); // Throws
        }
        destination.init(false, 1);
        destination.set(0, Mixed::from_int(count as i64));
    }
}
