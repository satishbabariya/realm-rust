//! Runs the program as a person would: several at once, stopped in the middle, and with a file of an older version.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, SystemTime};

use nmdb::{Class, Config, Error, Property, Type};

/// A directory with a file of notes. It is deleted at the end.
struct Notes(PathBuf);

impl Notes {
    fn new(test: &str) -> Self {
        let path = std::env::temp_dir().join(format!("notes-{}-{test}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Notes(path)
    }

    fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_notes"));
        command.args(arguments).env("NOTES_FILE", self.0.join("notes.nmdb")).current_dir(&self.0).stdin(Stdio::null());
        command
    }

    fn output(&self, arguments: &[&str]) -> Output {
        self.command(arguments).output().unwrap()
    }

    /// What the program prints. It must not complain.
    fn run(&self, arguments: &[&str]) -> String {
        let output = self.output(arguments);
        assert!(output.status.success() && output.stderr.is_empty(), "{arguments:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn fails(&self, arguments: &[&str]) -> String {
        let output = self.output(arguments);
        assert_eq!(output.status.code(), Some(1), "{arguments:?}: {output:?}");
        String::from_utf8(output.stderr).unwrap()
    }

    /// The titles that `list` prints, without the number, the time and the tags.
    fn titles(&self, arguments: &[&str]) -> Vec<String> {
        let lines = self.run(&[&["list"], arguments].concat());
        lines.lines().map(|line| line[26..].split(" #").next().unwrap().into()).collect()
    }
}

impl Drop for Notes {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A program that runs until the end of the test, and the lines that it prints.
struct Running(Child, Receiver<String>);

impl Running {
    fn new(mut command: Command) -> Self {
        let mut child = command.stdout(Stdio::piped()).spawn().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let (sender, lines) = channel();
        std::thread::spawn(move || output.lines().map_while(Result::ok).try_for_each(|line| sender.send(line)));
        Running(child, lines)
    }

    fn line(&self) -> String {
        self.1.recv_timeout(Duration::from_secs(60)).unwrap()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn everyday_use() {
    let notes = Notes::new("everyday");
    assert_eq!(notes.run(&["add", "Buy milk", "--tag", "home", "--tag", "shop"]), "Added note 1.\n");
    notes.run(&["add", "Trees", "--body", "The storage is a B+ tree", "--tag", "work"]);
    notes.run(&["add", "Größe", "--body", "crème brûlée"]);
    assert_eq!(notes.titles(&[]), ["Größe", "Trees", "Buy milk"]);
    assert_eq!(notes.titles(&["stor*"]), ["Trees"]);
    assert_eq!(notes.titles(&["creme", "brulee"]), ["Größe"]);
    assert_eq!(notes.titles(&["--tag", "home"]), ["Buy milk"]);
    notes.run(&["pin", "1"]);
    assert_eq!(notes.titles(&[]), ["Buy milk", "Größe", "Trees"]);

    // Links and attachments.
    notes.run(&["link", "1", "2"]);
    notes.run(&["link", "1", "2"]);
    std::fs::write(notes.0.join("data"), [0, 159, 146, 150]).unwrap();
    notes.run(&["attach", "1", "data"]);
    let shown = notes.run(&["show", "1"]);
    assert_eq!(shown.matches("Link to 2 Trees").count(), 1);
    assert!(shown.contains("File data (4 bytes)"));
    assert!(notes.run(&["show", "2"]).contains("Link from 1 Buy milk"));
    notes.run(&["extract", "1", "data", "copy"]);
    assert_eq!(std::fs::read(notes.0.join("copy")).unwrap(), [0, 159, 146, 150]);

    // The trash. A backup is another file with all notes.
    notes.run(&["delete", "1"]);
    assert_eq!((notes.titles(&[]).len(), notes.titles(&["--trash"]).len()), (2, 1));
    assert_eq!(notes.run(&["tags"]), "     1  work\n");
    notes.run(&["backup", "backup.nmdb"]);
    assert!(notes.fails(&["backup", "backup.nmdb"]).contains("exists"));
    assert_eq!(notes.run(&["empty-trash"]), "Deleted 1 notes.\n");
    assert_eq!(notes.run(&["empty-trash"]), "Deleted 0 notes.\n");
    assert!(notes.fails(&["show", "1"]).contains("no note 1"));
    // The number of a deleted note is not used again.
    assert_eq!(notes.run(&["add", "Short", "--body", "--help"]), "Added note 4.\n");
    assert!(notes.run(&["show", "4"]).ends_with("--help\n"));
    notes.run(&["delete", "4"]);
    notes.run(&["empty-trash"]);
    assert_eq!(notes.run(&["add", "Shorter"]), "Added note 5.\n");
    // The last changed one is the first.
    notes.run(&["tag", "2", "work", "tree"]);
    assert_eq!(notes.titles(&[]), ["Trees", "Shorter", "Größe"]);
    // A second file with the same name takes the place of the first.
    std::fs::write(notes.0.join("data"), "new").unwrap();
    notes.run(&["attach", "2", "copy"]);
    notes.run(&["attach", "2", "data"]);
    notes.run(&["attach", "2", "data"]);
    assert_eq!(notes.run(&["show", "2"]).matches("File data (3 bytes)").count(), 1);
    // Never over a file that exists, such as that of the notes.
    assert!(notes.fails(&["export", "notes.nmdb"]).contains("exists"));
    assert!(notes.fails(&["extract", "2", "data", "notes.nmdb"]).contains("exists"));
    assert!(notes.fails(&["show", "2", "--trash"]).contains("no option"));
    assert!(!notes.run(&["show", "2"]).contains("Link from"));
    notes.run(&["--file", "backup.nmdb", "restore", "1"]);
    assert!(notes.run(&["--file", "backup.nmdb", "show", "1"]).contains("File data (4 bytes)"));

    assert!(notes.run(&["compact"]).starts_with("The file had "));
    notes.run(&["edit", "3", "--title", "Size"]);
    assert_eq!((notes.titles(&["size"]), notes.titles(&["größe"])), (vec!["Size".into()], vec![]));
    assert!(notes.run(&["export", "-"]).contains("\"body\":\"crème brûlée\""));
    notes.fails(&["edit", "9", "--title", "Size"]);
    notes.fails(&["link", "3", "9"]);
    std::fs::write(notes.0.join("text"), "not a database").unwrap();
    assert!(notes.fails(&["--file", "text", "list"]).contains("text does not open"));
}

/// The first version of the program had other classes.
#[test]
fn a_file_of_version_1() -> Result<(), Error> {
    let notes = Notes::new("version-1");
    let class = Class::new("Note")
        .primary_key("id", Type::Int)
        .property(Property::new("title", Type::String))
        .property(Property::new("body", Type::String))
        .property(Property::new("tags", Type::String))
        .property(Property::new("changed", Type::Timestamp));
    let mut database = Config::new(notes.0.join("notes.nmdb")).class(class).schema_version(1).open()?;
    database.write(|tx| {
        for id in 1..=100 {
            let mut note = tx.create_with_key("Note", id)?;
            note.set("title", &format!("Note {id}"))?.set("body", "an old text")?.set("changed", SystemTime::UNIX_EPOCH)?;
            note.set("tags", ["", "home", "home, garden"][id as usize % 3])?;
        }
        Ok::<_, Error>(())
    })?;
    drop(database);

    // Several programs find the old file at the same time. Only one of them changes it.
    let programs: Vec<_> = (0..4).map(|_| notes.command(&["list", "old", "--tag", "garden"]).stdout(Stdio::piped()).spawn().unwrap()).collect();
    for program in programs {
        let output = program.wait_with_output().unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8(output.stdout).unwrap().lines().count(), 33);
    }
    assert_eq!(notes.run(&["tags"]), "    33  garden\n    67  home\n");
    let note = notes.run(&["show", "2"]);
    assert!(note.contains("Note 2 #garden #home\nCreated 1970-01-01 00:00\n"), "{note}");
    assert_eq!(notes.run(&["add", "A new one"]), "Added note 101.\n");
    Ok(())
}

#[test]
fn many_programs_at_once() {
    let notes = Notes::new("many");
    let watch = Running::new(notes.command(&["watch"]));
    assert_eq!(watch.line(), "Watching 0 notes.");
    std::thread::scope(|scope| {
        for writer in 0..4 {
            let notes = &notes;
            scope.spawn(move || (0..15).for_each(|i| drop(notes.run(&["add", &format!("{writer}-{i}"), "--tag", "load"]))));
        }
    });
    assert_eq!(notes.titles(&["--tag", "load"]).len(), 60);
    // Each note has its own number.
    assert!(notes.run(&["show", "60"]).contains("load") && notes.fails(&["show", "61"]).contains("no note"));
    assert!(notes.fails(&["compact"]).contains("Another program"));

    notes.run(&["add", "The last one"]);
    while watch.line() != "+ The last one" {}
    notes.run(&["edit", "61", "--title", "Another title"]);
    assert_eq!(watch.line(), "~ Another title");
    notes.run(&["delete", "61"]);
    assert_eq!(watch.line(), "- Another title");
    drop(watch);
    // The watching program was killed, and nothing waits for it.
    notes.run(&["compact"]);
}

/// An import is one transaction: all of its notes are there or none.
#[test]
fn killed_while_it_writes() {
    let notes = Notes::new("killed");
    let directory = notes.0.join("import");
    std::fs::create_dir(&directory).unwrap();
    for i in 0..300 {
        std::fs::write(directory.join(format!("{i}.md")), format!("---\ntags: a, b{i}\n---\n# Title {i}\n\n{}\n", "some words ".repeat(50))).unwrap();
    }
    let start = SystemTime::now();
    notes.run(&["import", "import"]);
    let duration = start.elapsed().unwrap();
    let mut count = 300;
    for i in 0..40 {
        let mut program = notes.command(&["import", "import"]).stdout(Stdio::null()).spawn().unwrap();
        std::thread::sleep(duration * i / 32);
        program.kill().unwrap();
        program.wait().unwrap();
        let now = notes.titles(&[]).len();
        assert!(now == count || now == count + 300, "{count} notes, then {now}");
        count = now;
        assert_eq!(notes.titles(&["words", "--tag", "b7"]).len(), count / 300);
    }
    notes.run(&["compact"]);
    assert_eq!(notes.titles(&[]).len(), count);
}

/// The server at this port
struct Server {
    port: u16,
}

impl Server {
    fn send(&self, method: &str, path: &str, headers: &str, body: &str) -> TcpStream {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        let request = format!("{method} {path} HTTP/1.1\r\n{headers}Content-Length: {}\r\n\r\n{body}", body.len());
        stream.write_all(request.as_bytes()).unwrap();
        stream
    }

    /// The status and the body.
    fn ask(&self, method: &str, path: &str, body: &str) -> (u16, String) {
        read(self.send(method, path, &format!("Host: localhost:{}\r\n", self.port), body))
    }
}

fn read(mut stream: TcpStream) -> (u16, String) {
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    (head[9..12].parse().unwrap(), body.into())
}

#[test]
fn the_page_and_the_terminal() {
    let notes = Notes::new("server");
    let program = Running::new(notes.command(&["serve", "0"]));
    let server = Server { port: program.line().rsplit(':').next().unwrap().parse().unwrap() };
    assert!(server.ask("GET", "/", "").1.contains("<title>Notes</title>"));
    let mut changes = BufReader::new(server.send("GET", "/api/changes", &format!("Host: 127.0.0.1:{}\r\n", server.port), ""));
    let mut line = String::new();
    while line != "\r\n" {
        line.clear();
        changes.read_line(&mut line).unwrap();
    }

    assert_eq!(server.ask("POST", "/api/notes", "title=A+%26+B&body=%22text%22&tags=x,+y"), (200, "1".into()));
    line.clear();
    changes.read_line(&mut line).unwrap();
    assert_eq!(line, "data: changed\n");
    assert!(notes.run(&["show", "1"]).contains("A & B #x #y"));
    notes.run(&["edit", "1", "--title", "<b>"]);
    let (status, list) = server.ask("GET", "/api/notes?words=text&tag=x", "");
    assert!(status == 200 && list.contains("\"title\":\"<b>\""), "{list}");
    assert_eq!(server.ask("POST", "/api/notes/1/delete", "").0, 200);
    assert_eq!(server.ask("GET", "/api/notes", ""), (200, "[]".into()));
    for (method, path) in [("GET", "/api/notes/7"), ("POST", "/api/notes/1/shout"), ("GET", "/api/files/1/x"), ("GET", "/x")] {
        assert_eq!(server.ask(method, path, "").0, 404, "{path}");
    }

    // The page of another website
    let host = format!("Host: localhost:{}\r\n", server.port);
    assert_eq!(read(server.send("POST", "/api/notes", &format!("{host}Origin: http://example.com\r\n"), "title=x")).0, 403);
    assert_eq!(read(server.send("GET", "/api/notes", "Host: example.com\r\n", "")).0, 403);

    // Many requests at once, together with the terminal.
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| (0..25).for_each(|_| assert_eq!(server.ask("POST", "/api/notes", "title=web&body=load").0, 200)));
        }
        scope.spawn(|| (0..15).for_each(|_| drop(notes.run(&["add", "terminal", "--body", "load"]))));
    });
    assert_eq!(notes.titles(&["load"]).len(), 115);
}
