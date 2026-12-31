//! A page for the browser. The server answers only this computer.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use nmdb::{Database, Transaction};

use crate::json;
use crate::store::{self, Draft, Filter};

const PAGE: &str = include_str!("page.html");
const MAX_BODY: usize = 10 << 20;

struct Request {
    method: String,
    path: String,
    /// Those after the `?`, and those of a form
    values: HashMap<String, String>,
    /// The page of another website can send requests to this server too. They have another host or origin.
    is_foreign: bool,
}

struct Response {
    status: &'static str,
    content_type: &'static str,
    body: Vec<u8>,
}

impl Response {
    fn json(text: String) -> Self {
        Response { status: "200 OK", content_type: "application/json", body: text.into() }
    }

    fn error(status: &'static str, message: &str) -> Self {
        Response { status, content_type: "text/plain; charset=utf-8", body: message.into() }
    }

    fn not_found() -> Self {
        Self::error("404 Not Found", "There is no such note or page.")
    }
}

/// `_database` stays open so that the threads open theirs faster.
pub fn serve(_database: Database, file: PathBuf, port: u16) -> io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    println!("The notes are at http://{}", listener.local_addr()?);
    io::stdout().flush()?;
    let file: Arc<PathBuf> = file.into();
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let file = file.clone();
        std::thread::spawn(move || {
            // The browser can go away at any time.
            let _ = answer(stream, &file);
        });
    }
    Ok(())
}

fn answer(mut stream: TcpStream, file: &PathBuf) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let request = match read(&stream)? {
        Some(request) if !request.is_foreign => request,
        Some(_) => return send(&mut stream, &Response::error("403 Forbidden", "The request is from another website.")),
        None => return send(&mut stream, &Response::error("400 Bad Request", "The request is not valid.")),
    };
    // A database is for one thread. It is closed after the answer, so that it does not keep an old version in the file.
    let mut database = match store::config(file).open() {
        Ok(database) => database,
        Err(error) => return send(&mut stream, &Response::error("500 Internal Server Error", &error.to_string())),
    };
    if request.path == "/api/changes" {
        return send_changes(stream, database);
    }
    let response =
        respond(&mut database, &request).unwrap_or_else(|error| Response::error("400 Bad Request", &error.to_string()));
    send(&mut stream, &response)
}

fn send(stream: &mut TcpStream, response: &Response) -> io::Result<()> {
    let Response { status, content_type, body } = response;
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nX-Content-Type-Options: nosniff\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)?;
    stream.flush()
}

/// Tells the browser whenever something changed, also by another program.
fn send_changes(mut stream: TcpStream, mut database: Database) -> io::Result<()> {
    stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n")?;
    loop {
        // The database goes to the new version, because it would keep the old one in the file.
        let changed =
            database.changed().wait(Duration::from_secs(15)).and_then(|changed| Ok(database.refresh()? || changed));
        match changed {
            Ok(true) => stream.write_all(b"data: changed\n\n")?,
            // Without this, nobody would notice that the browser is gone.
            Ok(false) => stream.write_all(b": nothing\n\n")?,
            Err(error) => return Err(io::Error::other(error)),
        }
        stream.flush()?;
    }
}

fn read(stream: &TcpStream) -> io::Result<Option<Request>> {
    let mut reader = BufReader::new(stream.take(MAX_BODY as u64 + (64 << 10)));
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split(' ');
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else { return Ok(None) };
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut request =
        Request { method: method.into(), path: decode(path, false), values: HashMap::new(), is_foreign: true };
    add_values(&mut request.values, query);

    let (mut length, mut host, mut origin) = (0, None, None);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let Some((name, value)) = line.trim_end().split_once(':') else { break };
        let value = value.trim();
        match &*name.to_ascii_lowercase() {
            "content-length" => length = value.parse().unwrap_or(usize::MAX),
            "host" => host = Some(value.to_string()),
            "origin" => origin = Some(value.to_string()),
            _ => {}
        }
    }
    let port = stream.local_addr()?.port();
    let hosts = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    request.is_foreign = !host.is_some_and(|host| hosts.contains(&host))
        || origin.is_some_and(|origin| !hosts.iter().any(|host| origin.strip_prefix("http://") == Some(host)));
    if length > MAX_BODY {
        return Ok(None);
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    add_values(&mut request.values, &String::from_utf8_lossy(&body));
    Ok(Some(request))
}

fn add_values(values: &mut HashMap<String, String>, text: &str) {
    for part in text.split('&').filter(|part| !part.is_empty()) {
        let (name, value) = part.split_once('=').unwrap_or((part, ""));
        values.insert(decode(name, true), decode(value, true));
    }
}

/// Decodes `%20`, and `+` in values.
fn decode(text: &str, has_plus: bool) -> String {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let [first, after @ ..] = rest {
        rest = after;
        let hex = |byte: u8| (byte as char).to_digit(16);
        match (first, after) {
            (b'+', _) if has_plus => bytes.push(b' '),
            (b'%', &[high, low, ref after @ ..]) if hex(high).is_some() && hex(low).is_some() => {
                bytes.push((hex(high).unwrap_or(0) * 16 + hex(low).unwrap_or(0)) as u8);
                rest = after;
            }
            _ => bytes.push(*first),
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn respond(database: &mut Database, request: &Request) -> nmdb::Result<Response> {
    let value = |name: &str| request.values.get(name).map_or("", String::as_str);
    let parts: Vec<&str> = request.path.trim_matches('/').split('/').collect();
    let id = parts.get(2).and_then(|id| id.parse::<i64>().ok());
    Ok(match (&*request.method, &*parts, id) {
        ("GET", [""], _) => Response { status: "200 OK", content_type: "text/html; charset=utf-8", body: PAGE.into() },
        ("GET", ["api", "notes"], _) => {
            let filter = Filter {
                words: value("words"),
                tag: Some(value("tag")).filter(|tag| !tag.is_empty()),
                trash: value("trash") == "1",
            };
            Response::json(json::array(store::list(database, &filter)?.iter().map(json::summary)))
        }
        ("GET", ["api", "tags"], _) => {
            let tags = store::tags(database)?;
            Response::json(json::array(tags.iter().map(|(name, count)| format!("{{\"name\":{},\"count\":{count}}}", json::string(name)))))
        }
        ("GET", ["api", "notes", _], Some(id)) => match store::note(database, id)? {
            Some(note) => Response::json(json::note(&note)),
            None => Response::not_found(),
        },
        // Never as a page, because a file could have a script that uses this server.
        ("GET", ["api", "files", _, name], Some(id)) => match store::attachment(database, id, name)? {
            Some(data) => Response { status: "200 OK", content_type: "application/octet-stream", body: data.into() },
            None => Response::not_found(),
        },
        ("POST", ["api", "notes"], _) => {
            let draft = Draft { title: value("title").into(), body: value("body").into(), tags: tags(value("tags")), ..Draft::default() };
            let id = database.write(|tx| store::add(tx, &draft))?;
            Response::json(id.to_string())
        }
        ("POST", ["api", "notes", _], Some(id)) => done(database.write(|tx| {
            store::edit(tx, id, |note| note.set("title", value("title"))?.set("body", value("body")).map(drop))?;
            store::set_tags(tx, id, value("tags").split(','))
        })?),
        ("POST", ["api", "notes", _, action], Some(id)) => {
            let set = |tx: &mut Transaction| match *action {
                "pin" | "unpin" => store::edit(tx, id, |note| note.set("pinned", *action == "pin").map(drop)),
                "delete" | "restore" => {
                    let deleted = (*action == "delete").then(SystemTime::now);
                    store::edit(tx, id, |note| note.set("deleted", deleted).map(drop))
                }
                _ => Ok(false),
            };
            done(database.write(set)?)
        }
        _ => Response::not_found(),
    })
}

fn tags(text: &str) -> Vec<String> {
    text.split(',').map(Into::into).collect()
}

fn done(found: bool) -> Response {
    if found { Response::json("true".into()) } else { Response::not_found() }
}

#[cfg(test)]
mod tests {
    use super::decode;

    #[test]
    fn decoding() {
        assert_eq!(decode("a+b%20c%C3%A9%zz%2", true), "a b cé%zz%2");
        assert_eq!(decode("a+b", false), "a+b");
    }
}
