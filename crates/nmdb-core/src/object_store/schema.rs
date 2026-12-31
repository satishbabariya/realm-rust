//! Port of `object-store/schema.cpp` and `object-store/schema_change.hpp`: [`Schema`], the classes of a database, and
//! [`SchemaChange`], a difference between two schemas.
//!
//! These are ordinary Rust types. The order of the classes and of the changes is that of the C++, because the order in
//! which tables and columns are made is part of the file.

#![forbid(unsafe_code)]

use core::cmp::Ordering;
use core::ops::Deref;
use std::collections::VecDeque;

use super::object_schema::{
    Errors, ObjectSchema, Property, PropertyType, ValidationMode, EMBEDDED, NULL_TABLE_KEY, VALIDATE_REJECT_EMBEDDED_ORPHANS,
};
use crate::std_sort;

/// `realm::Schema`: classes, sorted by name.
#[derive(Default, PartialEq)]
pub(crate) struct Schema(Vec<ObjectSchema>);

impl Clone for Schema {
    fn clone(&self) -> Self {
        Schema(self.0.clone())
    }

    /// Keeps the classes in place if there is room, and with them the addresses of the names that are the same.
    fn clone_from(&mut self, source: &Self) {
        self.0.clone_from(&source.0);
    }
}

impl Deref for Schema {
    type Target = [ObjectSchema];

    fn deref(&self) -> &[ObjectSchema] {
        &self.0
    }
}

/// `Schema(std::vector<ObjectSchema>)`
impl From<Vec<ObjectSchema>> for Schema {
    fn from(classes: Vec<ObjectSchema>) -> Self {
        let mut schema = Schema(classes);
        schema.sort();
        schema
    }
}

// ---------------------------------------------------------------------------
// Changes
// ---------------------------------------------------------------------------

/// `IndexType`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(i32)]
pub(crate) enum IndexType {
    General = 1,
    Fulltext = 2,
}

/// `realm::SchemaChange`: what has to be done to a class, so that it becomes that of the target schema.
#[derive(Clone, Copy)]
pub(crate) struct SchemaChange<'a> {
    /// The class of the target schema, if there is none in the existing schema or if its type changes. Otherwise that
    /// of the existing schema.
    pub(super) class: &'a ObjectSchema,
    pub(super) kind: ChangeKind<'a>,
}

/// The properties are those of the existing schema if they are in it.
#[derive(Clone, Copy)]
pub(super) enum ChangeKind<'a> {
    AddTable,
    RemoveTable,
    ChangeTableType { old: u8, new: u8 },
    AddInitialProperties,
    AddProperty(&'a Property),
    RemoveProperty(&'a Property),
    ChangePropertyType { old: &'a Property, new: &'a Property },
    MakePropertyNullable(&'a Property),
    MakePropertyRequired(&'a Property),
    AddIndex(&'a Property, IndexType),
    RemoveIndex(&'a Property),
    /// The new primary key, if there is one.
    ChangePrimaryKey(Option<&'a Property>),
}

// ---------------------------------------------------------------------------
// Schema
// ---------------------------------------------------------------------------

impl Schema {
    /// `sort_schema()`. Classes with the same name end up where `std::sort` puts them.
    fn sort(&mut self) {
        let classes = &mut self.0;
        let mut order: Vec<usize> = (0..classes.len()).collect();
        std_sort::sort(&mut order, |a, b| *classes[*a].name < *classes[*b].name);
        for at in 0..order.len() {
            let mut from = order[at];
            // What was there has been swapped to where this one came from.
            while from < at {
                from = order[from];
            }
            classes.swap(at, from);
        }
    }

    fn position(&self, name: &[u8]) -> Option<usize> {
        let at = self.partition_point(|class| *class.name < *name);
        self.get(at).filter(|class| *class.name == *name).map(|_| at)
    }

    /// `find(name)`
    pub(crate) fn find(&self, name: &[u8]) -> Option<&ObjectSchema> {
        self.position(name).map(|at| &self.0[at])
    }

    /// As [`find`](Self::find).
    pub(super) fn find_mut(&mut self, name: &[u8]) -> Option<&mut ObjectSchema> {
        self.position(name).map(|at| &mut self.0[at])
    }

    /// `find(table_key)`
    pub(crate) fn find_table(&self, key: u32) -> Option<&ObjectSchema> {
        self.iter().find(|class| class.table_key == key && key != NULL_TABLE_KEY)
    }

    pub(super) fn classes_mut(&mut self) -> &mut [ObjectSchema] {
        &mut self.0
    }

    /// The class that a property links to, if that is an embedded one. The schema must be a valid one.
    fn embedded_target(&self, property: &Property) -> Option<&ObjectSchema> {
        if !property.property_type.is(PropertyType::OBJECT) {
            return None;
        }
        self.find(&property.object_type).filter(|target| target.table_type == EMBEDDED)
    }

    /// `do_check(schema, start)`: the path from an embedded class back to itself, if there is one.
    fn embedded_cycle(&self, start: &ObjectSchema) -> Option<Vec<u8>> {
        let mut to_visit = VecDeque::from([(start, start.name.to_vec())]);
        let mut seen: Vec<&[u8]> = Vec::new();
        while let Some((class, path)) = to_visit.pop_front() {
            for property in &class.persisted_properties {
                let Some(target) = self.embedded_target(property) else { continue };
                if seen.contains(&&*target.name) {
                    continue;
                }
                let next_path = [&*path, b".", &*property.name].concat();
                if target.name == start.name {
                    return Some(next_path);
                }
                to_visit.push_back((target, next_path));
                seen.push(&target.name);
            }
        }
        None
    }

    /// `get_embedded_object_orphans(schema)`: the embedded classes that no other class has a path to.
    fn embedded_orphans(&self) -> NameSet<'_> {
        let mut to_check: VecDeque<_> = self.iter().filter(|class| class.table_type != EMBEDDED).collect();
        let mut reachable: Vec<&ObjectSchema> = Vec::new();
        let is_in = |classes: &[&ObjectSchema], class| classes.iter().any(|other| core::ptr::eq(*other, class));
        while let Some(class) = to_check.pop_front() {
            for target in class.persisted_properties.iter().filter_map(|property| self.embedded_target(property)) {
                if !is_in(&reachable, target) {
                    reachable.push(target);
                    to_check.push_back(target);
                }
            }
        }
        let mut orphans = NameSet::default();
        for class in self.iter().filter(|class| class.table_type == EMBEDDED && !is_in(&reachable, *class)) {
            orphans.insert(&class.name);
        }
        orphans
    }

    /// `validate(validation_mode)`: what is wrong.
    pub(crate) fn validate(&self, mode: ValidationMode) -> Errors {
        let mut errors = Errors::default();
        let mut rest = &**self;
        while let Some(at) = rest.windows(2).position(|pair| pair[0].name == pair[1].name) {
            errors.add("Type '%1' appears more than once in the schema.", &[&rest[at].name]);
            rest = &rest[at + 1..];
        }
        for class in self.iter() {
            class.validate(self, &mut errors, mode);
        }
        // The rest can only be checked if all links are to a class of the schema.
        if !errors.0.is_empty() {
            return errors;
        }
        for path in self.iter().filter(|class| class.table_type == EMBEDDED).filter_map(|class| self.embedded_cycle(class)) {
            errors.add("Cycles containing embedded objects are not currently supported: '%1'", &[&path]);
        }
        if mode & VALIDATE_REJECT_EMBEDDED_ORPHANS != 0 {
            for name in &self.embedded_orphans().names {
                errors.add("Embedded object '%1' is unreachable by any link path from top level objects.", &[name]);
            }
        }
        errors
    }

    /// `compare(target, schema_mode, include_table_removals)`: what has to be done so that this becomes `target`. With
    /// `ignore_orphans`, embedded classes of `target` that no other class has a path to are left out.
    pub(super) fn compare<'a>(&'a self, target: &'a Schema, ignore_orphans: bool, include_removals: bool) -> Vec<SchemaChange<'a>> {
        let orphans = if ignore_orphans { target.embedded_orphans() } else { NameSet::default() };
        let is_new = |class: &ObjectSchema| !orphans.names.contains(&&*class.name);
        let mut changes = Vec::new();

        // Add missing tables
        for pair in zip_matching(target, self) {
            match pair {
                (Some(class), None) if is_new(class) => changes.push(SchemaChange { class, kind: ChangeKind::AddTable }),
                (None, Some(class)) if include_removals => {
                    changes.push(SchemaChange { class, kind: ChangeKind::RemoveTable });
                }
                _ => {}
            }
        }
        // Modify columns
        for pair in zip_matching(target, self) {
            match pair {
                (Some(target), Some(existing)) => compare_classes(existing, target, &mut changes),
                (Some(class), None) if is_new(class) => {
                    changes.push(SchemaChange { class, kind: ChangeKind::AddInitialProperties });
                }
                _ => {}
            }
        }
        // Detect embedded table changes last, because a property that is added can make the change possible
        for pair in zip_matching(target, self) {
            if let (Some(class), Some(existing)) = pair {
                let (old, new) = (existing.table_type, class.table_type);
                if old != new {
                    changes.push(SchemaChange { class, kind: ChangeKind::ChangeTableType { old, new } });
                }
            }
        }
        changes
    }

    /// `copy_keys_from(other, subset_mode)`: takes the keys of the tables and columns from `other`. With
    /// `subset.include_types()` and `subset.include_properties()` it also takes the classes and properties that this
    /// schema does not have.
    pub(super) fn copy_keys_from(&mut self, other: &Schema, subset: SubsetMode) {
        let mut classes = self.0.iter_mut().peekable();
        let mut new_classes = Vec::new();
        for source in other.iter() {
            while classes.next_if(|class| *class.name < *source.name).is_some() {}
            let Some(class) = classes.next_if(|class| class.name == source.name) else {
                if subset.include_types() {
                    new_classes.push(source);
                }
                continue;
            };
            class.table_key = source.table_key;
            for property in &source.persisted_properties {
                if let Some(target) = class.property_mut(&property.name) {
                    target.column_key = property.column_key;
                } else if subset.include_properties() {
                    class.persisted_properties.push(property.clone());
                }
            }
        }
        if !new_classes.is_empty() {
            self.0.extend(new_classes.into_iter().cloned());
            self.sort();
        }
    }
}

/// `SchemaSubsetMode`: whether what is in the file and not in the schema of the user is reported.
#[derive(Clone, Copy)]
pub(crate) struct SubsetMode(pub(crate) u8);

impl SubsetMode {
    pub(super) const STRICT: Self = SubsetMode(0);

    fn include_types(self) -> bool {
        self.0 & 1 != 0
    }

    fn include_properties(self) -> bool {
        self.0 & 2 != 0
    }
}

/// `Schema::zip_matching(a, b)`: the classes of both, by name, with those of the same name together.
fn zip_matching<'a>(a: &'a [ObjectSchema], b: &'a [ObjectSchema]) -> Vec<(Option<&'a ObjectSchema>, Option<&'a ObjectSchema>)> {
    let (mut a, mut b) = (a.iter().peekable(), b.iter().peekable());
    let mut pairs = Vec::new();
    loop {
        let order = match (a.peek(), b.peek()) {
            (Some(a), Some(b)) => a.name.cmp(&b.name),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => return pairs,
        };
        pairs.push((a.next_if(|_| order.is_le()), b.next_if(|_| order.is_ge())));
    }
}

/// `compare(existing_schema, target_schema, changes)`
fn compare_classes<'a>(existing: &'a ObjectSchema, target: &'a ObjectSchema, changes: &mut Vec<SchemaChange<'a>>) {
    let mut add = |kind| changes.push(SchemaChange { class: existing, kind });
    for old in &existing.persisted_properties {
        let Some(new) = target.property(&old.name).filter(|new| !target.is_computed(new)) else {
            add(ChangeKind::RemoveProperty(old));
            continue;
        };
        let (old_type, new_type) = (old.property_type, new.property_type);
        let shape = |ty: PropertyType| (ty.base().0, ty.0 & PropertyType::COLLECTION);
        if shape(old_type) != shape(new_type) || old.object_type != new.object_type {
            add(ChangeKind::ChangePropertyType { old, new });
            continue;
        }
        match (old_type.is_nullable(), new_type.is_nullable()) {
            (true, false) => add(ChangeKind::MakePropertyRequired(old)),
            (false, true) => add(ChangeKind::MakePropertyNullable(old)),
            _ => {}
        }
        if new.requires_index() {
            if !old.is_indexed {
                add(ChangeKind::AddIndex(old, IndexType::General));
            }
        } else if old.requires_index() {
            add(ChangeKind::RemoveIndex(old));
        }
        if new.is_fulltext_indexed {
            if !old.is_fulltext_indexed {
                add(ChangeKind::AddIndex(old, IndexType::Fulltext));
            }
        } else if old.is_fulltext_indexed {
            add(ChangeKind::RemoveIndex(old));
        }
    }
    for new in &target.persisted_properties {
        if existing.property(&new.name).is_none() {
            add(ChangeKind::AddProperty(new));
        }
    }
    if existing.primary_key != target.primary_key {
        add(ChangeKind::ChangePrimaryKey(target.primary_key_property()));
    }
}

// ---------------------------------------------------------------------------
// The order of a hash set
// ---------------------------------------------------------------------------

/// Names in the order that a `std::unordered_set<std::string>` of libstdc++ gives them. The messages about them are in
/// this order.
#[derive(Default)]
struct NameSet<'a> {
    names: Vec<&'a [u8]>,
    /// The number of buckets.
    buckets: u64,
}

/// The numbers of buckets that a set that grows by one element at a time can have.
const BUCKETS: [u64; 14] = [13, 29, 59, 127, 257, 541, 1109, 2357, 5087, 10273, 20753, 42043, 85229, 172_933];

impl<'a> NameSet<'a> {
    /// Adds a name that is not in the set.
    fn insert(&mut self, name: &'a [u8]) {
        if self.names.len() as u64 >= self.buckets {
            if let Some(buckets) = BUCKETS.into_iter().find(|buckets| *buckets > self.buckets) {
                self.buckets = buckets;
                // The elements are put into the new buckets in the old order.
                core::mem::take(&mut self.names).into_iter().for_each(|name| self.put(name));
            }
        }
        self.put(name);
    }

    /// Puts a name before those of its bucket, or before all others if it is the first one there.
    fn put(&mut self, name: &'a [u8]) {
        let bucket = |name| hash(name) % self.buckets;
        let at = self.names.iter().position(|other| bucket(other) == bucket(name));
        self.names.insert(at.unwrap_or(0), name);
    }
}

/// `std::hash<std::string>` of libstdc++ for 64 bits (MurmurHash64A).
fn hash(name: &[u8]) -> u64 {
    const SEED: u64 = 0xc70f_6907;
    const MUL: u64 = 0xc6a4_a793_5bd1_e995;
    let shift_mix = |v: u64| v ^ (v >> 47);
    let mut hash = SEED ^ (name.len() as u64).wrapping_mul(MUL);
    let mut words = name.chunks_exact(8);
    for word in &mut words {
        let word = u64::from_le_bytes(word.try_into().expect("a chunk has 8 bytes"));
        hash = (hash ^ shift_mix(word.wrapping_mul(MUL)).wrapping_mul(MUL)).wrapping_mul(MUL);
    }
    let rest = words.remainder();
    if !rest.is_empty() {
        let word = rest.iter().rev().fold(0, |word, byte| word << 8 | u64::from(*byte));
        hash = (hash ^ word).wrapping_mul(MUL);
    }
    shift_mix(shift_mix(hash).wrapping_mul(MUL))
}

#[cfg(test)]
mod tests {
    use super::super::object_schema::{ObjectSchema, Property, PropertyType};
    use super::{NameSet, Schema};

    /// The orders are those that `std::unordered_set<std::string>` of libstdc++ has.
    #[test]
    fn name_set_has_the_order_of_libstdcxx() {
        let names: Vec<_> = (0..30).map(|n| format!("class{}", n * 7 % 61)).collect();
        let order = |len| {
            let mut set = NameSet::default();
            names[..len].iter().for_each(|name| set.insert(name.as_bytes()));
            let number = |name: &&[u8]| core::str::from_utf8(&name[5..]).unwrap().parse::<u32>().unwrap();
            set.names.iter().map(number).collect::<Vec<_>>()
        };
        assert_eq!(order(5), [28, 14, 7, 21, 0]);
        assert_eq!(order(13), [9, 16, 2, 56, 42, 35, 28, 14, 7, 23, 49, 21, 0]);
        assert_eq!(order(14), [30, 21, 49, 0, 23, 7, 14, 28, 42, 35, 56, 2, 16, 9]);
        #[rustfmt::skip]
        assert_eq!(order(30), [
            20, 9, 16, 53, 2, 56, 44, 42, 25, 46, 28, 6, 14, 37, 7, 23, 0, 49, 58, 21, 51, 4, 39, 30, 11, 18, 32, 60, 35, 13,
        ]);
    }

    fn class(name: &str, properties: &[(&str, u16)]) -> ObjectSchema {
        let property = |(name, base): &(&str, u16)| Property {
            name: name.as_bytes().into(),
            property_type: PropertyType(*base),
            ..Property::default()
        };
        ObjectSchema {
            name: name.as_bytes().into(),
            persisted_properties: properties.iter().map(property).collect(),
            ..ObjectSchema::default()
        }
    }

    #[test]
    fn a_schema_is_sorted_and_compares_by_name() {
        let int = PropertyType::INT.0;
        let old = Schema::from(vec![class("b", &[("x", int)]), class("a", &[("y", int)])]);
        assert_eq!(old.iter().map(|class| &class.name[..]).collect::<Vec<_>>(), [b"a", b"b"]);
        assert!(old.find(b"b").is_some() && old.find(b"c").is_none());
        assert!(old.compare(&old, false, false).is_empty());

        let new = Schema::from(vec![class("a", &[("y", int), ("z", int)]), class("b", &[]), class("c", &[])]);
        let changes = old.compare(&new, false, false);
        assert_eq!(changes.len(), 4, "a new class, its properties, a new property and one that is gone");
    }

    #[test]
    fn validation_finds_a_class_that_is_there_twice() {
        let schema = Schema::from(vec![class("a", &[]), class("a", &[])]);
        assert_eq!(schema.validate(0).0.len(), 1);
    }
}
