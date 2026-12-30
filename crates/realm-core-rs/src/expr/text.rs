//! The text of an expression: `description()` and the `SerialisationState` it is written with.

use super::link_map::LinkMap;
use super::Comparison;
use crate::serializer as ser;
use crate::table::Table;
use crate::to_string::with_built_string;
use crate::types::{data_type as dt, Mixed, TableRef};

/// Calls `construct` to build a `std::string`, and gives its bytes.
///
/// # Safety
/// `construct` must construct a `std::string` at its argument.
unsafe fn built(construct: impl FnOnce(*mut u8)) -> Vec<u8> {
    // SAFETY: same contract.
    unsafe { with_built_string(|ret| construct(ret.cast()), <[u8]>::to_vec) } // Throws
}

/// `util::serializer::SerialisationState`, which the query owns while it describes itself.
pub(crate) struct State(*mut u8);

impl State {
    /// # Safety
    /// `state` must be a live `SerialisationState` that nothing else uses while this is used.
    pub(crate) unsafe fn from_ptr(state: *mut u8) -> Self {
        State(state)
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        self.0
    }

    /// `get_column_name(table, col_key)`
    pub(crate) fn column_name(&mut self, table: &Table, col_key: i64) -> Vec<u8> {
        // SAFETY: the state is alive, and so is the table.
        unsafe { built(|ret| _ = ser::get_column_name(ret, self.0, table.own_ref(), col_key)) } // Throws
    }

    /// `get_variable_name(table)`
    pub(crate) fn variable_name(&mut self, table: TableRef) -> Vec<u8> {
        // SAFETY: as above.
        unsafe { built(|ret| _ = ser::get_variable_name(ret, self.0, table)) } // Throws
    }

    /// `describe_columns(link_map, target_col_key)`
    pub(crate) fn describe_columns(&mut self, link_map: &LinkMap, target_col_key: i64) -> Vec<u8> {
        let mut desc = self.prefixes().last().map(|prefix| prefix.to_vec()).unwrap_or_default();
        if link_map.links_exist() {
            if !desc.is_empty() {
                desc.extend(super::VALUE_SEPARATOR);
            }
            desc.extend(link_map.description(self)); // Throws
        }
        let target = link_map.target_table();
        if !target.table.is_null() && target_col_key != super::COLKEY_NULL {
            if !desc.is_empty() {
                desc.extend(super::VALUE_SEPARATOR);
            }
            // SAFETY: the tables of a link map are alive while the query is.
            desc.extend(self.column_name(unsafe { Table::from_ptr(target.table) }, target_col_key)); // Throws
        }
        desc
    }

    /// `describe_expression_type(type)`
    pub(crate) fn describe_expression_type(&self, comparison: Option<Comparison>) -> &'static [u8] {
        match comparison {
            None => b"",
            Some(Comparison::Any) => b"ANY ",
            Some(Comparison::All) => b"ALL ",
            Some(Comparison::None) => b"NONE ",
        }
    }

    fn raw(&self) -> &ser::SerialisationState {
        // SAFETY: the state is alive.
        unsafe { &*self.0.cast() }
    }

    /// `subquery_prefix_list`
    pub(crate) fn prefixes(&self) -> Vec<&[u8]> {
        self.raw().prefixes()
    }

    /// `subquery_prefix_list.push_back(prefix)`
    pub(crate) fn push_prefix(&mut self, prefix: &[u8]) {
        // SAFETY: the state is alive, and only this uses it.
        unsafe { (*self.0.cast::<ser::SerialisationState>()).push_prefix(prefix) } // Throws
    }

    /// `subquery_prefix_list.pop_back()`
    pub(crate) fn pop_prefix(&mut self) {
        // SAFETY: as above.
        unsafe { (*self.0.cast::<ser::SerialisationState>()).pop_prefix() }
    }

    pub(crate) fn target_table(&self) -> TableRef {
        // SAFETY: the state is alive, and has a table there.
        unsafe { self.0.add(crate::abi::layout::SerialisationState_target_table).cast::<TableRef>().read() }
    }

    pub(crate) fn set_target_table(&mut self, table: TableRef) {
        // SAFETY: as above.
        unsafe { self.0.add(crate::abi::layout::SerialisationState_target_table).cast::<TableRef>().write(table) }
    }

    pub(crate) fn group(&self) -> *mut u8 {
        // SAFETY: as above.
        unsafe { self.0.add(crate::abi::layout::SerialisationState_group).cast::<*mut u8>().read() }
    }
}

/// `print_value(ObjLink, state.group)`
pub(crate) fn print_link(key: i64, table_key: u32, state: &State) -> Vec<u8> {
    // SAFETY: the group of the state is null or alive.
    unsafe { built(|ret| _ = ser::print_value_obj_link(ret, key, u64::from(table_key), state.group())) } // Throws
}

/// `print_value(Mixed)`: `operator<<`.
pub(crate) fn print_mixed(value: &Mixed) -> Vec<u8> {
    crate::ostream::OStream::text_of(|out| crate::printable::Print::print(value, out))
}

/// How a `Value<T>` prints its values.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Printer {
    /// `print_value(val.get<T>())` for the type `T` of the value.
    Typed,
    /// `Value<Mixed>`: a typed link with the group, else `operator<<`.
    Mixed,
    /// `Value<ObjKey>`: a link to the target table of the state, if there is one.
    ObjKey,
    /// `Value<TypeOfValue>`
    TypeOfValue,
}

/// `Value<T>::value_to_string(ndx, state)`
pub(crate) fn value_to_string(value: &Mixed, printer: Printer, state: &State) -> Vec<u8> {
    if value.is_null() {
        return b"NULL".to_vec();
    }
    match printer {
        Printer::TypeOfValue => {
            // SAFETY: (all of these) the payload is of the type that is printed. A string or a binary is that of
            // the expression, or of the file, which is alive.
            unsafe { built(|ret| _ = ser::print_value_type_of_value(ret, value.int_val())) }
        }
        Printer::ObjKey => {
            let target = state.target_table();
            if target.table.is_null() {
                // SAFETY: as above.
                unsafe { built(|ret| _ = ser::print_value_obj_key(ret, value.int_val())) }
            } else {
                // SAFETY: the target table of the state is alive.
                let table_key = unsafe { Table::from_ptr(target.table) }.key();
                print_link(value.int_val(), table_key, state)
            }
        }
        Printer::Mixed if value.is_type(dt::TYPED_LINK) => {
            let link = value.link();
            print_link(link.key, link.table, state)
        }
        Printer::Mixed => print_mixed(value),
        Printer::Typed => print_typed(value, state),
    }
}

/// `print_value(val.get<T>())`, where `T` is the type of the value.
fn print_typed(value: &Mixed, state: &State) -> Vec<u8> {
    let [a, b] = value.payload();
    // SAFETY: as in `value_to_string`.
    unsafe {
        match value.data_type() {
            dt::INT => value.int_val().to_string().into_bytes(),
            dt::BOOL => built(|ret| _ = ser::print_value_bool(ret, i32::from(a != 0))),
            dt::FLOAT => built(|ret| _ = ser::print_value_float(ret, f32::from_bits(a as u32))),
            dt::DOUBLE => built(|ret| _ = ser::print_value_double(ret, f64::from_bits(a))),
            dt::STRING => built(|ret| _ = ser::print_value_string(ret, a as *const u8, b as usize)),
            dt::BINARY => built(|ret| _ = ser::print_value_binary(ret, a as *const u8, b as usize)),
            dt::TIMESTAMP => built(|ret| _ = ser::print_value_timestamp(ret, a, b)),
            dt::OBJECT_ID => built(|ret| _ = ser::print_value_object_id(ret, a, b)),
            dt::UUID => built(|ret| _ = ser::print_value_uuid(ret, a, b)),
            dt::DECIMAL => built(|ret| _ = crate::decimal128::to_string(ret, &value.decimal_val())),
            dt::LINK => built(|ret| _ = ser::print_value_obj_key(ret, value.int_val())),
            dt::TYPED_LINK => {
                let link = value.link();
                print_link(link.key, link.table, state)
            }
            super::geo::TYPE_GEOSPATIAL => {
                // SAFETY: a geospatial value points to the shape of its constant, which is alive.
                let geo = &*(a as *const crate::geospatial::Geospatial);
                crate::ostream::OStream::text_of(|out| geo.print(out)) // Throws
            }
            _ => print_mixed(value),
        }
    }
}

/// A local `SerialisationState`, which destroys its list of prefixes.
struct LocalState([u64; crate::abi::layout::SerialisationState_SIZE / 8]);

impl Drop for LocalState {
    fn drop(&mut self) {
        use crate::abi::layout as L;
        // SAFETY: the vector of prefixes is empty, or holds the strings that the state pushed. The buffer is only
        // used by the state.
        unsafe {
            let list = &mut *self.0.as_mut_ptr().cast::<u8>().add(L::SerialisationState_subquery_prefix_list).cast::<crate::query_engine::CxxVec<32>>();
            let mut p = list.begin;
            while p != list.end {
                crate::unicode::std_string_dispose(p);
                p = p.add(32);
            }
            list.free_storage();
        }
    }
}

/// Runs `f` with `SerialisationState(group)`: a state with no prefixes and no target table.
pub(crate) fn with_empty_state<R>(group: *mut u8, f: impl FnOnce(&mut State) -> R) -> R {
    use crate::abi::layout as L;
    let mut local = LocalState([0; L::SerialisationState_SIZE / 8]);
    local.0[L::SerialisationState_group / 8] = group as u64;
    // SAFETY: zeroed, the buffer is a state with an empty vector, the group and the null table ref.
    let mut state = unsafe { State::from_ptr(local.0.as_mut_ptr().cast()) };
    f(&mut state) // Throws
}
