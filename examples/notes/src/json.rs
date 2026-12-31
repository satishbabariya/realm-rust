//! Writes notes as JSON.

use std::fmt::Write as _;
use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};

use nmdb::View;

use crate::store::{self, Filter, Note, Summary};

/// A JSON string.
pub fn string(text: &str) -> String {
    let mut result = String::from('"');
    for character in text.chars() {
        match character {
            '"' | '\\' => result.extend(['\\', character]),
            '\n' => result += "\\n",
            '\0'..='\x1f' => write!(result, "\\u{:04x}", character as u32).unwrap(),
            _ => result.push(character),
        }
    }
    result.push('"');
    result
}

pub fn array(elements: impl IntoIterator<Item = String>) -> String {
    format!("[{}]", elements.into_iter().collect::<Vec<_>>().join(","))
}

fn summary_fields(note: &Summary) -> String {
    let (title, changed) = (string(&note.title), string(&date(note.changed)));
    let tags = array(note.tags.iter().map(|tag| string(tag)));
    format!("\"id\":{},\"title\":{title},\"changed\":{changed},\"pinned\":{},\"tags\":{tags}", note.id, note.is_pinned)
}

pub fn summary(note: &Summary) -> String {
    format!("{{{}}}", summary_fields(note))
}

pub fn note(note: &Note) -> String {
    let links = |notes: &[(i64, String)]| array(notes.iter().map(|(id, title)| format!("{{\"id\":{id},\"title\":{}}}", string(title))));
    let files = array(note.attachments.iter().map(|(name, size)| format!("{{\"name\":{},\"size\":{size}}}", string(name))));
    let details: Vec<_> = note.details.iter().map(|(key, value)| format!("{}:{}", string(key), string(value))).collect();
    format!(
        "{{{},\"body\":{},\"created\":{},\"trash\":{},\"links\":{},\"linkedFrom\":{},\"files\":{files},\"details\":{{{}}}}}",
        summary_fields(&note.summary),
        string(&note.body),
        string(&date(note.created)),
        note.is_in_trash,
        links(&note.links),
        links(&note.linked_from),
        details.join(",")
    )
}

/// Writes all notes, with those in the trash.
pub fn export(database: &View, out: &mut impl Write) -> Result<(), Box<dyn std::error::Error>> {
    let mut separator = "[\n";
    for trash in [false, true] {
        for summary in store::list(database, &Filter { trash, ..Filter::default() })? {
            if let Some(found) = store::note(database, summary.id)? {
                write!(out, "{separator}{}", note(&found))?;
                separator = ",\n";
            }
        }
    }
    writeln!(out, "{}]", if separator == "[\n" { "[" } else { "\n" })?;
    Ok(())
}

/// A time in UTC, such as `2026-01-31 12:00`.
pub fn date(time: SystemTime) -> String {
    let seconds = match time.duration_since(UNIX_EPOCH) {
        Ok(after) => after.as_secs() as i64,
        Err(before) => {
            let before = before.duration();
            -(before.as_secs() as i64) - i64::from(before.subsec_nanos() > 0)
        }
    };
    let (days, minutes) = (seconds.div_euclid(86400), seconds.rem_euclid(86400) / 60);
    // The days since 0000-03-01, in parts of 400 years. The leap day is the last of a year then.
    let days = days + 719_468;
    let (era, day) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day_of_month = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day_of_month:02} {:02}:{:02}", minutes / 60, minutes % 60)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn texts() {
        assert_eq!(super::string("a\"\\\n\u{1}é"), "\"a\\\"\\\\\\n\\u0001é\"");
        assert_eq!(super::date(UNIX_EPOCH), "1970-01-01 00:00");
        assert_eq!(super::date(UNIX_EPOCH + Duration::from_secs(1_709_210_096)), "2024-02-29 12:34");
        assert_eq!(super::date(UNIX_EPOCH - Duration::from_secs(60)), "1969-12-31 23:59");
        assert_eq!(super::date(UNIX_EPOCH - Duration::from_millis(60_500)), "1969-12-31 23:58");
    }
}
