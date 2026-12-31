# notes

A program for notes, as an example of the crate [`realm`](../../crates/realm). It works in the terminal and has a page for the browser. Both
can run at the same time, in several windows, and each one sees the changes of the others.

```
cargo run --release -p notes -- add "Buy milk" --tag home
cargo run --release -p notes -- list
cargo run --release -p notes -- import ~/my-markdown-files
cargo run --release -p notes -- serve
```

`notes --help` lists the commands. The notes are in `notes.realm` in the current directory, or in the file that `$NOTES_FILE` or `--file` names.
The page is at http://localhost:8080, and only this computer can open it.

What to look at:

- `src/store.rs` has all that uses the realm: the classes, a migration from the first version of the program, a text search, links in both
  directions, tags as a set of links, attachments as embedded objects, and details in a dictionary.
- `src/web.rs` opens a realm for each request, because a realm is for one thread. `/api/changes` waits for changes of any program.
- `watch` in `src/main.rs` prints which notes other programs add, change and delete.
- `tests/program.rs` runs several programs at once, and kills some while they write.
