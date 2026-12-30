//! A parser for JSON, for `realm_set_json()`.
//!
//! It accepts what `nlohmann::json::parse()` accepts, and gives the same values. It tells only that a document is
//! wrong and not where, because the caller does not say it either.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::mem::take;

/// A value of a document.
#[derive(Debug, PartialEq)]
pub(crate) enum Json {
    Null,
    Boolean(bool),
    /// An integer of up to 64 bits. One above the limit of `i64` is stored as the signed number with the same bits.
    Integer(i64),
    /// All other numbers.
    Double(f64),
    String(String),
    Array(Vec<Json>),
    /// If a document has a key twice, this has its last value.
    Object(BTreeMap<String, Json>),
}

/// A document can be so deep that there is no room for a call for each level, so this makes the descendants flat first.
impl Drop for Json {
    fn drop(&mut self) {
        let mut stack = Vec::new();
        self.take_children(&mut stack);
        while let Some(mut value) = stack.pop() {
            value.take_children(&mut stack);
        }
    }
}

impl Json {
    fn take_children(&mut self, stack: &mut Vec<Json>) {
        match self {
            Json::Array(elements) => stack.append(elements),
            Json::Object(members) => stack.extend(take(members).into_values()),
            _ => {}
        }
    }

    /// The value of a document. `None` if it is wrong.
    pub(crate) fn parse(text: &[u8]) -> Option<Json> {
        let text = std::str::from_utf8(text).ok()?;
        let mut parser = Parser { rest: text.strip_prefix('\u{feff}').unwrap_or(text) };
        let value = parser.document()?;
        parser.skip_space();
        parser.rest.is_empty().then_some(value)
    }
}

/// A container that has not ended.
enum Open {
    Array(Vec<Json>),
    /// With the key of the next value.
    Object(BTreeMap<String, Json>, String),
}

struct Parser<'a> {
    rest: &'a str,
}

impl<'a> Parser<'a> {
    fn skip_space(&mut self) {
        self.rest = self.rest.trim_start_matches([' ', '\t', '\n', '\r']);
    }

    /// Whether the text goes on with this, which it then skips.
    fn accept(&mut self, token: &str) -> bool {
        match self.rest.strip_prefix(token) {
            Some(rest) => {
                self.rest = rest;
                true
            }
            None => false,
        }
    }

    /// As [`accept`](Self::accept), but there can be space before the token.
    fn accept_token(&mut self, token: &str) -> bool {
        self.skip_space();
        self.accept(token)
    }

    /// Splits off the first bytes, which must be whole characters.
    fn take(&mut self, len: usize) -> &'a str {
        let (taken, rest) = self.rest.split_at(len);
        self.rest = rest;
        taken
    }

    /// The first value of the text.
    fn document(&mut self) -> Option<Json> {
        let mut open = Vec::new();
        loop {
            let mut value = if self.accept_token("[") {
                if !self.accept_token("]") {
                    open.push(Open::Array(Vec::new()));
                    continue;
                }
                Json::Array(Vec::new())
            } else if self.accept("{") {
                if !self.accept_token("}") {
                    open.push(Open::Object(BTreeMap::new(), self.key()?));
                    continue;
                }
                Json::Object(BTreeMap::new())
            } else {
                self.scalar()?
            };
            // Adds the value to its container, and that to its own one if it was the last value.
            loop {
                match open.pop() {
                    None => return Some(value),
                    Some(Open::Array(mut elements)) => {
                        elements.push(value);
                        if self.accept_token(",") {
                            open.push(Open::Array(elements));
                            break;
                        }
                        if !self.accept("]") {
                            return None;
                        }
                        value = Json::Array(elements);
                    }
                    Some(Open::Object(mut members, key)) => {
                        members.insert(key, value);
                        if self.accept_token(",") {
                            open.push(Open::Object(members, self.key()?));
                            break;
                        }
                        if !self.accept("}") {
                            return None;
                        }
                        value = Json::Object(members);
                    }
                }
            }
        }
    }

    /// A key and the colon after it.
    fn key(&mut self) -> Option<String> {
        if !self.accept_token("\"") {
            return None;
        }
        let key = self.string()?;
        self.accept_token(":").then_some(key)
    }

    fn scalar(&mut self) -> Option<Json> {
        if self.accept("\"") {
            return Some(Json::String(self.string()?));
        }
        for (name, value) in [("null", Json::Null), ("true", Json::Boolean(true)), ("false", Json::Boolean(false))] {
            if self.accept(name) {
                return Some(value);
            }
        }
        self.number()
    }

    /// The rest of a string that has started.
    fn string(&mut self) -> Option<String> {
        let mut string = String::new();
        loop {
            let len = self.rest.find(|c: char| c == '"' || c == '\\' || c < ' ')?;
            string.push_str(self.take(len));
            if self.accept("\"") {
                return Some(string);
            }
            if !self.accept("\\") {
                return None; // A control character.
            }
            let escape = self.rest.chars().next()?;
            self.take(escape.len_utf8());
            string.push(match escape {
                '"' | '\\' | '/' => escape,
                'b' => '\x08',
                'f' => '\x0c',
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                'u' => self.code_point()?,
                _ => return None,
            });
        }
    }

    /// The character of a `\u` escape. It takes two of them for one outside of the first plane.
    fn code_point(&mut self) -> Option<char> {
        let first = self.hex()?;
        if !(0xd800..0xdc00).contains(&first) {
            return char::from_u32(first); // None for the second half of a pair.
        }
        if !self.accept("\\u") {
            return None;
        }
        let second = self.hex()?;
        if !(0xdc00..0xe000).contains(&second) {
            return None;
        }
        char::from_u32(0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00))
    }

    fn hex(&mut self) -> Option<u32> {
        let digits = self.rest.get(..4)?;
        if !digits.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None; // `from_str_radix` takes a sign.
        }
        self.take(4);
        u32::from_str_radix(digits, 16).ok()
    }

    /// How many digits there are at this place.
    fn digits(&self, start: usize) -> usize {
        self.rest.as_bytes()[start..].iter().take_while(|c| c.is_ascii_digit()).count()
    }

    fn number(&mut self) -> Option<Json> {
        let text = self.rest.as_bytes();
        let mut len = usize::from(text.first() == Some(&b'-'));
        // There is nothing after a zero at the start.
        let digits = if text.get(len) == Some(&b'0') { 1 } else { self.digits(len) };
        if digits == 0 {
            return None;
        }
        len += digits;
        let mut is_integer = true;
        if text.get(len) == Some(&b'.') {
            is_integer = false;
            let digits = self.digits(len + 1);
            if digits == 0 {
                return None;
            }
            len += 1 + digits;
        }
        if matches!(text.get(len), Some(b'e' | b'E')) {
            is_integer = false;
            len += 1;
            len += usize::from(matches!(text.get(len), Some(b'+' | b'-')));
            let digits = self.digits(len);
            if digits == 0 {
                return None;
            }
            len += digits;
        }
        let number = self.take(len);
        if is_integer {
            if let Ok(value) = number.parse::<i64>() {
                return Some(Json::Integer(value));
            }
            if let Ok(value) = number.parse::<u64>() {
                return Some(Json::Integer(value as i64));
            }
        }
        let value: f64 = number.parse().ok()?;
        value.is_finite().then_some(Json::Double(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn string(s: &str) -> Json {
        Json::String(s.into())
    }

    #[test]
    fn values() {
        for (text, value) in [
            ("null", Json::Null),
            (" \t\r\ntrue ", Json::Boolean(true)),
            ("\u{feff}false", Json::Boolean(false)),
            ("0", Json::Integer(0)),
            ("-0", Json::Integer(0)),
            ("-12", Json::Integer(-12)),
            ("9223372036854775807", Json::Integer(i64::MAX)),
            ("-9223372036854775808", Json::Integer(i64::MIN)),
            ("18446744073709551615", Json::Integer(-1)),
            ("18446744073709551616", Json::Double(18446744073709551616.0)),
            ("-9223372036854775809", Json::Double(-9223372036854775808.0)),
            ("1.5", Json::Double(1.5)),
            ("0e0", Json::Double(0.0)),
            ("1E+2", Json::Double(100.0)),
            ("-2.5e-1", Json::Double(-0.25)),
            ("1e-999", Json::Double(0.0)),
            (r#""a\"\\\/\b\f\n\r\t\u00e9\u20AC\ud83d\ude00\u0000z""#, string("a\"\\/\x08\x0c\n\r\té€😀\0z")),
            ("\"é\u{7f}\"", string("é\u{7f}")),
            ("[]", Json::Array(vec![])),
            ("[ 1 , [ ] , {} ]", Json::Array(vec![Json::Integer(1), Json::Array(vec![]), Json::Object(BTreeMap::new())])),
        ] {
            assert_eq!(Json::parse(text.as_bytes()), Some(value), "{text}");
        }
    }

    #[test]
    fn the_last_value_of_a_key_counts() {
        let object = Json::parse(br#"{"b":1, "a" : [2], "b":{"c":null}}"#).unwrap();
        let Json::Object(members) = &object else { panic!() };
        assert_eq!(members.keys().collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(members["b"], Json::Object(BTreeMap::from([("c".into(), Json::Null)])));
    }

    #[test]
    fn errors() {
        for text in [
            "", " ", "nul", "nulll", "True", "01", "-", "-a", "+1", ".5", "1.", "1.e1", "1e", "1e+", "1e999", "0x1", "1 2", "[", "]", "[1",
            "[1,", "[1,]", "[,1]", "[1 2]", "{", "{}}", "{1:2}", "{\"a\"}", "{\"a\":}", "{\"a\":1,}", "{\"a\":1", "{\"a\" 1}", "\"", "\"a",
            "\"\\", "\"\\x\"", "\"\\u12\"", "\"\\u+123\"", "\"\\u12g4\"", "\"\\ud800\"", "\"\\ud800\\n\"", "\"\\ud800\\u0041\"",
            "\"\\udc00\"", "\"\n\"", "\"\0\"", "\u{feff}\u{feff}1", "'a'", "\u{a0}1", "\"\\é\"", "\"\\u00é\"",
        ] {
            assert_eq!(Json::parse(text.as_bytes()), None, "{text}");
        }
        assert_eq!(Json::parse(b"\"\xff\""), None);
        assert_eq!(Json::parse(b"\"\xed\xa0\x80\""), None);
    }

    #[test]
    fn deep_documents() {
        let deep = "[".repeat(1_000_000);
        assert_eq!(Json::parse(deep.as_bytes()), None);
        assert!(Json::parse((deep + &"]".repeat(1_000_000)).as_bytes()).is_some());
    }
}
