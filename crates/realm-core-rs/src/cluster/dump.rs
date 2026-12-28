//! `Cluster::dump_objects(int64_t key_offset, std::string lead) const`, which prints the objects
//! for a developer.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::MaybeUninit;
use core::slice;

use super::leaf::{Kind, LeafBuf};
use super::{leaf_kind, Cluster, FIRST_COLUMN};
use crate::abi::array::LocalArray;
use crate::array_fixed_bytes::{object_id, uuid};
use crate::cxx::with_string;
use crate::libstdcxx::StdString;
use crate::link_translator::printable_column_type;
use crate::mixed::ostream_mixed;
use crate::object_id::ObjectIdV;
use crate::query::arrays::decimal_get;
use crate::serializer::timestamp_text;
use crate::to_string::{printable_print, OStream};
use crate::table::{col_attrs, col_index, col_type, ATTR_LIST, COL_TYPE_INT};
use crate::types::{BinaryData, Mixed, Timestamp};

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

#[export_name = "_ZNK5realm7Cluster12dump_objectsElNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C-unwind" fn cluster_dump_objects(this: &Cluster, key_offset: i64, lead: &StdString) {
    let lead = lead.as_bytes();
    let len = this.len();
    OStream::with_cout(|out| {
        out.write(lead).write(b"leaf - size: ").ulong(len as u64).endl();
        if this.keys().is_none() {
            out.write(lead).write(b"compact form").endl();
        }
        for row in 0..len {
            let key = (this.key_value(row) as i64).wrapping_add(key_offset);
            out.write(lead).write(b"key: ").hex(key);
            for col in this.table().all_columns() {
                // SAFETY: the cluster has this row and the columns of its table.
                unsafe { dump_column(this, out, col, row) };
            }
            out.endl();
        }
    }) // Throws
}

/// Prints the value of one column.
///
/// # Safety
/// `this` must be a cluster as described above, which has this row and this column.
unsafe fn dump_column(this: &Cluster, out: &mut OStream, col: i64, row: usize) {
    // SAFETY: same contract. Each leaf has the class for its column, and lives as long as its buffer.
    unsafe {
        let alloc = this.array.allocator();
        let r#ref = this.array.get_ref(col_index(col) + FIRST_COLUMN);
        let kind = if col_attrs(col) & ATTR_LIST != 0 { Some(Kind::Ref) } else { leaf_kind(col) };
        let kind = match kind {
            Some(Kind::Backlink) => return,
            Some(Kind::TypedLink) | None => {
                out.write(b", Error");
                return;
            }
            Some(kind) => kind,
        };
        let mut buffer = LeafBuf::new();
        let leaf = buffer.construct(kind, alloc);
        leaf.set_spec(this.tree().as_ptr(), col_index(col) as u32);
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
                out.write(b", ").string_data((!value.is_null()).then(|| slice::from_raw_parts(value.data, value.size)));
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
                    out.write(timestamp_text(&value, &mut text).to_bytes());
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
        if col_type(col) == COL_TYPE_INT {
            let array = LocalArray::new(alloc);
            array.as_ptr().init_from_ref(r#ref);
            for ndx in 0..array.len() {
                out.long(array.get(ndx)).write(b", ");
            }
        } else {
            printable_print(&printable_column_type(col_type(col) as i64), out.as_mut_ptr(), 0);
        }
    }
}
