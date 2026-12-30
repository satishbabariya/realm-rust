//! `Compare<TCond>`: a condition between two expressions.

use super::*;
use crate::query::cond::{self, Cond as _};

/// The `TCond` of a `Compare<TCond>`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Condition {
    Equal,
    NotEqual,
    Greater,
    Less,
    GreaterEqual,
    LessEqual,
    EqualIns,
    NotEqualIns,
    BeginsWith,
    BeginsWithIns,
    EndsWith,
    EndsWithIns,
    Contains,
    ContainsIns,
    Like,
    LikeIns,
}

impl Condition {
    /// `TCond()(left, right)`
    fn test(self, left: &Mixed, right: &Mixed) -> bool {
        use Condition as C;
        // SAFETY: the strings and binaries of the values are those of the query or of the file, which are alive
        // while the query runs.
        unsafe {
            match self {
                C::Equal => cond::Equal::mixed(left, right),
                C::NotEqual => cond::NotEqual::mixed(left, right),
                C::Greater => cond::Greater::mixed(left, right),
                C::Less => cond::Less::mixed(left, right),
                C::GreaterEqual => cond::GreaterEqual::mixed(left, right),
                C::LessEqual => cond::LessEqual::mixed(left, right),
                C::EqualIns => cond::EqualIns::mixed(left, right),
                C::NotEqualIns => cond::NotEqualIns::mixed(left, right),
                C::BeginsWith => cond::BeginsWith::mixed(left, right),
                C::BeginsWithIns => cond::BeginsWithIns::mixed(left, right),
                C::EndsWith => cond::EndsWith::mixed(left, right),
                C::EndsWithIns => cond::EndsWithIns::mixed(left, right),
                C::Contains => cond::Contains::mixed(left, right),
                C::ContainsIns => cond::ContainsIns::mixed(left, right),
                C::Like => cond::Like::mixed(left, right),
                C::LikeIns => cond::LikeIns::mixed(left, right),
            }
        }
    }

    /// `TCond::description()`
    pub(crate) fn text(self) -> &'static [u8] {
        use Condition as C;
        match self {
            C::Equal => cond::Equal::DESC,
            C::NotEqual => cond::NotEqual::DESC,
            C::Greater => cond::Greater::DESC,
            C::Less => cond::Less::DESC,
            C::GreaterEqual => cond::GreaterEqual::DESC,
            C::LessEqual => cond::LessEqual::DESC,
            C::EqualIns => cond::EqualIns::DESC,
            C::NotEqualIns => cond::NotEqualIns::DESC,
            C::BeginsWith => cond::BeginsWith::DESC,
            C::BeginsWithIns => cond::BeginsWithIns::DESC,
            C::EndsWith => cond::EndsWith::DESC,
            C::EndsWithIns => cond::EndsWithIns::DESC,
            C::Contains => cond::Contains::DESC,
            C::ContainsIns => cond::ContainsIns::DESC,
            C::Like => cond::Like::DESC,
            C::LikeIns => cond::LikeIns::DESC,
        }
    }

    /// The string conditions, which have their arguments the other way around.
    fn is_string(self) -> bool {
        use Condition as C;
        matches!(
            self,
            C::BeginsWith | C::BeginsWithIns | C::EndsWith | C::EndsWithIns | C::Contains | C::ContainsIns | C::Like | C::LikeIns
        )
    }

    fn is_order(self) -> bool {
        matches!(self, Condition::Greater | Condition::GreaterEqual | Condition::Less | Condition::LessEqual)
    }
}

/// `ValueBase::compare<TCond>(left, right, left_cmp_type, right_cmp_type)`: the index of the first match, or
/// `NPOS`. It sorts the values of a side with more than two from a list, and can change them.
fn compare_values(
    cond: Condition,
    left: &mut Values,
    right: &mut Values,
    left_cmp_type: Option<Comparison>,
    right_cmp_type: Option<Comparison>,
) -> usize {
    let test = |a: &Mixed, b: &Mixed| cond.test(a, b);
    if !left.from_list && !right.from_list {
        // Compare values one-by-one (one value is one row; no link lists)
        let min = left.len().min(right.len());
        return (0..min).find(|&m| test(&left.get(m), &right.get(m))).unwrap_or(NPOS);
    }
    if left.from_list && right.from_list && left_cmp_type.is_none() && right_cmp_type.is_none() {
        // Both lists and no ANY, NONE, ALL specified - simple element by element comparison
        if left.len() != right.len() {
            return if cond == Condition::NotEqual { 0 } else { NPOS };
        }
        let all = (0..left.len()).all(|i| test(&left.get(i), &right.get(i)));
        return if all { 0 } else { NPOS };
    }
    let compare_left = left_cmp_type.unwrap_or(Comparison::Any);
    let compare_right = right_cmp_type.unwrap_or(Comparison::Any);
    let mut left_size = if left.from_list { left.len() } else { 1 };
    let mut right_size = if right.from_list { right.len() } else { 1 };

    if left_size > 2 && right_size > 2 {
        left.sort();
        right.sort();
        if cond == Condition::Equal {
            if compare_left != Comparison::None && compare_right == Comparison::Any {
                // Optimization with O(n) complexity
                let any = compare_left == Comparison::Any;
                let (mut l, mut r) = (0, 0);
                while r < right_size {
                    let (lv, rv) = (left.get(l), right.get(r));
                    if test(&lv, &rv) {
                        l += 1;
                        r += 1;
                        if any || l == left_size {
                            return 0;
                        }
                    } else if less(&lv, &rv) {
                        if any && l < left_size - 1 {
                            l += 1;
                        } else {
                            return NPOS;
                        }
                    } else {
                        r += 1;
                    }
                }
                return NPOS;
            }
        } else if cond.is_order() {
            // Only consider first and last
            let last = left.get(left_size - 1);
            left.as_mut_slice()[1] = last;
            left_size = 2;
            let last = right.get(right_size - 1);
            right.as_mut_slice()[1] = last;
            right_size = 2;
        } else {
            // remove duplicates to reduce comparison time in nested loops
            left_size = left.unique();
            right_size = right.unique();
        }
    }

    // `first` against each of `others`, with the quantifier of `others`.
    let matches = |first: &Mixed, others: &Values, size: usize, quantifier: Comparison, swap: bool| -> bool {
        for i in 0..size {
            let other = others.get(i);
            let hit = if swap { test(&other, first) } else { test(first, &other) };
            if hit {
                if quantifier == Comparison::Any {
                    return true;
                }
                if quantifier == Comparison::None {
                    return false; // one matched
                }
            } else if quantifier == Comparison::All {
                return false; // one didn't match
            }
        }
        quantifier == Comparison::None || quantifier == Comparison::All
    };
    // The string conditions have their arguments the other way around.
    let (outer, outer_size, outer_quantifier, inner, inner_size, inner_quantifier) = if cond.is_string() {
        (&*right, right_size, compare_right, &*left, left_size, compare_left)
    } else {
        (&*left, left_size, compare_left, &*right, right_size, compare_right)
    };
    for i in 0..outer_size {
        if matches(&outer.get(i), inner, inner_size, inner_quantifier, cond.is_string()) {
            if outer_quantifier == Comparison::Any {
                return 0;
            }
            if outer_quantifier == Comparison::None {
                return NPOS; // one matched
            }
        } else if outer_quantifier == Comparison::All {
            return NPOS; // one didn't match
        }
    }
    if outer_quantifier == Comparison::None || outer_quantifier == Comparison::All {
        return 0; // either none or all
    }
    NPOS
}

/// `Compare<TCond>` (with `CompareBase`)
pub(crate) struct Compare {
    cond: Condition,
    left: Box<dyn Subexpr>,
    right: Box<dyn Subexpr>,
    /// Whether a side is a constant, whose values are compared in place.
    left_const: bool,
    right_const: bool,
    cluster: Option<core::ptr::NonNull<Cluster>>,
    has_matches: bool,
    /// The objects that match, from a search index, in order.
    matches: Vec<i64>,
    index_get: core::cell::Cell<usize>,
    index_end: usize,
}

impl Clone for Compare {
    /// `CompareBase(const CompareBase&)` copies only the two sides.
    fn clone(&self) -> Self {
        Compare::new(self.cond, self.left.clone(), self.right.clone())
    }
}

fn is_const(side: &dyn Subexpr) -> bool {
    side.has_constant_evaluation() && side.as_values().is_some()
}

impl Compare {
    pub(crate) fn new(cond: Condition, left: Box<dyn Subexpr>, right: Box<dyn Subexpr>) -> Self {
        let (left_const, right_const) = (is_const(&*left), is_const(&*right));
        // Both can be: `property.@type` is a constant. C++ has an assertion against that only in debug builds.
        Compare {
            cond,
            left,
            right,
            left_const,
            right_const,
            cluster: None,
            has_matches: false,
            matches: Vec::new(),
            index_get: core::cell::Cell::new(0),
            index_end: 0,
        }
    }

    fn cluster(&self) -> &Cluster {
        // SAFETY: a query sets the cluster before it searches it, and the cluster stays in place while it does.
        unsafe { self.cluster.expect("set_cluster comes before find_first").as_ref() }
    }

    /// `find_first_with_matches(start, end)`
    fn find_first_with_matches(&self, start: usize, end: usize) -> usize {
        if self.index_end == 0 || start >= end {
            return NPOS;
        }
        let cluster = self.cluster();
        let first_key = cluster.key(start);
        let mut get = self.index_get.get();
        // Sequential lookup optimization: when the query isn't constrained to a LnkLst we'll get find_first()
        // requests in ascending order, so we can do a simple linear scan.
        let actual_key = if get < self.index_end && self.matches[get] <= first_key {
            let mut key = self.matches[get];
            // skip through keys which are in "earlier" leafs than the one selected by start..end:
            while first_key > key {
                get += 1;
                self.index_get.set(get);
                if get == self.index_end {
                    return NPOS;
                }
                key = self.matches[get];
            }
            key
        } else {
            // Otherwise if we get requests out of order we have to do a more expensive binary search
            match self.matches.get(self.matches.partition_point(|&key| key < first_key)) {
                Some(key) => *key,
                None => return NPOS,
            }
        };
        // if actual key is bigger than last key, it is not in this leaf
        let last_key = if start + 1 == end { first_key } else { cluster.key(end - 1) };
        if actual_key > last_key {
            return NPOS;
        }
        // key is known to be in this leaf, so find key whithin leaf keys
        assert!(actual_key as u64 >= cluster.offset());
        cluster.lower_bound_key((actual_key as u64).wrapping_sub(cluster.offset()))
    }
}

impl Expression for Compare {
    fn init(&mut self) -> f64 {
        let mut d_t = 50.0;
        if !(self.left.has_single_value() || self.right.has_single_value()) {
            return d_t;
        }
        d_t = 10.0;
        if self.cond != Condition::Equal {
            return d_t;
        }
        // If the property not being constant has a search index we can speed things up by finding all matches up
        // front.
        let (const_value, const_cmp_type, column) = if self.left.has_single_value() {
            (self.left.get_mixed(), self.left.get_comparison_type(), &self.right)
        } else {
            (self.right.get_mixed(), self.right.get_comparison_type(), &self.left)
        };
        if !(column.has_search_index()
            && !column.has_indexes_in_link_map()
            && column.get_comparison_type().unwrap_or(Comparison::Any) == Comparison::Any
            && const_cmp_type.unwrap_or(Comparison::Any) != Comparison::None)
        {
            return d_t;
        }
        let mut matches = if const_value.is_null() {
            // when checking for null across links, null links are considered matches, so we must compute the
            // slow matching even if there is an index.
            match self.right.as_property() {
                Some(prop) if !prop.links_exist() => column.find_all(Mixed::NULL), // Throws
                _ => return d_t,
            }
        } else {
            if column.get_type() != const_value.data_type() {
                // If the type we are looking for is not the same type as the target column, we cannot use the
                // index
                return d_t;
            }
            column.find_all(const_value) // Throws
        };
        matches.sort_unstable();
        matches.dedup();
        self.index_end = matches.len();
        self.matches = matches;
        self.has_matches = true;
        self.index_get.set(0);
        0.0
    }

    fn find_first(&mut self, mut start: usize, end: usize) -> usize {
        if self.has_matches {
            return self.find_first_with_matches(start, end);
        }
        let mut left_buf = Values::default();
        let mut right_buf = Values::default();
        let left_cmp_type = self.left.get_comparison_type();
        let right_cmp_type = self.right.get_comparison_type();
        let (left_const, right_const) = (self.left_const, self.right_const);
        while start < end {
            // In case of wildcard query strings, we will get a value for every collection matching the path. We
            // need to match those separately against the other value - which might also come in multiple instances.
            let mut right_index = Index::new(start);
            loop {
                let mut left_index = Index::new(start);
                if !right_const {
                    self.right.evaluate(&mut right_index, &mut right_buf); // Throws
                }
                loop {
                    if !left_const {
                        self.left.evaluate(&mut left_index, &mut left_buf); // Throws
                    }
                    let left = if left_const { self.left.as_values_mut().expect("a constant") } else { &mut left_buf };
                    let right = if right_const { self.right.as_values_mut().expect("a constant") } else { &mut right_buf };
                    let m = compare_values(self.cond, left, right, left_cmp_type, right_cmp_type);
                    if m != NPOS && m.wrapping_add(start) < end {
                        return start + m;
                    }
                    if !left_index.more() {
                        break;
                    }
                }
                if !right_index.more() {
                    break;
                }
            }
            let left = if left_const { self.left.as_values().expect("a constant") } else { &left_buf };
            let right = if right_const { self.right.as_values().expect("a constant") } else { &right_buf };
            let rows = if left.from_list || right.from_list { 1 } else { right.len().min(left.len()) };
            start += rows;
        }
        NPOS // no match
    }

    fn set_base_table(&mut self, table: TableRef) {
        self.left.set_base_table(table);
        self.right.set_base_table(table);
    }

    fn set_cluster(&mut self, cluster: &Cluster) {
        if self.has_matches {
            self.cluster = Some(core::ptr::NonNull::from(cluster));
        } else {
            self.left.set_cluster(cluster);
            self.right.set_cluster(cluster);
        }
    }

    fn collect_dependencies(&self, tables: &mut Vec<u32>) {
        self.left.collect_dependencies(tables);
        self.right.collect_dependencies(tables);
    }

    fn get_base_table(&self) -> TableRef {
        let l = self.left.get_base_table();
        let r = self.right.get_base_table();
        // All main tables in each subexpression of a query (table.columns() or table.link()) must be the same.
        assert!(l.table.is_null() || r.table.is_null() || l == r);
        if l.table.is_null() {
            r
        } else {
            l
        }
    }

    fn description(&self, state: &mut State) -> Vec<u8> {
        if self.cond.is_string() {
            // these string conditions have the arguments reversed but the order is important; ==, and != can be
            // reversed because they produce the same results both ways. GCC evaluates the arguments of the format
            // from the last one.
            let left = self.left.description(state); // Throws
            let right = self.right.description(state); // Throws
            [&right[..], b" ", self.cond.text(), b" ", &left[..]].concat()
        } else {
            state.set_target_table(self.right.get_target_table());
            let mut desc = self.left.description(state); // Throws
            desc.push(b' ');
            desc.extend_from_slice(self.cond.text());
            desc.push(b' ');
            state.set_target_table(self.left.get_target_table());
            desc.extend(self.right.description(state)); // Throws
            desc
        }
    }

    fn clone_box(&self) -> Box<dyn Expression> {
        Box::new(self.clone())
    }
}

/// `TrueExpression` (`truth`) and `FalseExpression`.
#[derive(Clone)]
pub(crate) struct Constant {
    truth: bool,
}

impl Constant {
    pub(crate) fn new(truth: bool) -> Self {
        Constant { truth }
    }
}

impl Expression for Constant {
    fn find_first(&mut self, start: usize, end: usize) -> usize {
        if self.truth {
            assert!(start <= end);
            if start != end {
                return start;
            }
        }
        NPOS
    }

    fn set_base_table(&mut self, _table: TableRef) {}

    fn set_cluster(&mut self, _cluster: &Cluster) {}

    fn get_base_table(&self) -> TableRef {
        TableRef::NULL
    }

    fn description(&self, _state: &mut State) -> Vec<u8> {
        let text: &[u8] = if self.truth { b"TRUEPREDICATE" } else { b"FALSEPREDICATE" };
        text.to_vec()
    }

    fn clone_box(&self) -> Box<dyn Expression> {
        Box::new(self.clone())
    }
}
