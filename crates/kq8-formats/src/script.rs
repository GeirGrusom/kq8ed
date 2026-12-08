//! The game's console scripts (`.cs`), as far as placing objects goes.
//!
//! A script is a list of command lines; `#` starts a comment. Words are
//! separated by blanks, a word in double quotes may hold blanks, and
//! `$name` is replaced by a variable's text.
//!
//! [`ScriptDoc`] keeps a script's lines exactly as read so single lines
//! can be rewritten, added or commented out while everything else stays
//! byte for byte the same.

use std::ops::Range;

/// A script's text, line by line.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptDoc {
    lines: Vec<String>,
    newline: &'static str,
    ends_with_newline: bool,
}

impl ScriptDoc {
    /// Bytes are read as Latin-1 so every byte survives a load and save.
    pub fn parse(bytes: &[u8]) -> Self {
        let text: String = bytes.iter().map(|&b| b as char).collect();
        let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
        let ends_with_newline = text.ends_with('\n');
        let mut lines: Vec<String> = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l).to_string()).collect();
        if ends_with_newline {
            lines.pop();
        }
        ScriptDoc { lines, newline, ends_with_newline }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut text = self.lines.join(self.newline);
        if self.ends_with_newline {
            text.push_str(self.newline);
        }
        text.chars().map(|c| if (c as u32) < 256 { c as u8 } else { b'?' }).collect()
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Line by index (from 0).
    pub fn line(&self, index: usize) -> &str {
        &self.lines[index]
    }

    pub fn set_line(&mut self, index: usize, text: String) {
        self.lines[index] = text;
    }

    pub fn remove_line(&mut self, index: usize) -> String {
        self.lines.remove(index)
    }

    pub fn insert_line(&mut self, index: usize, text: String) {
        self.lines.insert(index.min(self.lines.len()), text);
    }
}

/// One word of a command line and where it sits in the line.
#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    /// The word without its quotes.
    pub text: String,
    /// Byte range in the line, quotes included.
    pub span: Range<usize>,
}

/// Splits a line into words, stopping at a `#` comment.
pub fn words(line: &str) -> Vec<Word> {
    let bytes = line.as_bytes();
    let mut found = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b' ' | b'\t' => i += 1,
            b'#' => break,
            b'"' => {
                let start = i;
                i += 1;
                let from = i;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += 1;
                }
                let text = line[from..i].to_string();
                i = (i + 1).min(bytes.len());
                found.push(Word { text, span: start..i });
            }
            _ => {
                let start = i;
                while i < bytes.len() && !matches!(bytes[i], b' ' | b'\t' | b'#') {
                    i += 1;
                }
                found.push(Word { text: line[start..i].to_string(), span: start..i });
            }
        }
    }
    found
}

/// Writes a number the way the scripts do: no exponent, no trailing zeros.
pub fn format_number(value: f64) -> String {
    if value == value.round() && value.abs() < 1e15 {
        return format!("{}", value as i64);
    }
    let text = format!("{value:.4}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" { "0".into() } else { text.to_string() }
}

/// Rewrites the place given on a `loadKQ <file> <name> x y z [dx dy dz]`
/// line, leaving the rest of the line (blanks, comment) alone. Returns
/// `None` if the line has no position to rewrite.
pub fn rewrite_load_place(line: &str, position: [f64; 3], angles: [f64; 3]) -> Option<String> {
    let w = words(line);
    if w.len() < 5 || !w[0].text.eq_ignore_ascii_case("loadKQ") {
        return None;
    }
    let numbers = w[3..].iter().take_while(|x| x.text.parse::<f64>().is_ok()).count();
    if numbers < 3 {
        return None;
    }
    let mut out = line.to_string();
    let has_angles = numbers >= 6;
    // Replace from the back so earlier spans stay valid.
    if has_angles {
        for k in (0..3).rev() {
            out.replace_range(w[6 + k].span.clone(), &format_number(angles[k]));
        }
    } else if angles != [0.0; 3] {
        // Fewer than three angles are ignored by the game: replace them.
        let end = w[2 + numbers].span.end;
        let text: Vec<String> = angles.iter().map(|a| format_number(*a)).collect();
        out.replace_range(w[5].span.end..end, &format!(" {}", text.join(" ")));
    }
    for k in (0..3).rev() {
        out.replace_range(w[3 + k].span.clone(), &format_number(position[k]));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_words_quotes_and_comments() {
        let w = words("\tloadKQ  a.kq \"two words\" 1 # note");
        let texts: Vec<&str> = w.iter().map(|x| x.text.as_str()).collect();
        assert_eq!(texts, ["loadKQ", "a.kq", "two words", "1"]);
        assert!(words("  # only a comment").is_empty());
    }

    #[test]
    fn numbers_are_written_plainly() {
        assert_eq!(format_number(13981.0), "13981");
        assert_eq!(format_number(-0.81), "-0.81");
        assert_eq!(format_number(1.570796), "1.5708");
        assert_eq!(format_number(-0.00001), "0");
    }

    #[test]
    fn rewrites_a_place_in_the_line() {
        let line = "loadKQ\tstool.kq\tstool.02\t260045\t225746\t13981\t0\t0\t-0.81 # by the pub";
        assert_eq!(
            rewrite_load_place(line, [1.0, 2.5, -1.0], [0.0, 0.0, 3.0]).unwrap(),
            "loadKQ\tstool.kq\tstool.02\t1\t2.5\t-1\t0\t0\t3 # by the pub"
        );
        assert_eq!(
            rewrite_load_place("loadKQ a.kq same 1 2 3", [4.0, 5.0, 6.0], [0.0, 0.0, 0.5]).unwrap(),
            "loadKQ a.kq same 4 5 6 0 0 0.5"
        );
        assert_eq!(rewrite_load_place("loadKQ a.kq same 1 2 3 9", [4.0, 5.0, 6.0], [0.0; 3]).unwrap(), "loadKQ a.kq same 4 5 6 9");
        assert_eq!(rewrite_load_place("loadKQ a.kq", [0.0; 3], [0.0; 3]), None);
        assert_eq!(rewrite_load_place("loadKQ a.kq @ $KQObject::loc", [0.0; 3], [0.0; 3]), None);
    }

    #[test]
    fn script_round_trips() {
        for text in ["a\r\nb\r\n", "a\nb", "", "\n"] {
            assert_eq!(ScriptDoc::parse(text.as_bytes()).to_bytes(), text.as_bytes());
        }
    }
}
