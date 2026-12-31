//! Check, format and minify JSON and XML.
//!
//! These functions only change the spaces *between* tokens. They never change
//! values: big numbers, repeated keys and escapes stay exactly the same.

use quick_xml::{Reader, events::Event};

const INDENT: &str = "  ";

/// An error in the text. `line` and `column` start at 1.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub line: usize,
    pub column: usize,
    pub message: String,
}

impl std::fmt::Display for Issue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Line {}, column {}: {}",
            self.line, self.column, self.message
        )
    }
}

pub fn check_json(text: &str) -> Result<(), Issue> {
    match serde_json::from_str::<serde::de::IgnoredAny>(text) {
        Ok(_) => Ok(()),
        Err(error) => {
            let message = error.to_string();
            // serde adds " at line X column Y"; we show the position ourselves.
            let message = message.split(" at line ").next().unwrap_or(&message);
            // serde counts bytes, people count characters.
            let line = text.split('\n').nth(error.line().saturating_sub(1));
            let before = line.unwrap_or("").as_bytes();
            let before = &before[..error.column().min(before.len())];
            Err(Issue {
                line: error.line().max(1),
                column: String::from_utf8_lossy(before).chars().count().max(1),
                message: message.to_string(),
            })
        }
    }
}

pub fn pretty_json(text: &str) -> Result<String, Issue> {
    rewrite_json(text, true)
}

pub fn minify_json(text: &str) -> Result<String, Issue> {
    rewrite_json(text, false)
}

fn rewrite_json(text: &str, pretty: bool) -> Result<String, Issue> {
    // After this check the text is valid JSON, so the loop can be simple.
    check_json(text)?;

    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len() * if pretty { 2 } else { 1 });
    let mut depth = 0;
    let mut i = 0;
    let newline = |out: &mut String, depth: usize| {
        if pretty {
            out.push('\n');
            out.extend(std::iter::repeat_n(INDENT, depth));
        }
    };

    while i < bytes.len() {
        let start = i;
        i += 1;
        match bytes[start] {
            b' ' | b'\t' | b'\r' | b'\n' => {}
            b'"' => {
                while bytes[i] != b'"' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
                i += 1;
                out.push_str(&text[start..i]);
            }
            open @ (b'{' | b'[') => {
                out.push(open as char);
                while bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if matches!(bytes[i], b'}' | b']') {
                    // Keep empty objects and lists on one line: {} []
                    out.push(bytes[i] as char);
                    i += 1;
                } else {
                    depth += 1;
                    newline(&mut out, depth);
                }
            }
            close @ (b'}' | b']') => {
                depth -= 1;
                newline(&mut out, depth);
                out.push(close as char);
            }
            b',' => {
                out.push(',');
                newline(&mut out, depth);
            }
            b':' => out.push_str(if pretty { ": " } else { ":" }),
            // Part of a number, true, false or null.
            other => out.push(other as char),
        }
    }
    if pretty {
        out.push('\n');
    }
    Ok(out)
}

pub fn check_xml(text: &str) -> Result<(), Issue> {
    parse_xml(text).map(|_| ())
}

/// One XML token, with the exact text it has in the file.
struct Token<'a> {
    kind: Kind,
    raw: &'a str,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// `keep` is true when spaces inside this element are part of its content.
    Open {
        keep: bool,
    },
    Close,
    Text,
    /// `<empty/>`, comments, `<?xml ?>` and `<!DOCTYPE>`.
    Other,
}

fn issue_at(text: &str, offset: usize, message: String) -> Issue {
    let before = &text.as_bytes()[..offset.min(text.len())];
    let line_start = memchr::memrchr(b'\n', before).map_or(0, |ix| ix + 1);
    Issue {
        line: memchr::memchr_iter(b'\n', before).count() + 1,
        column: String::from_utf8_lossy(&before[line_start..])
            .chars()
            .count()
            + 1,
        message,
    }
}

fn parse_xml(text: &str) -> Result<Vec<Token<'_>>, Issue> {
    let mut reader = Reader::from_str(text);
    let mut tokens: Vec<Token> = Vec::new();
    let mut open: Vec<usize> = Vec::new(); // positions of open tags in `tokens`
    let mut has_root = false;

    loop {
        let start = reader.buffer_position() as usize;
        let event = reader
            .read_event()
            .map_err(|error| issue_at(text, reader.error_position() as usize, error.to_string()))?;
        let raw = &text[start..reader.buffer_position() as usize];

        let kind = match &event {
            Event::Eof => break,
            Event::Start(tag) | Event::Empty(tag) => {
                for attribute in tag.attributes() {
                    attribute.map_err(|error| issue_at(text, start, error.to_string()))?;
                }
                if open.is_empty() {
                    if has_root {
                        let message = "Only one root element is allowed".to_string();
                        return Err(issue_at(text, start, message));
                    }
                    has_root = true;
                }
                if matches!(event, Event::Empty(_)) {
                    Kind::Other
                } else {
                    let keep = tag
                        .try_get_attribute("xml:space")
                        .ok()
                        .flatten()
                        .is_some_and(|a| a.value.as_ref() == b"preserve");
                    open.push(tokens.len());
                    Kind::Open { keep }
                }
            }
            Event::End(_) => {
                open.pop();
                Kind::Close
            }
            Event::Text(_) | Event::CData(_) | Event::GeneralRef(_) => {
                let blank = matches!(event, Event::Text(_)) && raw.trim().is_empty();
                if !blank {
                    match open.last() {
                        // Real text here: do not add or remove spaces inside.
                        Some(&parent) => tokens[parent].kind = Kind::Open { keep: true },
                        None if raw.trim_start_matches('\u{feff}').trim().is_empty() => {}
                        None => {
                            let message = "Text is not allowed outside the root element";
                            return Err(issue_at(text, start, message.to_string()));
                        }
                    }
                }
                Kind::Text
            }
            _ => Kind::Other,
        };
        tokens.push(Token { kind, raw });
    }

    if let Some(&ix) = open.last() {
        let offset = tokens[ix].raw.as_ptr() as usize - text.as_ptr() as usize;
        let message = format!("This tag is never closed: {}", tokens[ix].raw);
        return Err(issue_at(text, offset, message));
    }
    if !has_root {
        return Err(issue_at(text, 0, "There is no root element".to_string()));
    }
    Ok(tokens)
}

pub fn pretty_xml(text: &str) -> Result<String, Issue> {
    let tokens = parse_xml(text)?;
    let mut out = String::with_capacity(text.len() * 3 / 2);
    let mut depth = 0;
    let mut keep_depth = 0; // > 0 while inside an element with real text
    let new_line = |out: &mut String, depth: usize| {
        if !out.is_empty() {
            out.push('\n');
        }
        out.extend(std::iter::repeat_n(INDENT, depth));
    };

    let mut i = 0;
    while i < tokens.len() {
        let Token { kind, raw } = tokens[i];
        if keep_depth > 0 {
            match kind {
                Kind::Open { .. } => keep_depth += 1,
                Kind::Close => keep_depth -= 1,
                _ => {}
            }
            out.push_str(raw);
            i += 1;
            continue;
        }
        match kind {
            Kind::Open { keep } => {
                new_line(&mut out, depth);
                out.push_str(raw);
                if keep {
                    keep_depth = 1;
                } else if tokens.get(i + 1).is_some_and(|t| t.kind == Kind::Close) {
                    // <a></a> stays on one line.
                    out.push_str(tokens[i + 1].raw);
                    i += 1;
                } else {
                    depth += 1;
                }
            }
            Kind::Close => {
                depth -= 1;
                new_line(&mut out, depth);
                out.push_str(raw);
            }
            // Blank text between tags: this is the part we replace.
            Kind::Text => {}
            Kind::Other => {
                new_line(&mut out, depth);
                out.push_str(raw);
            }
        }
        i += 1;
    }
    out.push('\n');
    Ok(out)
}

/// Find JSON or XML inside a log line and format it, for the details panel.
/// Returns the language and the text: the start of the line, then the data.
pub fn pretty_log_line(line: &str) -> Option<(&'static str, String)> {
    let join = |start: usize, body: String, rest: &str| {
        let before = line[..start].trim();
        [before, body.trim_end(), rest.trim()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    };

    // Try a few "{" and "[" only, so a strange line cannot make this slow.
    for (start, _) in line.match_indices(['{', '[']).take(16) {
        let mut stream =
            serde_json::Deserializer::from_str(&line[start..]).into_iter::<serde::de::IgnoredAny>();
        if !matches!(stream.next(), Some(Ok(_))) {
            continue;
        }
        let end = start + stream.byte_offset();
        // "[12]" or "{}" is valid JSON, but it is not worth formatting.
        if line[start..end].contains(['"', ',']) {
            let body = pretty_json(&line[start..end]).ok()?;
            return Some(("json", join(start, body, &line[end..])));
        }
    }

    let start = line.find('<')?;
    let end = line.rfind('>')? + 1;
    let body = line.get(start..end)?;
    let pretty = pretty_xml(body).ok()?;
    // A small tag like <main> alone is not XML data.
    body.contains("</")
        .then(|| ("xml", join(start, pretty, &line[end..])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_keeps_values_exactly() {
        let text = r#"{"id":12345678901234567890123,"n":1.10,"n":-2E+5,"s":"a\"{,}\\","e":[],"o":{ },"l":[1,true,null],"ñ":"\u00e9"}"#;
        let pretty = pretty_json(text).unwrap();
        let expected = r#"{
  "id": 12345678901234567890123,
  "n": 1.10,
  "n": -2E+5,
  "s": "a\"{,}\\",
  "e": [],
  "o": {},
  "l": [
    1,
    true,
    null
  ],
  "ñ": "\u00e9"
}
"#;
        assert_eq!(pretty, expected);
        assert_eq!(minify_json(&pretty).unwrap(), text.replace("{ }", "{}"));
        assert_eq!(pretty_json(&pretty).unwrap(), pretty);
    }

    #[test]
    fn json_error_has_a_position() {
        let issue = pretty_json("{\n  \"a\": 1,\n}").unwrap_err();
        assert_eq!((issue.line, issue.column), (3, 1));
        assert!(!issue.message.contains("at line"));
        assert!(check_json("").is_err());
    }

    #[test]
    fn xml_is_indented_and_text_is_kept() {
        let text = "<?xml version=\"1.0\"?><a x='1>2'><b>  hi <i>you</i> </b><c/><d></d><!-- n --><e> <f>&amp;</f></e></a>";
        let expected = "<?xml version=\"1.0\"?>
<a x='1>2'>
  <b>  hi <i>you</i> </b>
  <c/>
  <d></d>
  <!-- n -->
  <e>
    <f>&amp;</f>
  </e>
</a>
";
        assert_eq!(pretty_xml(text).unwrap(), expected);
        assert_eq!(pretty_xml(expected).unwrap(), expected);
    }

    #[test]
    fn xml_space_preserve_is_respected() {
        let text = "<a xml:space=\"preserve\"> <b/> </a>";
        assert_eq!(pretty_xml(text).unwrap(), format!("{text}\n"));
    }

    #[test]
    fn xml_errors() {
        let issue = check_xml("<a>\n  <b>\n</a>").unwrap_err();
        assert_eq!(issue.line, 3, "{issue}");
        assert_eq!(check_xml("<a>\n  <b>").unwrap_err().line, 2);
        assert!(check_xml("<a/><b/>").is_err());
        assert!(check_xml("hello").is_err());
        assert!(check_xml("").is_err());
        assert!(check_xml("<a x='1' x='2'/>").is_err());
    }

    #[test]
    fn finds_data_in_log_lines() {
        let (language, text) =
            pretty_log_line(r#"12:00 [main] INFO body={"a":1,"b":[2]} done"#).unwrap();
        assert_eq!(language, "json");
        assert!(text.starts_with("12:00 [main] INFO body=\n{\n  \"a\": 1,"));
        assert!(text.ends_with("}\ndone"));

        let (language, text) = pretty_log_line("got <a><b>1</b></a>").unwrap();
        assert_eq!(language, "xml");
        assert_eq!(text, "got\n<a>\n  <b>1</b>\n</a>");

        assert_eq!(pretty_log_line("INFO [12] nothing <here>"), None);
        assert_eq!(pretty_log_line("a > b < c"), None);
    }
}
