//! `Database::create_key_path_array`: finds the columns that key paths such as `children.*.name` stand for.
//!
//! A `*` stands for all properties of a class, so one key path can become more than one here.

#![forbid(unsafe_code)]

use super::Database;
use crate::db::p_bytes;
use crate::error_codes::code;
use crate::group::Group;
use crate::object_store::deep_change_checker::{KeyPath, KeyPathArray};
use crate::object_store::object_schema::{ObjectSchema, Property, PropertyType};
use crate::object_store::object_store::find_table;
use crate::object_store::schema::Schema;
use crate::table::columns::get_opposite_column;
use crate::throw::{throw_format, Class};

/// `PropId`: a property in the tree of those that a key path stands for.
struct Node<'a> {
    column: (u32, i64),
    property: &'a Property,
    /// The class of the objects that it links to, if it does.
    target: Option<&'a ObjectSchema>,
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
    group: &'a Group,
    schema: &'a Schema,
    full_path: &'a [u8],
}

impl<'a> Resolver<'a> {
    /// The tree node for this property of `class`.
    fn node(&self, class: &ObjectSchema, property: &'a Property, is_mandatory: bool) -> Node<'a> {
        let is_type = |wanted| property.property_type.is(wanted);
        let mut column = property.column_key;
        let mut target = None;
        if is_type(PropertyType::OBJECT) || is_type(PropertyType::LINKING_OBJECTS) {
            target = self.schema.find(&property.object_type);
        }
        if let Some(target) = target.filter(|_| is_type(PropertyType::LINKING_OBJECTS)) {
            let origin = target.property(&property.link_origin_property_name).expect("the schema was validated");
            let table = find_table(self.group, &target.name).expect("each class of the schema has a table");
            column = get_opposite_column(table, origin.column_key);
        }
        Node { column: (class.table_key, column), property, target, children: Vec::new(), is_mandatory }
    }

    /// The nodes that `path` stands for in this class, without those where the rest of the path does not fit. If the
    /// path is mandatory it throws when there is no such property.
    fn resolve_in(&self, class: &'a ObjectSchema, path: &[u8], is_mandatory: bool) -> Vec<Node<'a>> {
        let (mut nodes, rest) = if let Some(rest) = path.strip_prefix(b"*") {
            (class.properties().map(|property| self.node(class, property, false)).collect::<Vec<_>>(), rest) // Throws
        } else {
            let (name, rest) = path.split_at(path.iter().position(|c| *c == b'.').unwrap_or(path.len()));
            match class.public_property(name) {
                Some(property) => (vec![self.node(class, property, true)], rest), // Throws
                None if is_mandatory => throw_format(
                    Class::InvalidArgument,
                    code::InvalidArgument,
                    c"Property '%1' in KeyPath '%2' is not a valid property in %3.",
                    &[p_bytes(name), p_bytes(self.full_path), p_bytes(&class.name)],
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
            throw_format(
                Class::InvalidArgument,
                code::InvalidArgument,
                c"Property '%1' in KeyPath '%2' is not a collection of objects or an object reference, so it cannot be used as an intermediate keypath element.",
                &[p_bytes(&node.property.public_name), p_bytes(self.full_path)],
            );
        }
        // Check if the rest of the path is stars. If not, we should exclude this property
        path.split(|c| *c == b'.').all(|element| element == b"*")
    }
}

/// `create_key_path_array(table_key, key_paths)`. Throws if a key path does not fit.
pub(crate) fn create_key_path_array(database: &Database, table_key: u32, key_paths: &[&[u8]]) -> KeyPathArray {
    let mut result = KeyPathArray::new();
    let schema = database.schema();
    for full_path in key_paths {
        let transaction = database.transaction(); // Throws
        let resolver = Resolver { group: transaction.group(), schema: &schema, full_path };
        let class = schema.find_table(table_key);
        // Build property tree
        let nodes = class.map_or_else(Vec::new, |class| resolver.resolve_in(class, full_path, true)); // Throws
        if nodes.is_empty() {
            let format = c"'%1' does not resolve in any valid key paths.";
            throw_format(Class::InvalidArgument, code::InvalidArgument, format, &[p_bytes(full_path)]);
        }
        // Expand tree into separate lines
        nodes.iter().for_each(|node| node.expand(&mut KeyPath::new(), &mut result));
    }
    result
}
