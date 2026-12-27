//! `Cluster::dump_objects(int64_t key_offset, std::string lead) const`, which prints the objects
//! for a developer.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::MaybeUninit;

use super::*;
use crate::array_fixed_bytes::{object_id, uuid};
use crate::cxx::with_string;
use crate::libstdcxx::StdString;
use crate::link_translator::printable_column_type;
use crate::mixed::ostream_mixed;
use crate::object_id::ObjectIdV;
use crate::query::arrays::decimal_get;
use crate::serializer::timestamp_to_string;
use crate::to_string::{printable_print, OStream};
use crate::types::{BinaryData, Timestamp};

/// `out << value`
///
/// # Safety
/// The data of the value must be readable.
unsafe fn write_mixed(out: &mut OStream, value: &Mixed) {
    // SAFETY: same contract.
    unsafe { ostream_mixed(out.as_mut_ptr(), value) }; // Throws
}

/// Prints a separator, and the value if there is one.
fn write_or_null<T>(out: &mut OStream, value: Option<T>, write: impl FnOnce(&mut OStream, T)) {
    match value {
        None => {
            out.write(b", null"); // Throws
        }
        Some(value) => write(out.write(b", "), value), // Throws
    }
}

fn not_null(value: Mixed) -> Option<Mixed> {
    (value.m_type != 0).then_some(value)
}

/// `out << string`, with a temporary `std::string` as in C++.
fn write_string(out: &mut OStream, value: &[u8]) {
    with_string(value, |value| {
        out.write(value.as_bytes());
    }) // Throws
}

/// `out << BinaryData`
fn write_binary(out: &mut OStream, value: BinaryData) {
    if value.is_null() {
        out.write(b"null");
    } else {
        out.write(b"BinaryData(").pointer(value.data).write(b", ").ulong(value.size as u64).write(b")");
    }
}

/// # Safety
/// `this` must be an attached `Cluster` that does not change during the call, and `lead` a string.
#[export_name = "_ZNK5realm7Cluster12dump_objectsElNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn cluster_dump_objects(this: *const u8, key_offset: i64, lead: &StdString) {
    let lead = lead.as_bytes();
    // SAFETY: same contract.
    let (len, has_keys) = unsafe { (cluster_node_size(this), keys_attached(this)) };
    OStream::with_cout(|out| {
        out.write(lead).write(b"leaf - size: ").ulong(len as u64).endl();
        if !has_keys {
            out.write(lead).write(b"compact form").endl();
        }
        for row in 0..len {
            // SAFETY: same contract. The cluster has this row and the columns of its table.
            unsafe {
                let key = (keys_get(this, row) as i64).wrapping_add(key_offset);
                out.write(lead).write(b"key: ").hex(key);
                for_each_column(owning_table(this), |col| dump_column(this, out, col, row));
            }
            out.endl();
        }
    }) // Throws
}

/// Prints the value of one column.
///
/// # Safety
/// `this` must be a cluster as described above, which has this row and this column.
unsafe fn dump_column(this: *const u8, out: &mut OStream, col: i64, row: usize) {
    // SAFETY: same contract. Each leaf has the class for its column, and lives as long as its buffer.
    unsafe {
        let alloc = alloc_of(this);
        let r#ref = arr(this).get(col_idx(col) + S_FIRST_COL_INDEX) as usize;
        let is_nullable = col_attrs(col) & ATTR_NULLABLE != 0;
        let is_list = col_attrs(col) & ATTR_LIST != 0;
        let kind = match col_type(col) {
            _ if is_list => Kind::Ref,
            CT_INT if is_nullable => Kind::IntNull,
            CT_INT => Kind::Int,
            CT_BOOL => Kind::BoolNull,
            CT_FLOAT => Kind::Float,
            CT_DOUBLE => Kind::Double,
            CT_STRING => Kind::String,
            CT_BINARY => Kind::Binary,
            CT_MIXED => Kind::Mixed,
            CT_TIMESTAMP => Kind::Timestamp,
            CT_DECIMAL => Kind::Decimal,
            CT_OBJECTID => Kind::ObjectIdNull,
            CT_UUID => Kind::UuidNull,
            CT_LINK => Kind::Key,
            CT_BACKLINK => return,
            _ => {
                out.write(b", Error");
                return;
            }
        };
        let mut buffer = LeafBuf::new();
        let leaf = buffer.construct(kind, alloc);
        if matches!(kind, Kind::String) {
            leaf.set_spec(tree_top(this), col_idx(col) as u32);
        }
        leaf.init_from_ref(r#ref);
        // Throws
        match kind {
            Kind::Ref => {
                out.write(b", {");
                dump_list(alloc, out, col, leaf.array().get(row) as usize);
                out.write(b"}");
            }
            Kind::IntNull => write_or_null(out, leaf.nullable_ints().get(row), |out, value| {
                out.long(value);
            }),
            Kind::Int => {
                out.write(b", ").long(leaf.array().get(row));
            }
            Kind::BoolNull => {
                out.write(match leaf.array().get(row) {
                    0 => b", false",
                    3 => b", null",
                    _ => b", true",
                });
            }
            Kind::Float => write_or_null(out, leaf.floats().get_nullable(row), |out, value| {
                out.double(f64::from(value));
            }),
            Kind::Double => write_or_null(out, leaf.doubles().get_nullable(row), |out, value| {
                out.double(value);
            }),
            Kind::String => {
                let value = crate::array_string::get(leaf.as_ptr(), row);
                out.write(b", ").string_data((!value.is_null()).then(|| value.bytes()));
            }
            Kind::Binary => write_binary(out.write(b", "), crate::array_binary::get(leaf.as_ptr(), row)),
            Kind::Mixed => {
                let mut value = Mixed::NULL;
                crate::array_mixed::get(&mut value, leaf.as_ptr(), row);
                write_mixed(out.write(b", "), &value);
            }
            Kind::Timestamp => {
                let (seconds, nanoseconds) = leaf.timestamps();
                write_or_null(out, seconds.get(row), |out, seconds| {
                    let value = Timestamp { seconds, nanoseconds: nanoseconds.get(row) as i32, is_null: false };
                    let mut text = [0; 32];
                    let text = timestamp_to_string((&raw const value).cast(), &mut text);
                    out.write(core::ffi::CStr::from_ptr(text.cast()).to_bytes());
                });
            }
            Kind::Decimal => {
                let value = decimal_get(leaf.as_ptr(), row);
                write_or_null(out, (!value.is_null()).then_some(value), |out, value| {
                    write_string(out, value.to_text().as_bytes());
                });
            }
            Kind::ObjectIdNull => {
                let mut value = MaybeUninit::uninit();
                object_id::null_get_any(value.as_mut_ptr(), leaf.as_ptr(), row);
                write_or_null(out, not_null(value.assume_init()), |out, value| {
                    let id: &ObjectIdV = &*value.w.as_ptr().cast();
                    write_string(out, &id.format());
                });
            }
            Kind::UuidNull => {
                let mut value = MaybeUninit::uninit();
                uuid::null_get_any(value.as_mut_ptr(), leaf.as_ptr(), row);
                write_or_null(out, not_null(value.assume_init()), |out, value| write_mixed(out, &value));
            }
            // The leaf stores the key plus one.
            Kind::Key => {
                out.write(b", ObjKey(").long(leaf.array().get(row).wrapping_sub(1)).write(b")");
            }
            _ => unreachable!("no column type has this kind of leaf"),
        }
    }
}

/// Prints the elements of a list of integers, or the type of the elements of another list.
///
/// # Safety
/// `ref` must be 0 or that of such a list.
unsafe fn dump_list(alloc: *const u8, out: &mut OStream, col: i64, r#ref: usize) {
    if r#ref == 0 {
        return;
    }
    // SAFETY: same contract.
    unsafe {
        // Throws
        if col_type(col) == CT_INT {
            let mut array = crate::abi::array::stack_array(alloc);
            let array = array.ptr();
            array.init_from_ref(r#ref);
            for ndx in 0..array.size() {
                out.long(array.get(ndx)).write(b", ");
            }
        } else {
            printable_print(&printable_column_type(col_type(col) as i64), out.as_mut_ptr(), 0);
        }
    }
}
