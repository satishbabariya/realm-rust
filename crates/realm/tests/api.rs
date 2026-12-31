//! The API, as a program uses it.

use std::path::PathBuf;

use realm::{Class, Config, Error, Property, Realm, Result, Type, Value};

/// A new path for a realm. The directory is deleted at the end.
struct Directory(PathBuf);

impl Directory {
    fn new(test: &str) -> Self {
        let path = std::env::temp_dir().join(format!("realm-api-{}-{test}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Directory(path)
    }

    fn config(&self) -> Config {
        Config::new(self.0.join("test.realm"))
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn person() -> Class {
    Class::new("Person")
        .primary_key("id", Type::Int)
        .property(Property::new("name", Type::String).indexed())
        .property(Property::new("age", Type::Int).optional())
        .property(Property::new("best", Type::Link("Person".into())))
        .property(Property::new("friends", Type::Link("Person".into())).list())
        .property(Property::new("notes", Type::String).list())
}

/// Ada (36), Grace (85) and Alan, who has no age.
fn people(directory: &Directory) -> Realm {
    let mut realm = directory.config().class(person()).open().unwrap();
    realm
        .write(|tx| {
            for (id, name, age) in [(1, "Ada", Some(36)), (2, "Grace", Some(85)), (3, "Alan", None)] {
                tx.create_with_key("Person", id)?.set("name", name)?.set("age", age)?;
            }
            Ok::<_, Error>(())
        })
        .unwrap();
    realm
}

fn names(realm: &Realm, query: &str, arguments: &[Value]) -> Result<Vec<String>> {
    realm.query("Person", query, arguments)?.iter().map(|person| person?.get("name")).collect()
}

#[test]
fn objects_are_in_the_file() -> Result<()> {
    let directory = Directory::new("file");
    drop(people(&directory));

    let realm = directory.config().open()?;
    assert_eq!(realm.classes(), ["Person"]);
    assert_eq!(realm.all("Person")?.len()?, 3);
    let ada = realm.find("Person", 1)?.unwrap();
    assert_eq!(ada.get::<&str>("name")?, "Ada");
    assert_eq!(ada.get::<Option<i64>>("age")?, Some(36));
    assert_eq!(realm.find("Person", 3)?.unwrap().get::<Option<i64>>("age")?, None);
    assert!(realm.find("Person", 4)?.is_none());
    assert!(realm.find("Person", "Ada")?.is_none());
    Ok(())
}

#[test]
fn queries() -> Result<()> {
    let directory = Directory::new("queries");
    let realm = people(&directory);
    assert_eq!(names(&realm, "TRUEPREDICATE SORT(name DESC)", &[])?, ["Grace", "Alan", "Ada"]);
    assert_eq!(names(&realm, "name BEGINSWITH $0 && age > $1", &["A".into(), 30.into()])?, ["Ada"]);
    assert_eq!(names(&realm, "age == $0", &[Value::Null])?, ["Alan"]);
    assert!(realm.query("Person", "name ==", &[]).is_err());
    assert!(realm.query("Person", "name == $0", &[]).is_err());
    assert!(realm.query("Animal", "TRUEPREDICATE", &[]).is_err());
    assert!(realm.all("Person")?.get(3).is_err());
    assert_eq!(realm.query("Person", "age > 100", &[])?.first()?.map(|person| person.key()), None);
    Ok(())
}

#[test]
fn links_and_lists() -> Result<()> {
    let directory = Directory::new("links");
    let mut realm = people(&directory);
    let grace = realm.find("Person", 2)?.unwrap().key();
    let alan = realm.find("Person", 3)?.unwrap().key();
    let ada = realm.find("Person", 1)?.unwrap().key();
    realm.write(|tx| {
        let mut ada = tx.get_mut(ada)?.unwrap();
        ada.set("best", grace)?;
        let mut friends = ada.list("friends")?;
        friends.push(alan)?;
        friends.insert(0, grace)?;
        assert!(friends.push("Grace").is_err());
        assert!(friends.insert(3, grace).is_err());
        let mut notes = ada.list("notes")?;
        notes.push("one")?;
        notes.push("two")?;
        notes.set(0, "three")?;
        assert_eq!(notes.get::<&str>(0)?, "three");
        notes.remove(1)?;
        assert!(notes.push(Value::Null).is_err());
        Ok::<_, Error>(())
    })?;

    let person = realm.get(ada)?.unwrap();
    assert_eq!(person.linked("best")?.unwrap().get::<&str>("name")?, "Grace");
    assert_eq!(person.get::<Value>("best")?, Value::Link(grace));
    assert_eq!(person.list("friends")?.iter().collect::<Result<Vec<realm::ObjectKey>>>()?, [grace, alan]);
    assert_eq!(person.list("notes")?.iter().collect::<Result<Vec<&str>>>()?, ["three"]);
    assert_eq!(names(&realm, "ANY friends.name == 'Alan'", &[])?, ["Ada"]);
    assert_eq!(names(&realm, "best == $0", &[grace.into()])?, ["Ada"]);

    // Links to a deleted object go away.
    realm.write(|tx| tx.delete(grace))?;
    let person = realm.get(ada)?.unwrap();
    assert!(person.linked("best")?.is_none());
    assert_eq!(person.list("friends")?.len()?, 1);
    assert!(realm.get(grace)?.is_none());
    Ok(())
}

#[test]
fn a_failed_transaction_changes_nothing() -> Result<()> {
    let directory = Directory::new("rollback");
    let mut realm = people(&directory);
    let result: Result<()> = realm.write(|tx| {
        tx.delete_all("Person")?;
        assert!(tx.all("Person")?.is_empty()?);
        tx.create_with_key("Person", 7)?.set("name", 5)?;
        Ok(())
    });
    assert!(result.is_err());
    assert_eq!(realm.all("Person")?.len()?, 3);

    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        realm.write(|tx| -> Result<()> {
            tx.delete_all("Person")?;
            panic!("in a transaction")
        })
    }));
    assert!(panicked.is_err());
    assert_eq!(realm.all("Person")?.len()?, 3);

    let mut transaction = realm.begin()?;
    transaction.delete_all("Person")?;
    drop(transaction);
    assert_eq!(realm.all("Person")?.len()?, 3);
    Ok(())
}

#[test]
fn errors() -> Result<()> {
    let directory = Directory::new("errors");
    let mut realm = people(&directory);
    let ada = realm.find("Person", 1)?.unwrap();
    assert!(ada.get::<i64>("name").is_err());
    assert!(ada.get::<i64>("size").is_err());
    assert!(ada.get::<Value>("notes").is_err());
    assert!(ada.list("name").is_err());
    realm.write(|tx| {
        assert!(tx.create("Person").is_err());
        assert!(tx.create_with_key("Person", 1).is_err());
        assert!(tx.create_with_key("Person", "one").is_err());
        let (mut ada, is_new) = tx.find_or_create("Person", 1)?;
        assert!(!is_new);
        assert!(ada.set("name", Value::Null).is_err());
        assert!(ada.set("notes", "a").is_err());
        assert!(ada.set("id", 9).is_err());
        assert!(ada.add("id", 1).is_err());
        assert!(ada.add("name", 1).is_err());
        assert!(ada.add("notes", 1).is_err());
        ada.add("age", 1)?;
        assert_eq!(ada.get::<i64>("age")?, 37);
        Ok(())
    })
}

#[test]
fn versions() -> Result<()> {
    let directory = Directory::new("versions");
    let mut realm = people(&directory);
    let path = directory.0.join("test.realm");
    std::thread::spawn(move || {
        let mut realm = Config::new(path).open().unwrap();
        realm.write(|tx| tx.delete_all("Person")).unwrap();
    })
    .join()
    .unwrap();
    // The other thread has changed the file, but not what this realm shows.
    assert_eq!(names(&realm, "name == 'Ada'", &[])?, ["Ada"]);
    assert!(realm.refresh()?);
    assert!(!realm.refresh()?);
    assert!(realm.all("Person")?.is_empty()?);
    Ok(())
}

#[test]
fn values_of_every_type() -> Result<()> {
    let directory = Directory::new("types");
    let types = [
        ("int", Type::Int, Value::Int(i64::MIN)),
        ("bool", Type::Bool, Value::Bool(true)),
        ("float", Type::Float, Value::Float(1.5)),
        ("double", Type::Double, Value::Double(-0.25)),
        ("string", Type::String, Value::String("grüße 🎉")),
        ("binary", Type::Binary, Value::Binary(b"a\0b")),
        ("timestamp", Type::Timestamp, Value::Timestamp(-5, -999_999_999)),
        ("object_id", Type::ObjectId, Value::ObjectId([7; 12])),
        ("uuid", Type::Uuid, Value::Uuid([9; 16])),
    ];
    let mut class = Class::new("Values").property(Property::new("any", Type::Any));
    for (name, value_type, _) in &types {
        class = class.property(Property::new(*name, value_type.clone()));
        class = class.property(Property::new(format!("{name}_optional"), value_type.clone()).optional());
        class = class.property(Property::new(format!("{name}_list"), value_type.clone()).optional().list());
    }
    for encryption_key in [None, Some([3; 64])] {
        let mut config = Config::new(directory.0.join(format!("{}.realm", encryption_key.is_some()))).class(class.clone());
        if let Some(key) = encryption_key {
            config = config.encryption_key(key);
        }
        let mut realm = config.open()?;
        let key = realm.write(|tx| {
            let mut object = tx.create("Values")?;
            for (name, _, value) in types.clone() {
                object.set(name, value)?.set(&format!("{name}_optional"), value)?;
                assert_eq!(object.get::<Value>(&format!("{name}_optional"))?, value);
                object.set(&format!("{name}_optional"), Value::Null)?;
                let mut list = object.list(&format!("{name}_list"))?;
                list.push(value)?;
                list.push(Value::Null)?;
                object.set("any", value)?;
                assert_eq!(object.get::<Value>("any")?, value);
            }
            Ok::<_, Error>(object.key())
        })?;
        let object = realm.get(key)?.unwrap();
        for (name, _, value) in types.clone() {
            assert_eq!(object.get::<Value>(name)?, value);
            assert_eq!(object.get::<Value>(&format!("{name}_optional"))?, Value::Null);
            let list = object.list(&format!("{name}_list"))?.iter().collect::<Result<Vec<Value>>>()?;
            assert_eq!(list, [value, Value::Null]);
        }
    }
    Ok(())
}
