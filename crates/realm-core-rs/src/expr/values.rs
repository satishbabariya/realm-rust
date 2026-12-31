//! `ValueBase`: the values that an expression gives for one object (or for a run of objects).

use crate::table::aggregates::{mixed_double, mixed_float};
use crate::types::Mixed;

/// `ValueBase`. The values are `Mixed`s, which can point to text in the file or in the expression that made them.
#[derive(Clone)]
pub(crate) struct Values {
    /// If true, all values come from a collection (or from links) of one object. If false, value `i` is the value
    /// of object `i` of a run.
    pub(crate) from_list: bool,
    sorted: bool,
    /// The data is in the file, in the expression that made the values, or in an argument of the query. None of these changes while an
    /// expression is evaluated.
    values: Vec<Mixed<'static>>,
}

/// The value for [`Values::values`].
fn keep(value: Mixed) -> Mixed<'static> {
    // SAFETY: the data stays where it is as long as the values are used, as said there.
    unsafe { value.outliving() }
}

impl Default for Values {
    /// `ValueBase()`: one null value.
    fn default() -> Self {
        Values { from_list: false, sorted: false, values: vec![Mixed::NULL] }
    }
}

impl Values {
    /// `ValueBase(value)`
    pub(crate) fn of(value: Mixed) -> Self {
        Values { from_list: false, sorted: false, values: vec![keep(value)] }
    }

    /// Makes this one null value again. It keeps its memory for the next values.
    pub(crate) fn reset(&mut self) {
        self.values.clear();
        self.init(false, 1);
    }

    /// `init(from_link_list, nb_values)`. Values that are kept from before stay; new ones are null.
    pub(crate) fn init(&mut self, from_list: bool, size: usize) {
        self.from_list = from_list;
        self.sorted = false;
        self.values.resize(size, Mixed::NULL);
    }

    /// `init_for_links(only_unary_links, size)`
    pub(crate) fn init_for_links(&mut self, only_unary_links: bool, size: usize) {
        if only_unary_links {
            debug_assert!(size <= 1);
            self.init(false, 1);
            self.set_null(0);
        } else {
            self.init(true, size);
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.values.len()
    }

    pub(crate) fn as_slice(&self) -> &[Mixed<'_>] {
        &self.values
    }

    pub(crate) fn as_mut_slice(&mut self) -> &mut [Mixed<'static>] {
        &mut self.values
    }

    pub(crate) fn get(&self, i: usize) -> Mixed<'static> {
        self.values[i]
    }

    /// The first value. A list with no values gives null, where C++ reads past its end.
    pub(crate) fn first(&self) -> Mixed<'static> {
        self.values.first().copied().unwrap_or(Mixed::NULL)
    }

    pub(crate) fn set_null(&mut self, i: usize) {
        self.values[i] = Mixed::NULL;
    }

    /// `set(i, Mixed)`
    pub(crate) fn set(&mut self, i: usize, value: Mixed) {
        self.values[i] = keep(value);
    }

    /// Adds a value at the end.
    pub(crate) fn push(&mut self, value: Mixed) {
        self.values.push(keep(value));
    }

    /// `set<T>(i, value)` for a typed value: a float or double null (the NaN of `null::is_null_float`) becomes null.
    pub(crate) fn set_typed(&mut self, i: usize, value: Mixed) {
        self.values[i] = keep(normalize(value));
    }

    /// Adds a typed value at the end, as [`set_typed`](Self::set_typed) sets it.
    pub(crate) fn push_typed(&mut self, value: Mixed) {
        self.values.push(keep(normalize(value)));
    }

    /// `operator=`: the values of another.
    pub(crate) fn assign(&mut self, other: &Values) {
        self.init(other.from_list, other.len());
        self.values.copy_from_slice(&other.values);
    }

    /// `sort()`: `std::sort` with `Mixed::operator<`. The order of equal values is the one of libstdc++, because
    /// values of different types can be equal.
    pub(crate) fn sort(&mut self) {
        if !self.sorted {
            crate::std_sort::sort(&mut self.values, |a: &Mixed, b: &Mixed| crate::expr::less(a, b));
            self.sorted = true;
        }
    }

    /// `std::unique(begin, end) - begin`, as libstdc++ does it.
    pub(crate) fn unique(&mut self) -> usize {
        let values = &mut self.values[..];
        let n = values.len();
        let Some(i) = (0..n.saturating_sub(1)).find(|&i| crate::expr::equal(&values[i], &values[i + 1])) else {
            return n;
        };
        let mut dest = i;
        for j in i + 2..n {
            if !crate::expr::equal(&values[dest], &values[j]) {
                dest += 1;
                values[dest] = values[j];
            }
        }
        dest + 1
    }
}

/// The float and double nulls are particular NaNs, which a `ValueBase` keeps as null.
fn normalize(value: Mixed<'_>) -> Mixed<'_> {
    match value {
        Mixed::Float(value) => mixed_float(value),
        Mixed::Double(value) => mixed_double(value),
        _ => value,
    }
}
