//! [`Subexpr`]: an expression of a query, which is an object of C++ layout.

use core::ptr::NonNull;

use super::*;
use crate::abi::array::vtable_fn;
use crate::cxx::StdStringObj;
use crate::parser::qe::compare::{compare_base_c1, C_SIZE};
use crate::parser::qe::ops::{operator_construct, OPR_SIZE};
use crate::parser::qe::sca::StateGuard;
use crate::parser::qe::sub::*;
use crate::parser::syntax::{CompareOp, Quantifier};
use crate::query_engine::{rd, wr};
use crate::query_expression::{vb_first, vb_size, NewGuard};
use crate::types::Mixed;

/// A `Subexpr` on the heap, which this owns.
pub(super) struct Subexpr(NonNull<u8>);

/// The address point of a vtable.
pub(super) fn vptr(vtable: *const [*const u8; 0]) -> *const u8 {
    vtable.cast::<u8>().wrapping_add(16)
}

/// Declares the classes that an expression can be cast to.
macro_rules! classes {
    ($($(#[$doc:meta])* $name:ident = $symbol:literal, $hint:literal;)*) => {
        #[derive(Clone, Copy)]
        pub(super) enum ExprClass { $($(#[$doc])* $name),* }

        impl ExprClass {
            /// The `type_info`, and the hint for `__dynamic_cast` that says if `Subexpr` is a base of the class (0) or
            /// not (-2).
            fn type_info(self) -> (*const u8, isize) {
                match self {
                    $(ExprClass::$name => {
                        extern "C" {
                            #[link_name = $symbol]
                            static TYPE_INFO: u8;
                        }
                        (&raw const TYPE_INFO, $hint)
                    })*
                }
            }
        }
    };
}
classes! {
    ObjPropertyBase = "_ZTIN5realm15ObjPropertyBaseE", -2;
    ColumnListBase = "_ZTIN5realm14ColumnListBaseE", -2;
    SubColumnBase = "_ZTIN5realm13SubColumnBaseE", -2;
    ValueBase = "_ZTIN5realm9ValueBaseE", -2;
    ValueOfType = "_ZTIN5realm5ValueINS_11TypeOfValueEEE", 0;
    ConstantMixedList = "_ZTIN5realm17ConstantMixedListE", 0;
    ColumnsLink = "_ZTIN5realm7ColumnsINS_4LinkEEE", 0;
    ColumnsString = "_ZTIN5realm7ColumnsINS_10StringDataEEE", 0;
    ColumnsBinary = "_ZTIN5realm7ColumnsINS_10BinaryDataEEE", 0;
    ColumnsMixed = "_ZTIN5realm7ColumnsINS_5MixedEEE", 0;
    ColumnsDictionary = "_ZTIN5realm7ColumnsINS_10DictionaryEEE", 0;
    ColumnsListMixed = "_ZTIN5realm7ColumnsINS_3LstINS_5MixedEEEEE", 0;
    ColumnsCollectionMixed = "_ZTIN5realm17ColumnsCollectionINS_5MixedEEE", 0;
}

/// `std::optional<ExpressionComparisonType>` as the functions of the expressions have it: the value, and whether there
/// is one in the upper byte.
pub(super) fn comparison_type(quantifier: Option<Quantifier>) -> u16 {
    quantifier.map_or(0, |quantifier| 0x100 | quantifier as u16)
}

/// The property of an expression of the class `ObjPropertyBase`.
pub(super) struct ObjProperty {
    pub(super) column: Option<i64>,
    /// Whether it is a property of linked objects.
    pub(super) has_links: bool,
    /// Whether it is an element in the property.
    pub(super) has_path: bool,
}

const OBJ_PROPERTY_LINKS: usize = 8;
const OBJ_PROPERTY_COLUMN: usize = 0xd8;

impl Subexpr {
    /// # Safety
    /// `expression` must be a `Subexpr` that `new` made, and that nothing else owns.
    pub(super) unsafe fn from_raw(expression: *mut u8) -> Self {
        Subexpr(NonNull::new(expression).expect("there is an expression"))
    }

    pub(super) fn into_raw(self) -> *mut u8 {
        core::mem::ManuallyDrop::new(self).0.as_ptr()
    }

    pub(super) fn as_ptr(&self) -> *mut u8 {
        self.0.as_ptr()
    }

    /// Makes an expression with `clone()` of another one, which `construct` makes in zeroed memory.
    ///
    /// # Safety
    /// `construct` must construct a `Subexpr` of no more than [`Prototype`]'s size at its argument.
    pub(super) unsafe fn clone_of(construct: impl FnOnce(*mut u8)) -> Self {
        let mut prototype = Prototype([0; 0x700]);
        let this = prototype.0.as_mut_ptr();
        construct(this);
        // SAFETY: there is an expression, whose first virtual function is its destructor. It stays in place.
        unsafe {
            let clone = Self::from_raw(s_clone(this));
            vtable_fn::<unsafe extern "C-unwind" fn(*mut u8)>(this, 0)(this);
            clone
        }
    }

    // --- The functions of a `Subexpr` ---

    /// `get_type()`
    pub(super) fn data_type(&self) -> i32 {
        // SAFETY: (all of these) the expression is alive.
        unsafe { s_get_type(self.as_ptr()) }
    }

    /// `get_mixed()`. A text in it is in the expression.
    pub(super) fn value(&self) -> Mixed {
        if self.values().is_some_and(<[_]>::is_empty) {
            // C++ reads the first value of a list that has none.
            return Mixed::NULL;
        }
        // SAFETY: as above.
        unsafe { s_get_mixed(self.as_ptr()) }
    }

    pub(super) fn has_single_value(&self) -> bool {
        // SAFETY: as above.
        unsafe { s_has_single_value(self.as_ptr()) }
    }

    pub(super) fn has_multiple_values(&self) -> bool {
        // SAFETY: as above.
        unsafe { s_has_multiple_values(self.as_ptr()) }
    }

    pub(super) fn has_constant_evaluation(&self) -> bool {
        // SAFETY: as above.
        unsafe { s_has_constant_evaluation(self.as_ptr()) }
    }

    /// `get_comparison_type()`
    pub(super) fn quantifier(&self) -> Option<Quantifier> {
        // SAFETY: as above.
        match unsafe { s_get_comparison_type(self.as_ptr()) } {
            0x100 => Some(Quantifier::Any),
            0x101 => Some(Quantifier::All),
            0x102 => Some(Quantifier::None),
            _ => None,
        }
    }

    /// `description(state)`
    pub(super) fn description(&self) -> Vec<u8> {
        let mut state = StateGuard([0; _]);
        let mut text = StdStringObj::new();
        // SAFETY: as above. This constructs the string, which stays in place.
        unsafe { text.construct(|text| s_description(text, self.as_ptr(), state.0.as_mut_ptr().cast())) }; // Throws
        text.string().as_bytes().to_vec()
    }

    // --- Classes ---

    /// `dynamic_cast<To*>(this)`
    pub(super) fn cast(&self, class: ExprClass) -> Option<*mut u8> {
        extern "C" {
            #[link_name = "_ZTIN5realm7SubexprE"]
            static SUBEXPR: u8;
            fn __dynamic_cast(object: *const u8, from: *const u8, to: *const u8, hint: isize) -> *mut u8;
        }
        let (type_info, hint) = class.type_info();
        // SAFETY: the object is a `Subexpr`, and these are the `type_info`s of classes.
        let object = unsafe { __dynamic_cast(self.as_ptr(), &raw const SUBEXPR, type_info, hint) };
        (!object.is_null()).then_some(object)
    }

    pub(super) fn is(&self, class: ExprClass) -> bool {
        self.cast(class).is_some()
    }

    /// `dynamic_cast<const ObjPropertyBase*>(this)`
    pub(super) fn obj_property(&self) -> Option<ObjProperty> {
        let property = self.cast(ExprClass::ObjPropertyBase)?;
        // SAFETY: the object has these fields. `has_path` is its first virtual function.
        unsafe {
            let column: i64 = rd(property, OBJ_PROPERTY_COLUMN);
            Some(ObjProperty {
                column: (column != crate::table::COLKEY_NULL).then_some(column),
                has_links: rd::<usize>(property, OBJ_PROPERTY_LINKS) != rd::<usize>(property, OBJ_PROPERTY_LINKS + 8),
                has_path: vtable_fn::<unsafe extern "C-unwind" fn(*const u8) -> bool>(property, 0)(property),
            })
        }
    }

    /// The values of a constant, or `None` if this is something else.
    pub(super) fn values(&self) -> Option<&[Mixed]> {
        let values = self.cast(ExprClass::ValueBase)?;
        // SAFETY: it is a `ValueBase`.
        if unsafe { vb_size(values) } == 0 {
            // It can have a null pointer.
            return Some(&[]);
        }
        // SAFETY: a `ValueBase` has this many values there, and does not change while this is borrowed.
        Some(unsafe { core::slice::from_raw_parts(vb_first(values).cast(), vb_size(values)) })
    }
}

impl Drop for Subexpr {
    fn drop(&mut self) {
        // SAFETY: this owns the expression.
        unsafe { s_delete(self.as_ptr()) }
    }
}

/// Room for an expression that is only made for its `clone()`.
#[repr(C, align(16))]
struct Prototype([u8; 0x700]);

// --- Expressions of others ---------------------------------------------------

macro_rules! vtable {
    ($symbol:literal) => {{
        extern "C" {
            #[link_name = $symbol]
            static VTABLE: [*const u8; 0];
        }
        $crate::parser::driver::subexpr::vptr(&raw const VTABLE)
    }};
}
pub(super) use vtable;

/// `Query(std::make_unique<Compare<Condition>>(left, right))`, with the condition for the operator. Without case, only
/// these operators have one: `==`, `!=`, `IN` and those for text.
pub(super) fn compare(op: CompareOp, case_sensitive: bool, left: Subexpr, right: Subexpr) -> Query {
    let vtable = match (op, case_sensitive) {
        (CompareOp::Equal | CompareOp::In, true) => vtable!("_ZTVN5realm7CompareINS_5EqualEEE"),
        (CompareOp::NotEqual, true) => vtable!("_ZTVN5realm7CompareINS_8NotEqualEEE"),
        (CompareOp::Equal | CompareOp::In, false) => vtable!("_ZTVN5realm7CompareINS_8EqualInsEEE"),
        (CompareOp::NotEqual, false) => vtable!("_ZTVN5realm7CompareINS_11NotEqualInsEEE"),
        (CompareOp::Greater, _) => vtable!("_ZTVN5realm7CompareINS_7GreaterEEE"),
        (CompareOp::Less, _) => vtable!("_ZTVN5realm7CompareINS_4LessEEE"),
        (CompareOp::GreaterEqual, _) => vtable!("_ZTVN5realm7CompareINS_12GreaterEqualEEE"),
        (CompareOp::LessEqual, _) => vtable!("_ZTVN5realm7CompareINS_9LessEqualEEE"),
        (CompareOp::BeginsWith, true) => vtable!("_ZTVN5realm7CompareINS_10BeginsWithEEE"),
        (CompareOp::EndsWith, true) => vtable!("_ZTVN5realm7CompareINS_8EndsWithEEE"),
        (CompareOp::Contains, true) => vtable!("_ZTVN5realm7CompareINS_8ContainsEEE"),
        (CompareOp::Like, true) => vtable!("_ZTVN5realm7CompareINS_4LikeEEE"),
        (CompareOp::BeginsWith, false) => vtable!("_ZTVN5realm7CompareINS_13BeginsWithInsEEE"),
        (CompareOp::EndsWith, false) => vtable!("_ZTVN5realm7CompareINS_11EndsWithInsEEE"),
        (CompareOp::Contains, false) => vtable!("_ZTVN5realm7CompareINS_11ContainsInsEEE"),
        (CompareOp::Like, false) => vtable!("_ZTVN5realm7CompareINS_7LikeInsEEE"),
        // C++ returns `Query()`.
        (CompareOp::Text, _) => return Query::default(),
    };
    let (mut left, mut right) = (left.into_raw(), right.into_raw());
    // SAFETY: the memory has the size of this class, whose vtable this is. It takes the operands, and the query takes it.
    unsafe {
        let this = NewGuard::new(C_SIZE);
        compare_base_c1(this.p, &mut left, &mut right); // Throws
        wr(this.p, 0, vtable);
        Query::of_expression(&mut this.release()) // Throws
    }
}

/// `std::make_unique<Operator<Op>>(left, right)`
pub(super) fn operation(op: u8, left: Subexpr, right: Subexpr) -> Subexpr {
    let vtable = match op {
        b'+' => vtable!("_ZTVN5realm8OperatorINS_4PlusEEE"),
        b'-' => vtable!("_ZTVN5realm8OperatorINS_5MinusEEE"),
        b'*' => vtable!("_ZTVN5realm8OperatorINS_3MulEEE"),
        b'/' => vtable!("_ZTVN5realm8OperatorINS_3DivEEE"),
        _ => unreachable!("the grammar has no other operator"),
    };
    // SAFETY: the memory has the size of this class, whose vtable this is. It takes the operands.
    unsafe {
        let this = NewGuard::new(OPR_SIZE);
        operator_construct(this.p, vtable, left.into_raw(), right.into_raw()); // Throws
        Subexpr::from_raw(this.release())
    }
}

/// `TrueExpression` or `FalseExpression`
pub(super) fn true_or_false(value: bool) -> Query {
    let vtable = match value {
        true => vtable!("_ZTVN5realm14TrueExpressionE"),
        false => vtable!("_ZTVN5realm15FalseExpressionE"),
    };
    // SAFETY: these classes have only the pointer to the vtable. The query takes the expression.
    unsafe {
        let this = NewGuard::new(8);
        wr(this.p, 0, vtable);
        Query::of_expression(&mut this.release()) // Throws
    }
}
