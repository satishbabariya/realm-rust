//! How to open a database, and the classes in it.

use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once};

use super::changed::{OneThread, Signal};
use super::error::{attempt, Error, Result};
use crate::logger::{level, set_default_level, LogCategory};
use crate::object_store::object_schema::{ObjectSchema, EMBEDDED, TOP_LEVEL, Property as CoreProperty, PropertyType};
use crate::object_store::schema::Schema;
use crate::object_store::shared_database::config::MigrationFunction;
use crate::object_store::shared_database::{Database as CoreDatabase, DatabaseConfig, DatabaseRef};
use super::database::{Migration, Database, View};

/// The type of a property.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Type {
    Int,
    Bool,
    Float,
    Double,
    /// A text with less than 16 MiB.
    String,
    /// Bytes, less than 16 MiB. A larger file must be in several objects or elements of a list.
    Binary,
    Timestamp,
    ObjectId,
    Uuid,
    Decimal,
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
    is_full_text: bool,
    /// The flag of the collection, or 0.
    collection: u16,
}

impl Property {
    pub fn new(name: impl Into<String>, value: Type) -> Self {
        Property { name: name.into(), value, is_optional: false, is_indexed: false, is_full_text: false, collection: 0 }
    }

    /// The value, or an element of the collection, can be null. Values of any type and links always can, except for links in a list or a set.
    pub fn optional(mut self) -> Self {
        self.is_optional = true;
        self
    }

    /// The property has an index, which makes queries for equal values fast.
    pub fn indexed(mut self) -> Self {
        self.is_indexed = true;
        self.is_full_text = false;
        self
    }

    /// The property has an index of the words in its texts, which a query with `TEXT` needs. `body TEXT 'rust -file data*'` finds the
    /// texts with the word `rust` and one that starts with `data`, but without `file`. A property has one index, so this takes the
    /// place of [`indexed`](Self::indexed), and the reverse.
    pub fn full_text(mut self) -> Self {
        self.is_full_text = true;
        self.is_indexed = false;
        self
    }

    /// The property has a list of such values.
    pub fn list(mut self) -> Self {
        self.collection = PropertyType::ARRAY;
        self
    }

    /// The property has a set of such values, which has each value once.
    pub fn set(mut self) -> Self {
        self.collection = PropertyType::SET;
        self
    }

    /// The property has a dictionary of such values, with texts as keys.
    pub fn dictionary(mut self) -> Self {
        self.collection = PropertyType::DICTIONARY;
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
            Type::Decimal => PropertyType::DECIMAL,
            Type::Any => PropertyType::MIXED,
            Type::Link(_) => PropertyType::OBJECT,
        };
        let is_nullable = match self.value {
            // Objects in a list or a set cannot be null, all others can.
            Type::Link(_) => matches!(self.collection, 0 | PropertyType::DICTIONARY),
            Type::Any => true,
            _ => self.is_optional,
        };
        let flags = self.collection | if is_nullable { PropertyType::NULLABLE } else { 0 };
        CoreProperty {
            name: self.name.as_bytes().into(),
            property_type: PropertyType(base.0 | flags),
            object_type: if let Type::Link(class) = &self.value { class.as_bytes().into() } else { Default::default() },
            is_primary,
            is_indexed: self.is_indexed,
            is_fulltext_indexed: self.is_full_text,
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
    is_embedded: bool,
}

impl Class {
    pub fn new(name: impl Into<String>) -> Self {
        Class { name: name.into(), primary_key: None, properties: Vec::new(), is_embedded: false }
    }

    /// Adds a property whose value is another one in each object, and which finds the object.
    pub fn primary_key(mut self, name: impl Into<String>, value: Type) -> Self {
        self.primary_key = Some(Property::new(name, value));
        self
    }

    /// An object of the class is a part of another one, which has the only link to it. It is deleted with that link.
    pub fn embedded(mut self) -> Self {
        self.is_embedded = true;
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
            table_type: if self.is_embedded { EMBEDDED } else { TOP_LEVEL },
            persisted_properties: primary.chain(self.properties.iter().map(|property| property.to_core(false))).collect(),
            ..Default::default()
        }
    }
}

/// How to open a database.
#[derive(Clone)]
pub struct Config {
    path: PathBuf,
    classes: Vec<Class>,
    version: u64,
    encryption_key: Option<Box<[u8; 64]>>,
    in_memory: bool,
    migration: Option<MigrationFunction>,
}

impl Config {
    /// The file is made if there is none.
    pub fn new(path: impl AsRef<Path>) -> Self {
        Config { path: path.as_ref().into(), classes: Vec::new(), version: 0, encryption_key: None, in_memory: false, migration: None }
    }

    /// Adds a class. Without any, the database has those that are in the file.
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

    /// The data is gone when the last database for the path is closed.
    pub fn in_memory(mut self) -> Self {
        self.in_memory = true;
        self
    }

    /// What to do when the file has a lower version of the classes. It gets the database as it was, and the one with the new classes.
    /// The file does not change if it fails.
    ///
    /// Properties of the same name and type keep their values without this.
    pub fn migration<F>(mut self, migrate: F) -> Self
    where
        F: Fn(&View, &mut Migration) -> Result<()> + Send + Sync + 'static,
    {
        self.migration = Some(Arc::new(move |old: &DatabaseRef, new: &DatabaseRef, _: &Arc<Schema>| {
            let old = View::new(old.clone());
            Migration::run(new.clone(), |new| migrate(&old, new)).map_err(Error::into_core)
        }));
        self
    }

    /// Opens the database. Only warnings and errors that no function returns are written to `stderr`.
    pub fn open(&self) -> Result<Database> {
        static QUIET: Once = Once::new();
        // The core would also tell when it makes the file smaller, for example.
        QUIET.call_once(|| set_default_level(LogCategory::Database, level::WARN));
        let signal = Arc::new(Signal::default());
        let mut config = DatabaseConfig {
            path: self.path.as_os_str().as_bytes().into(),
            encryption_key: self.encryption_key.as_ref().map(|key| key.to_vec()).unwrap_or_default(),
            in_memory: self.in_memory,
            // Other processes only hear of a write if this is on.
            automatic_change_notifications: true,
            scheduler: Some(Arc::new(OneThread::new(signal.clone()))),
            ..DatabaseConfig::default()
        };
        if !self.classes.is_empty() {
            config.schema = Some(Schema::from(self.classes.iter().map(Class::to_core).collect::<Vec<_>>()));
            config.schema_version = self.version;
            config.migration_function = self.migration.clone();
        }
        attempt(|| {
            let database = CoreDatabase::open(config).map_err(Error::of)?;
            database.transaction(); // Throws
            Ok(Database::new(database, signal))
        })?
    }
}
