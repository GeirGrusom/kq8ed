//! The game's `.kq` description files: `[section]` headers followed by
//! `key=value` lines; `;` starts a comment line.
//!
//! The document keeps every line exactly as read, so a file that is loaded,
//! edited and saved changes only on the lines that were edited. Keys are
//! matched without regard to case, as the game does.

/// One line of a `.kq` file.
#[derive(Debug, Clone, PartialEq)]
enum Line {
    /// `[name]`
    Header { raw: String },
    /// `key=value`; `raw` is the line as read, used until the value changes.
    Entry { key: String, value: String, raw: Option<String> },
    /// Comment, blank line or anything else, kept as written.
    Other(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Section {
    pub name: String,
    lines: Vec<Line>,
}

impl Section {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.lines.iter().find_map(|l| match l {
            Line::Entry { key: k, value, .. } if k.eq_ignore_ascii_case(key) => Some(value.as_str()),
            _ => None,
        })
    }

    /// `key` as a number, if present and numeric.
    pub fn number(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(|v| v.trim().parse().ok())
    }

    /// Entries in file order.
    pub fn entries(&self) -> impl Iterator<Item = (&str, &str)> {
        self.lines.iter().filter_map(|l| match l {
            Line::Entry { key, value, .. } => Some((key.as_str(), value.as_str())),
            _ => None,
        })
    }

    /// Changes `key`'s value, or adds the entry after the last one.
    pub fn set(&mut self, key: &str, value: &str) {
        for line in &mut self.lines {
            if let Line::Entry { key: k, value: v, raw } = line {
                if k.eq_ignore_ascii_case(key) {
                    if v != value {
                        // Keep the line's own spelling of the key and the
                        // blanks around `=`; only the value changes.
                        *raw = raw.as_ref().and_then(|r| {
                            let eq = r.find('=')?;
                            let lead = r[eq + 1..].len() - r[eq + 1..].trim_start().len();
                            let tail = &r[r.trim_end().len()..];
                            Some(format!("{}{}{}", &r[..eq + 1 + lead], value, tail))
                        });
                        *v = value.to_string();
                    }
                    return;
                }
            }
        }
        let at = self
            .lines
            .iter()
            .rposition(|l| matches!(l, Line::Entry { .. } | Line::Header { .. }))
            .map_or(0, |i| i + 1);
        self.lines.insert(at, Line::Entry { key: key.to_string(), value: value.to_string(), raw: None });
    }

    /// Removes every entry called `key`. Returns true if any was there.
    pub fn remove(&mut self, key: &str) -> bool {
        let before = self.lines.len();
        self.lines.retain(|l| !matches!(l, Line::Entry { key: k, .. } if k.eq_ignore_ascii_case(key)));
        self.lines.len() != before
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct KqDoc {
    /// The first section has an empty name and holds lines before any header.
    sections: Vec<Section>,
    newline: &'static str,
    ends_with_newline: bool,
}

impl KqDoc {
    /// Parses a file. Bytes are read as Latin-1 (1998 Windows text), so any
    /// byte survives a load and save.
    pub fn parse(bytes: &[u8]) -> Self {
        let text: String = bytes.iter().map(|&b| b as char).collect();
        let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
        let ends_with_newline = text.ends_with('\n');
        let mut sections = vec![Section { name: String::new(), lines: Vec::new() }];
        let mut rest = text.as_str();
        while !rest.is_empty() {
            let (raw, tail) = match rest.find('\n') {
                Some(i) => (&rest[..i], &rest[i + 1..]),
                None => (rest, ""),
            };
            rest = tail;
            let raw = raw.strip_suffix('\r').unwrap_or(raw);
            let trimmed = raw.trim();
            if let Some(name) = trimmed.strip_prefix('[').and_then(|t| t.strip_suffix(']')) {
                sections.push(Section {
                    name: name.trim().to_string(),
                    lines: vec![Line::Header { raw: raw.to_string() }],
                });
                continue;
            }
            let line = match trimmed.split_once('=') {
                Some((k, v)) if !trimmed.starts_with(';') && !trimmed.starts_with('#') => Line::Entry {
                    key: k.trim().to_string(),
                    value: v.trim().to_string(),
                    raw: Some(raw.to_string()),
                },
                _ => Line::Other(raw.to_string()),
            };
            sections.last_mut().unwrap().lines.push(line);
        }
        KqDoc { sections, newline, ends_with_newline }
    }

    /// The file's bytes. Unchanged lines come out exactly as they went in.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut lines: Vec<String> = Vec::new();
        for section in &self.sections {
            for line in &section.lines {
                lines.push(match line {
                    Line::Header { raw } | Line::Other(raw) => raw.clone(),
                    Line::Entry { raw: Some(raw), .. } => raw.clone(),
                    Line::Entry { key, value, raw: None } => format!("{key}={value}"),
                });
            }
        }
        let mut text = lines.join(self.newline);
        if self.ends_with_newline {
            text.push_str(self.newline);
        }
        text.chars().map(|c| if (c as u32) < 256 { c as u8 } else { b'?' }).collect()
    }

    /// Named sections in file order.
    pub fn sections(&self) -> impl Iterator<Item = &Section> {
        self.sections.iter().filter(|s| !s.name.is_empty())
    }

    pub fn section(&self, name: &str) -> Option<&Section> {
        self.sections().find(|s| s.name.eq_ignore_ascii_case(name))
    }

    pub fn section_mut(&mut self, name: &str) -> Option<&mut Section> {
        self.sections.iter_mut().find(|s| !s.name.is_empty() && s.name.eq_ignore_ascii_case(name))
    }

    /// The section that describes the object: the first one with a
    /// `classType` entry, else the first section.
    pub fn main_section(&self) -> Option<&Section> {
        self.sections().find(|s| s.get("classType").is_some()).or_else(|| self.sections().next())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &[u8] = b"; made by hand\r\n[Barn]\r\nclassType = KQInterior\r\nLocX=12.5\r\n;locY=3\r\n\r\n[other]\r\nx=1\r\n";

    #[test]
    fn round_trips_untouched() {
        assert_eq!(KqDoc::parse(SAMPLE).to_bytes(), SAMPLE);
        let odd = b"[a]\nk=v\n\n\nno equals here";
        assert_eq!(KqDoc::parse(odd).to_bytes(), odd);
    }

    #[test]
    fn reads_ignoring_case_and_comments() {
        let doc = KqDoc::parse(SAMPLE);
        let barn = doc.section("barn").unwrap();
        assert_eq!(barn.get("classtype"), Some("KQInterior"));
        assert_eq!(barn.number("locx"), Some(12.5));
        assert_eq!(barn.get("locY"), None);
        assert_eq!(doc.main_section().unwrap().name, "Barn");
    }

    #[test]
    fn edits_only_touched_lines() {
        let mut doc = KqDoc::parse(SAMPLE);
        let barn = doc.section_mut("Barn").unwrap();
        barn.set("locx", "40");
        barn.set("locZ", "7");
        let out = String::from_utf8(doc.to_bytes()).unwrap();
        assert_eq!(
            out,
            "; made by hand\r\n[Barn]\r\nclassType = KQInterior\r\nLocX=40\r\nlocZ=7\r\n;locY=3\r\n\r\n[other]\r\nx=1\r\n"
        );
        let mut doc = KqDoc::parse(b"[m]\nmonster0=\ta\tb\t \n");
        doc.section_mut("m").unwrap().set("Monster0", "a\tc");
        assert_eq!(doc.to_bytes(), b"[m]\nmonster0=\ta\tc\t \n");
    }
}
