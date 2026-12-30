//! `Realm::create_key_path_array`: finds the columns that key paths such as `children.*.name` stand for.
//!
//! A `*` stands for all properties of a class, so one key path can become more than one here.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::{offset_of, size_of};

use super::{schema, throw_invalid_argument_fmt, transaction};
use crate::db::p_bytes;
use crate::libstdcxx::{StdString, StdVec};
use crate::object_store::deep_change_checker::{KeyPath, KeyPathArray};
use crate::object_store::object_schema::{property_for_name_const, property_for_public_name_const};
use crate::object_store::object_store::table_for_object_type;
use crate::object_store::schema as layout;
use crate::table::columns::get_opposite_column;
use crate::table::Table;
use crate::types::StringData;

/// `PropertyType`: the type is in the lower bits.
const TYPE_OBJECT: u16 = 7;
const TYPE_LINKING_OBJECTS: u16 = 8;
const TYPE_MASK: u16 = 0xfc3f;

/// `Property`
#[repr(C)]
struct Property {
    name: StdString,
    public_name: StdString,
    property_type: u16,
    /// The class of the objects that it links to.
    object_type: StdString,
    /// The property that has the links, if this one has the objects that link to its object.
    link_origin_property_name: StdString,
    flags: [bool; 3],
    column_key: i64,
}
const _: () = {
    assert!(offset_of!(Property, name) == layout::P_NAME && offset_of!(Property, public_name) == layout::P_PUBLIC_NAME);
    assert!(offset_of!(Property, property_type) == layout::P_TYPE);
    assert!(offset_of!(Property, object_type) == layout::P_OBJECT_TYPE);
    assert!(offset_of!(Property, link_origin_property_name) == layout::P_LINK_ORIGIN);
    assert!(offset_of!(Property, flags) == layout::P_IS_PRIMARY);
    assert!(offset_of!(Property, column_key) == layout::P_COLUMN_KEY && size_of::<Property>() == layout::PROPERTY_SIZE);
};

/// `ObjectSchema`
#[repr(C)]
struct Class {
    name: StdString,
    persisted_properties: StdVec<Property>,
    computed_properties: StdVec<Property>,
    primary_key: StdString,
    table_key: u32,
    table_type: u8,
    alias: StdString,
}
const _: () = {
    assert!(offset_of!(Class, name) == layout::OS_NAME && offset_of!(Class, persisted_properties) == layout::OS_PERSISTED);
    assert!(offset_of!(Class, computed_properties) == layout::OS_COMPUTED);
    assert!(offset_of!(Class, primary_key) == layout::OS_PRIMARY_KEY && offset_of!(Class, table_key) == layout::OS_TABLE_KEY);
    assert!(offset_of!(Class, table_type) == layout::OS_TABLE_TYPE);
    assert!(offset_of!(Class, alias) == layout::OS_ALIAS && size_of::<Class>() == layout::OS_SIZE);
};

impl Class {
    fn as_ptr(&self) -> *const u8 {
        (&raw const *self).cast()
    }

    fn property(&self, name: &[u8]) -> Option<&Property> {
        // SAFETY: this is an `ObjectSchema`, and the result is null or one of its properties.
        unsafe { property_for_name_const(self.as_ptr(), name.as_ptr(), name.len()).cast::<Property>().as_ref() }
    }

    fn public_property(&self, name: &[u8]) -> Option<&Property> {
        // SAFETY: as above.
        unsafe { property_for_public_name_const(self.as_ptr(), name.as_ptr(), name.len()).cast::<Property>().as_ref() }
    }
}

/// `PropId`: a property in the tree of those that a key path stands for.
struct Node<'a> {
    column: (u32, i64),
    property: &'a Property,
    /// The class of the objects that it links to, if it does.
    target: Option<&'a Class>,
    children: Vec<Node<'a>>,
    /// Whether the key path has its name, and not a `*`.
    is_mandatory: bool,
}

impl Node<'_> {
    /// Adds a key path to `result` for each leaf below this. `path` has the columns before this one.
    fn expand(&self, path: &mut KeyPath, result: &mut KeyPathArray) {
        path.push(self.column);
        if self.children.is_empty() {
            result.push(path.clone());
        }
        self.children.iter().for_each(|child| child.expand(path, result));
        path.pop();
    }
}

/// `KeyPathResolver`
struct Resolver<'a> {
    group: *mut u8,
    classes: &'a [Class],
    full_path: &'a [u8],
}

impl<'a> Resolver<'a> {
    /// The tree node for this property of `class`.
    fn node(&self, class: &Class, property: &'a Property, is_mandatory: bool) -> Node<'a> {
        let is_type = |wanted| (property.property_type ^ wanted) & TYPE_MASK == 0;
        let mut column = property.column_key;
        let mut target = None;
        if is_type(TYPE_OBJECT) || is_type(TYPE_LINKING_OBJECTS) {
            let name = property.object_type.as_bytes();
            target = self.classes.iter().find(|class| class.name.as_bytes() == name);
        }
        if let Some(target) = target.filter(|_| is_type(TYPE_LINKING_OBJECTS)) {
            let origin = target.property(property.link_origin_property_name.as_bytes());
            let origin = origin.expect("the schema was validated").column_key;
            // SAFETY: the group is that of the realm, which has a table for each class of its schema.
            column = unsafe {
                let table = table_for_object_type(self.group, StringData::of(target.name.as_bytes())); // Throws
                get_opposite_column(Table::from_ref(&table), origin)
            };
        }
        Node { column: (class.table_key, column), property, target, children: Vec::new(), is_mandatory }
    }

    /// The nodes that `path` stands for in this class, without those where the rest of the path does not fit. If the
    /// path is mandatory it throws when there is no such property.
    fn resolve_in(&self, class: &'a Class, path: &[u8], is_mandatory: bool) -> Vec<Node<'a>> {
        let (mut nodes, rest) = if let Some(rest) = path.strip_prefix(b"*") {
            let properties = class.persisted_properties.as_slice().iter().chain(class.computed_properties.as_slice());
            (properties.map(|property| self.node(class, property, false)).collect::<Vec<_>>(), rest) // Throws
        } else {
            let (name, rest) = path.split_at(path.iter().position(|c| *c == b'.').unwrap_or(path.len()));
            match class.public_property(name) {
                Some(property) => (vec![self.node(class, property, true)], rest), // Throws
                None if is_mandatory => throw_invalid_argument_fmt(
                    c"Property '%1' in KeyPath '%2' is not a valid property in %3.",
                    &[p_bytes(name), p_bytes(self.full_path), p_bytes(class.name.as_bytes())],
                ),
                None => return Vec::new(),
            }
        };
        if let Some(rest) = rest.strip_prefix(b".") {
            nodes.retain_mut(|node| self.resolve_below(node, rest)); // Throws
        }
        nodes
    }

    /// Finds the children of `node`. The result is false if the path does not fit there.
    fn resolve_below(&self, node: &mut Node<'a>, path: &[u8]) -> bool {
        if let Some(target) = node.target {
            node.children = self.resolve_in(target, path, node.is_mandatory); // Throws
            return !node.children.is_empty();
        }
        if node.is_mandatory {
            throw_invalid_argument_fmt(
                c"Property '%1' in KeyPath '%2' is not a collection of objects or an object reference, so it cannot be used as an intermediate keypath element.",
                &[p_bytes(node.property.public_name.as_bytes()), p_bytes(self.full_path)],
            );
        }
        // Check if the rest of the path is stars. If not, we should exclude this property
        path.split(|c| *c == b'.').all(|element| element == b"*")
    }
}

/// `create_key_path_array(table_key, key_paths)`. Throws if a key path does not fit.
///
/// # Safety
/// `realm` must be a `Realm`.
pub(crate) unsafe fn create_key_path_array(realm: *mut u8, table_key: u32, key_paths: &[&[u8]]) -> KeyPathArray {
    let mut result = KeyPathArray::new();
    for full_path in key_paths {
        // SAFETY: same contract. The schema of a realm is a vector of classes, which is not changed here.
        let (group, classes) = unsafe { (transaction(realm), &*schema(realm).cast::<StdVec<Class>>()) }; // Throws
        let resolver = Resolver { group, classes: classes.as_slice(), full_path };
        let class = resolver.classes.iter().find(|class| class.table_key == table_key);
        // Build property tree
        let nodes = class.map_or_else(Vec::new, |class| resolver.resolve_in(class, full_path, true)); // Throws
        if nodes.is_empty() {
            throw_invalid_argument_fmt(c"'%1' does not resolve in any valid key paths.", &[p_bytes(full_path)]);
        }
        // Expand tree into separate lines
        nodes.iter().for_each(|node| node.expand(&mut KeyPath::new(), &mut result));
    }
    result
}
