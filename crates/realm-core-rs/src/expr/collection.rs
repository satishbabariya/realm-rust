//! The expressions over collection properties: `ColumnsCollection<T>` (`Columns<Lst<T>>`, `Columns<Set<T>>`,
//! `Columns<Lst<Mixed>>`, `Columns<Dictionary>`), `ColumnListSize<T>`, `DictionarySize`,
//! `ColumnListElementLength<T>`, `ColumnDictionaryKeys` and `CollectionColumnAggregate<T, Operation>`.

use super::columns::OwnedLeaf;
use super::nested::PathSearch;
use super::operators::{SizeOf, SizeOperator};
use super::property::table_of;
use super::*;
use crate::abi::decimal::Decimal128;
use crate::bplustree::base_init_from_ref;
use crate::bpt::{with_tree, Bpt, Tree};
use crate::cluster::leaf::Kind;
use crate::collection_parent::elem::{self as ce, Agg, SumKind};
use crate::dictionary::Dictionary;
use crate::libstdcxx::StdVec;
use crate::table::Table;
use crate::types::data_type as dt;

/// The element type of the `BPlusTree<StorageType>` of a list: `util::Optional<T>` for a nullable column of
/// `ObjectId`, `Int`, `Bool` and `UUID`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Storage {
    Int,
    OptInt,
    Bool,
    OptBool,
    Float,
    Double,
    String,
    Binary,
    Timestamp,
    Decimal,
    ObjectId,
    OptObjectId,
    Uuid,
    OptUuid,
    Key,
    TypedLink,
    Mixed,
}

impl Storage {
    fn of(column: i64) -> Self {
        let nullable = is_nullable(column);
        match col_type(column) as i32 {
            dt::INT if nullable => Storage::OptInt,
            dt::INT => Storage::Int,
            dt::BOOL if nullable => Storage::OptBool,
            dt::BOOL => Storage::Bool,
            dt::FLOAT => Storage::Float,
            dt::DOUBLE => Storage::Double,
            dt::STRING => Storage::String,
            dt::BINARY => Storage::Binary,
            dt::TIMESTAMP => Storage::Timestamp,
            dt::DECIMAL => Storage::Decimal,
            dt::OBJECT_ID if nullable => Storage::OptObjectId,
            dt::OBJECT_ID => Storage::ObjectId,
            dt::UUID if nullable => Storage::OptUuid,
            dt::UUID => Storage::Uuid,
            dt::LINK => Storage::Key,
            dt::TYPED_LINK => Storage::TypedLink,
            super::value::TYPE_MIXED => Storage::Mixed,
            _ => unreachable_code(),
        }
    }
}

/// A `BPlusTree<StorageType>` that holds a list, read as `Mixed` values.
trait List {
    fn len(&self) -> usize;
    /// `Mixed(list.get(ndx))`
    fn get(&self, ndx: usize) -> Mixed;
    /// `op.accumulate(v)` for each `v` that is not null.
    fn accumulate(&self, op: &mut Accumulator);
}

impl<E: Bpt> List for Tree<'_, E> {
    fn len(&self) -> usize {
        Tree::len(*self)
    }

    fn get(&self, ndx: usize) -> Mixed {
        E::to_mixed(Tree::get(*self, ndx)) // Throws
    }

    fn accumulate(&self, op: &mut Accumulator) {
        let size = Tree::len(*self);
        // `for (unsigned j = 0; j < s; j++)`
        let mut j: u32 = 0;
        while (j as usize) < size {
            let v = Tree::get(*self, j as usize); // Throws
            if !E::is_null(&v) {
                op.accumulate::<E>(&v);
            }
            j = j.wrapping_add(1);
        }
    }
}

/// Runs `f` with `BPlusTree<StorageType> list(alloc); list.init_from_ref(ref)`.
fn with_list<R>(storage: Storage, alloc: *const u8, r#ref: usize, f: impl FnOnce(&dyn List) -> R) -> R {
    macro_rules! go {
        ($E:ty) => {
            with_tree::<$E, R>(alloc, |tree| base_init_from_ref(tree, r#ref), |tree| f(&tree))
        };
    }
    // SAFETY: the allocator is that of the table with the column, and the ref that of a list of the storage type
    // of the column in its file.
    unsafe {
        match storage {
            Storage::Int => go!(ce::I64),
            Storage::OptInt => go!(ce::OptI64E),
            Storage::Bool => go!(ce::Bool),
            Storage::OptBool => go!(ce::OptBoolE),
            Storage::Float => go!(ce::F32),
            Storage::Double => go!(ce::F64),
            Storage::String => go!(ce::StrE),
            Storage::Binary => go!(ce::BinE),
            Storage::Timestamp => go!(ce::TsE),
            Storage::Decimal => go!(ce::Dec),
            Storage::ObjectId => go!(ce::OidE),
            Storage::OptObjectId => go!(ce::OptOidE),
            Storage::Uuid => go!(ce::UuidE),
            Storage::OptUuid => go!(ce::OptUuidE),
            Storage::Key => go!(crate::lst::key::KeyE),
            Storage::TypedLink => go!(ce::LinkE),
            Storage::Mixed => go!(ce::MixE),
        }
    }
}

/// The ref at `ndx` of the list refs. In `list + list` the second list gets the index of the first one, which can
/// be past its end: C++ reads behind the values there, and this reads no list.
fn ref_at(refs: &Values, ndx: usize) -> usize {
    refs.as_slice().get(ndx).map_or(0, |value| value.w[0] as usize)
}

// --- `aggregate_operations` ---

/// The `Operation` of a `CollectionColumnAggregate`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum AggOp {
    Min,
    Max,
    Sum,
    Avg,
}

impl AggOp {
    pub(crate) fn text(self) -> &'static [u8] {
        match self {
            AggOp::Min => b"@min",
            AggOp::Max => b"@max",
            AggOp::Sum => b"@sum",
            AggOp::Avg => b"@avg",
        }
    }

    fn aggregate(self) -> crate::collection::base::Aggregate {
        use crate::collection::base::Aggregate;
        match self {
            AggOp::Min => Aggregate::Min,
            AggOp::Max => Aggregate::Max,
            AggOp::Sum => Aggregate::Sum,
            AggOp::Avg => Aggregate::Avg,
        }
    }
}

/// `ResultType m_result` of `Sum<T>` and `Average<T>`.
#[derive(Clone, Copy)]
enum Total {
    Int(i64),
    Double(f64),
    Decimal(Decimal128),
}

/// `Minimum<T>`, `Maximum<T>`, `Sum<T>` or `Average<T>`.
pub(crate) struct Accumulator {
    op: AggOp,
    /// How `T` sums, if it does.
    kind: Option<SumKind>,
    best: Option<Agg>,
    total: Total,
    count: usize,
}

impl Accumulator {
    pub(crate) fn new(op: AggOp, kind: Option<SumKind>) -> Self {
        let total = match kind {
            Some(SumKind::Int) if op == AggOp::Sum => Total::Int(0),
            Some(SumKind::Decimal | SumKind::Mixed) => Total::Decimal(Decimal128::new()),
            _ => Total::Double(0.0),
        };
        Accumulator { op, kind, best: None, total, count: 0 }
    }

    fn accumulate<E: Bpt>(&mut self, v: &E::V) {
        self.add(E::agg(v), || E::to_mixed(*v));
    }

    /// `op.accumulate(value)` for a value that is not null: `value` is it after `valid_for_agg`, and `mixed` gives
    /// it as a `Mixed`, which `Sum<Mixed>` and `Average<Mixed>` add.
    pub(crate) fn add(&mut self, value: Option<Agg>, mixed: impl FnOnce() -> Mixed) {
        match self.op {
            AggOp::Min | AggOp::Max => {
                let Some(value) = value else { return };
                let order = if self.op == AggOp::Min { core::cmp::Ordering::Less } else { core::cmp::Ordering::Greater };
                let better = match &self.best {
                    None => true,
                    // SAFETY: the data of both is in the file or the query, which do not change meanwhile.
                    Some(best) => unsafe { value.compare(best) == Some(order) },
                };
                if better {
                    self.best = Some(value);
                }
            }
            AggOp::Sum | AggOp::Avg => {
                let counts = match (&mut self.total, value) {
                    (Total::Decimal(sum), _) if self.kind == Some(SumKind::Mixed) => {
                        crate::mixed::accumulate_numeric_to(&mixed(), sum)
                    }
                    (Total::Int(sum), Some(Agg::I(x))) => {
                        *sum = sum.wrapping_add(x);
                        true
                    }
                    (Total::Double(sum), Some(Agg::I(x))) => {
                        *sum += x as f64;
                        true
                    }
                    (Total::Double(sum), Some(Agg::F(x))) => {
                        *sum += f64::from(x);
                        true
                    }
                    (Total::Double(sum), Some(Agg::D(x))) => {
                        *sum += x;
                        true
                    }
                    (Total::Decimal(sum), Some(Agg::Dec(x))) => {
                        crate::decimal128::add_assign(sum, x);
                        true
                    }
                    _ => false,
                };
                self.count += usize::from(counts);
            }
        }
    }

    pub(crate) fn is_null(&self) -> bool {
        match self.op {
            AggOp::Min | AggOp::Max => self.best.is_none(),
            AggOp::Sum => false,
            AggOp::Avg => self.count == 0,
        }
    }

    /// `op.result()`
    pub(crate) fn result(&self) -> Mixed {
        match (self.op, self.total) {
            (AggOp::Min | AggOp::Max, _) => self.best.map_or(Mixed::NULL, Agg::to_mixed),
            (AggOp::Sum, Total::Int(sum)) => Mixed::from_int(sum),
            (AggOp::Sum, Total::Double(sum)) => Agg::D(sum).to_mixed(),
            (AggOp::Sum, Total::Decimal(sum)) => Agg::Dec(sum).to_mixed(),
            (AggOp::Avg, Total::Int(sum)) => Agg::D(sum as f64 / self.count as f64).to_mixed(),
            (AggOp::Avg, Total::Double(sum)) => Agg::D(sum / self.count as f64).to_mixed(),
            (AggOp::Avg, Total::Decimal(sum)) => Agg::Dec(crate::decimal128::div_usize(&sum, self.count)).to_mixed(),
        }
    }
}

/// How the values of a type sum, for the types that do.
pub(crate) fn sum_kind(data_type: i32) -> Option<SumKind> {
    match data_type {
        dt::INT => Some(SumKind::Int),
        dt::FLOAT | dt::DOUBLE => Some(SumKind::Double),
        dt::DECIMAL => Some(SumKind::Decimal),
        super::value::TYPE_MIXED => Some(SumKind::Mixed),
        _ => None,
    }
}

// --- `ColumnListBase` ---

/// `ColumnListBase`: a collection column, maybe of linked objects.
#[derive(Clone)]
pub(crate) struct ListBase {
    pub(crate) column: i64,
    pub(crate) link_map: LinkMap,
    pub(crate) comparison: Option<Comparison>,
    leaf: OwnedLeaf,
}

impl ListBase {
    fn new(column: i64, table: TableRef, links: Vec<ColumnKey>, comparison: Option<Comparison>) -> Self {
        ListBase { column, link_map: LinkMap::new(table, links), comparison, leaf: OwnedLeaf::default() }
    }

    fn target(&self) -> &Table {
        table_of(self.link_map.tables().last().expect("a link map has a base table"))
    }

    /// `get_alloc()`: that of the target table.
    fn alloc(&self) -> *const u8 {
        self.target().allocator()
    }

    fn links_exist(&self) -> bool {
        self.link_map.has_links()
    }

    fn set_cluster(&mut self, cluster: &Cluster) {
        if self.link_map.has_links() {
            self.link_map.set_cluster(cluster);
        } else {
            let base = self.link_map.base_table();
            self.leaf.attach(Kind::Int, table_of(&base), cluster, self.column);
        }
    }

    /// The value of the column in a linked object: the ref of its collection.
    fn ref_of(&self, key: i64) -> i64 {
        let obj = self.target().clusters.get(key); // Throws
        // SAFETY: a collection column holds refs, and is never null.
        unsafe { obj.int_field(crate::col_key::col_index(self.column) as u32) } // Throws
    }

    /// The ref in the leaf of the base table at `row`.
    fn leaf_ref(&self, row: usize) -> i64 {
        self.leaf.get().expect("set_cluster comes before evaluate").array().get(row)
    }

    /// `get_lists(index, destination)`: the refs of the collections of `row`.
    fn get_lists(&self, row: usize, destination: &mut Values) {
        if self.link_map.has_links() {
            let links = self.link_map.links(row); // Throws
            if self.link_map.only_unary_links() {
                let value = if links.len() == 1 { self.ref_of(links[0]) } else { 0 }; // Throws
                destination.init(false, 1);
                destination.set(0, Mixed::from_int(value));
            } else {
                destination.init(true, links.len());
                for (t, key) in links.into_iter().enumerate() {
                    destination.set(t, Mixed::from_int(self.ref_of(key))); // Throws
                }
            }
        } else {
            destination.init(false, 1);
            destination.set(0, Mixed::from_int(self.leaf_ref(row)));
        }
    }

    fn description(&self, state: &mut State) -> Vec<u8> {
        let mut desc = state.describe_expression_type(self.comparison).to_vec();
        desc.extend(state.describe_columns(&self.link_map, self.column)); // Throws
        desc
    }
}

impl Clone for OwnedLeaf {
    /// The copy constructors do not copy the leaf.
    fn clone(&self) -> Self {
        OwnedLeaf::default()
    }
}

/// `[elem]` for each element of a path: `util::to_string(path)`.
fn path_text(path: &[Elem]) -> Vec<u8> {
    let mut text = Vec::new();
    for elem in path {
        text.push(b'[');
        text.extend(elem.text());
        text.push(b']');
    }
    text
}

/// The class of a `ColumnsCollection<T>`.
#[derive(Clone)]
enum Of {
    /// `Columns<Lst<T>>`, and `Columns<LnkLst>`
    List,
    /// `Columns<Set<T>>`, and `Columns<LnkSet>`
    Set,
    /// `Columns<Lst<Mixed>>`
    ListMixed { ctrl: PathSearch, sub_index: Index },
    /// `Columns<Dictionary>`
    Dictionary { key_type: i32, ctrl: PathSearch },
}

/// `ColumnsCollection<T>`: the elements of the collections of a column.
#[derive(Clone)]
pub(crate) struct Collection {
    base: ListBase,
    storage: Storage,
    /// `m_index`: one element of each list.
    index: Option<usize>,
    /// `m_list_refs`
    list_refs: Values,
    of: Of,
}

impl Collection {
    /// `Columns<Lst<T>>`, `Columns<Set<T>>` or `Columns<Lst<Mixed>>` for a list or set column.
    pub(crate) fn new(column: i64, table: TableRef, links: Vec<ColumnKey>, comparison: Option<Comparison>) -> Self {
        let storage = Storage::of(column);
        let of = if is_set(column) {
            Of::Set
        } else if storage == Storage::Mixed {
            Of::ListMixed { ctrl: PathSearch::new(), sub_index: Index::new(0) }
        } else {
            Of::List
        };
        Collection {
            base: ListBase::new(column, table, links, comparison),
            storage,
            index: None,
            list_refs: Values::default(),
            of,
        }
    }

    /// `Columns<Dictionary>(column, table, links, type)`
    pub(crate) fn dictionary(column: i64, table: TableRef, links: Vec<ColumnKey>, comparison: Option<Comparison>) -> Self {
        let base = ListBase::new(column, table, links, comparison);
        let key_type = base.target().dictionary_key_type(column);
        let mut ctrl = PathSearch::new();
        ctrl.path.push(Elem::All);
        Collection { base, storage: Storage::Mixed, index: None, list_refs: Values::default(), of: Of::Dictionary { key_type, ctrl } }
    }

    pub(crate) fn is_dictionary(&self) -> bool {
        matches!(self.of, Of::Dictionary { .. })
    }

    /// `get_key_type()` of a dictionary.
    pub(crate) fn key_type(&self) -> i32 {
        match &self.of {
            Of::Dictionary { key_type, .. } => *key_type,
            _ => unreachable_code(),
        }
    }

    /// `Columns<Dictionary>::init_path(begin, end)`
    fn init_path(&mut self, path: &[Elem]) {
        let Of::Dictionary { ctrl, .. } = &mut self.of else { unreachable_code() };
        ctrl.path.clear();
        ctrl.path_only_unary_keys = true;
        for elem in path {
            if *elem == Elem::All {
                ctrl.path_only_unary_keys = false;
            }
            ctrl.path.push(elem.clone());
        }
        if ctrl.path.is_empty() {
            ctrl.path_only_unary_keys = false;
            ctrl.path.push(Elem::All);
        }
    }

    /// `Columns<Dictionary>::path(path)` and `Columns<Lst<Mixed>>::path(path)`
    pub(crate) fn path(&mut self, path: &[Elem]) {
        match &self.of {
            Of::Dictionary { .. } => self.init_path(path),
            Of::ListMixed { .. } => {
                if !self.indexes(path) {
                    crate::throw::throw_invalid_argument(b"Illegal path");
                }
            }
            _ => unreachable_code(),
        }
    }

    /// `Columns<Lst<Mixed>>::indexes(path)`
    pub(crate) fn indexes(&mut self, path: &[Elem]) -> bool {
        assert!(!path.is_empty());
        if self.select(&path[0]) {
            let Of::ListMixed { ctrl, .. } = &mut self.of else { unreachable_code() };
            ctrl.path.extend(path.iter().cloned());
            true
        } else {
            false
        }
    }

    /// `index(path_element)`
    fn select(&mut self, element: &Elem) -> bool {
        match (&self.of, element) {
            (Of::Set | Of::Dictionary { .. }, _) => false,
            (_, Elem::Index(ndx)) => {
                self.index = Some(*ndx);
                true
            }
            (_, Elem::All) => true,
            _ => false,
        }
    }

    /// The `T` of `ColumnsCollection<T>`: a dictionary is one of `Mixed`, whatever its values are.
    fn data_type(&self) -> i32 {
        match self.of {
            Of::Dictionary { .. } => super::value::TYPE_MIXED,
            _ => col_type(self.base.column) as i32,
        }
    }

    fn is_numeric(&self) -> bool {
        matches!(self.storage, Storage::Int | Storage::OptInt | Storage::Float | Storage::Double | Storage::Decimal | Storage::Mixed)
    }

    /// `ColumnsCollection<T>::evaluate<StorageType>(index, destination)`
    fn evaluate_lists(&mut self, index: &mut Index, destination: &mut Values) {
        destination.init(true, 0);
        if index.initialize() {
            self.base.get_lists(index.row, &mut self.list_refs); // Throws
            if !index.set_size(self.list_refs.len()) {
                return;
            }
        }
        let list_ref = ref_at(&self.list_refs, index.next_sub());
        if list_ref == 0 {
            return;
        }
        let element = self.index;
        with_list(self.storage, self.base.alloc(), list_ref, |list| {
            let size = list.len();
            if size == 0 {
                return;
            }
            if let Some(ndx) = element {
                destination.init(true, 1);
                if ndx < size {
                    destination.set(0, list.get(ndx)); // Throws
                } else if ndx == NPOS {
                    destination.set(0, list.get(size - 1)); // Throws
                }
            } else {
                destination.init(true, size);
                for j in 0..size {
                    destination.set(j, list.get(j)); // Throws
                }
            }
        }); // Throws
    }

    /// `Columns<Lst<Mixed>>::evaluate(index, destination)`
    fn evaluate_list_mixed(&mut self, index: &mut Index, destination: &mut Values) {
        let Of::ListMixed { ctrl, .. } = &self.of else { unreachable_code() };
        if ctrl.path.len() <= 1 {
            // `ColumnsCollection` handles path[0].
            return self.evaluate_lists(index, destination);
        }
        if index.initialize() {
            let mut sub_index = *index;
            let Of::ListMixed { ctrl, .. } = &mut self.of else { unreachable_code() };
            ctrl.matches.clear();
            loop {
                let mut values = Values::default();
                self.evaluate_lists(&mut sub_index, &mut values); // Throws
                let Of::ListMixed { ctrl, .. } = &mut self.of else { unreachable_code() };
                for value in values.as_slice() {
                    // SAFETY: the allocator and the group are those of the tables, and the value is from them.
                    unsafe { ctrl.get_any(*value, 1) }; // Throws
                }
                if !sub_index.more() {
                    break;
                }
            }
            let Of::ListMixed { ctrl, sub_index: kept } = &mut self.of else { unreachable_code() };
            *kept = sub_index;
            if !index.set_size(ctrl.matches.len()) {
                destination.init(true, 0);
                return;
            }
        }
        let Of::ListMixed { ctrl, .. } = &self.of else { unreachable_code() };
        copy_match(ctrl, index, destination);
    }

    /// `Columns<Dictionary>::evaluate(index, destination)`
    fn evaluate_dictionary(&mut self, index: &mut Index, destination: &mut Values) {
        if index.initialize() {
            let Of::Dictionary { ctrl, .. } = &mut self.of else { unreachable_code() };
            ctrl.matches.clear();
            let base = &self.base;
            if base.links_exist() {
                let links = base.link_map.links(index.row); // Throws
                if !base.link_map.only_unary_links() {
                    ctrl.path_only_unary_keys = false;
                }
                for key in links {
                    let value = base.target().clusters.get(key).value(base.column); // Throws
                    if !value.is_null() {
                        // SAFETY: as in `evaluate_list_mixed`.
                        unsafe { ctrl.get_any(value, 0) }; // Throws
                    }
                }
            } else {
                let r#ref = base.leaf_ref(index.row) as u64;
                if r#ref != 0 {
                    // SAFETY: as in `evaluate_list_mixed`.
                    unsafe { ctrl.get_any(Mixed::new(dt::DICTIONARY, [r#ref, 0]), 0) }; // Throws
                }
            }
            if !index.set_size(ctrl.matches.len()) {
                destination.init(true, 0);
                return;
            }
        }
        let Of::Dictionary { ctrl, .. } = &self.of else { unreachable_code() };
        copy_match(ctrl, index, destination);
    }

    /// The `ColumnsCollection<T>` part of this, which the classes built on it copy: the path of a
    /// `Columns<Lst<Mixed>>` or `Columns<Dictionary>` is not in it.
    fn sliced(&self) -> Collection {
        let mut copy = self.clone();
        if let Of::ListMixed { .. } | Of::Dictionary { .. } = copy.of {
            copy.of = Of::List;
        }
        copy
    }

    /// `ColumnListSize<T>` or `DictionarySize`, in a `SizeOperator<int64_t>`.
    fn size_operator(&self) -> SizeOperator {
        let dictionary = self.is_dictionary();
        // `DictionarySize` is a `Columns<Dictionary>`.
        let list = if dictionary { self.clone() } else { self.sliced() };
        let size = ListSize { list, dictionary };
        SizeOperator::new(SizeOf::Int, Box::new(size))
    }

    fn aggregate(&self, op: AggOp) -> Option<Box<dyn Subexpr>> {
        self.is_numeric().then(|| Box::new(CollectionAggregate::new(self.sliced(), op)) as Box<dyn Subexpr>)
    }

    /// `ColumnDictionaryKeys(dict)`
    pub(crate) fn keys(&self) -> DictionaryKeys {
        assert!(self.key_type() == dt::STRING);
        DictionaryKeys {
            column: self.base.column,
            link_map: self.base.link_map.clone(),
            comparison: self.base.comparison,
            leaf: OwnedLeaf::default(),
            links: Vec::new(),
        }
    }
}

/// `destination.init(...); destination.set(matches.begin(), matches.end())` for the next match.
fn copy_match(ctrl: &PathSearch, index: &mut Index, destination: &mut Values) {
    let matches = &ctrl.matches[index.next_sub()];
    destination.init(!ctrl.path_only_unary_keys || matches.is_empty(), matches.len());
    for (i, value) in matches.iter().enumerate() {
        destination.set(i, *value);
    }
}

impl Subexpr for Collection {
    fn clone_box(&self) -> Box<dyn Subexpr> {
        Box::new(self.clone())
    }

    fn set_base_table(&mut self, table: TableRef) {
        self.base.link_map.set_base_table(table);
        let alloc = self.base.alloc();
        let group = table_of(&table).parent_group().map_or(core::ptr::null(), |g| g as *const _);
        if let Of::ListMixed { ctrl, .. } | Of::Dictionary { ctrl, .. } = &mut self.of {
            ctrl.alloc = alloc;
            ctrl.group = group;
        }
    }

    fn description(&self, state: &mut State) -> Vec<u8> {
        let mut desc = self.base.description(state); // Throws
        match &self.of {
            Of::ListMixed { ctrl, .. } | Of::Dictionary { ctrl, .. } => desc.extend(path_text(&ctrl.path)),
            _ => {
                if let Some(ndx) = self.index {
                    desc.extend(path_text(&[Elem::Index(ndx)]));
                }
            }
        }
        desc
    }

    fn set_cluster(&mut self, cluster: &Cluster) {
        self.base.set_cluster(cluster);
    }

    fn get_base_table(&self) -> TableRef {
        self.base.link_map.base_table()
    }

    fn collect_dependencies(&self, tables: &mut Vec<u32>) {
        self.base.link_map.collect_dependencies(tables);
    }

    fn has_multiple_values(&self) -> bool {
        true
    }

    fn has_search_index(&self) -> bool {
        matches!(self.of, Of::List)
            && self.storage == Storage::String
            && crate::table::index::search_index_type(self.base.target(), self.base.column)
                == crate::table::index::INDEX_GENERAL
    }

    fn find_all(&self, value: Mixed) -> Vec<i64> {
        assert!(self.has_search_index());
        let target = self.base.target();
        let index = target.index(crate::obj::col_idx(self.base.column) as usize).expect("the column has an index");
        let mut keys = StdVec::EMPTY;
        // SAFETY: a text in the value is that of the query, which is alive.
        unsafe { index.find_all(&mut keys, value, false) }; // Throws
        let found = keys.as_slice().to_vec();
        keys.free();
        found.into_iter().flat_map(|key| self.base.link_map.origin_objkeys(key, 0)).collect()
    }

    fn get_target_table(&self) -> TableRef {
        crate::table::columns::get_opposite_table(self.base.target(), self.base.column) // Throws
    }

    fn get_type(&self) -> i32 {
        match self.storage {
            Storage::Key => dt::LINK,
            _ => self.data_type(),
        }
    }

    fn evaluate(&mut self, index: &mut Index, destination: &mut Values) {
        match self.of {
            Of::ListMixed { .. } => self.evaluate_list_mixed(index, destination),
            Of::Dictionary { .. } => self.evaluate_dictionary(index, destination),
            _ => self.evaluate_lists(index, destination),
        }
    }

    fn get_comparison_type(&self) -> Option<Comparison> {
        self.base.comparison
    }

    fn as_column_list(&self) -> Option<&dyn ColumnList> {
        Some(self)
    }

    fn class(&self) -> Class {
        match &self.of {
            Of::Dictionary { .. } => Class::Columns(ColumnsOf::Dictionary),
            Of::ListMixed { .. } => Class::Columns(ColumnsOf::ListMixed),
            _ if self.storage == Storage::Mixed => Class::ColumnsCollectionMixed,
            _ => Class::Other,
        }
    }
}

impl ColumnList for Collection {
    fn size(&self) -> Box<dyn Subexpr> {
        Box::new(self.size_operator())
    }

    fn element_length(&self) -> Option<Box<dyn Subexpr>> {
        let strings = matches!(self.storage, Storage::String | Storage::Binary | Storage::Mixed);
        (strings && !self.is_dictionary()).then(|| Box::new(ElementLength { list: self.sliced() }) as Box<dyn Subexpr>)
    }

    fn max_of(&self) -> Option<Box<dyn Subexpr>> {
        self.aggregate(AggOp::Max)
    }

    fn min_of(&self) -> Option<Box<dyn Subexpr>> {
        self.aggregate(AggOp::Min)
    }

    fn sum_of(&self) -> Option<Box<dyn Subexpr>> {
        self.aggregate(AggOp::Sum)
    }

    fn avg_of(&self) -> Option<Box<dyn Subexpr>> {
        self.aggregate(AggOp::Avg)
    }

    fn index(&mut self, element: &Elem) -> bool {
        self.select(element)
    }
}

/// Forwards the members of `Subexpr` that a class takes from the collection in its field `list`.
macro_rules! forward_to_list {
    () => {
        fn set_base_table(&mut self, table: TableRef) {
            self.list.set_base_table(table);
        }

        fn set_cluster(&mut self, cluster: &Cluster) {
            self.list.set_cluster(cluster);
        }

        fn get_base_table(&self) -> TableRef {
            self.list.get_base_table()
        }

        fn collect_dependencies(&self, tables: &mut Vec<u32>) {
            self.list.collect_dependencies(tables);
        }
    };
}

/// `ColumnListSize<T>` and `DictionarySize`: the size of each collection.
#[derive(Clone)]
pub(crate) struct ListSize {
    list: Collection,
    dictionary: bool,
}

impl Subexpr for ListSize {
    fn clone_box(&self) -> Box<dyn Subexpr> {
        Box::new(self.clone())
    }

    forward_to_list!();

    fn description(&self, state: &mut State) -> Vec<u8> {
        self.list.description(state)
    }

    fn has_multiple_values(&self) -> bool {
        true
    }

    fn get_type(&self) -> i32 {
        self.list.get_type()
    }

    fn get_comparison_type(&self) -> Option<Comparison> {
        self.list.get_comparison_type()
    }

    fn evaluate(&mut self, index: &mut Index, destination: &mut Values) {
        let alloc = self.list.base.alloc();
        let mut list_refs = Values::default();
        self.list.base.get_lists(index.row, &mut list_refs); // Throws
        destination.init(list_refs.from_list, list_refs.len());
        for i in 0..list_refs.len() {
            let list_ref = ref_at(&list_refs, i);
            let size = if self.dictionary {
                // SAFETY: the ref is 0 or that of a dictionary in the file of the target table.
                unsafe { crate::collection::get_collection_size_from_ref(list_ref, alloc) }
            } else if list_ref != 0 {
                with_list(self.list.storage, alloc, list_ref, |list| list.len()) // Throws
            } else {
                0
            };
            destination.set(i, Mixed::from_int(size as i64));
        }
    }
}

/// `ColumnListElementLength<T>`: the length of each string or binary in the collections.
#[derive(Clone)]
pub(crate) struct ElementLength {
    list: Collection,
}

impl Subexpr for ElementLength {
    fn clone_box(&self) -> Box<dyn Subexpr> {
        Box::new(self.clone())
    }

    forward_to_list!();

    fn description(&self, state: &mut State) -> Vec<u8> {
        let mut desc = self.list.description(state); // Throws
        desc.extend_from_slice(VALUE_SEPARATOR);
        desc.extend_from_slice(b"length");
        desc
    }

    fn has_multiple_values(&self) -> bool {
        true
    }

    fn get_type(&self) -> i32 {
        dt::INT
    }

    fn get_comparison_type(&self) -> Option<Comparison> {
        self.list.get_comparison_type()
    }

    fn evaluate(&mut self, index: &mut Index, destination: &mut Values) {
        let alloc = self.list.base.alloc();
        let mut list_refs = Values::default();
        self.list.base.get_lists(index.row, &mut list_refs); // Throws
        let mixed = self.list.storage == Storage::Mixed;
        let mut sizes = Vec::new();
        for i in 0..list_refs.len() {
            let list_ref = ref_at(&list_refs, i);
            if list_ref == 0 {
                continue;
            }
            with_list(self.list.storage, alloc, list_ref, |list| {
                for j in 0..list.len() {
                    let v = list.get(j); // Throws
                    if mixed {
                        if !v.is_null() && matches!(v.data_type(), dt::STRING | dt::BINARY) {
                            sizes.push(v.w[1] as i64);
                        }
                    } else {
                        // The size of a null string or binary is 0.
                        sizes.push(if v.is_null() { 0 } else { v.w[1] as i64 });
                    }
                }
            }); // Throws
        }
        destination.init(true, sizes.len());
        for (i, size) in sizes.into_iter().enumerate() {
            destination.set(i, Mixed::from_int(size));
        }
    }
}

/// `CollectionColumnAggregate<T, Operation>`: `.@min`, `.@max`, `.@sum` or `.@avg` of each collection.
#[derive(Clone)]
pub(crate) struct CollectionAggregate {
    list: Collection,
    op: AggOp,
    dictionary_key_type: Option<i32>,
}

impl CollectionAggregate {
    fn new(list: Collection, op: AggOp) -> Self {
        let dictionary_key_type = is_dictionary(list.base.column).then(|| list.base.target().dictionary_key_type(list.base.column));
        CollectionAggregate { list, op, dictionary_key_type }
    }

    /// `do_dictionary_agg(dict)`
    fn dictionary_aggregate(&self, dictionary: &Dictionary) -> Mixed {
        dictionary.aggregate_attached(self.op.aggregate()) // Throws
    }

    /// `set_value_for_empty_dictionary(destination, ndx)`
    fn set_empty(&self, destination: &mut Values, ndx: usize) {
        if self.op == AggOp::Sum {
            destination.set(ndx, Mixed::from_int(0)); // The sum of nothing is zero.
        } else {
            destination.set_null(ndx);
        }
    }

    fn evaluate_dictionaries(&self, index: &Index, destination: &mut Values) {
        let base = &self.list.base;
        if base.links_exist() {
            let links = base.link_map.links(index.row); // Throws
            destination.init_for_links(base.link_map.only_unary_links(), links.len());
            if links.is_empty() && base.link_map.only_unary_links() {
                self.set_empty(destination, 0);
            }
            for (t, key) in links.into_iter().enumerate() {
                let obj = base.target().clusters.get(key); // Throws
                Dictionary::with_owner(&obj, base.column, |dictionary| {
                    if dictionary.len() > 0 {
                        destination.set(t, self.dictionary_aggregate(dictionary)); // Throws
                    } else {
                        self.set_empty(destination, t);
                    }
                }); // Throws
            }
        } else {
            let r#ref = base.leaf_ref(index.row) as usize;
            if r#ref != 0 {
                let table = self.list.get_base_table();
                let alloc = table_of(&table).allocator().cast_mut();
                // SAFETY: the ref is that of a dictionary in the file of the base table, whose allocator this is.
                let value = unsafe { Dictionary::with_ref(alloc, base.column, r#ref, |d| self.dictionary_aggregate(d)) }; // Throws
                destination.set(0, value);
            } else {
                self.set_empty(destination, 0);
            }
        }
    }
}

impl Subexpr for CollectionAggregate {
    fn clone_box(&self) -> Box<dyn Subexpr> {
        Box::new(self.clone())
    }

    forward_to_list!();

    fn description(&self, state: &mut State) -> Vec<u8> {
        let mut desc = self.list.description(state); // Throws
        desc.extend_from_slice(VALUE_SEPARATOR);
        desc.extend_from_slice(self.op.text());
        desc
    }

    fn get_type(&self) -> i32 {
        self.list.data_type()
    }

    fn evaluate(&mut self, index: &mut Index, destination: &mut Values) {
        if self.dictionary_key_type.is_some() {
            return self.evaluate_dictionaries(index, destination);
        }
        let alloc = self.list.base.alloc();
        let mut list_refs = Values::default();
        self.list.base.get_lists(index.row, &mut list_refs); // Throws
        // The result is an aggregate value for each table.
        destination.init_for_links(!list_refs.from_list, list_refs.len());
        for i in 0..list_refs.len() {
            let list_ref = ref_at(&list_refs, i);
            let mut op = Accumulator::new(self.op, sum_kind(self.list.data_type()));
            if list_ref != 0 {
                with_list(self.list.storage, alloc, list_ref, |list| list.accumulate(&mut op)); // Throws
            }
            if op.is_null() {
                destination.set_null(i);
            } else {
                destination.set(i, op.result());
            }
        }
    }
}

/// `ColumnDictionaryKeys`: the keys of the dictionaries of a column.
#[derive(Clone)]
pub(crate) struct DictionaryKeys {
    column: i64,
    link_map: LinkMap,
    comparison: Option<Comparison>,
    leaf: OwnedLeaf,
    links: Vec<i64>,
}

impl Subexpr for DictionaryKeys {
    fn clone_box(&self) -> Box<dyn Subexpr> {
        Box::new(self.clone())
    }

    fn set_base_table(&mut self, table: TableRef) {
        self.link_map.set_base_table(table);
    }

    fn description(&self, state: &mut State) -> Vec<u8> {
        let mut desc = state.describe_expression_type(self.comparison).to_vec();
        desc.extend(state.describe_columns(&self.link_map, self.column)); // Throws
        desc.extend_from_slice(b".@keys");
        desc
    }

    fn set_cluster(&mut self, cluster: &Cluster) {
        if self.link_map.has_links() {
            self.link_map.set_cluster(cluster);
        } else {
            let base = self.link_map.base_table();
            self.leaf.attach(Kind::Int, table_of(&base), cluster, self.column);
        }
    }

    fn get_base_table(&self) -> TableRef {
        self.link_map.base_table()
    }

    fn collect_dependencies(&self, tables: &mut Vec<u32>) {
        self.link_map.collect_dependencies(tables);
    }

    fn get_type(&self) -> i32 {
        dt::STRING
    }

    fn get_comparison_type(&self) -> Option<Comparison> {
        self.comparison
    }

    fn evaluate(&mut self, index: &mut Index, destination: &mut Values) {
        let set_keys = |dictionary: &Dictionary, by_ref: bool, destination: &mut Values| {
            let mut keys = Vec::new();
            // SAFETY: this does not change the dictionary. One of a ref alone has no owner to update from.
            unsafe {
                if by_ref {
                    dictionary.for_each_string_key_attached(|key| keys.push(key))
                } else {
                    dictionary.for_each_string_key(|key| keys.push(key))
                }
            }; // Throws
            destination.init(true, keys.len()); // Throws
            for (n, key) in keys.into_iter().enumerate() {
                destination.set(n, key);
            }
        };
        if self.link_map.has_links() {
            if index.initialize() {
                self.links = self.link_map.links(index.row); // Throws
                if !index.set_size(self.links.len()) {
                    destination.init(true, 0);
                    return;
                }
            }
            let target = self.link_map.target_table();
            let obj = table_of(&target).clusters.get(self.links[index.next_sub()]); // Throws
            Dictionary::with_owner(&obj, self.column, |d| set_keys(d, false, destination)); // Throws
        } else {
            let r#ref = self.leaf.get().expect("set_cluster comes before evaluate").array().get(index.row) as usize;
            if r#ref != 0 {
                let base = self.link_map.base_table();
                let alloc = table_of(&base).allocator().cast_mut();
                // SAFETY: the ref is that of a dictionary with strings for keys in the file of the base table.
                unsafe { Dictionary::with_ref(alloc, self.column, r#ref, |d| set_keys(d, true, destination)) }; // Throws
            }
        }
    }
}
