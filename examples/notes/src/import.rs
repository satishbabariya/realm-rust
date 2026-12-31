//! Reads Markdown files.

use std::io;
use std::path::Path;

use crate::store::Draft;

/// The notes of all `.md` files below a directory, in the order of their paths.
pub fn directory(path: &Path) -> io::Result<Vec<Draft>> {
    let mut paths: Vec<_> = std::fs::read_dir(path)?.map(|entry| entry.map(|entry| entry.path())).collect::<io::Result<_>>()?;
    paths.sort();
    let mut drafts = Vec::new();
    for path in paths {
        // A link could lead back to a directory above.
        if path.is_dir() && !path.is_symlink() {
            drafts.extend(directory(&path)?);
        } else if path.extension().is_some_and(|extension| extension == "md") {
            let bytes = std::fs::read(&path)?;
            let name = path.file_stem().unwrap_or_default().to_string_lossy();
            drafts.push(file(&name, &String::from_utf8_lossy(&bytes)));
        }
    }
    Ok(drafts)
}

/// A file can start with lines such as `tags: home, garden` between two lines `---`. The title is there, or in the first line
/// `# Title`, or it is the name of the file.
fn file(name: &str, text: &str) -> Draft {
    let mut draft = Draft::default();
    // Files from Windows
    let text = &*text.replace("\r\n", "\n");
    let mut body = text;
    if let Some((head, rest)) = text.strip_prefix("---\n").and_then(|rest| rest.split_once("\n---\n")) {
        body = rest;
        for (key, value) in head.lines().filter_map(|line| line.split_once(':')) {
            let value = value.trim();
            match key.trim() {
                "title" => draft.title = value.trim_matches('"').into(),
                "tags" => draft.tags = value.trim_matches(['[', ']']).split(',').map(|tag| tag.trim().into()).collect(),
                key => draft.details.push((key.into(), value.into())),
            }
        }
    }
    body = body.trim_start_matches('\n');
    if draft.title.is_empty() {
        if let Some(rest) = body.strip_prefix("# ") {
            let (title, rest) = rest.split_once('\n').unwrap_or((rest, ""));
            draft.title = title.trim().into();
            body = rest.trim_start_matches('\n');
        }
    }
    if draft.title.is_empty() {
        draft.title = name.into();
    }
    draft.body = body.into();
    draft
}

#[cfg(test)]
mod tests {
    use super::file;

    #[test]
    fn heads() {
        let draft = file("a", "---\ntitle: \"Soup\"\ntags: [food, winter]\nauthor: Ada\n---\n\nBoil water.\n");
        assert_eq!((&*draft.title, &*draft.body), ("Soup", "Boil water.\n"));
        assert_eq!(draft.tags, ["food", "winter"]);
        assert_eq!(draft.details, [("author".into(), "Ada".into())]);
        let draft = file("a", "---\r\ntags: food\r\n---\r\n# Soup\r\n\r\nBoil\r\n");
        assert_eq!((&*draft.title, &*draft.body, draft.tags.len()), ("Soup", "Boil\n", 1));
        let draft = file("a", "# Soup\n\nBoil water.");
        assert_eq!((&*draft.title, &*draft.body), ("Soup", "Boil water."));
        let draft = file("a", "---\nno end");
        assert_eq!((&*draft.title, &*draft.body), ("a", "---\nno end"));
    }
}
