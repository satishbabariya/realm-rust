//! Port of `object-store/property.hpp` and `object-store/object_schema.cpp`: [`Property`] and [`ObjectSchema`],
//! the description of a class.
//!
//! These are ordinary Rust types. The C API only hands out the addresses of their names.

#![forbid(unsafe_code)]

use core::cmp::Ordering;
use core::ops::Deref;

use super::schema::Schema;
#[cfg(not(test))]
use crate::collection::base::CollectionType;
use crate::std_sort;
use crate::col_key::{col_attrs, col_type, ATTR_DICTIONARY, ATTR_LIST, ATTR_NULLABLE, ATTR_SET};

// ---------------------------------------------------------------------------
// Names
// ---------------------------------------------------------------------------

/// A name, with a NUL after it, because the C API gives out its address as a `const char*`.
#[derive(Default)]
pub(crate) struct Name(Box<[u8]>);

impl Name {
    /// The first byte. It can be read until the name changes, and there is a NUL after the last one.
    pub(crate) fn as_ptr(&self) -> *const u8 {
        if self.0.is_empty() { b"\0".as_ptr() } else { self.0.as_ptr() }
    }
}

impl From<&[u8]> for Name {
    fn from(name: &[u8]) -> Self {
        if name.is_empty() { Name::default() } else { Name([name, b"\0"].concat().into()) }
    }
}

impl Deref for Name {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        self.0.split_last().map_or(&[], |(_, name)| name)
    }
}

impl PartialEq for Name {
    fn eq(&self, other: &Name) -> bool {
        **self == **other
    }
}

impl Clone for Name {
    fn clone(&self) -> Self {
        Name(self.0.clone())
    }

    /// Keeps the address if the name is the same.
    fn clone_from(&mut self, source: &Self) {
        if self != source {
            *self = source.clone();
        }
    }
}

// ---------------------------------------------------------------------------
// Property types
// ---------------------------------------------------------------------------

/// `PropertyType`: a base type, and flags.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct PropertyType(pub(crate) u16);

impl PropertyType {
    pub(crate) const INT: Self = PropertyType(0);
    pub(crate) const BOOL: Self = PropertyType(1);
    pub(crate) const STRING: Self = PropertyType(2);
    pub(crate) const DATA: Self = PropertyType(3);
    pub(crate) const DATE: Self = PropertyType(4);
    pub(crate) const FLOAT: Self = PropertyType(5);
    pub(crate) const DOUBLE: Self = PropertyType(6);
    pub(crate) const OBJECT: Self = PropertyType(7);
    pub(crate) const LINKING_OBJECTS: Self = PropertyType(8);
    pub(crate) const MIXED: Self = PropertyType(9);
    pub(crate) const OBJECT_ID: Self = PropertyType(10);
    pub(crate) const DECIMAL: Self = PropertyType(11);
    pub(crate) const UUID: Self = PropertyType(12);

    pub(crate) const NULLABLE: u16 = 64;
    pub(crate) const ARRAY: u16 = 128;
    pub(crate) const SET: u16 = 256;
    pub(crate) const DICTIONARY: u16 = 512;
    pub(crate) const COLLECTION: u16 = Self::ARRAY | Self::SET | Self::DICTIONARY;
    const FLAGS: u16 = Self::NULLABLE | Self::COLLECTION;

    /// The type without its flags.
    pub(crate) fn base(self) -> Self {
        PropertyType(self.0 & !Self::FLAGS)
    }

    /// Whether this is `base`, with any flags.
    pub(crate) fn is(self, base: Self) -> bool {
        self.base() == base
    }

    /// Whether this has one of these flags.
    pub(crate) fn has(self, flags: u16) -> bool {
        self.0 & flags != 0
    }

    pub(crate) fn is_nullable(self) -> bool {
        self.has(Self::NULLABLE)
    }

    pub(crate) fn is_array(self) -> bool {
        self.has(Self::ARRAY)
    }

    pub(crate) fn is_set(self) -> bool {
        self.has(Self::SET)
    }

    /// `string_for_property_type(type)`
    pub(crate) fn name(self) -> &'static str {
        match self.base() {
            base if self.is_array() && base != Self::LINKING_OBJECTS => "array",
            Self::LINKING_OBJECTS if self.is_array() => "linking objects",
            _ if self.is_set() => "set",
            _ if self.has(Self::DICTIONARY) => "dictionary",
            Self::STRING => "string",
            Self::INT => "int",
            Self::BOOL => "bool",
            Self::DATE => "date",
            Self::DATA => "data",
            Self::DOUBLE => "double",
            Self::FLOAT => "float",
            Self::OBJECT => "object",
            Self::MIXED => "mixed",
            Self::UUID => "uuid",
            Self::LINKING_OBJECTS => "linking objects",
            Self::OBJECT_ID => "object id",
            Self::DECIMAL => "decimal",
            _ => "",
        }
    }

    /// `from_core_type(column_key)`: the type of the values of a column.
    pub(crate) fn of_column(column: i64) -> Self {
        let base = match col_type(column) {
            0 => Self::INT,
            1 => Self::BOOL,
            2 => Self::STRING,
            4 => Self::DATA,
            6 => Self::MIXED,
            8 => Self::DATE,
            9 => Self::FLOAT,
            10 => Self::DOUBLE,
            11 => Self::DECIMAL,
            12 | 16 => Self::OBJECT,
            15 => Self::OBJECT_ID,
            17 => Self::UUID,
            other => unreachable!("a column of type {other}"),
        };
        let has = |attribute| col_attrs(column) & attribute != 0;
        let collection = if has(ATTR_LIST) {
            Self::ARRAY
        } else if has(ATTR_SET) {
            Self::SET
        } else if has(ATTR_DICTIONARY) {
            Self::DICTIONARY
        } else {
            0
        };
        PropertyType(base.0 | collection | if has(ATTR_NULLABLE) { Self::NULLABLE } else { 0 })
    }

    /// `to_core_type(type)`: the `DataType` of a column for this. There is none for links.
    pub(super) fn core_type(self) -> i32 {
        match self.base() {
            Self::INT => 0,
            Self::BOOL => 1,
            Self::STRING => 2,
            Self::DATA => 4,
            Self::MIXED => 6,
            Self::DATE => 8,
            Self::FLOAT => 9,
            Self::DOUBLE => 10,
            Self::DECIMAL => 11,
            Self::OBJECT_ID => 15,
            Self::UUID => 17,
            other => unreachable!("a property of type {}", other.0),
        }
    }

    /// `process_collection(property)`: the type of the collection in the column, if it has one.
    #[cfg(not(test))]
    pub(super) fn core_collection_type(self) -> Option<CollectionType> {
        if self.is_array() {
            Some(CollectionType::List)
        } else if self.is_set() {
            Some(CollectionType::Set)
        } else if self.has(Self::DICTIONARY) {
            Some(CollectionType::Dictionary)
        } else {
            None
        }
    }

    /// `property.type_is_nullable()`
    fn can_be_nullable(self) -> bool {
        !(self.has(Self::ARRAY | Self::SET) && self.is(Self::OBJECT)) && !self.is(Self::LINKING_OBJECTS)
    }

    /// `property.type_is_indexable()`
    fn can_be_indexed(self) -> bool {
        let base = self.base();
        (!self.has(Self::COLLECTION) || (self.is_array() && base == Self::STRING))
            && [Self::INT, Self::BOOL, Self::DATE, Self::STRING, Self::OBJECT_ID, Self::UUID, Self::MIXED].contains(&base)
    }
}

// ---------------------------------------------------------------------------
// Property
// ---------------------------------------------------------------------------

/// `ColKey()` and `TableKey()`
pub(crate) const NULL_COL_KEY: i64 = i64::MAX;
pub(crate) const NULL_TABLE_KEY: u32 = 0x7fff_ffff;

/// `realm::Property`
pub(crate) struct Property {
    pub(crate) name: Name,
    pub(crate) public_name: Name,
    pub(crate) property_type: PropertyType,
    /// The class of the objects that it links to.
    pub(crate) object_type: Name,
    /// The property that has the links, if this one has the objects that link to its object.
    pub(crate) link_origin_property_name: Name,
    pub(crate) is_primary: bool,
    pub(crate) is_indexed: bool,
    pub(crate) is_fulltext_indexed: bool,
    pub(crate) column_key: i64,
}

impl Default for Property {
    fn default() -> Self {
        Property {
            name: Name::default(),
            public_name: Name::default(),
            property_type: PropertyType::INT,
            object_type: Name::default(),
            link_origin_property_name: Name::default(),
            is_primary: false,
            is_indexed: false,
            is_fulltext_indexed: false,
            column_key: NULL_COL_KEY,
        }
    }
}

impl Clone for Property {
    fn clone(&self) -> Self {
        let mut copy = Property::default();
        copy.clone_from(self);
        copy
    }

    /// Keeps the addresses of the names that are the same.
    fn clone_from(&mut self, source: &Self) {
        self.name.clone_from(&source.name);
        self.public_name.clone_from(&source.public_name);
        self.property_type = source.property_type;
        self.object_type.clone_from(&source.object_type);
        self.link_origin_property_name.clone_from(&source.link_origin_property_name);
        self.is_primary = source.is_primary;
        self.is_indexed = source.is_indexed;
        self.is_fulltext_indexed = source.is_fulltext_indexed;
        self.column_key = source.column_key;
    }
}

/// The public name and the column are not compared. A primary key is as good as an index.
impl PartialEq for Property {
    fn eq(&self, other: &Property) -> bool {
        self.property_type == other.property_type
            && self.is_primary == other.is_primary
            && self.requires_index() == other.requires_index()
            && self.is_fulltext_indexed == other.is_fulltext_indexed
            && self.name == other.name
            && self.object_type == other.object_type
            && self.link_origin_property_name == other.link_origin_property_name
    }
}

impl Property {
    /// `requires_index()`
    pub(crate) fn requires_index(&self) -> bool {
        self.is_primary || self.is_indexed
    }

    /// `type_string()`
    pub(crate) fn type_string(&self) -> Vec<u8> {
        let ty = self.property_type;
        let element = |prefix: &str| {
            let is_link = ty.is(PropertyType::OBJECT) || ty.is(PropertyType::LINKING_OBJECTS);
            let element = if is_link { &*self.object_type } else { ty.base().name().as_bytes() };
            [prefix.as_bytes(), element, b">"].concat()
        };
        if ty.is_array() {
            element(if ty.is(PropertyType::LINKING_OBJECTS) { "linking objects<" } else { "array<" })
        } else if ty.is_set() {
            element("set<")
        } else if ty.has(PropertyType::DICTIONARY) {
            element("dictionary<string, ")
        } else {
            match ty.base() {
                PropertyType::OBJECT => element("<"),
                PropertyType::LINKING_OBJECTS => element("linking objects<"),
                base => base.name().into(),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// ObjectSchema
// ---------------------------------------------------------------------------

/// `ObjectSchema::ObjectType`. This is a number, because a file can have one that is not known.
pub(crate) const TOP_LEVEL: u8 = 0;
pub(crate) const EMBEDDED: u8 = 1;
pub(crate) const TOP_LEVEL_ASYMMETRIC: u8 = 2;

/// `operator<<(ostream&, ObjectType)`
pub(super) fn object_type_name(table_type: u8) -> Vec<u8> {
    match table_type {
        TOP_LEVEL => b"TopLevel".into(),
        EMBEDDED => b"Embedded".into(),
        TOP_LEVEL_ASYMMETRIC => b"TopLevelAsymmetric".into(),
        _ => [&b"Invalid table type: "[..], &[table_type]].concat(),
    }
}

/// `SchemaValidationMode`
pub(crate) type ValidationMode = u64;
pub(crate) const VALIDATE_BASIC: ValidationMode = 0;
const VALIDATE_SYNC_PBS: ValidationMode = 1;
pub(crate) const VALIDATE_REJECT_EMBEDDED_ORPHANS: ValidationMode = 2;
const VALIDATE_SYNC_FLX: ValidationMode = 4;

/// `realm::ObjectSchema`
pub(crate) struct ObjectSchema {
    pub(crate) name: Name,
    pub(crate) persisted_properties: Vec<Property>,
    pub(crate) computed_properties: Vec<Property>,
    pub(crate) primary_key: Name,
    pub(crate) table_key: u32,
    pub(crate) table_type: u8,
    pub(crate) alias: Name,
}

impl Default for ObjectSchema {
    fn default() -> Self {
        ObjectSchema {
            name: Name::default(),
            persisted_properties: Vec::new(),
            computed_properties: Vec::new(),
            primary_key: Name::default(),
            table_key: NULL_TABLE_KEY,
            table_type: TOP_LEVEL,
            alias: Name::default(),
        }
    }
}

impl Clone for ObjectSchema {
    fn clone(&self) -> Self {
        let mut copy = ObjectSchema::default();
        copy.clone_from(self);
        copy
    }

    /// Keeps the addresses of the names that are the same.
    fn clone_from(&mut self, source: &Self) {
        self.name.clone_from(&source.name);
        self.persisted_properties.clone_from(&source.persisted_properties);
        self.computed_properties.clone_from(&source.computed_properties);
        self.primary_key.clone_from(&source.primary_key);
        self.table_key = source.table_key;
        self.table_type = source.table_type;
        self.alias.clone_from(&source.alias);
    }
}

/// The key of the table and the alias are not compared.
impl PartialEq for ObjectSchema {
    fn eq(&self, other: &ObjectSchema) -> bool {
        self.name == other.name
            && self.table_type == other.table_type
            && self.primary_key == other.primary_key
            && self.persisted_properties == other.persisted_properties
            && self.computed_properties == other.computed_properties
    }
}

impl ObjectSchema {
    /// The persisted properties, and then the computed ones.
    pub(crate) fn properties(&self) -> impl Iterator<Item = &Property> {
        self.persisted_properties.iter().chain(&self.computed_properties)
    }

    /// `property_for_name(name)`
    pub(crate) fn property(&self, name: &[u8]) -> Option<&Property> {
        self.properties().find(|property| *property.name == *name)
    }

    /// As [`property`](Self::property).
    pub(super) fn property_mut(&mut self, name: &[u8]) -> Option<&mut Property> {
        let mut properties = self.persisted_properties.iter_mut().chain(&mut self.computed_properties);
        properties.find(|property| *property.name == *name)
    }

    /// `property_for_public_name(name)`
    pub(crate) fn public_property(&self, name: &[u8]) -> Option<&Property> {
        let is_named = |property: &&Property| property.public_name.is_empty() && *property.name == *name;
        let mut persisted = self.persisted_properties.iter();
        let found = persisted.find(|property| *property.public_name == *name || is_named(property));
        found.or_else(|| {
            let has_alias = |property: &&Property| !property.public_name.is_empty() && *property.public_name == *name;
            self.computed_properties.iter().find(|property| has_alias(property) || is_named(property))
        })
    }

    /// Sets the name of the primary key, and marks its property.
    pub(crate) fn set_primary_key(&mut self, name: &[u8]) {
        self.primary_key = name.into();
        if let Some(property) = self.property_mut(name).filter(|_| !name.is_empty()) {
            property.is_primary = true;
        }
    }

    /// `property_is_computed(property)`
    pub(super) fn is_computed(&self, property: &Property) -> bool {
        self.computed_properties.contains(property)
    }

    /// `primary_key_property()`
    pub(super) fn primary_key_property(&self) -> Option<&Property> {
        self.property(&self.primary_key)
    }

    /// `validate(schema, exceptions, validation_mode)`: adds what is wrong to `errors`.
    pub(super) fn validate(&self, schema: &Schema, errors: &mut Errors, mode: ValidationMode) {
        fn sorted(mut names: Vec<&[u8]>) -> Vec<&[u8]> {
            std_sort::sort(&mut names, |a, b| a < b);
            names
        }
        let aliases = self.properties().map(|property| &*property.public_name).filter(|alias| !alias.is_empty());
        let aliases = sorted(aliases.collect());
        let names = sorted(self.properties().map(|property| &*property.name).collect());

        // Check that property names and aliases are unique
        for alias in duplicates(&aliases) {
            errors.add("Alias '%1' appears more than once in the schema for type '%2'.", &[alias, &self.name]);
        }
        for name in duplicates(&names) {
            errors.add("Property '%1' appears more than once in the schema for type '%2'.", &[name, &self.name]);
        }
        // Check that no aliases conflict with property names
        for alias in intersection(&aliases, &names) {
            let property = self.public_property(alias).expect("it has this alias");
            errors.add(
                "Property '%1.%2' has an alias '%3' that conflicts with a property of the same name.",
                &[&self.name, &property.name, alias],
            );
        }

        let mut primary = None;
        for property in self.properties() {
            self.validate_property(schema, property, &mut primary, errors);
        }

        let (has_primary_key, is_embedded) = (!self.primary_key.is_empty(), self.table_type == EMBEDDED);
        if has_primary_key && is_embedded {
            errors.add("Embedded object type '%1' cannot have a primary key.", &[&self.name]);
        }
        if has_primary_key && primary.is_none() && self.primary_key_property().is_none() {
            errors.add("Specified primary key '%1.%2' does not exist.", &[&self.name, &self.primary_key]);
        }

        let is_synchronized = mode & (VALIDATE_SYNC_PBS | VALIDATE_SYNC_FLX) != 0;
        if is_synchronized && !is_embedded {
            if !has_primary_key {
                errors.add(
                    text!("There must be a primary key property named '_id' on a synchronized database but none was found for type '%1'"),
                    &[&self.name],
                );
            } else if *self.primary_key != *b"_id" {
                errors.add(
                    text!("The primary key property on a synchronized database must be named '_id' but found '%1' for type '%2'"),
                    &[&self.primary_key, &self.name],
                );
            }
        }
        if self.table_type == TOP_LEVEL_ASYMMETRIC {
            if !is_synchronized {
                errors.add(text!("Asymmetric table '%1' not allowed in a local database"), &[&self.name]);
            }
            if mode & (VALIDATE_SYNC_PBS | VALIDATE_SYNC_FLX) == VALIDATE_SYNC_PBS {
                errors.add("Asymmetric table '%1' not allowed in partition based sync", &[&self.name]);
            }
        }
    }

    /// `validate_property(schema, parent_object, prop, &primary, exceptions)`. `primary` is the last property before
    /// this one that is marked as the primary key.
    fn validate_property<'a>(
        &self,
        schema: &Schema,
        property: &'a Property,
        primary: &mut Option<&'a Property>,
        errors: &mut Errors,
    ) {
        type T = PropertyType;
        let (ty, name) = (property.property_type, &*property.name);
        let (class, type_name) = (&*self.name, ty.name().as_bytes());
        let is_backlink = ty.is(T::LINKING_OBJECTS);

        if is_backlink && !ty.is_array() {
            errors.add("Linking Objects property '%1.%2' must be an array.", &[class, name]);
        }

        // check nullablity
        if ty.is_nullable() {
            if !ty.can_be_nullable() {
                errors.add("Property '%1.%2' of type '%3' cannot be nullable.", &[class, name, type_name]);
            }
        } else if ty.is(T::OBJECT) && !ty.has(T::ARRAY | T::SET) {
            errors.add("Property '%1.%2' of type 'object' must be nullable.", &[class, name]);
        } else if ty.is(T::MIXED) {
            errors.add("Property '%1.%2' of type 'Mixed' must be nullable.", &[class, name]);
        }

        // check primary keys
        if property.is_primary {
            if ![T::INT, T::STRING, T::OBJECT_ID, T::UUID].contains(&ty.base()) {
                errors.add("Property '%1.%2' of type '%3' cannot be made the primary key.", &[class, name, type_name]);
            }
            if let Some(primary) = primary {
                errors.add(
                    "Properties '%1' and '%2' are both marked as the primary key of '%3'.",
                    &[name, &primary.name, class],
                );
            }
            *primary = Some(property);
        }

        // check indexable
        if property.is_indexed && !ty.can_be_indexed() {
            errors.add("Property '%1.%2' of type '%3' cannot be indexed.", &[class, name, type_name]);
        }

        // check that only link properties have object types
        let origin = &*property.link_origin_property_name;
        if !is_backlink && !origin.is_empty() {
            errors.add("Property '%1.%2' of type '%3' cannot have an origin property name.", &[class, name, type_name]);
        } else if is_backlink && origin.is_empty() {
            errors.add("Property '%1.%2' of type '%3' must have an origin property name.", &[class, name, type_name]);
        }
        let object_type = &*property.object_type;
        if !ty.is(T::OBJECT) && !is_backlink {
            if !object_type.is_empty() {
                let ty = property.type_string();
                errors.add("Property '%1.%2' of type '%3' cannot have an object type.", &[class, name, &ty]);
            }
            return;
        }

        // check that the object_type is valid for link properties
        let Some(target) = schema.find(object_type) else {
            errors.add(
                "Property '%1.%2' of type '%3' has unknown object type '%4'",
                &[class, name, type_name, object_type],
            );
            return;
        };
        if ty.is_set() && target.table_type == EMBEDDED {
            errors.add(
                "Set property '%1.%2' cannot contain embedded object type '%3'. Set semantics are not applicable to embedded objects.",
                &[class, name, object_type],
            );
            return;
        }
        if target.table_type == TOP_LEVEL_ASYMMETRIC {
            errors.add("Property '%1.%2' of type '%3' cannot be a link to an asymmetric object.", &[class, name, type_name]);
            return;
        }
        if !is_backlink {
            return;
        }
        match target.property(origin) {
            None => errors.add(
                "Property '%1.%2' declared as origin of linking objects property '%3.%4' does not exist",
                &[object_type, origin, class, name],
            ),
            Some(link) if !link.property_type.is(T::OBJECT) => errors.add(
                "Property '%1.%2' declared as origin of linking objects property '%3.%4' is not a link",
                &[object_type, origin, class, name],
            ),
            Some(link) if *link.object_type != *class => errors.add(
                "Property '%1.%2' declared as origin of linking objects property '%3.%4' links to type '%5'",
                &[object_type, origin, class, name, &link.object_type],
            ),
            Some(_) => {}
        }
    }
}

/// The names that `std::adjacent_find` gives: one for each pair of the same names.
fn duplicates<'a>(sorted: &[&'a [u8]]) -> Vec<&'a [u8]> {
    let mut result = Vec::new();
    let mut rest = sorted;
    while let Some(at) = rest.windows(2).position(|pair| pair[0] == pair[1]) {
        result.push(rest[at]);
        rest = &rest[at + 2..];
    }
    result
}

/// `std::set_intersection`
fn intersection<'a>(mut a: &[&'a [u8]], mut b: &[&'a [u8]]) -> Vec<&'a [u8]> {
    let mut result = Vec::new();
    while let ([first_a, rest_a @ ..], [first_b, rest_b @ ..]) = (a, b) {
        match first_a.cmp(first_b) {
            Ordering::Less => a = rest_a,
            Ordering::Greater => b = rest_b,
            Ordering::Equal => {
                result.push(*first_a);
                (a, b) = (rest_a, rest_b);
            }
        }
    }
    result
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// `std::vector<ObjectSchemaValidationException>`: the messages.
#[derive(Default)]
pub(crate) struct Errors(pub(super) Vec<Vec<u8>>);

impl Errors {
    /// Adds `util::format(format, args...)`.
    pub(super) fn add(&mut self, format: &str, args: &[&[u8]]) {
        let mut parts = format.split('%');
        let mut message: Vec<u8> = parts.next().unwrap_or_default().into();
        for part in parts {
            let (number, text) = part.split_at(1);
            let number: usize = number.parse().expect("a `%` is followed by a number");
            message.extend_from_slice(args[number - 1]);
            message.extend_from_slice(text.as_bytes());
        }
        self.0.push(message);
    }
}
