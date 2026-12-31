//! Notes in a database file: a program for the terminal, with a page for the browser.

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
  attach ID FILE                           Copies a file into a note, in place of one with its name.
  extract ID NAME FILE                     Writes an attachment to a new file.
  delete ID, restore ID                    Moves a note to the trash, or back.
  empty-trash                              Deletes the notes in the trash.
  tags                                     Lists the tags.
  import DIRECTORY                         Adds the Markdown files of a directory.
  export FILE                              Writes all notes as JSON to a new file. '-' is the standard output.
  backup FILE                              Writes a copy of the database file.
  compact                                  Makes the database file as small as possible.
  watch                                    Shows changes until the program is stopped.
  serve [PORT]                             Shows the notes in the browser. The port is 8080 if there is none.

After -- there are no more options. The file is $NOTES_FILE, or notes.database in the current directory.
";

type Any<T> = Result<T, Box<dyn Error>>;

fn main() {
    let mut out = BufWriter::new(io::stdout().lock());
    let result = Arguments::new(std::env::args().skip(1)).and_then(|arguments| run(arguments, &mut out)).and_then(|()| Ok(out.flush()?));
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

/// What stands after the name of the program. A value can look like an option, such as in `--body --help`.
#[derive(Default)]
struct Arguments {
    words: Vec<String>,
    file: Option<String>,
    title: Option<String>,
    body: Option<String>,
    tags: Vec<String>,
    is_trash: bool,
    is_help: bool,
}

impl Arguments {
    fn new(mut all: impl Iterator<Item = String>) -> Any<Self> {
        let mut result = Self::default();
        while let Some(argument) = all.next() {
            let mut value = || all.next().ok_or_else(|| format!("{argument} needs a value"));
            match &*argument {
                "--file" => result.file = Some(value()?),
                "--title" => result.title = Some(value()?),
                "--body" => result.body = Some(value()?),
                "--tag" => result.tags.push(value()?),
                "--trash" => result.is_trash = true,
                "--help" => result.is_help = true,
                "--" => result.words.extend(all.by_ref()),
                option if option.starts_with("--") => return Err(format!("There is no option {option}").into()),
                _ => result.words.push(argument),
            }
        }
        Ok(result)
    }

    /// Fails if there is an option that the command does not have.
    fn check(&self, command: &str) -> Any<()> {
        for (option, is_there, commands) in [
            ("--title", self.title.is_some(), &["edit"][..]),
            ("--body", self.body.is_some(), &["add", "edit"]),
            ("--tag", !self.tags.is_empty(), &["add", "list"]),
            ("--trash", self.is_trash, &["list"]),
        ] {
            if is_there && !commands.contains(&command) {
                return Err(format!("{command} has no option {option}").into());
            }
        }
        if command == "list" && self.tags.len() > 1 {
            return Err("list has only one --tag".into());
        }
        Ok(())
    }
}

/// A new file. One that exists stays as it is: it could even be the one with the notes.
fn create(path: &str) -> Any<std::fs::File> {
    std::fs::File::create_new(path).map_err(|error| format!("{path}: {error}").into())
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

fn run(arguments: Arguments, out: &mut impl Write) -> Any<()> {
    let [command, words @ ..] = &*arguments.words else {
        out.write_all(HELP.as_bytes())?;
        return Ok(());
    };
    if arguments.is_help {
        out.write_all(HELP.as_bytes())?;
        return Ok(());
    }
    arguments.check(command)?;
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let file = arguments.file.map(PathBuf::from).or_else(|| std::env::var_os("NOTES_FILE").map(PathBuf::from));
    let file = file.unwrap_or_else(|| "notes.nmdb".into());
    let (title, tags, trash) = (arguments.title, arguments.tags, arguments.is_trash);
    let body = arguments.body.map(text).transpose()?;

    let mut database = store::config(&file).open().map_err(|error| format!("{} does not open: {error}", file.display()))?;
    match (&**command, &*words) {
        ("add", [title]) => {
            let draft = Draft { title: title.to_string(), body: body.unwrap_or_default(), tags, ..Draft::default() };
            let id = database.write(|tx| store::add(tx, &draft))?;
            writeln!(out, "Added note {id}.")?;
        }
        ("list", words) => {
            let words = words.join(" ");
            let filter = Filter { words: &words, tag: tags.first().map(String::as_str), trash };
            for note in store::list(&database, &filter)? {
                writeln!(out, "{}", line(&note))?;
            }
        }
        ("show", [id]) => {
            let note = store::note(&database, number(id)?)?.ok_or_else(|| format!("There is no note {id}"))?;
            show(out, &note)?;
        }
        ("edit", [id]) => {
            if title.is_none() && body.is_none() {
                return Err("edit needs --title or --body".into());
            }
            let edited = database.write(|tx| {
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
            found(id, database.write(|tx| Ok::<_, nmdb::Error>(store::set_tags(tx, number, tags.iter().copied())? && store::edit(tx, number, |_| Ok(()))?))?)?;
        }
        ("pin" | "unpin", [id]) => {
            let number = number(id)?;
            found(id, database.write(|tx| store::edit(tx, number, |note| note.set("pinned", command == "pin").map(drop)))?)?;
        }
        ("delete" | "restore", [id]) => {
            let number = number(id)?;
            let deleted = (command == "delete").then(SystemTime::now);
            found(id, database.write(|tx| store::edit(tx, number, |note| note.set("deleted", deleted).map(drop)))?)?;
        }
        ("link", [from, to]) => {
            let (from_number, to_number) = (number(from)?, number(to)?);
            found(&format!("{from} or {to}"), database.write(|tx| store::link(tx, from_number, to_number))?)?;
        }
        ("attach", [id, path]) => {
            let (number, path) = (number(id)?, Path::new(path));
            let data = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
            let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
            found(id, database.write(|tx| store::attach(tx, number, &name, &data))?)?;
        }
        ("extract", [id, name, path]) => {
            let data = store::attachment(&database, number(id)?, name)?.ok_or_else(|| format!("Note {id} has no file {name:?}"))?;
            create(path)?.write_all(data).map_err(|error| format!("{path}: {error}"))?;
        }
        ("empty-trash", []) => {
            let count = database.write(store::empty_trash)?;
            writeln!(out, "Deleted {count} notes.")?;
        }
        ("tags", []) => {
            for (name, count) in store::tags(&database)? {
                writeln!(out, "{count:6}  {name}")?;
            }
        }
        ("import", [directory]) => {
            let drafts = import::directory(Path::new(directory))?;
            database.write(|tx| drafts.iter().try_for_each(|draft| store::add(tx, draft).map(drop)))?;
            writeln!(out, "Added {} notes.", drafts.len())?;
        }
        ("export", ["-"]) => json::export(&database, out)?,
        ("export", [path]) => {
            let mut file = BufWriter::new(create(path)?);
            json::export(&database, &mut file)?;
            file.flush()?;
        }
        ("backup", [path]) => database.write_copy(path, None)?,
        ("compact", []) => {
            let before = std::fs::metadata(&file)?.len();
            if !database.compact()? {
                return Err("Another program uses the file".into());
            }
            writeln!(out, "The file had {before} bytes, and has {} now.", std::fs::metadata(&file)?.len())?;
        }
        ("watch", []) => watch(&mut database, out)?,
        ("serve", []) => web::serve(database, file, 8080)?,
        ("serve", [port]) => web::serve(database, file, port.parse().map_err(|_| format!("{port:?} is not a port"))?)?,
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
fn watch(database: &mut nmdb::Database, out: &mut impl Write) -> Any<()> {
    let mut watch = store::find(database, &Filter::default())?.watch()?;
    let mut shown = store::list(database, &Filter::default())?;
    writeln!(out, "Watching {} notes.", shown.len())?;
    loop {
        out.flush()?;
        database.changed().wait(Duration::MAX)?;
        database.refresh()?;
        let changes = watch.changes();
        if changes.iter().all(nmdb::Changes::is_empty) {
            // The first changes are empty. The next indexes are those of the list of now.
            shown = store::list(database, &Filter::default())?;
            continue;
        }
        let now = store::list(database, &Filter::default())?;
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
