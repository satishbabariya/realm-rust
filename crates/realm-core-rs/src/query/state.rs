//! What a query or an aggregate does with the objects that match: `QueryStateCount`, `QueryStateFindAll`,
//! `QueryStateSum`, `QueryStateMin` and `QueryStateMax`.

use crate::abi::decimal::Decimal128;
use crate::cluster::leaf::Leaf;
use crate::cluster::Cluster;
use crate::libstdcxx::StdVec;
use crate::mixed::{accumulate_numeric_to, compare};
use crate::table::aggregates::Extreme;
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
    pub(crate) value: Option<Mixed>,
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
        // SAFETY: the values are those of objects, and nothing changes during an aggregate.
        let order = unsafe { compare(value, best) };
        match self.extreme {
            Extreme::Min => order < 0,
            Extreme::Max => order > 0,
        }
    }
}

/// `QueryStateBase`
///
pub(crate) struct QueryState<'a> {
    collect: Collect<'a>,
    match_count: usize,
    limit: usize,
    /// The number of rows in the cluster.
    rows: usize,
    /// The offset of the keys in the cluster, and their array if there is one.
    key_offset: u64,
    key_values: *const u8,
    /// The values of the rows, for a sum or an extreme.
    source: *const Leaf<'static>,
}

impl<'a> QueryState<'a> {
    pub(crate) fn new(limit: usize, collect: Collect<'a>) -> Self {
        let (key_values, source) = (core::ptr::null(), core::ptr::null());
        QueryState { collect, match_count: 0, limit, rows: 0, key_offset: 0, key_values, source }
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

    /// The matches are rows of the cluster now. A sum or an extreme needs the leaf with their values.
    ///
    /// # Safety
    /// The cluster and the leaf must not change until this gets other ones, or the last call of [`match_row`](Self::match_row).
    pub(crate) unsafe fn set_rows(&mut self, cluster: &Cluster, source: Option<&Leaf<'_>>) {
        self.rows = cluster.len();
        self.key_offset = cluster.offset();
        self.key_values = cluster.key_array();
        self.source = source.map_or(core::ptr::null(), |leaf| (&raw const *leaf).cast());
    }

    /// A row of the cluster matches. Returns whether to go on.
    #[inline]
    pub(crate) fn match_row(&mut self, ndx: usize) -> bool {
        assert!(ndx < self.rows);
        let (key_offset, key_values, source) = (self.key_offset, self.key_values, self.source);
        let key = || {
            // SAFETY: the array has a key for each row.
            let key = if key_values.is_null() { ndx as u64 } else { unsafe { crate::array_unsigned::get(key_values.cast_mut(), ndx) } };
            key.wrapping_add(key_offset) as i64
        };
        // SAFETY: this is only called for a sum or an extreme, which has a leaf with a value for each row.
        self.add(key, || unsafe { (*source).get_any(ndx) })
    }

    /// An object matches that is not looked up in a cluster. Returns whether to go on.
    pub(crate) fn match_object(&mut self, key: i64, value: Mixed) -> bool {
        self.add(|| key, || value)
    }

    #[inline]
    fn add(&mut self, key: impl FnOnce() -> i64, value: impl FnOnce() -> Mixed) -> bool {
        match &mut self.collect {
            Collect::Count => {}
            Collect::Keys(keys) => keys.push(key()),
            Collect::Sum(total) => {
                let value = value();
                if value.is_null() || !total.add(&value) {
                    return true;
                }
            }
            Collect::Best(best) => {
                let value = value();
                if value.is_null() || !best.is_better(&value) {
                    return true;
                }
                best.value = Some(value);
                best.key = key();
            }
        }
        self.match_count += 1;
        self.limit > self.match_count
    }
}
