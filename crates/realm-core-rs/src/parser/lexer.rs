//! The scanner of query strings: the tables that flex makes of `query_flex.ll`, and the loop that uses them.

use super::flex_tables::*;
use super::syntax::SyntaxError;

/// A token: what it is (`symbol_kind`), and its text if the grammar uses it.
pub(super) struct Token {
    pub(super) kind: usize,
    pub(super) text: Vec<u8>,
}

/// The state that the scanner starts in for each token.
const START: usize = 1;
/// The class of the characters that no rule names. A NUL in the text has it too.
const OTHER: u8 = 1;

pub(super) struct Lexer<'a> {
    text: &'a [u8],
}

/// The state after a character of this class.
fn next_state(mut state: usize, mut class: u8) -> usize {
    let index = |state: usize, class: u8| (i32::from(YY_BASE[state]) + i32::from(class)) as usize;
    while YY_CHK[index(state, class)] as usize != state {
        state = YY_DEF[state] as usize;
        if state >= YY_META_STATE {
            class = YY_META[usize::from(class)];
        }
    }
    YY_NXT[index(state, class)] as usize
}

/// The rule for the longest token that `text` starts with, and the length of that token.
fn longest_match(text: &[u8]) -> (usize, usize) {
    let mut found = None;
    let mut state = START;
    let mut length = 0;
    loop {
        if YY_ACCEPT[state] != 0 {
            found = Some((YY_ACCEPT[state] as usize, length));
        }
        let Some(&c) = text.get(length) else { break };
        state = next_state(state, if c == 0 { OTHER } else { YY_EC[usize::from(c)] });
        if state == YY_JAM_STATE {
            break;
        }
        length += 1;
    }
    found.expect("there is a rule for each character")
}

/// `yytranslate_(token)`: the kind for the number of a token.
fn kind(token: usize) -> usize {
    YY_TRANSLATE[token] as usize
}

/// `check_escapes(text)`: an escaped space, tab or line end becomes one.
fn check_escapes(text: &[u8]) -> Vec<u8> {
    let mut unescaped = Vec::with_capacity(text.len());
    let mut chars = text.iter();
    while let Some(&c) = chars.next() {
        if c != b'\\' {
            unescaped.push(c);
            continue;
        }
        match chars.next() {
            Some(b' ') => unescaped.push(b' '),
            Some(b't') => unescaped.push(b'\t'),
            Some(b'r') => unescaped.push(b'\r'),
            Some(b'n') => unescaped.push(b'\n'),
            _ => {}
        }
    }
    unescaped
}

impl<'a> Lexer<'a> {
    pub(super) fn new(text: &'a [u8]) -> Self {
        Lexer { text }
    }

    /// The next token. It has the kind 0 at the end of the text.
    pub(super) fn next(&mut self) -> Result<Token, SyntaxError> {
        while !self.text.is_empty() {
            let (rule, length) = longest_match(self.text);
            let (text, rest) = self.text.split_at(length);
            self.text = rest;
            // C++ has the text of a token as a C string.
            let text = text.split(|&c| c == 0).next().unwrap_or_default();
            let (kind, text) = match RULE_ACTS[rule - 1] {
                Act::Skip | Act::Echo => continue,
                Act::Char => (kind(usize::from(text[0])), Vec::new()),
                Act::Tok(token) => (kind(token), Vec::new()),
                Act::Str(token) => (kind(token), text.to_vec()),
                Act::Id => (kind(TOK_ID), check_escapes(text)),
                Act::Invalid => return Err(SyntaxError([b"invalid character: ", text].concat())),
            };
            return Ok(Token { kind, text });
        }
        Ok(Token { kind: 0, text: Vec::new() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(text: &str) -> Vec<String> {
        let mut lexer = Lexer::new(text.as_bytes());
        let mut texts = Vec::new();
        loop {
            let token = lexer.next().unwrap();
            if token.kind == 0 {
                return texts;
            }
            texts.push(String::from_utf8(token.text).unwrap());
        }
    }

    #[test]
    fn a_token_is_as_long_as_it_can_be() {
        assert_eq!(texts("name12 == 12.5"), ["name12", "", "12.5"]);
        assert_eq!(texts("'a b'>=$K0"), ["'a b'", "", "$K0"]);
        assert_eq!(texts("  \n"), [""; 0]);
    }

    #[test]
    fn a_name_can_have_escapes() {
        assert_eq!(texts(r"first\ name"), ["first name"]);
        assert_eq!(check_escapes(br"a\tb\n"), b"a\tb\n");
    }

    #[test]
    fn a_nul_ends_the_text_of_a_token() {
        let mut lexer = Lexer::new(b"'a\0b'");
        assert_eq!(lexer.next().unwrap().text, b"'a");
        assert_eq!(lexer.next().unwrap().kind, 0);
    }

    #[test]
    fn other_characters_are_an_error() {
        assert_eq!(Lexer::new(b"#").next().err(), Some(SyntaxError(b"invalid character: #".into())));
        assert_eq!(Lexer::new(b"\0").next().err(), Some(SyntaxError(b"invalid character: ".into())));
    }
}
