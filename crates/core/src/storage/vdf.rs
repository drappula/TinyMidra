// NeoMidra - Steam game setup and manifest tool
// Copyright (c) 2025-2026 drappula (https://github.com/drappula)
//
// This file is part of NeoMidra.
//
// NeoMidra is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// NeoMidra is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with NeoMidra.  If not, see <https://www.gnu.org/licenses/>.

//! Text (KeyValues) VDF parsing and rendering.
//!
//! The grammar is the one the Python `vdf` package reads (see
//! `sff/core/storage/vdf.py`): quoted or bare key/value tokens, `{`/`}`
//! nesting, and `//` comments. Unlike Python's line-oriented reader this
//! is a token-stream parser, so several pairs may share a line. Escape
//! handling matches Python's reader exactly: only `\n \t \v \b \r \f \a
//! \\ \? \" \'` are translated, any other `\x` keeps its backslash (so a
//! single-backslash Windows path survives). Valve conditionals such as
//! `[$WIN32]` are skipped; no NeoMidra usage site relies on them, but
//! discarding them keeps such files from misparsing.
//!
//! [`render`] writes Steam-style output: quoted keys/values, tab
//! indentation, `"key"\t\t"value"` leaf lines, trailing newline.

use std::fmt;

/// Maximum nesting depth for parsed tables, counting nested tables below
/// the root. Bounds recursion in the parser, renderer, and derived
/// `Clone`/`Eq`/`Drop` for any tree produced by [`parse`].
const MAX_DEPTH: usize = 128;

/// A node in a parsed VDF document. Tables keep entries in file order,
/// including duplicate keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VdfValue {
    Str(String),
    Table(Vec<(String, VdfValue)>),
}

impl VdfValue {
    /// Look up `key` (ASCII case-insensitive), returning the LAST
    /// match. Duplicate keys are preserved in the tree (and in
    /// [`render`] output), but Python reads VDF into a dict, where a
    /// repeated key keeps its first position with its last value —
    /// lookups here mirror that value resolution. Returns `None` on a
    /// `Str` value or when the key is absent.
    pub fn get(&self, key: &str) -> Option<&VdfValue> {
        match self {
            VdfValue::Table(entries) => entries
                .iter()
                .rev()
                .find(|(k, _)| k.eq_ignore_ascii_case(key))
                .map(|(_, v)| v),
            VdfValue::Str(_) => None,
        }
    }

    /// Mutable counterpart of [`VdfValue::get`]: mutates the LAST
    /// matching duplicate, the same entry `get` returns.
    pub fn get_mut(&mut self, key: &str) -> Option<&mut VdfValue> {
        match self {
            VdfValue::Table(entries) => entries
                .iter_mut()
                .rev()
                .find(|(k, _)| k.eq_ignore_ascii_case(key))
                .map(|(_, v)| v),
            VdfValue::Str(_) => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            VdfValue::Str(s) => Some(s),
            VdfValue::Table(_) => None,
        }
    }

    pub fn as_table(&self) -> Option<&Vec<(String, VdfValue)>> {
        match self {
            VdfValue::Str(_) => None,
            VdfValue::Table(entries) => Some(entries),
        }
    }
}

/// Errors returned by [`parse`]. Positions are 1-based line/column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VdfError {
    /// A quoted string never reached its closing quote.
    UnterminatedString { line: usize, column: usize },
    /// End of input inside a `{ ... }` table.
    UnclosedTable { line: usize, column: usize },
    /// `}` without a matching `{`.
    UnmatchedCloseBrace { line: usize, column: usize },
    /// A key was followed by `}` or end of input instead of a value/`{`.
    MissingValue { line: usize, column: usize },
    /// A token that cannot start an entry (a stray `{`).
    UnexpectedToken {
        line: usize,
        column: usize,
        found: char,
    },
    /// A `{` would nest deeper than the maximum depth of 128 tables below
    /// the root; `depth` is the attempted depth of that table.
    TooDeep {
        line: usize,
        column: usize,
        depth: usize,
    },
}

impl fmt::Display for VdfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnterminatedString { line, column } => {
                write!(f, "unterminated quoted string at {line}:{column}")
            }
            Self::UnclosedTable { line, column } => {
                write!(
                    f,
                    "unclosed table: expected '}}' before end of input at {line}:{column}"
                )
            }
            Self::UnmatchedCloseBrace { line, column } => {
                write!(f, "unmatched '}}' at {line}:{column}")
            }
            Self::MissingValue { line, column } => {
                write!(f, "expected a value or '{{' after key at {line}:{column}")
            }
            Self::UnexpectedToken {
                line,
                column,
                found,
            } => write!(f, "unexpected '{found}' at {line}:{column}"),
            Self::TooDeep {
                line,
                column,
                depth,
            } => write!(
                f,
                "table nesting too deep (depth {depth}) at {line}:{column}"
            ),
        }
    }
}

impl std::error::Error for VdfError {}

/// Parse a text VDF document. The result is always a [`VdfValue::Table`]
/// holding the top-level pairs (possibly empty), mirroring the Python
/// reader's top-level dict.
///
/// A parsed tree is at most 128 deep: inputs nesting tables more than
/// 128 levels below the root fail with [`VdfError::TooDeep`] instead of
/// recursing without bound. This bounds recursion in [`render`] and the
/// derived operations on the returned tree.
pub fn parse(text: &str) -> Result<VdfValue, VdfError> {
    let mut parser = Parser {
        chars: text.chars().collect(),
        pos: 0,
        line: 1,
        column: 1,
    };
    parser.strip_bom();
    let entries = parser.parse_entries(0)?;
    Ok(VdfValue::Table(entries))
}

/// Render a value in Steam style (see module docs). Rendering the root
/// table gives a whole document; rendering a lone `Str` yields just the
/// quoted value and a newline.
pub fn render(v: &VdfValue) -> String {
    let mut out = String::new();
    match v {
        VdfValue::Table(entries) => render_entries(&mut out, entries, 0),
        VdfValue::Str(s) => {
            out.push('"');
            out.push_str(&escape(s));
            out.push_str("\"\n");
        }
    }
    out
}

fn render_entries(out: &mut String, entries: &[(String, VdfValue)], level: usize) {
    let indent = "\t".repeat(level);
    for (key, value) in entries {
        out.push_str(&indent);
        out.push('"');
        out.push_str(&escape(key));
        out.push('"');
        match value {
            VdfValue::Table(sub) => {
                out.push_str("\n");
                out.push_str(&indent);
                out.push_str("{\n");
                render_entries(out, sub, level + 1);
                out.push_str(&indent);
                out.push_str("}\n");
            }
            VdfValue::Str(s) => {
                out.push_str("\t\t\"");
                out.push_str(&escape(s));
                out.push_str("\"\n");
            }
        }
    }
}

/// Escape a key/value for a quoted string, mirroring Python `vdf`'s
/// writer — except `'` and `?` stay plain: NeoMidra's Python `vdf_dump`
/// strips the library's `\'` escape before writing, and a plain `?` is
/// read back unchanged by both Steam and Python readers.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\u{000B}' => out.push_str("\\v"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\u{0007}' => out.push_str("\\a"),
            c => out.push(c),
        }
    }
    out
}

/// Python `vdf` reader unescaping: only the mapped sequences translate;
/// an unknown `\x` keeps both characters.
fn unescape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('v') => out.push('\u{000B}'),
            Some('b') => out.push('\u{0008}'),
            Some('r') => out.push('\r'),
            Some('f') => out.push('\u{000C}'),
            Some('a') => out.push('\u{0007}'),
            Some(other) if "\\?\"'".contains(other) => out.push(other),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
    line: usize,
    column: usize,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_second(&self) -> Option<char> {
        self.chars.get(self.pos + 1).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        if c == '\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some(c)
    }

    fn strip_bom(&mut self) {
        while matches!(self.peek(), Some('\u{FEFF}' | '\u{FFFE}')) {
            self.bump();
        }
    }

    /// Skip whitespace, `//` line comments, and `[...]` conditionals.
    fn skip_ws_and_comments(&mut self) {
        loop {
            match self.peek() {
                Some(c) if c.is_whitespace() => {
                    self.bump();
                }
                Some('/') if self.peek_second() == Some('/') => {
                    while let Some(c) = self.peek() {
                        if c == '\n' {
                            break;
                        }
                        self.bump();
                    }
                }
                Some('[') => {
                    self.bump();
                    while let Some(c) = self.bump() {
                        if c == ']' {
                            break;
                        }
                    }
                }
                _ => break,
            }
        }
    }

    fn parse_entries(&mut self, depth: usize) -> Result<Vec<(String, VdfValue)>, VdfError> {
        let mut entries = Vec::new();
        loop {
            self.skip_ws_and_comments();
            match self.peek() {
                None => {
                    if depth > 0 {
                        return Err(VdfError::UnclosedTable {
                            line: self.line,
                            column: self.column,
                        });
                    }
                    return Ok(entries);
                }
                Some('}') => {
                    if depth == 0 {
                        return Err(VdfError::UnmatchedCloseBrace {
                            line: self.line,
                            column: self.column,
                        });
                    }
                    self.bump();
                    return Ok(entries);
                }
                Some('{') => {
                    return Err(VdfError::UnexpectedToken {
                        line: self.line,
                        column: self.column,
                        found: '{',
                    });
                }
                Some(_) => {}
            }

            let key = self.parse_token()?;
            self.skip_ws_and_comments();
            match self.peek() {
                Some('{') => {
                    let (line, column) = (self.line, self.column);
                    let next_depth = depth + 1;
                    if next_depth > MAX_DEPTH {
                        return Err(VdfError::TooDeep {
                            line,
                            column,
                            depth: next_depth,
                        });
                    }
                    self.bump();
                    let sub = self.parse_entries(next_depth)?;
                    entries.push((key, VdfValue::Table(sub)));
                }
                Some('}') | None => {
                    return Err(VdfError::MissingValue {
                        line: self.line,
                        column: self.column,
                    });
                }
                Some(_) => {
                    let value = self.parse_token()?;
                    entries.push((key, VdfValue::Str(value)));
                }
            }
        }
    }

    /// Parse one quoted or bare token. Callers guarantee the next
    /// character can start a token.
    fn parse_token(&mut self) -> Result<String, VdfError> {
        if self.peek() == Some('"') {
            self.parse_quoted()
        } else {
            Ok(self.parse_bare())
        }
    }

    fn parse_quoted(&mut self) -> Result<String, VdfError> {
        let (line, column) = (self.line, self.column);
        self.bump(); // opening quote
        let mut raw = String::new();
        loop {
            match self.bump() {
                None => {
                    return Err(VdfError::UnterminatedString { line, column });
                }
                Some('"') => break,
                Some('\\') => {
                    raw.push('\\');
                    match self.bump() {
                        Some(next) => raw.push(next),
                        None => return Err(VdfError::UnterminatedString { line, column }),
                    }
                }
                Some(c) => raw.push(c),
            }
        }
        Ok(unescape(&raw))
    }

    fn parse_bare(&mut self) -> String {
        let mut token = String::new();
        while let Some(c) = self.peek() {
            if c.is_whitespace() || c == '"' || c == '{' || c == '}' {
                break;
            }
            if c == '/' && self.peek_second() == Some('/') {
                break;
            }
            token.push(c);
            self.bump();
        }
        // Python's reader unescapes bare tokens too, not just quoted ones.
        unescape(&token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vdf_parses_libraryfolders() {
        let v =
            parse("\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"C:\\\\Steam\"\n\t}\n}\n")
                .unwrap();
        assert_eq!(
            v.get("LIBRARYFOLDERS")
                .unwrap()
                .get("0")
                .unwrap()
                .get("Path")
                .unwrap()
                .as_str(),
            Some("C:\\Steam")
        );
    }

    #[test]
    fn vdf_roundtrip_preserves_entries() {
        let src = "\"AppState\"\n{\n\t\"appid\"\t\t\"400\"\n\t\"StateFlags\"\t\t\"4\"\n}\n";
        let v = parse(src).unwrap();
        let again = parse(&render(&v)).unwrap();
        assert_eq!(
            again
                .get("appstate")
                .unwrap()
                .get("stateflags")
                .unwrap()
                .as_str(),
            Some("4")
        );
    }

    #[test]
    fn vdf_mutation_keeps_siblings() {
        let mut v = parse("\"a\" { \"b\" \"1\" \"c\" \"2\" }").unwrap();
        *v.get_mut("A").unwrap().get_mut("c").unwrap() = VdfValue::Str("9".into());
        assert_eq!(v.get("a").unwrap().get("b").unwrap().as_str(), Some("1"));
        assert_eq!(v.get("a").unwrap().get("c").unwrap().as_str(), Some("9"));
    }

    #[test]
    fn vdf_render_format_is_steam_style() {
        let src = "\"AppState\"\n{\n\t\"appid\"\t\t\"400\"\n\t\"StateFlags\"\t\t\"4\"\n}\n";
        let v = parse(src).unwrap();
        assert_eq!(render(&v), src);
    }

    #[test]
    fn vdf_skips_comments_and_bare_tokens() {
        let v = parse("// header\n\"a\" 1 // trailing\nbare value\n\"p\" C:/Steam // x\n").unwrap();
        assert_eq!(v.get("A").unwrap().as_str(), Some("1"));
        assert_eq!(v.get("bare").unwrap().as_str(), Some("value"));
        assert_eq!(v.get("p").unwrap().as_str(), Some("C:/Steam"));
        // Bare tokens get the same unescaping as quoted ones (Python parity).
        let v = parse("path C:\\\\Steam\nk a\\tb\n").unwrap();
        assert_eq!(v.get("path").unwrap().as_str(), Some("C:\\Steam"));
        assert_eq!(v.get("k").unwrap().as_str(), Some("a\tb"));
    }

    #[test]
    fn vdf_preserves_duplicate_keys_in_order() {
        let v = parse("\"a\" { \"k\" \"1\" \"k\" \"2\" }").unwrap();
        let entries = v.get("a").unwrap().as_table().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].1.as_str(), Some("1"));
        assert_eq!(entries[1].1.as_str(), Some("2"));
        // get returns the LAST match (Python dict semantics); the
        // tree and render output still preserve both duplicates.
        assert_eq!(v.get("a").unwrap().get("K").unwrap().as_str(), Some("2"));
        assert_eq!(
            render(&v),
            "\"a\"\n{\n\t\"k\"\t\t\"1\"\n\t\"k\"\t\t\"2\"\n}\n"
        );
    }

    #[test]
    fn vdf_escapes_match_python_reader() {
        // File content uses Python vdf's escape set; unknown escapes keep
        // their backslash (so single-backslash paths survive).
        let v = parse("\"k\" \"line1\\nline2\\t\\\\end \\\"q\\\" \\'a\\' \\? \\z\"\n").unwrap();
        assert_eq!(
            v.get("k").unwrap().as_str(),
            Some("line1\nline2\t\\end \"q\" 'a' ? \\z")
        );
    }

    #[test]
    fn vdf_render_escapes_and_roundtrips() {
        let value = "Assassin's Creed\t\"x\" \\ path\nnext ?end";
        let v = VdfValue::Table(vec![("name".to_string(), VdfValue::Str(value.to_string()))]);
        let out = render(&v);
        // Apostrophe stays plain, like NeoMidra's Python vdf_dump output.
        assert!(out.contains("Assassin's Creed"), "got: {out}");
        assert!(!out.contains("\\'"), "got: {out}");
        let again = parse(&out).unwrap();
        assert_eq!(again.get("name").unwrap().as_str(), Some(value));
    }

    #[test]
    fn vdf_parses_python_writer_output_verbatim() {
        // Byte-for-byte what Python NeoMidra writes for an ACF
        // (vdf.dumps(pretty=True) + vdf_dump's tabbed post-processing),
        // generated with the real Python `vdf` 3.4 library.
        let src = "\"AppState\"\n{\n\t\"appid\"\t\t\"400\"\n\t\"name\"\t\t\"Assassin's Creed IV: Black Flag\"\n\t\"installdir\"\t\t\"C:\\\\Steam\\\\steamapps\\\\common\\\\Assassin's Creed IV\"\n\t\"StateFlags\"\t\t\"4\"\n\t\"LaunchOptions\"\t\t\"-onlinefix -windowed \\\"quoted\\\"\"\n\t\"UserConfig\"\n\t{\n\t\t\"language\"\t\t\"english\"\n\t}\n}\n";
        let v = parse(src).unwrap();
        let app = v.get("appstate").unwrap();
        assert_eq!(
            app.get("name").unwrap().as_str(),
            Some("Assassin's Creed IV: Black Flag")
        );
        assert_eq!(
            app.get("installdir").unwrap().as_str(),
            Some("C:\\Steam\\steamapps\\common\\Assassin's Creed IV")
        );
        assert_eq!(
            app.get("launchoptions").unwrap().as_str(),
            Some("-onlinefix -windowed \"quoted\"")
        );
        assert_eq!(
            app.get("userconfig")
                .unwrap()
                .get("language")
                .unwrap()
                .as_str(),
            Some("english")
        );
        assert_eq!(render(&v), src);
    }

    #[test]
    fn vdf_empty_input_is_empty_table() {
        for src in ["", " \n\t\n", "// only a comment\n"] {
            let v = parse(src).unwrap();
            assert_eq!(v.as_table().unwrap().len(), 0);
            assert_eq!(render(&v), "");
        }
    }

    #[test]
    fn vdf_bom_is_stripped() {
        let v = parse("\u{FEFF}\"a\" \"1\"").unwrap();
        assert_eq!(v.get("a").unwrap().as_str(), Some("1"));
    }

    #[test]
    fn vdf_conditionals_are_skipped() {
        let v = parse("\"a\" \"1\" [$WIN32]\n\"t\" [!$X360] { \"x\" \"y\" }\n").unwrap();
        assert_eq!(v.get("a").unwrap().as_str(), Some("1"));
        assert_eq!(v.get("t").unwrap().get("x").unwrap().as_str(), Some("y"));
    }

    #[test]
    fn vdf_accessors_on_wrong_kind_are_none() {
        let mut v = parse("\"a\" \"1\"").unwrap();
        assert_eq!(v.get("missing"), None);
        assert_eq!(v.get("a").unwrap().as_table(), None);
        assert_eq!(v.as_str(), None);
        assert_eq!(v.get_mut("missing"), None);
        assert_eq!(v.get("a").unwrap().get("x"), None);
        assert_eq!(v.get_mut("a").unwrap().get_mut("x"), None);
    }

    #[test]
    fn vdf_errors_on_malformed_input() {
        assert!(matches!(
            parse("\"a\" \"unterminated"),
            Err(VdfError::UnterminatedString { .. })
        ));
        assert!(matches!(
            parse("}"),
            Err(VdfError::UnmatchedCloseBrace { .. })
        ));
        assert!(matches!(
            parse("\"a\" { \"b\" \"1\""),
            Err(VdfError::UnclosedTable { .. })
        ));
        assert!(matches!(
            parse("\"a\" { \"b\" }"),
            Err(VdfError::MissingValue { .. })
        ));
        assert!(matches!(
            parse("\"lonely\""),
            Err(VdfError::MissingValue { .. })
        ));
        assert!(matches!(parse("{"), Err(VdfError::UnexpectedToken { .. })));
    }

    #[test]
    fn vdf_rejects_nesting_beyond_max_depth() {
        let src = deeply_nested(200);
        assert!(matches!(
            parse(&src),
            Err(VdfError::TooDeep { depth: 129, .. })
        ));
    }

    #[test]
    fn vdf_accepts_nesting_at_max_depth() {
        let src = deeply_nested(MAX_DEPTH);
        let v = parse(&src).unwrap();
        let mut cur = &v;
        for _ in 0..MAX_DEPTH {
            cur = cur.get("a").unwrap();
        }
        assert_eq!(cur.get("v").unwrap().as_str(), Some("1"));
    }

    fn deeply_nested(depth: usize) -> String {
        let mut src = String::new();
        for _ in 0..depth {
            src.push_str("\"a\" { ");
        }
        src.push_str("\"v\" \"1\" ");
        for _ in 0..depth {
            src.push_str("} ");
        }
        src
    }
}
