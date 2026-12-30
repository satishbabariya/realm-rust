//! Port of `realm/util/serializer.cpp`: the text forms used by query descriptions (`util::serializer::print_value<T>`,
//! the names of columns and variables of a `SerialisationState`) and `Timestamp::to_string`.

#![forbid(unsafe_code)]

use core::ffi::CStr;
use std::io::Write;

use crate::abi::layout as L;
use crate::group::Group;
use crate::object_id::ObjectIdV;
use crate::printable::Print;
use crate::table::objects::{find_backlink_origin, get_class_name, get_name};
use crate::table::{Table, COLKEY_NULL};
use crate::throw::{throw, Class};
use crate::to_string::OStream;
use crate::types::{ObjLink, TableRef, Timestamp};
use crate::uuid::UuidV;

// --- Timestamp::to_string ------------------------------------------------------

/// `julian_to_date` (Fliegel & Van Flandern), in its `uint64_t` arithmetic.
fn julian_to_date(jd: i32) -> (i32, i32, i32) {
    let mut l = (jd.wrapping_add(68569)) as i64 as u64;
    let n = l.wrapping_mul(4) / 146097;
    l = l.wrapping_sub(n.wrapping_mul(146097).wrapping_add(3) / 4);
    let i = l.wrapping_add(1).wrapping_mul(4000) / 1461001;
    l = l.wrapping_sub(i.wrapping_mul(1461) / 4).wrapping_add(31);
    let j = l.wrapping_mul(80) / 2447;
    let d = l.wrapping_sub(j.wrapping_mul(2447) / 80) as i32;
    l = j / 11;
    let m = j.wrapping_add(2).wrapping_sub(l.wrapping_mul(12)) as i32;
    let y = n.wrapping_sub(49).wrapping_mul(100).wrapping_add(i).wrapping_add(l) as i32;
    (y, m, d)
}

/// Writes a date and time in pieces.
struct DateText<'a> {
    buffer: &'a mut [u8; 32],
    len: usize,
}

impl DateText<'_> {
    fn put(&mut self, c: u8) {
        self.buffer[self.len] = c;
        self.len += 1;
    }

    /// `out_dec`: `width` decimal digits of `val` (the low ones), with the
    /// `(val * 6554) >> 16` division by ten.
    fn digits(&mut self, mut val: u32, width: usize) {
        for digit in self.buffer[self.len..][..width].iter_mut().rev() {
            let div10 = val.wrapping_mul(6554) >> 16;
            *digit = (val.wrapping_sub(div10.wrapping_mul(10)) as u8).wrapping_add(b'0');
            val = div10;
        }
        self.len += width;
    }
}

/// `Timestamp::to_string(buffer)`
pub(crate) fn timestamp_text<'a>(timestamp: &Timestamp, buffer: &'a mut [u8; 32]) -> &'a CStr {
    const DAY: i64 = 24 * 60 * 60;
    const EPOCH_JULIAN_DAYS: i64 = 2440588;
    if timestamp.is_null {
        return c"null";
    }
    let (mut seconds, mut nano) = (timestamp.seconds, timestamp.nanoseconds);
    if nano < 0 {
        nano += 1_000_000_000;
        seconds = seconds.wrapping_sub(1);
    }
    let days = seconds.div_euclid(DAY);
    let julian_days = days.wrapping_add(EPOCH_JULIAN_DAYS) as i32;
    let seconds_in_day = seconds.rem_euclid(DAY) as u32;
    let (year, month, day) = julian_to_date(julian_days);

    *buffer = [0; 32];
    let mut text = DateText { buffer, len: 0 };
    if year < 0 {
        text.put(b'-');
    }
    text.digits(year.unsigned_abs(), 4);
    text.put(b'-');
    text.digits(month as u32, 2);
    text.put(b'-');
    text.digits(day as u32, 2);
    text.put(b' ');
    text.digits(seconds_in_day / 3600, 2);
    text.put(b':');
    text.digits(seconds_in_day / 60 % 60, 2);
    text.put(b':');
    text.digits(seconds_in_day % 60, 2);
    let DateText { buffer, len } = text;
    if nano != 0 {
        // The last byte stays zero, as with `snprintf`. A fraction that does not fit is cut off.
        let _ = write!(&mut buffer[len..31], ".{nano:09}");
    }
    CStr::from_bytes_until_nul(buffer).unwrap_or_default()
}

// --- print_value ---------------------------------------------------------------

/// `print_value<BinaryData>`
pub(crate) fn print_value_binary(data: Option<&[u8]>) -> Vec<u8> {
    match data {
        None => b"NULL".to_vec(),
        Some(_) => [b"binary(", &*print_value_string(data), b")"].concat(),
    }
}

/// `print_value<bool>`
pub(crate) fn print_value_bool(value: bool) -> &'static [u8] {
    if value { b"true" } else { b"false" }
}

/// `print_with_nan_check<T>`: a NaN with its sign, else the number with so many digits.
fn print_with_nan_check(value: f64, precision: usize) -> Vec<u8> {
    if value.is_nan() {
        return if value.is_sign_negative() { b"-nan".to_vec() } else { b"nan".to_vec() };
    }
    OStream::text_of(|out| {
        out.set_precision(precision);
        out.double(value);
    })
}

/// `print_value<float>`
pub(crate) fn print_value_float(value: f32) -> Vec<u8> {
    // A NaN keeps its sign when it is made a double.
    print_with_nan_check(f64::from(value), 9)
}

/// `print_value<double>`
pub(crate) fn print_value_double(value: f64) -> Vec<u8> {
    print_with_nan_check(value, 17)
}

/// `contains_invalids(data)`
fn contains_invalids(data: &[u8]) -> bool {
    const WHITELIST: &[u8] = b" {|}~:;<=>?@!#$%&()*+,-./[]^_`";
    let mut rest = data.iter();
    while let Some(&c) = rest.next() {
        let len = crate::unicode::sequence_length(i32::from(c as i8));
        let is_valid = if len == 1 {
            c.is_ascii_alphanumeric() || WHITELIST.contains(&c)
        } else {
            (1..len).all(|_| rest.next().is_some_and(|c| c & 0x80 != 0))
        };
        if !is_valid {
            return true;
        }
    }
    false
}

/// `print_value<StringData>`: `"text"`, or `B64"..."` when the text holds
/// anything outside alphanumerics, the whitelist and well-formed UTF-8.
pub(crate) fn print_value_string(data: Option<&[u8]>) -> Vec<u8> {
    let Some(bytes) = data else { return b"NULL".to_vec() };
    if !contains_invalids(bytes) {
        return [b"\"", bytes, b"\""].concat();
    }
    let mut encoded = vec![0; 4 * bytes.len().div_ceil(3)];
    crate::base64::encode(bytes, &mut encoded);
    [b"B64\"", &*encoded, b"\""].concat()
}

/// `print_value<Timestamp>` of one that is not null: `T<seconds>:<nanoseconds>`
pub(crate) fn print_value_timestamp((seconds, nanoseconds): (i64, i32)) -> Vec<u8> {
    format!("T{seconds}:{nanoseconds}").into_bytes()
}

/// `print_value<ObjectId>`
pub(crate) fn print_value_object_id(id: &ObjectIdV) -> Vec<u8> {
    [b"oid(", &id.format()[..], b")"].concat()
}

/// `print_value<ObjKey>`: `"NULL"` or `O<value>`
pub(crate) fn print_value_obj_key(key: i64) -> Vec<u8> {
    if key == L::ObjKey_null_value { b"NULL".to_vec() } else { format!("O{key}").into_bytes() }
}

/// `print_value(ObjLink, Group*)`: `"NULL"`; `obj("<table>",<pk>)` when the
/// target table has a primary key and the object exists; else `L<table>:<key>`.
pub(crate) fn print_value_obj_link(link: ObjLink, group: Option<&Group>) -> Vec<u8> {
    if !link.truthy() {
        return b"NULL".to_vec();
    }
    let table = group.map(|group| group.attached_table(link.table)); // Throws
    let with_key = table.filter(|table| table.primary_key_col() != COLKEY_NULL);
    let Some((table, object)) = with_key.and_then(|table| Some((table, table.clusters.find(link.key)?))) else {
        return format!("L{}:{}", link.table, link.key).into_bytes();
    };
    let primary_key = object.value(table.primary_key_col()); // Throws
    OStream::text_of(|out| {
        out.write(b"obj(").write(&print_value_string(Some(get_name(table)))).write(b",");
        primary_key.print(out); // Throws
        out.put(b')');
    })
}

/// `throw StaleAccessor("Stale transaction")`
#[cold]
pub(crate) fn throw_stale_accessor() -> ! {
    throw(Class::StaleAccessor, crate::error_codes::code::StaleAccessor, b"Stale transaction")
}

/// `print_value<UUID>`
pub(crate) fn print_value_uuid(uuid: &UuidV) -> Vec<u8> {
    [b"uuid(", &uuid.format()[..], b")"].concat()
}

/// `print_value<TypeOfValue>`: the names of the types, in quotes.
pub(crate) fn print_value_type_of_value(attributes: i64) -> Vec<u8> {
    [b"\"", &*crate::query_value::type_names(attributes), b"\""].concat()
}

// --- SerialisationState ---------------------------------------------------------

/// `realm::util::serializer::SerialisationState`
pub(crate) struct SerialisationState<'g> {
    /// The names of the variables of the subqueries that the text is in.
    prefixes: Vec<Vec<u8>>,
    /// The group of the links in the text.
    group: Option<&'g Group>,
    /// The table of the links that a comparison is about. Only the expressions use it.
    target_table: TableRef,
}

impl<'g> SerialisationState<'g> {
    /// `SerialisationState(group)`
    pub(crate) fn new(group: Option<&'g Group>) -> Self {
        SerialisationState { prefixes: Vec::new(), group, target_table: TableRef::NULL }
    }

    pub(crate) fn push_prefix(&mut self, prefix: &[u8]) {
        self.prefixes.push(prefix.to_vec());
    }

    pub(crate) fn pop_prefix(&mut self) {
        self.prefixes.pop();
    }

    /// The name of the variable of the innermost subquery.
    pub(crate) fn prefix(&self) -> Option<&[u8]> {
        self.prefixes.last().map(Vec::as_slice)
    }

    pub(crate) fn group(&self) -> Option<&'g Group> {
        self.group
    }

    pub(crate) fn target_table(&self) -> TableRef {
        self.target_table
    }

    pub(crate) fn set_target_table(&mut self, table: TableRef) {
        self.target_table = table;
    }

    /// `get_variable_name(table)`: the first of `$x, $y, $z, $a, ..., $w, $xx, ...` that is neither a prefix in use
    /// nor the name of a column.
    pub(crate) fn variable_name(&self, table: TableRef) -> Vec<u8> {
        const START: u8 = b'x';
        let mut name = vec![b'$', START];
        loop {
            // Throws
            if !self.prefixes.contains(&name) && table.table().column_key(&name) == COLKEY_NULL {
                return name;
            }
            let last = name.last_mut().expect("the name is not empty");
            *last = if *last == b'z' { b'a' } else { *last + 1 };
            if *last == START {
                name.push(START);
            }
        }
    }

    /// `describe_column(table, col_key)`
    pub(crate) fn describe_column(&self, table: TableRef, col_key: i64) -> Vec<u8> {
        if table.is_null() || col_key == COLKEY_NULL {
            return Vec::new();
        }
        let mut text = Vec::new();
        if let Some(prefix) = self.prefix() {
            text.extend_from_slice(prefix);
            text.push(b'.');
        }
        text.extend(column_name(table.table(), col_key)); // Throws
        text
    }
}

/// `SerialisationState::get_column_name(table, col_key)`: a backlink column is
/// `@links.<origin class>.<origin column>`; otherwise the column name with its whitespace escaped.
pub(crate) fn column_name(table: &Table, col_key: i64) -> Vec<u8> {
    if col_key == COLKEY_NULL {
        return Vec::new();
    }
    if crate::obj::col_type(col_key) == u64::from(L::ColType_BackLink) {
        let origin = find_backlink_origin(table, col_key); // Throws
        let (origin, origin_col) = origin.get().expect("a backlink column has an origin");
        let origin = origin.table(); // Throws
        return [b"@links.", get_class_name(origin), b".", &column_name(origin, origin_col)].concat(); // Throws
    }
    escape_whitespace(table.column_name(col_key))
}

/// Puts a backslash before every whitespace character. Tab, CR and LF also become `t`, `r`, `n`.
fn escape_whitespace(name: &[u8]) -> Vec<u8> {
    let mut text = Vec::with_capacity(name.len());
    for &c in name {
        match c {
            b' ' => text.extend(b"\\ "),
            b'\t' => text.extend(b"\\t"),
            b'\r' => text.extend(b"\\r"),
            b'\n' => text.extend(b"\\n"),
            _ => text.push(c),
        }
    }
    text
}
