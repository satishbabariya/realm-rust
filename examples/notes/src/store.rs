//! The notes in the database file.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::SystemTime;

use nmdb::{Class, Config, Migration, Object, ObjectMut, Property, Result, Transaction, Type, Value, View};

/// A note, without its text and its attachments.
pub struct Summary {
    pub id: i64,
    pub title: String,
    pub changed: SystemTime,
    pub is_pinned: bool,
    pub tags: Vec<String>,
}

pub struct Note {
    pub summary: Summary,
    pub body: String,
    pub created: SystemTime,
    pub is_in_trash: bool,
    /// The notes that this one has a link to, and those with a link to this one
    pub links: Vec<(i64, String)>,
    pub linked_from: Vec<(i64, String)>,
    pub attachments: Vec<(String, usize)>,
    /// What an imported file had in its head, such as the author
    pub details: Vec<(String, String)>,
}

/// What a new note has.
#[derive(Default)]
pub struct Draft {
    pub title: String,
    pub body: String,
    pub tags: Vec<String>,
    pub details: Vec<(String, String)>,
}

/// Which notes to list.
#[derive(Default)]
pub struct Filter<'a> {
    /// Words that the title or the text must have. `word*` is the start of one, `-word` must not be there.
    pub words: &'a str,
    pub tag: Option<&'a str>,
    pub trash: bool,
}

/// How to open the file. Every thread opens it for itself.
pub fn config(path: &Path) -> Config {
    let link = |class: &str| Type::Link(class.into());
    let note = Class::new("Note")
        .primary_key("id", Type::Int)
        .property(Property::new("title", Type::String).full_text())
        .property(Property::new("body", Type::String).full_text())
        .property(Property::new("created", Type::Timestamp))
        .property(Property::new("changed", Type::Timestamp))
        .property(Property::new("pinned", Type::Bool))
        .property(Property::new("deleted", Type::Timestamp).optional())
        .property(Property::new("tags", link("Tag")).set())
        .property(Property::new("links", link("Note")).list())
        .property(Property::new("attachments", link("Attachment")).list())
        .property(Property::new("details", Type::String).dictionary());
    let tag = Class::new("Tag").primary_key("name", Type::String);
    let attachment = Class::new("Attachment")
        .embedded()
        .property(Property::new("name", Type::String))
        .property(Property::new("data", Type::Binary));
    let counter = Class::new("Counter").primary_key("name", Type::String).property(Property::new("last", Type::Int));
    Config::new(path).class(note).class(tag).class(attachment).class(counter).schema_version(2).migration(migrate)
}

/// Version 1 had the tags as one text, such as "home, garden", and only the time of the last change.
fn migrate(old: &View, new: &mut Migration) -> Result<()> {
    if old.schema_version() < 2 && old.classes().iter().any(|class| class == "Note") {
        for note in &old.all("Note")? {
            let note = note?;
            let (id, tags, changed) = (note.get::<i64>("id")?, note.get::<&str>("tags")?, note.get::<SystemTime>("changed")?);
            new.find_or_create("Note", id)?.0.set("created", changed)?;
            set_tags(new, id, tags.split(','))?;
        }
    }
    Ok(())
}

fn not_deleted(filter: &Filter) -> &'static str {
    if filter.trash { "deleted != nil" } else { "deleted == nil" }
}

/// The notes of a filter, pinned ones first and then the last changed ones.
pub fn list(database: &View, filter: &Filter) -> Result<Vec<Summary>> {
    find(database, filter)?.iter().map(|note| summary(&note?)).collect()
}

/// The results for [`list`], which can also be watched.
pub fn find<'r>(database: &'r View, filter: &Filter) -> Result<nmdb::Results<'r>> {
    let mut query = not_deleted(filter).to_string();
    let mut arguments: Vec<Value> = Vec::new();
    if !filter.words.trim().is_empty() {
        query += " AND (title TEXT $0 OR body TEXT $0)";
        arguments.push(filter.words.into());
    }
    if let Some(tag) = filter.tag {
        query += &format!(" AND tags.name == ${}", arguments.len());
        arguments.push(tag.into());
    }
    query += " SORT(pinned DESC, changed DESC, id DESC)";
    database.query("Note", &query, &arguments)
}

fn summary(note: &Object) -> Result<Summary> {
    let mut tags: Vec<String> = note.set_of("tags")?.objects().map(|tag| tag?.get("name")).collect::<Result<_>>()?;
    tags.sort();
    Ok(Summary {
        id: note.get("id")?,
        title: note.get("title")?,
        changed: note.get("changed")?,
        is_pinned: note.get("pinned")?,
        tags,
    })
}

pub fn note(database: &View, id: i64) -> Result<Option<Note>> {
    let Some(note) = database.find("Note", id)? else { return Ok(None) };
    let title = |note: Result<Object>| -> Result<(i64, String)> {
        let note = note?;
        Ok((note.get("id")?, note.get("title")?))
    };
    let details = note.dictionary("details")?;
    let mut details: Vec<_> = details.iter().map(|detail| detail.map(|(key, value)| (key.to_string(), value))).collect::<Result<_>>()?;
    details.sort();
    Ok(Some(Note {
        summary: summary(&note)?,
        body: note.get("body")?,
        created: note.get("created")?,
        is_in_trash: note.get::<Option<SystemTime>>("deleted")?.is_some(),
        links: note.list("links")?.objects().map(title).collect::<Result<_>>()?,
        linked_from: database
            .query("Note", "links == $0 SORT(id ASC)", &[note.key().into()])?
            .iter()
            .map(title)
            .collect::<Result<_>>()?,
        attachments: note
            .list("attachments")?
            .objects()
            .map(|file| {
                let file = file?;
                Ok((file.get("name")?, file.get::<&[u8]>("data")?.len()))
            })
            .collect::<Result<_>>()?,
        details,
    }))
}

/// The tags that notes have, with the number of notes.
pub fn tags(database: &View) -> Result<Vec<(String, usize)>> {
    let mut tags = Vec::new();
    for tag in &database.query("Tag", "TRUEPREDICATE SORT(name ASC)", &[])? {
        let name: String = tag?.get("name")?;
        let count = find(database, &Filter { tag: Some(&name), ..Filter::default() })?.len()?;
        if count > 0 {
            tags.push((name, count));
        }
    }
    Ok(tags)
}

pub fn attachment<'r>(database: &'r View, id: i64, name: &str) -> Result<Option<&'r [u8]>> {
    let Some(note) = database.find("Note", id)? else { return Ok(None) };
    for file in note.list("attachments")?.objects() {
        let file = file?;
        if file.get::<&str>("name")? == name {
            return file.get("data").map(Some);
        }
    }
    Ok(None)
}

/// Adds a note and returns its number.
pub fn add(tx: &mut Transaction, draft: &Draft) -> Result<i64> {
    // A number is not used again after its note is deleted, because someone could still have it open. A file of version 1 has no counter.
    let largest = tx.all("Note")?.max::<i64>("id")?.unwrap_or(0);
    let mut counter = tx.find_or_create("Counter", "Note")?.0;
    let id = largest.max(counter.get("last")?) + 1;
    counter.set("last", id)?;
    let now = SystemTime::now();
    let mut note = tx.create_with_key("Note", id)?;
    note.set("title", &draft.title)?.set("body", &draft.body)?.set("created", now)?.set("changed", now)?;
    let mut details = note.dictionary("details")?;
    for (key, value) in &draft.details {
        details.insert(key, value)?;
    }
    set_tags(tx, id, draft.tags.iter().map(String::as_str))?;
    Ok(id)
}

/// Changes a note with `change`. False if there is no such note.
pub fn edit(tx: &mut Transaction, id: i64, change: impl FnOnce(&mut ObjectMut) -> Result<()>) -> Result<bool> {
    let Some(mut note) = tx.find_mut("Note", id)? else { return Ok(false) };
    change(&mut note)?;
    note.set("changed", SystemTime::now())?;
    Ok(true)
}

/// Gives a note these tags and no others.
pub fn set_tags<'t>(tx: &mut Transaction, id: i64, tags: impl Iterator<Item = &'t str>) -> Result<bool> {
    let names: BTreeSet<_> = tags.map(str::trim).filter(|name| !name.is_empty()).collect();
    let mut keys = Vec::new();
    for name in names {
        keys.push(tx.find_or_create("Tag", name)?.0.key());
    }
    let Some(mut note) = tx.find_mut("Note", id)? else { return Ok(false) };
    let mut set = note.set_of("tags")?;
    set.clear()?;
    for key in keys {
        set.insert(key)?;
    }
    Ok(true)
}

/// Adds a link from one note to another. False if one of them does not exist.
pub fn link(tx: &mut Transaction, from: i64, to: i64) -> Result<bool> {
    let Some(to) = tx.find("Note", to)?.map(|note| note.key()) else { return Ok(false) };
    edit(tx, from, |note| {
        let mut links = note.list("links")?;
        if links.view().index_of(to)?.is_none() {
            links.push(to)?;
        }
        Ok(())
    })
}

/// Adds a file. It takes the place of one with the same name.
pub fn attach(tx: &mut Transaction, id: i64, name: &str, data: &[u8]) -> Result<bool> {
    edit(tx, id, |note| {
        let mut files = note.list("attachments")?;
        let names: Vec<String> = files.view().objects().map(|file| file?.get("name")).collect::<Result<_>>()?;
        match names.iter().position(|known| known == name) {
            Some(index) => files.object(index)?.set("data", data)?,
            None => files.push_embedded()?.set("name", name)?.set("data", data)?,
        };
        Ok(())
    })
}

/// Deletes what is in the trash, and tags that nothing has any more. Returns how many notes that were.
pub fn empty_trash(tx: &mut Transaction) -> Result<usize> {
    let count = tx.delete_where("Note", "deleted != nil", &[])?;
    tx.delete_where("Tag", "@links.@count == 0", &[])?;
    Ok(count)
}
