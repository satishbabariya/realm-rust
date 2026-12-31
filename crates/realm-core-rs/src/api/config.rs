//! How to open a realm, and the classes in it.

use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::ThreadId;

use super::error::{attempt, Result};
use super::realm::Realm;
use crate::object_store::object_schema::{ObjectSchema, Property as CoreProperty, PropertyType};
use crate::object_store::scheduler::{Scheduler, Work};
use crate::object_store::schema::Schema;
use crate::object_store::shared_realm::{Realm as CoreRealm, RealmConfig};

/// The type of a property.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Type {
    Int,
    Bool,
    Float,
    Double,
    String,
    Binary,
    Timestamp,
    ObjectId,
    Uuid,
    /// A value of any type, or null.
    Any,
    /// A link to an object of this class, or null.
    Link(String),
}

/// A property of a [`Class`].
#[derive(Clone, Debug)]
pub struct Property {
    name: String,
    value: Type,
    is_optional: bool,
    is_indexed: bool,
    is_list: bool,
}

impl Property {
    pub fn new(name: impl Into<String>, value: Type) -> Self {
        Property { name: name.into(), value, is_optional: false, is_indexed: false, is_list: false }
    }

    /// The value, or an element of the list, can be null. Links and values of any type always can.
    pub fn optional(mut self) -> Self {
        self.is_optional = true;
        self
    }

    /// The property has an index, which makes queries for equal values fast.
    pub fn indexed(mut self) -> Self {
        self.is_indexed = true;
        self
    }

    /// The property has a list of such values.
    pub fn list(mut self) -> Self {
        self.is_list = true;
        self
    }

    fn to_core(&self, is_primary: bool) -> CoreProperty {
        let base = match self.value {
            Type::Int => PropertyType::INT,
            Type::Bool => PropertyType::BOOL,
            Type::Float => PropertyType::FLOAT,
            Type::Double => PropertyType::DOUBLE,
            Type::String => PropertyType::STRING,
            Type::Binary => PropertyType::DATA,
            Type::Timestamp => PropertyType::DATE,
            Type::ObjectId => PropertyType::OBJECT_ID,
            Type::Uuid => PropertyType::UUID,
            Type::Any => PropertyType::MIXED,
            Type::Link(_) => PropertyType::OBJECT,
        };
        let is_link = matches!(self.value, Type::Link(_));
        let is_nullable = (self.is_optional && !(is_link && self.is_list)) || self.value == Type::Any || (is_link && !self.is_list);
        let mut flags = 0;
        if is_nullable {
            flags |= PropertyType::NULLABLE;
        }
        if self.is_list {
            flags |= PropertyType::ARRAY;
        }
        CoreProperty {
            name: self.name.as_bytes().into(),
            property_type: PropertyType(base.0 | flags),
            object_type: if let Type::Link(class) = &self.value { class.as_bytes().into() } else { Default::default() },
            is_primary,
            is_indexed: self.is_indexed,
            ..Default::default()
        }
    }
}

/// A class of objects.
#[derive(Clone, Debug)]
pub struct Class {
    name: String,
    primary_key: Option<Property>,
    properties: Vec<Property>,
}

impl Class {
    pub fn new(name: impl Into<String>) -> Self {
        Class { name: name.into(), primary_key: None, properties: Vec::new() }
    }

    /// Adds a property whose value is another one in each object, and which finds the object.
    pub fn primary_key(mut self, name: impl Into<String>, value: Type) -> Self {
        self.primary_key = Some(Property::new(name, value));
        self
    }

    pub fn property(mut self, property: Property) -> Self {
        self.properties.push(property);
        self
    }

    fn to_core(&self) -> ObjectSchema {
        let primary = self.primary_key.iter().map(|property| property.to_core(true));
        ObjectSchema {
            name: self.name.as_bytes().into(),
            primary_key: self.primary_key.as_ref().map(|property| property.name.as_bytes().into()).unwrap_or_default(),
            persisted_properties: primary.chain(self.properties.iter().map(|property| property.to_core(false))).collect(),
            ..Default::default()
        }
    }
}

/// How to open a realm.
#[derive(Clone)]
pub struct Config {
    path: PathBuf,
    classes: Vec<Class>,
    version: u64,
    encryption_key: Option<Box<[u8; 64]>>,
    in_memory: bool,
}

impl Config {
    /// The file is made if there is none.
    pub fn new(path: impl AsRef<Path>) -> Self {
        Config { path: path.as_ref().into(), classes: Vec::new(), version: 0, encryption_key: None, in_memory: false }
    }

    /// Adds a class. Without any, the realm has those that are in the file.
    pub fn class(mut self, class: Class) -> Self {
        self.classes.push(class);
        self
    }

    /// The version of the classes. It must be higher than that in the file if properties changed.
    pub fn schema_version(mut self, version: u64) -> Self {
        self.version = version;
        self
    }

    /// Encrypts the file with this key.
    pub fn encryption_key(mut self, key: [u8; 64]) -> Self {
        self.encryption_key = Some(Box::new(key));
        self
    }

    /// The data is gone when the last realm for the path is closed.
    pub fn in_memory(mut self) -> Self {
        self.in_memory = true;
        self
    }

    pub fn open(&self) -> Result<Realm> {
        let mut config = RealmConfig {
            path: self.path.as_os_str().as_bytes().into(),
            encryption_key: self.encryption_key.as_ref().map(|key| key.to_vec()).unwrap_or_default(),
            in_memory: self.in_memory,
            // The realm changes only when the program says so.
            automatic_change_notifications: false,
            scheduler: Some(Arc::new(OneThread(std::thread::current().id()))),
            ..RealmConfig::default()
        };
        if !self.classes.is_empty() {
            config.schema = Some(Schema::from(self.classes.iter().map(Class::to_core).collect::<Vec<_>>()));
            config.schema_version = self.version;
        }
        attempt(|| {
            let realm = CoreRealm::open(config); // Throws
            realm.transaction(); // Throws
            Realm::new(realm)
        })
    }
}

/// The scheduler of a realm that is for one thread and gets no notifications.
struct OneThread(ThreadId);

impl Scheduler for OneThread {
    fn invoke(&self, _: Work) {}

    fn is_on_thread(&self) -> bool {
        self.0 == std::thread::current().id()
    }

    fn is_same_as(&self, other: &dyn Scheduler) -> bool {
        let other: &dyn core::any::Any = other;
        other.downcast_ref::<Self>().is_some_and(|other| other.0 == self.0)
    }

    fn can_invoke(&self) -> bool {
        false
    }
}
