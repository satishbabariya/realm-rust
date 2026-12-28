//! The aggregates of a view: min, max, sum, avg and count.

use super::{TableView, NULL_KEY};
use crate::abi::decimal::Decimal128;
use crate::bpt::export;
use crate::decimal128::div_usize;
use crate::mixed::{accumulate_numeric_to, cmp};
use crate::obj::Obj;
use crate::table::aggregates::{is_scalar, mixed_decimal, mixed_double, mixed_float, mixed_timestamp, Extreme};
use crate::table::{
    col_type, COL_TYPE_DECIMAL, COL_TYPE_DOUBLE, COL_TYPE_FLOAT, COL_TYPE_INT, COL_TYPE_MIXED, COL_TYPE_TIMESTAMP,
};
use crate::types::{data_type, Mixed, OptMixed, Timestamp};

/// `valid_for_agg(value)`, for a value that is not null. Only a column of floating point numbers has NaNs that
/// don't count: those in a column of mixed values do.
fn counts(col_type: i32, value: &Mixed) -> bool {
    match (col_type, value.data_type()) {
        (COL_TYPE_FLOAT | COL_TYPE_DOUBLE, _) => !value.to_f64().is_nan(),
        (_, data_type::DECIMAL) => !value.decimal_val().is_nan(),
        _ => true,
    }
}

impl TableView {
    /// Runs `f` with each object of the view that still exists.
    fn for_each_object(&self, mut f: impl FnMut(&Obj)) {
        for key in self.keys.iter().filter(|key| *key != NULL_KEY) {
            // Throws
            if let Some(object) = self.find(key).filter(Obj::is_valid) {
                f(&object);
            }
        }
    }

    /// Runs `f` with each value of the column that counts, and the key of its object.
    fn for_each_value(&self, col_key: i64, mut f: impl FnMut(Mixed, i64)) {
        self.for_each_object(|object| {
            // Throws
            if object.is_null(col_key) {
                return;
            }
            let value = object.value(col_key); // Throws
            if !value.is_null() && counts(col_type(col_key), &value) {
                f(value, object.key);
            }
        });
    }

    /// The smallest or largest value and the key of the first object that has it, if the column is of a type
    /// that has them.
    fn extreme(&self, col_key: i64, extreme: Extreme) -> Option<(Mixed, i64)> {
        if !matches!(
            col_type(col_key),
            COL_TYPE_INT | COL_TYPE_FLOAT | COL_TYPE_DOUBLE | COL_TYPE_TIMESTAMP | COL_TYPE_DECIMAL | COL_TYPE_MIXED
        ) {
            return None;
        }
        let mut best = (Mixed::NULL, NULL_KEY);
        self.for_each_value(col_key, |value, key| {
            // SAFETY: the strings are in the database.
            let order = unsafe { cmp(&value, &best.0) };
            let is_better = if extreme == Extreme::Max { order.is_gt() } else { order.is_lt() };
            if best.0.is_null() || is_better {
                best = (value, key);
            }
        });
        Some(best)
    }

    /// The sum of the values as `double`, and how many there are.
    fn double_sum(&self, col_key: i64) -> (f64, usize) {
        let mut sum = (0.0, 0);
        self.for_each_value(col_key, |value, _| sum = (sum.0 + value.to_f64(), sum.1 + 1)); // Throws
        sum
    }

    /// The sum of the numbers as `Decimal128`, and how many there are.
    fn decimal_sum(&self, col_key: i64) -> (Decimal128, usize) {
        let mut sum = (Decimal128::new(), 0);
        self.for_each_value(col_key, |value, _| sum.1 += usize::from(accumulate_numeric_to(&value, &mut sum.0)));
        sum
    }

    /// `min(column, return_key)` or `max(column, return_key)`
    fn min_or_max(&self, col_key: i64, extreme: Extreme, return_key: Option<&mut i64>) -> OptMixed {
        // Throws
        if !is_scalar(self.table(), col_key) {
            return None.into();
        }
        let best = self.extreme(col_key, extreme); // Throws
        if let (Some(return_key), Some((_, key))) = (return_key, best) {
            *return_key = key;
        }
        best.map(|(value, _)| value).into()
    }

    /// `sum(column)`
    fn sum(&self, col_key: i64) -> OptMixed {
        // Throws
        if !is_scalar(self.table(), col_key) {
            return None.into();
        }
        // Throws
        let sum = match col_type(col_key) {
            COL_TYPE_INT => {
                let mut sum = 0_i64;
                self.for_each_value(col_key, |value, _| sum = sum.wrapping_add(value.int_val()));
                Mixed::from_int(sum)
            }
            COL_TYPE_FLOAT | COL_TYPE_DOUBLE => mixed_double(self.double_sum(col_key).0),
            COL_TYPE_DECIMAL | COL_TYPE_MIXED => mixed_decimal(&self.decimal_sum(col_key).0),
            _ => return None.into(),
        };
        Some(sum).into()
    }

    /// `avg(column, value_count)`
    fn average(&self, col_key: i64, value_count: Option<&mut usize>) -> OptMixed {
        // Throws
        if !is_scalar(self.table(), col_key) {
            return None.into();
        }
        // Throws
        let (average, count) = match col_type(col_key) {
            COL_TYPE_INT | COL_TYPE_FLOAT | COL_TYPE_DOUBLE => {
                let (sum, count) = self.double_sum(col_key);
                (mixed_double(sum / count as f64), count)
            }
            COL_TYPE_DECIMAL | COL_TYPE_MIXED => {
                let (sum, count) = self.decimal_sum(col_key);
                (mixed_decimal(&div_usize(&sum, count.max(1))), count)
            }
            _ => return None.into(),
        };
        if let Some(value_count) = value_count {
            *value_count = count;
        }
        Some(if count == 0 { Mixed::NULL } else { average }).into()
    }

    /// The number of objects with this value in the column.
    fn count(&self, col_key: i64, target: &Mixed) -> usize {
        let mut count = 0;
        self.for_each_object(|object| {
            let value = object.value(col_key); // Throws
            // SAFETY: the strings are in the database, or from the caller.
            count += usize::from(unsafe { cmp(&value, target) }.is_eq());
        });
        count
    }
}

/// `std::optional<Mixed> TableView::min(ColKey, ObjKey*) const`
#[export_name = "_ZNK5realm9TableView3minENS_6ColKeyEPNS_6ObjKeyE"]
pub extern "C-unwind" fn min(this: &TableView, col_key: i64, return_key: Option<&mut i64>) -> OptMixed {
    this.min_or_max(col_key, Extreme::Min, return_key) // Throws
}

/// `std::optional<Mixed> TableView::max(ColKey, ObjKey*) const`
#[export_name = "_ZNK5realm9TableView3maxENS_6ColKeyEPNS_6ObjKeyE"]
pub extern "C-unwind" fn max(this: &TableView, col_key: i64, return_key: Option<&mut i64>) -> OptMixed {
    this.min_or_max(col_key, Extreme::Max, return_key) // Throws
}

/// `std::optional<Mixed> TableView::sum(ColKey) const`
#[export_name = "_ZNK5realm9TableView3sumENS_6ColKeyE"]
pub extern "C-unwind" fn sum(this: &TableView, col_key: i64) -> OptMixed {
    this.sum(col_key) // Throws
}

/// `std::optional<Mixed> TableView::avg(ColKey, size_t*) const`
#[export_name = "_ZNK5realm9TableView3avgENS_6ColKeyEPm"]
pub extern "C-unwind" fn avg(this: &TableView, col_key: i64, value_count: Option<&mut usize>) -> OptMixed {
    this.average(col_key, value_count) // Throws
}

export!("_ZNK5realm9TableView9count_intENS_6ColKeyEl", fn(this: &TableView, col_key: i64, target: i64) -> usize {
    this.count(col_key, &Mixed::from_int(target)) // Throws
});
// A NaN is not equal to any value.
export!("_ZNK5realm9TableView11count_floatENS_6ColKeyEf", fn(this: &TableView, col_key: i64, target: f32) -> usize {
    if target.is_nan() { 0 } else { this.count(col_key, &mixed_float(target)) } // Throws
});
export!("_ZNK5realm9TableView12count_doubleENS_6ColKeyEd", fn(this: &TableView, col_key: i64, target: f64) -> usize {
    if target.is_nan() { 0 } else { this.count(col_key, &mixed_double(target)) } // Throws
});
export!("_ZNK5realm9TableView15count_timestampENS_6ColKeyENS_9TimestampE",
    fn(this: &TableView, col_key: i64, target: Timestamp) -> usize {
        this.count(col_key, &mixed_timestamp(&target)) // Throws
    }
);
export!("_ZNK5realm9TableView13count_decimalENS_6ColKeyENS_10Decimal128E",
    fn(this: &TableView, col_key: i64, target: Decimal128) -> usize {
        this.count(col_key, &mixed_decimal(&target)) // Throws
    }
);
export!("_ZNK5realm9TableView11count_mixedENS_6ColKeyENS_5MixedE",
    fn(this: &TableView, col_key: i64, target: Mixed) -> usize {
        this.count(col_key, &target) // Throws
    }
);
