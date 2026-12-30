//! `Operator<oper>` (`+ - * /`), `SizeOperator<T>` (`.@size`) and `TypeOfValueOperator<T>` (`.@type`).

use super::*;
use crate::types::data_type as dt;

/// The `oper` of an `Operator`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Arithmetic {
    Plus,
    Minus,
    Mul,
    Div,
}

impl Arithmetic {
    fn apply(self, a: &Mixed, b: &Mixed) -> Mixed<'static> {
        match self {
            Arithmetic::Plus => crate::mixed::add(a, b),
            Arithmetic::Minus => crate::mixed::sub(a, b),
            Arithmetic::Mul => crate::mixed::mul(a, b),
            Arithmetic::Div => crate::mixed::div(a, b),
        }
    }

    fn text(self) -> &'static [u8] {
        match self {
            Arithmetic::Plus => b"+",
            Arithmetic::Minus => b"-",
            Arithmetic::Mul => b"*",
            Arithmetic::Div => b"/",
        }
    }
}

/// `Operator<oper>`: `left oper right`, for each pair of values.
#[derive(Clone)]
pub(crate) struct Operator {
    oper: Arithmetic,
    left: Box<dyn Subexpr>,
    right: Box<dyn Subexpr>,
    left_is_const: bool,
    right_is_const: bool,
    /// Its data is in one of the two operands.
    const_value: Mixed<'static>,
}

impl Operator {
    pub(crate) fn new(oper: Arithmetic, left: Box<dyn Subexpr>, right: Box<dyn Subexpr>) -> Self {
        let left_is_const = left.has_single_value();
        let right_is_const = right.has_single_value();
        let const_value = match (left_is_const, right_is_const) {
            (true, _) => left.get_mixed(),
            (_, true) => right.get_mixed(),
            _ => Mixed::NULL,
        };
        // SAFETY: the data is that of the operand, which this has.
        let const_value = unsafe { const_value.outliving() };
        Operator { oper, left, right, left_is_const, right_is_const, const_value }
    }

    /// `ValueBase::fun<oper>(left, right)`
    fn fun(&self, left: &Values, right: &Values, result: &mut Values) {
        let o = |a: &Mixed, b: &Mixed| self.oper.apply(a, b);
        match (left.from_list, right.from_list) {
            (false, false) => {
                // One value is one row: no links.
                let min = left.len().min(right.len());
                result.init(false, min);
                for i in 0..min {
                    result.set(i, o(&left.get(i), &right.get(i)));
                }
            }
            (true, true) => crate::obj::throw_logic_error(
                crate::error_codes::code::InvalidQuery,
                b"Operations involving two lists are not supported",
            ),
            (false, true) => {
                result.init(true, right.len());
                let left_value = left.get(0);
                for i in 0..right.len() {
                    result.set(i, o(&left_value, &right.get(i)));
                }
            }
            (true, false) => {
                result.init(true, left.len());
                let right_value = right.get(0);
                for i in 0..left.len() {
                    result.set(i, o(&left.get(i), &right_value));
                }
            }
        }
    }
}

impl Subexpr for Operator {
    fn clone_box(&self) -> Box<dyn Subexpr> {
        Box::new(self.clone())
    }

    fn set_base_table(&mut self, table: TableRef) {
        self.left.set_base_table(table);
        self.right.set_base_table(table);
    }

    fn description(&self, state: &mut State) -> Vec<u8> {
        let mut desc = b"(".to_vec();
        desc.extend(self.left.description(state)); // Throws
        desc.push(b' ');
        desc.extend_from_slice(self.oper.text());
        desc.push(b' ');
        desc.extend(self.right.description(state)); // Throws
        desc.push(b')');
        desc
    }

    fn set_cluster(&mut self, cluster: &Cluster) {
        self.left.set_cluster(cluster);
        self.right.set_cluster(cluster);
    }

    fn get_base_table(&self) -> TableRef {
        let l = self.left.get_base_table();
        let r = self.right.get_base_table();
        // Queries do not support multiple different tables; all tables must be the same.
        assert!(l.table.is_null() || r.table.is_null() || l == r);
        if l.table.is_null() {
            r
        } else {
            l
        }
    }

    fn get_type(&self) -> i32 {
        self.left.get_type()
    }

    fn evaluate(&mut self, index: &mut Index, destination: &mut Values) {
        let mut result = Values::default();
        let mut left = Values::default();
        let mut right = Values::default();
        if self.left_is_const {
            self.right.evaluate(index, &mut right); // Throws
            result.init(right.from_list, right.len());
            for i in 0..right.len() {
                result.set(i, self.oper.apply(&self.const_value, &right.get(i)));
            }
        } else if self.right_is_const {
            self.left.evaluate(index, &mut left); // Throws
            result.init(left.from_list, left.len());
            for i in 0..left.len() {
                result.set(i, self.oper.apply(&left.get(i), &self.const_value));
            }
        } else {
            self.left.evaluate(index, &mut left); // Throws
            self.right.evaluate(index, &mut right); // Throws
            self.fun(&left, &right, &mut result); // Throws
        }
        destination.assign(&result);
    }

    fn get_comparison_type(&self) -> Option<Comparison> {
        if !self.left_is_const {
            self.left.get_comparison_type()
        } else if !self.right_is_const {
            self.right.get_comparison_type()
        } else {
            None
        }
    }
}

/// The `T` of a `SizeOperator<T>`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SizeOf {
    /// `int64_t`: the operand is the size of a list already.
    Int,
    /// `Mixed`: of a string, binary, list or dictionary.
    Mixed,
    /// `StringData` or `BinaryData`
    Data,
}

/// The size of the list or dictionary of a `Mixed`, with `ref`, as the collection of an object of `table`.
fn nested_size(table: TableRef, r#ref: usize, list: bool) -> usize {
    // SAFETY: the base table of an expression that is evaluated is alive, and the ref that of a collection in its file.
    let parent = unsafe { crate::dictionary::json::DummyParent::new(table, r#ref) }; // Throws
    if list {
        crate::lst::mixed::LstMixed::with_parent(&parent, 0, |list| list.len()) // Throws
    } else {
        crate::dictionary::Dictionary::with_parent(&parent, 0, crate::dictionary::Dictionary::len) // Throws
    }
}

/// `SizeOperator<T>`
#[derive(Clone)]
pub(crate) struct SizeOperator {
    of: SizeOf,
    expr: Box<dyn Subexpr>,
}

impl SizeOperator {
    pub(crate) fn new(of: SizeOf, expr: Box<dyn Subexpr>) -> Self {
        SizeOperator { of, expr }
    }
}

impl Subexpr for SizeOperator {
    fn clone_box(&self) -> Box<dyn Subexpr> {
        Box::new(self.clone())
    }

    fn set_base_table(&mut self, table: TableRef) {
        self.expr.set_base_table(table);
    }

    fn description(&self, state: &mut State) -> Vec<u8> {
        let mut desc = self.expr.description(state); // Throws
        desc.extend_from_slice(VALUE_SEPARATOR);
        desc.extend_from_slice(b"@size");
        desc
    }

    fn set_cluster(&mut self, cluster: &Cluster) {
        self.expr.set_cluster(cluster);
    }

    fn get_base_table(&self) -> TableRef {
        self.expr.get_base_table()
    }

    fn get_type(&self) -> i32 {
        dt::INT
    }

    fn evaluate(&mut self, index: &mut Index, destination: &mut Values) {
        let mut v = Values::default();
        self.expr.evaluate(index, &mut v); // Throws
        destination.init(v.from_list, v.len());
        for (i, elem) in v.as_slice().iter().enumerate() {
            let size = |n: u64| Mixed::from_int(n as i64);
            match self.of {
                SizeOf::Int => destination.set(i, *elem),
                SizeOf::Data => {
                    // `get<StringData>()` and `get<BinaryData>()` are null for a null value.
                    if elem.is_null() || elem.payload()[0] == 0 {
                        destination.set_null(i);
                    } else {
                        destination.set(i, size(elem.payload()[1]));
                    }
                }
                SizeOf::Mixed => match elem.data_type() {
                    _ if elem.is_null() => destination.set_null(i),
                    dt::STRING | dt::BINARY => destination.set(i, size(elem.payload()[1])),
                    dt::LIST => {
                        let n = nested_size(self.expr.get_base_table(), elem.payload()[0] as usize, true); // Throws
                        destination.set(i, size(n as u64));
                    }
                    dt::DICTIONARY => {
                        let n = nested_size(self.expr.get_base_table(), elem.payload()[0] as usize, false); // Throws
                        destination.set(i, size(n as u64));
                    }
                    _ => {}
                },
            }
        }
    }
}

/// `TypeOfValueOperator<T>`: `.@type`.
#[derive(Clone)]
pub(crate) struct TypeOfValueOperator {
    expr: Box<dyn Subexpr>,
}

impl TypeOfValueOperator {
    pub(crate) fn new(expr: Box<dyn Subexpr>) -> Self {
        TypeOfValueOperator { expr }
    }
}

impl Subexpr for TypeOfValueOperator {
    fn clone_box(&self) -> Box<dyn Subexpr> {
        Box::new(self.clone())
    }

    fn set_base_table(&mut self, table: TableRef) {
        self.expr.set_base_table(table);
    }

    fn description(&self, state: &mut State) -> Vec<u8> {
        let mut desc = self.expr.description(state); // Throws
        desc.extend_from_slice(VALUE_SEPARATOR);
        desc.extend_from_slice(b"@type");
        desc
    }

    fn set_cluster(&mut self, cluster: &Cluster) {
        self.expr.set_cluster(cluster);
    }

    fn get_base_table(&self) -> TableRef {
        self.expr.get_base_table()
    }

    fn get_type(&self) -> i32 {
        super::value::TYPE_TYPE_OF_VALUE
    }

    fn evaluate(&mut self, index: &mut Index, destination: &mut Values) {
        let mut v = Values::default();
        self.expr.evaluate(index, &mut v); // Throws
        destination.init(v.from_list, v.len());
        for (i, elem) in v.as_slice().iter().enumerate() {
            let attributes = crate::query_value::attributes_of(elem);
            destination.set(i, Mixed::new(super::value::TYPE_TYPE_OF_VALUE, [attributes as u64, 0]));
        }
    }

    fn get_comparison_type(&self) -> Option<Comparison> {
        self.expr.get_comparison_type()
    }
}
