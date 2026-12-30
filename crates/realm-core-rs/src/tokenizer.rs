//! `realm/tokenizer.cpp`: splits a text into words for the full-text index.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;

/// The longest token. Characters that do not fit are left out.
const MAX_TOKEN_SIZE: usize = 64;

/// Latin-1 Supplement letters (U+00C0..U+00FF, indexed by the low six bits)
/// to their lowercase form with diacritics removed; 0 = drop the character.
static LATIN1_MAP: [u8; 64] = [
    0x61, 0x61, 0x61, 0x61, 0x61, 0xe5, 0xe6, 0x63, 0x65, 0x65, 0x65, 0x65, 0x69, 0x69, 0x69, 0x69, //
    0xf0, 0x6e, 0x6f, 0x6f, 0x6f, 0x6f, 0x6f, 0x0, 0xf8, 0x75, 0x75, 0x75, 0x75, 0x79, 0xfe, 0xdf, //
    0x61, 0x61, 0x61, 0x61, 0x61, 0xe5, 0xe6, 0x63, 0x65, 0x65, 0x65, 0x65, 0x69, 0x69, 0x69, 0x69, //
    0xf0, 0x6e, 0x6f, 0x6f, 0x6f, 0x6f, 0x6f, 0x0, 0xf8, 0x75, 0x75, 0x75, 0x75, 0x79, 0xfe, 0xff,
];

/// `DefaultTokenizer`: gives the words of a text in lower case and without diacritics.
///
/// A word has ASCII letters and digits and Latin-1 letters. Everything else is between words.
struct Tokenizer<'a> {
    text: &'a [u8],
    pos: usize,
    /// Where the words end. The text can go on after that, and a character that is cut off here takes
    /// its second byte from there, as in C++.
    end: usize,
}

impl<'a> Tokenizer<'a> {
    fn new(text: &'a [u8]) -> Self {
        Tokenizer { text, pos: 0, end: text.len() }
    }

    /// The character at the position as it is in a token, if it can be in one. Goes to its last byte.
    fn letter(&mut self) -> Option<Vec<u8>> {
        // A string has a 0 after it.
        let byte = |pos: usize| self.text.get(pos).copied().unwrap_or(0);
        match byte(self.pos) {
            c if c.is_ascii_alphanumeric() => return Some(vec![c.to_ascii_lowercase()]),
            c if c & 0xE0 == 0xC0 => {
                self.pos += 1;
                let c = u32::from(c & 0x1F) << 6 | u32::from(byte(self.pos) & 0x3F);
                if (0xC0..0xFF).contains(&c) {
                    return Some(match LATIN1_MAP[(c & 0x3F) as usize] {
                        0 => vec![],
                        ascii @ ..0x80 => vec![ascii],
                        c => vec![(c >> 6) | 0xC0, (c & 0x3F) | 0x80],
                    });
                }
            }
            c if c & 0xF0 == 0xE0 => self.pos += 2,
            c if c & 0xF8 == 0xF0 => self.pos += 3,
            _ => {}
        }
        None
    }
}

impl Iterator for Tokenizer<'_> {
    type Item = Vec<u8>;

    fn next(&mut self) -> Option<Vec<u8>> {
        let mut token = None;
        while self.pos < self.end {
            let letter = self.letter();
            self.pos += 1;
            match letter {
                Some(letter) => {
                    let token = token.get_or_insert_with(Vec::new);
                    if token.len() + letter.len() <= MAX_TOKEN_SIZE {
                        token.extend(letter);
                    }
                }
                None if token.is_some() => break,
                None => {}
            }
        }
        token
    }
}

/// `reset(text)`, then `get_all_tokens()`.
pub(crate) fn all_tokens(text: &[u8]) -> BTreeSet<Vec<u8>> {
    Tokenizer::new(text).collect()
}

/// The words of a search.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct SearchTokens {
    /// A result has all of these. One that ends with `*` is the start of a word.
    pub(crate) includes: BTreeSet<Vec<u8>>,
    /// A result has none of these.
    pub(crate) excludes: BTreeSet<Vec<u8>>,
}

impl SearchTokens {
    /// `reset(text)`, then `get_search_tokens()`: splits the text at white space. A word that starts
    /// with `-` must not be in the results. An error is a message for the user.
    pub(crate) fn parse(text: &[u8]) -> Result<Self, &'static str> {
        const NON_ALNUM: &str = "Non alphanumeric characters not allowed inside search word";
        let is_space = |c: &u8| c.is_ascii_whitespace() || *c == 0x0B;

        let mut tokens = SearchTokens::default();
        let mut excludes = Vec::new();
        let mut start = 0;
        for word in text.split(is_space) {
            let end = start + word.len();
            if word.starts_with(b"-") {
                excludes.push(start + 1..end);
            } else if !word.is_empty() {
                let mut words = Tokenizer { text, pos: start, end };
                let mut token = words.next().unwrap_or_default();
                if word.ends_with(b"*") {
                    token.push(b'*');
                }
                tokens.includes.insert(token);
                if words.next().is_some() {
                    return Err(NON_ALNUM);
                }
            }
            start = end + 1;
        }
        for range in excludes {
            let mut words = Tokenizer { text, pos: range.start, end: range.end };
            let token = words.next().unwrap_or_default();
            if tokens.includes.contains(&token) {
                return Err("You can't include and exclude the same token");
            }
            tokens.excludes.insert(token);
            if words.next().is_some() {
                return Err(NON_ALNUM);
            }
        }
        Ok(tokens)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(tokens: &[&str]) -> BTreeSet<Vec<u8>> {
        tokens.iter().map(|token| token.as_bytes().to_vec()).collect()
    }

    #[test]
    fn words_are_in_lower_case_and_without_diacritics() {
        assert_eq!(all_tokens("The quick, quick FOX2!".as_bytes()), set(&["the", "quick", "fox2"]));
        assert_eq!(all_tokens("Élan crème Ångström Ærø".as_bytes()), set(&["elan", "creme", "ångstrom", "ærø"]));
        assert_eq!(all_tokens("日本 a日b 😀c".as_bytes()), set(&["a", "b", "c"]));
        assert_eq!(all_tokens(b""), set(&[]));
    }

    #[test]
    fn a_character_can_be_cut_off() {
        assert_eq!(all_tokens(b"x\xc3"), set(&["xa"]));
        assert_eq!(all_tokens(b"x\xe6"), set(&["x"]));
        assert_eq!(all_tokens(b"x\xf0\x9f"), set(&["x"]));
    }

    #[test]
    fn a_token_keeps_what_fits() {
        let text = format!("{}éa", "x".repeat(63));
        assert_eq!(all_tokens(text.as_bytes()), set(&[&format!("{}e", "x".repeat(63))]));
        let text = format!("{}åa", "x".repeat(63));
        assert_eq!(all_tokens(text.as_bytes()), set(&[&format!("{}a", "x".repeat(63))]));
    }

    #[test]
    fn a_search_has_words_to_include_and_exclude() {
        let tokens = SearchTokens::parse(b" Gun\t-Rose\x0bro* ").unwrap();
        assert_eq!(tokens, SearchTokens { includes: set(&["gun", "ro*"]), excludes: set(&["rose"]) });
        assert!(SearchTokens::parse(b"a-b").unwrap_err().starts_with("Non alphanumeric"));
        assert!(SearchTokens::parse(b"a -A").unwrap_err().starts_with("You can't"));
        // Without a letter there is an empty token.
        assert_eq!(SearchTokens::parse(b"!").unwrap().includes, set(&[""]));
    }
}
