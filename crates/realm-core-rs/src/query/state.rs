//! What a query or an aggregate does with the objects that match: `QueryStateCount`, `QueryStateFindAll`,
//! `QueryStateSum`, `QueryStateMin` and `QueryStateMax`.

use crate::abi::decimal::Decimal128;
use crate::cluster::Cluster;
use crate::leaf::Leaf;
use crate::libstdcxx::StdVec;
use crate::mixed::{accumulate_numeric_to, compare};
use crate::table::aggregates::Extreme;
use crate::table::Table;
use crate::types::{data_type, Mixed};

const NULL_KEY: i64 = -1;

/// What is kept of the matches.
pub(crate) enum Collect<'a> {
    /// Only their number.
    Count,
    Keys(&'a mut StdVec<i64>),
    Sum(Total),
    Best(Best),
}

/// A sum so far.
#[derive(Clone, Copy)]
pub(crate) enum Total {
    Int(i64),
    Double(f64),
    Decimal(Decimal128),
}

/// The smallest or largest value so far.
pub(crate) struct Best {
    pub(crate) extreme: Extreme,
    /// The values are those of a column of floats or doubles, where NaN does not count.
    pub(crate) skips_nan: bool,
    /// Its data is in the file, which does not change during the aggregate.
    pub(crate) value: Option<Mixed<'static>>,
    /// The key of the object with the value.
    pub(crate) key: i64,
}

impl Total {
    /// Adds a value that is not null. Returns whether it counts.
    fn add(&mut self, value: &Mixed) -> bool {
        match self {
            Total::Int(sum) => *sum = sum.wrapping_add(value.int_val()),
            Total::Double(sum) => {
                let value = value.to_f64();
                if value.is_nan() {
                    return false;
                }
                *sum += value;
            }
            Total::Decimal(sum) => return accumulate_numeric_to(value, sum),
        }
        true
    }
}

impl Best {
    pub(crate) fn new(extreme: Extreme, skips_nan: bool) -> Self {
        Best { extreme, skips_nan, value: None, key: NULL_KEY }
    }

    /// Whether the value, which is not null, is better than the others.
    fn is_better(&self, value: &Mixed) -> bool {
        let is_nan = match value.data_type() {
            data_type::DECIMAL => value.decimal_val().is_nan(),
            data_type::FLOAT | data_type::DOUBLE => self.skips_nan && value.to_f64().is_nan(),
            _ => false,
        };
        if is_nan {
            return false;
        }
        let Some(best) = &self.value else { return true };
        let order = compare(value, best);
        match self.extreme {
            Extreme::Min => order < 0,
            Extreme::Max => order > 0,
        }
    }
}

/// `QueryStateBase`
pub(crate) struct QueryState<'a> {
    collect: Collect<'a>,
    match_count: usize,
    limit: usize,
    /// For a sum or an extreme, the column with the values, and its leaf in the cluster.
    source: Option<(i64, Leaf)>,
}

impl<'a> QueryState<'a> {
    /// `collect` must not be a sum or an extreme.
    pub(crate) fn new(limit: usize, collect: Collect<'a>) -> Self {
        QueryState { collect, match_count: 0, limit, source: None }
    }

    /// For a sum or an extreme of the values in a column.
    pub(crate) fn of_values(table: &Table, column: i64, collect: Collect<'a>) -> Self {
        QueryState { collect, match_count: 0, limit: usize::MAX, source: Some((column, table.new_leaf(column))) }
    }

    /// The column of a sum or an extreme.
    pub(crate) fn column(&self) -> Option<i64> {
        self.source.as_ref().map(|(column, _)| *column)
    }

    pub(crate) fn match_count(&self) -> usize {
        self.match_count
    }

    pub(crate) fn limit(&self) -> usize {
        self.limit
    }

    pub(crate) fn is_full(&self) -> bool {
        self.match_count == self.limit
    }

    pub(crate) fn into_collected(self) -> (Collect<'a>, usize) {
        (self.collect, self.match_count)
    }

    /// The matches are rows of this cluster now.
    pub(crate) fn set_cluster(&mut self, cluster: &Cluster) {
        if let Some((column, leaf)) = &mut self.source {
            cluster.attach_leaf(*column, leaf); // Throws
        }
    }

    /// A row of the cluster matches. Returns whether to go on.
    #[inline]
    pub(crate) fn match_row(&mut self, cluster: &Cluster, row: usize) -> bool {
        let value = match &self.source {
            Some((_, leaf)) => leaf.get_any(row),
            None => Mixed::NULL,
        };
        let is_added = self.collect.add(|| cluster.key(row), value);
        self.count(is_added)
    }

    /// An object matches that is not looked up in a cluster. Returns whether to go on.
    pub(crate) fn match_object(&mut self, key: i64, value: Mixed) -> bool {
        let is_added = self.collect.add(|| key, value);
        self.count(is_added)
    }

    /// Counts this many matches, if only their number is kept. Returns whether it is.
    pub(crate) fn count_all(&mut self, len: usize) -> bool {
        let is_count = matches!(self.collect, Collect::Count);
        if is_count {
            self.match_count += len.min(self.limit - self.match_count);
        }
        is_count
    }

    /// Counts a match if it counts. Returns whether to go on.
    #[inline]
    fn count(&mut self, is_counted: bool) -> bool {
        self.match_count += usize::from(is_counted);
        !is_counted || self.match_count < self.limit
    }
}

impl Collect<'_> {
    /// Adds a match, if it counts. Returns whether it does.
    #[inline]
    fn add(&mut self, key: impl FnOnce() -> i64, value: Mixed) -> bool {
        match self {
            Collect::Count => {}
            Collect::Keys(keys) => keys.push(key()),
            Collect::Sum(total) => return !value.is_null() && total.add(&value),
            Collect::Best(best) => {
                if value.is_null() || !best.is_better(&value) {
                    return false;
                }
                // SAFETY: the value is that of an object, whose data stays where it is during the aggregate.
                best.value = Some(unsafe { value.outliving() });
                best.key = key();
            }
        }
        true
    }
}
