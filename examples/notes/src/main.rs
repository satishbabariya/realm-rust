//! Notes in a realm file: a program for the terminal, with a page for the browser.

mod import;
mod json;
mod store;
mod web;

use std::error::Error;
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use store::{Draft, Filter, Summary};

const HELP: &str = "\
notes [--file FILE] COMMAND

  add TITLE [--body TEXT] [--tag TAG]...   Adds a note. With '--body -' the text comes from the standard input.
  list [WORD]... [--tag TAG] [--trash]     Lists notes with all words. word* is the start of a word, -word must be missing.
  show ID                                  Shows a note.
  edit ID [--title TEXT] [--body TEXT]     Changes a note.
  tag ID [TAG]...                          Gives a note these tags and no others.
  pin ID, unpin ID                         Keeps a note at the top, or no longer.
  link ID ID                               Makes a link from the first note to the second.
  attach ID FILE                           Copies a file into a note.
  extract ID NAME FILE                     Writes an attachment to a file.
  delete ID, restore ID                    Moves a note to the trash, or back.
  empty-trash                              Deletes the notes in the trash.
  tags                                     Lists the tags.
  import DIRECTORY                         Adds the Markdown files of a directory.
  export FILE                              Writes all notes as JSON. '-' is the standard output.
  backup FILE                              Writes a copy of the realm file.
  compact                                  Makes the realm file as small as possible.
  watch                                    Shows changes until the program is stopped.
  serve [PORT]                             Shows the notes in the browser. The port is 8080 if there is none.

The file is $NOTES_FILE, or notes.realm in the current directory.
";

type Any<T> = Result<T, Box<dyn Error>>;

fn main() {
    let mut out = BufWriter::new(io::stdout().lock());
    let result = run(std::env::args().skip(1).collect(), &mut out).and_then(|()| Ok(out.flush()?));
    if let Err(error) = result {
        // `notes list | head` closes the output early, which is no error.
        if error.downcast_ref::<io::Error>().is_some_and(|error| error.kind() == io::ErrorKind::BrokenPipe) {
            return;
        }
        drop(out);
        eprintln!("notes: {error}");
        std::process::exit(1);
    }
}

/// Takes `name VALUE` out of the arguments.
fn option(arguments: &mut Vec<String>, name: &str) -> Any<Option<String>> {
    let Some(at) = arguments.iter().position(|argument| argument == name) else { return Ok(None) };
    if at + 1 == arguments.len() {
        return Err(format!("{name} needs a value").into());
    }
    arguments.remove(at);
    Ok(Some(arguments.remove(at)))
}

fn flag(arguments: &mut Vec<String>, name: &str) -> bool {
    let at = arguments.iter().position(|argument| argument == name);
    at.map(|at| arguments.remove(at)).is_some()
}

fn text(value: String) -> Any<String> {
    if value != "-" {
        return Ok(value);
    }
    let mut text = String::new();
    io::stdin().read_to_string(&mut text)?;
    Ok(text)
}

fn number(text: &str) -> Any<i64> {
    text.parse().map_err(|_| format!("{text:?} is not the number of a note").into())
}

fn found(id: &str, found: bool) -> Any<()> {
    if found { Ok(()) } else { Err(format!("There is no note {id}").into()) }
}

fn run(mut arguments: Vec<String>, out: &mut impl Write) -> Any<()> {
    let file = option(&mut arguments, "--file")?.map(PathBuf::from).or_else(|| std::env::var_os("NOTES_FILE").map(PathBuf::from));
    let file = file.unwrap_or_else(|| "notes.realm".into());
    if arguments.is_empty() || flag(&mut arguments, "--help") {
        out.write_all(HELP.as_bytes())?;
        return Ok(());
    }
    let command = arguments.remove(0);
    let mut tags = Vec::new();
    if matches!(&*command, "add" | "list") {
        while let Some(tag) = option(&mut arguments, "--tag")? {
            tags.push(tag);
        }
    }
    let body = if matches!(&*command, "add" | "edit") { option(&mut arguments, "--body")?.map(text).transpose()? } else { None };
    let title = if command == "edit" { option(&mut arguments, "--title")? } else { None };
    let trash = command == "list" && flag(&mut arguments, "--trash");
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();

    let mut realm = store::config(&file).open().map_err(|error| format!("{} does not open: {error}", file.display()))?;
    match (&*command, &*arguments) {
        ("add", [title]) => {
            let draft = Draft { title: title.to_string(), body: body.unwrap_or_default(), tags, ..Draft::default() };
            let id = realm.write(|tx| store::add(tx, &draft))?;
            writeln!(out, "Added note {id}.")?;
        }
        ("list", words) => {
            let words = words.join(" ");
            let filter = Filter { words: &words, tag: tags.first().map(String::as_str), trash };
            for note in store::list(&realm, &filter)? {
                writeln!(out, "{}", line(&note))?;
            }
        }
        ("show", [id]) => {
            let note = store::note(&realm, number(id)?)?.ok_or_else(|| format!("There is no note {id}"))?;
            show(out, &note)?;
        }
        ("edit", [id]) => {
            if title.is_none() && body.is_none() {
                return Err("edit needs --title or --body".into());
            }
            let edited = realm.write(|tx| {
                store::edit(tx, number(id)?, |note| {
                    if let Some(title) = &title {
                        note.set("title", title)?;
                    }
                    if let Some(body) = &body {
                        note.set("body", body)?;
                    }
                    Ok(())
                })
                .map_err(Box::<dyn Error>::from)
            })?;
            found(id, edited)?;
        }
        ("tag", [id, tags @ ..]) => {
            let number = number(id)?;
            found(id, realm.write(|tx| store::set_tags(tx, number, tags.iter().copied()))?)?;
        }
        ("pin" | "unpin", [id]) => {
            let number = number(id)?;
            found(id, realm.write(|tx| store::edit(tx, number, |note| note.set("pinned", command == "pin").map(drop)))?)?;
        }
        ("delete" | "restore", [id]) => {
            let number = number(id)?;
            let deleted = (command == "delete").then(SystemTime::now);
            found(id, realm.write(|tx| store::edit(tx, number, |note| note.set("deleted", deleted).map(drop)))?)?;
        }
        ("link", [from, to]) => {
            let (from_number, to_number) = (number(from)?, number(to)?);
            found(&format!("{from} or {to}"), realm.write(|tx| store::link(tx, from_number, to_number))?)?;
        }
        ("attach", [id, path]) => {
            let (number, path) = (number(id)?, Path::new(path));
            let data = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
            let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
            found(id, realm.write(|tx| store::attach(tx, number, &name, &data))?)?;
        }
        ("extract", [id, name, path]) => {
            let data = store::attachment(&realm, number(id)?, name)?.ok_or_else(|| format!("Note {id} has no file {name:?}"))?;
            std::fs::write(path, data).map_err(|error| format!("{path}: {error}"))?;
        }
        ("empty-trash", []) => {
            let count = realm.write(store::empty_trash)?;
            writeln!(out, "Deleted {count} notes.")?;
        }
        ("tags", []) => {
            for (name, count) in store::tags(&realm)? {
                writeln!(out, "{count:6}  {name}")?;
            }
        }
        ("import", [directory]) => {
            let drafts = import::directory(Path::new(directory))?;
            realm.write(|tx| drafts.iter().try_for_each(|draft| store::add(tx, draft).map(drop)))?;
            writeln!(out, "Added {} notes.", drafts.len())?;
        }
        ("export", ["-"]) => json::export(&realm, out)?,
        ("export", [path]) => {
            let mut file = BufWriter::new(std::fs::File::create(path)?);
            json::export(&realm, &mut file)?;
            file.flush()?;
        }
        ("backup", [path]) => realm.write_copy(path, None)?,
        ("compact", []) => {
            let before = std::fs::metadata(&file)?.len();
            if !realm.compact()? {
                return Err("Another program uses the file".into());
            }
            writeln!(out, "The file had {before} bytes, and has {} now.", std::fs::metadata(&file)?.len())?;
        }
        ("watch", []) => watch(&mut realm, out)?,
        ("serve", []) => web::serve(realm, file, 8080)?,
        ("serve", [port]) => web::serve(realm, file, port.parse().map_err(|_| format!("{port:?} is not a port"))?)?,
        _ => return Err(format!("{command} is not a command, or has other arguments. See notes --help.").into()),
    }
    Ok(())
}

fn line(note: &Summary) -> String {
    let pin = if note.is_pinned { '*' } else { ' ' };
    let tags: String = note.tags.iter().map(|tag| format!(" #{tag}")).collect();
    format!("{:5} {pin} {}  {}{tags}", note.id, json::date(note.changed), note.title)
}

fn show(out: &mut impl Write, note: &store::Note) -> io::Result<()> {
    writeln!(out, "{}", line(&note.summary))?;
    writeln!(out, "Created {}{}", json::date(note.created), if note.is_in_trash { ", in the trash" } else { "" })?;
    for (key, value) in &note.details {
        writeln!(out, "{key}: {value}")?;
    }
    for (what, notes) in [("Link to", &note.links), ("Link from", &note.linked_from)] {
        for (id, title) in notes {
            writeln!(out, "{what} {id} {title}")?;
        }
    }
    for (name, size) in &note.attachments {
        writeln!(out, "File {name} ({size} bytes)")?;
    }
    if !note.body.is_empty() {
        writeln!(out, "\n{}", note.body.trim_end())?;
    }
    Ok(())
}

/// Prints what other programs change.
fn watch(realm: &mut realm::Realm, out: &mut impl Write) -> Any<()> {
    let mut watch = store::find(realm, &Filter::default())?.watch()?;
    let mut shown = store::list(realm, &Filter::default())?;
    writeln!(out, "Watching {} notes.", shown.len())?;
    loop {
        out.flush()?;
        realm.changed().wait(Duration::MAX)?;
        realm.refresh()?;
        let changes = watch.changes();
        if changes.iter().all(realm::Changes::is_empty) {
            continue;
        }
        let now = store::list(realm, &Filter::default())?;
        // The indexes are those of each step. With several steps, only the first and the last list are known.
        if let [change] = &*changes {
            for &index in &change.deletions {
                if !change.moves.iter().any(|&(from, _)| from == index) {
                    writeln!(out, "- {}", shown[index].title)?;
                }
            }
            for &index in &change.insertions {
                if !change.moves.iter().any(|&(_, to)| to == index) {
                    writeln!(out, "+ {}", now[index].title)?;
                }
            }
            for &index in &change.new_modifications {
                writeln!(out, "~ {}", now[index].title)?;
            }
        } else {
            writeln!(out, "{} notes", now.len())?;
        }
        shown = now;
    }
}
