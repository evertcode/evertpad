//! Searches a text in many files.

use std::{
    collections::HashMap,
    io::{BufRead as _, Read as _},
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::Sender,
    },
};

use anyhow::{Context as _, Result};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use ignore::{WalkBuilder, WalkState};
use regex::bytes::{NoExpand, Regex};

use crate::{
    log_file::clean_for_display,
    log_source,
    text_file::{self, TextFile},
};

/// Stop after this many lines, so a search for "e" does not fill the memory.
pub const MAX_HITS: usize = 10_000;
/// In a longer line, the rest is searched as if it were another line.
const MAX_LINE_BYTES: u64 = 64 * 1024 * 1024;
const PREVIEW_BEFORE: usize = 60;
const PREVIEW_AFTER: usize = 240;

/// A line with at least one match. `line` and `column` start at 0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub line: u32,
    pub column: u32,
    /// The line, or the part of it near the first match.
    pub preview: String,
    /// The matches in `preview`.
    pub ranges: Vec<Range<usize>>,
}

/// Gives the text of an open tab. This includes the changes that are not saved.
pub type TextReader = Arc<dyn Fn() -> TextFile + Send + Sync>;

pub enum Message<S> {
    Found {
        source: S,
        hits: Vec<Hit>,
    },
    /// A file or folder that could not be read.
    Failed,
    Done {
        files: usize,
        too_many: bool,
    },
}

/// The state shared by all the threads of one search.
pub struct Search<S> {
    pub pattern: Regex,
    pub cancel: Arc<AtomicBool>,
    pub sender: Sender<Message<S>>,
    hits: AtomicUsize,
    files: AtomicUsize,
}

/// Read "*.log, *.xml". An empty text means all the files.
pub fn parse_file_filter(text: &str) -> Result<Option<GlobSet>> {
    let mut set = GlobSetBuilder::new();
    let mut empty = true;
    for part in text.split([',', ';']).map(str::trim) {
        if !part.is_empty() {
            set.add(GlobBuilder::new(part).case_insensitive(true).build()?);
            empty = false;
        }
    }
    Ok(if empty { None } else { Some(set.build()?) })
}

/// Replace the text in one file. Returns the number of lines that changed.
pub fn replace_in_file(path: &Path, replace: &Replace) -> Result<usize> {
    let name = path.display();
    if log_source::is_gzip(path) {
        anyhow::bail!("{name} is compressed, so it cannot change");
    }
    if std::fs::metadata(path)?.len() > text_file::MAX_EDITOR_BYTES {
        anyhow::bail!("{name} is too big to change");
    }
    let file = text_file::load(path)?;
    let (text, lines) = replace.apply(&file.text)?;
    if lines > 0 {
        text_file::save(path, &text, file.format)?;
    }
    Ok(lines)
}

#[derive(Clone)]
pub struct Replace {
    pub pattern: Regex,
    pub with: String,
    /// If true, `$1` in `with` is the first group of the pattern.
    pub use_groups: bool,
}

impl Replace {
    /// Returns the new text and the number of lines that changed. It works line
    /// by line, exactly like the search.
    pub fn apply(&self, text: &str) -> Result<(String, usize)> {
        let mut out = Vec::with_capacity(text.len());
        let mut changed = 0;
        for full_line in text.split_inclusive('\n') {
            let line = full_line.strip_suffix('\n').unwrap_or(full_line);
            let line = line.strip_suffix('\r').unwrap_or(line);
            let new_line = if self.use_groups {
                self.pattern
                    .replace_all(line.as_bytes(), self.with.as_bytes())
            } else {
                let with = NoExpand(self.with.as_bytes());
                self.pattern.replace_all(line.as_bytes(), with)
            };
            changed += (*new_line != *line.as_bytes()) as usize;
            out.extend_from_slice(&new_line);
            out.extend_from_slice(&full_line.as_bytes()[line.len()..]);
        }
        let text = String::from_utf8(out).context("The new text is not valid")?;
        Ok((text, changed))
    }
}

impl<S: Send> Search<S> {
    pub fn new(pattern: Regex, cancel: Arc<AtomicBool>, sender: Sender<Message<S>>) -> Self {
        Self {
            pattern,
            cancel,
            sender,
            hits: AtomicUsize::new(0),
            files: AtomicUsize::new(0),
        }
    }

    fn too_many(&self) -> bool {
        self.hits.load(Ordering::Relaxed) >= MAX_HITS
    }

    fn stopped(&self) -> bool {
        self.too_many() || self.cancel.load(Ordering::Relaxed)
    }

    fn finish(&self) {
        let files = self.files.load(Ordering::Relaxed);
        let too_many = self.too_many();
        self.sender.send(Message::Done { files, too_many }).ok();
    }

    /// Search the files and open tabs in this list.
    pub fn run_list(&self, list: Vec<(S, Option<PathBuf>, Option<TextReader>)>) {
        for (source, path, reader) in list {
            if self.stopped() {
                break;
            }
            let hits = match (reader, path) {
                (Some(reader), _) => Ok(self.search_text(&reader().text)),
                (None, Some(path)) => self.search_file(&path),
                (None, None) => continue,
            };
            self.report(source, hits);
        }
        self.finish();
    }

    /// Search all the files in a folder and its subfolders. Hidden files are
    /// skipped. `open` has the files with unsaved changes in the editor.
    pub fn run_folder(
        &self,
        folder: &Path,
        filter: Option<&GlobSet>,
        open: &HashMap<PathBuf, TextReader>,
        to_source: impl Fn(&Path) -> S + Sync,
    ) where
        S: Send,
    {
        let walker = WalkBuilder::new(folder)
            // Do not use .gitignore: it often hides *.log files.
            .standard_filters(false)
            .hidden(true)
            .build_parallel();
        walker.run(|| {
            Box::new(|entry| {
                if self.stopped() {
                    return WalkState::Quit;
                }
                let Ok(entry) = entry else {
                    self.sender.send(Message::Failed).ok();
                    return WalkState::Continue;
                };
                let is_file = entry.file_type().is_some_and(|kind| kind.is_file());
                let matches = filter.is_none_or(|filter| filter.is_match(entry.file_name()));
                if is_file && matches {
                    let path = entry.path();
                    let hits = match open.get(path) {
                        Some(reader) => Ok(self.search_text(&reader().text)),
                        None => self.search_file(path),
                    };
                    self.report(to_source(path), hits);
                }
                WalkState::Continue
            })
        });
        self.finish();
    }

    fn report(&self, source: S, hits: Result<Vec<Hit>>) {
        self.files.fetch_add(1, Ordering::Relaxed);
        match hits {
            Ok(hits) if hits.is_empty() => {}
            Ok(hits) => {
                self.sender.send(Message::Found { source, hits }).ok();
            }
            Err(_) => {
                self.sender.send(Message::Failed).ok();
            }
        }
    }

    fn search_file(&self, path: &Path) -> Result<Vec<Hit>> {
        let gzip = log_source::is_gzip(path);
        let mut file = log_source::open_reader(path).with_context(|| path.display().to_string())?;
        let size = std::fs::metadata(path)?.len();
        let mut head = Vec::new();
        file.by_ref().take(8192).read_to_end(&mut head)?;
        let is_utf16 = head.starts_with(b"\xFF\xFE") || head.starts_with(b"\xFE\xFF");
        if head.contains(&0) && !is_utf16 {
            return Ok(Vec::new()); // Not a text file.
        }
        if !gzip && size <= text_file::MAX_EDITOR_BYTES {
            return Ok(self.search_text(&text_file::load(path)?.text));
        }

        // A big or compressed file: read it line by line.
        let mut reader = std::io::Cursor::new(head).chain(file);
        let mut hits = Vec::new();
        let mut line = Vec::new();
        let mut number = 0;
        while !self.stopped() {
            line.clear();
            if (&mut reader)
                .take(MAX_LINE_BYTES)
                .read_until(b'\n', &mut line)?
                == 0
            {
                break;
            }
            self.search_line(&line, number, &mut hits);
            number += line.ends_with(b"\n") as u32;
        }
        Ok(hits)
    }

    fn search_text(&self, text: &str) -> Vec<Hit> {
        let mut hits = Vec::new();
        for (number, line) in (0..).zip(text.split_inclusive('\n')) {
            if self.stopped() {
                break;
            }
            self.search_line(line.as_bytes(), number, &mut hits);
        }
        hits
    }

    fn search_line(&self, line: &[u8], number: u32, hits: &mut Vec<Hit>) {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let Some(first) = self.pattern.find(line) else {
            return;
        };
        if self.hits.fetch_add(1, Ordering::Relaxed) >= MAX_HITS {
            return;
        }

        // Show only the part of the line that is near the match.
        let mut start = first.start().saturating_sub(PREVIEW_BEFORE);
        while start > 0 && is_middle_of_character(line[start]) {
            start -= 1;
        }
        let mut end = (first.start() + PREVIEW_AFTER).min(line.len());
        while end < line.len() && is_middle_of_character(line[end]) {
            end += 1;
        }
        let show = |range: Range<usize>| clean_for_display(&String::from_utf8_lossy(&line[range]));
        let mut preview = String::from(if start > 0 { "… " } else { "" });
        let mut ranges = Vec::new();
        let mut done = start;
        for found in self.pattern.find_iter(line) {
            if found.start() >= end {
                break;
            }
            preview.push_str(&show(done..found.start()));
            let from = preview.len();
            done = found.end().min(end);
            preview.push_str(&show(found.start()..done));
            if preview.len() > from {
                ranges.push(from..preview.len());
            }
        }
        preview.push_str(&show(done..end));
        if end < line.len() {
            preview.push_str(" …");
        }
        let column = String::from_utf8_lossy(&line[..first.start()])
            .chars()
            .count();
        hits.push(Hit {
            line: number,
            column: column as u32,
            preview,
            ranges,
        });
    }
}

fn is_middle_of_character(byte: u8) -> bool {
    byte & 0b1100_0000 == 0b1000_0000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_line_by_line() {
        let replace = |pattern: &str, with: &str, use_groups| Replace {
            pattern: Regex::new(pattern).unwrap(),
            with: with.into(),
            use_groups,
        };
        let text = "port=80\r\nñ port=80 port=81\n\nend";
        let (new, lines) = replace("port=", "$1:", false).apply(text).unwrap();
        assert_eq!(new, "$1:80\r\nñ $1:80 $1:81\n\nend");
        assert_eq!(lines, 2);
        // "$" is the end of each line, and "\r" stays.
        let (new, lines) = replace(r"(\d)$", "${1}0", true).apply(text).unwrap();
        assert_eq!(new, "port=800\r\nñ port=80 port=810\n\nend");
        assert_eq!(lines, 2);
    }

    #[test]
    fn replacing_keeps_the_encoding() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        let replace = |with: &str| Replace {
            pattern: Regex::new("old").unwrap(),
            with: with.into(),
            use_groups: false,
        };
        // Windows-1252, with CRLF.
        std::fs::write(&path, b"ma\xF1ana old\r\nx\r\n").unwrap();
        assert_eq!(replace_in_file(&path, &replace("new")).unwrap(), 1);
        assert_eq!(std::fs::read(&path).unwrap(), b"ma\xF1ana new\r\nx\r\n");
        // This character does not exist in Windows-1252: the file must not change.
        std::fs::write(&path, b"ma\xF1ana old").unwrap();
        assert!(replace_in_file(&path, &replace("\u{4F60}")).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"ma\xF1ana old");
    }
    use std::{fs, sync::mpsc};

    type Found = Vec<(String, Vec<Hit>)>;

    fn search(folder: &Path, pattern: &str, filter: &str, open: &[(&str, &str)]) -> (Found, usize) {
        let (sender, receiver) = mpsc::channel();
        let search = Search::new(Regex::new(pattern).unwrap(), Arc::default(), sender);
        let open = open.iter().map(|(name, text)| {
            let text = text.to_string();
            let reader: TextReader = Arc::new(move || TextFile {
                text: text.clone(),
                format: Default::default(),
                modified: None,
            });
            (folder.join(name), reader)
        });
        let filter = parse_file_filter(filter).unwrap();
        search.run_folder(folder, filter.as_ref(), &open.collect(), |path| {
            let name = path.strip_prefix(folder).unwrap();
            name.to_string_lossy().replace('\\', "/")
        });
        let mut found = Vec::new();
        let mut searched = 0;
        for message in receiver.try_iter() {
            match message {
                Message::Found { source, hits } => found.push((source, hits)),
                Message::Done { files, .. } => searched = files,
                Message::Failed => panic!("a file was not read"),
            }
        }
        found.sort_by(|a, b| a.0.cmp(&b.0));
        (found, searched)
    }

    fn names(found: &Found) -> Vec<&str> {
        found.iter().map(|(name, _)| name.as_str()).collect()
    }

    #[test]
    fn searches_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("sub/.git")).unwrap();
        fs::write(root.join(".gitignore"), "*.log").unwrap();
        fs::write(root.join("a.log"), "one\r\nx café y café\r\n").unwrap();
        fs::write(root.join("sub/b.txt"), b"caf\xe9\n").unwrap();
        fs::write(root.join("sub/c.XML"), "<a>nothing</a>").unwrap();
        fs::write(root.join("sub/.git/d.txt"), "café").unwrap();
        fs::write(root.join("e.bin"), "café\0").unwrap();
        fs::write(root.join("utf16.txt"), b"\xFF\xFEc\0a\0f\0\xe9\0").unwrap();

        let (found, files) = search(root, "café", "", &[]);
        assert_eq!(names(&found), ["a.log", "sub/b.txt", "utf16.txt"]);
        assert_eq!(files, 5);
        assert_eq!(
            found[0].1,
            [Hit {
                line: 1,
                column: 2,
                preview: "x café y café".into(),
                ranges: vec![2..7, 10..15],
            }]
        );

        let (found, files) = search(root, "a", "*.xml; *.txt", &[]);
        assert_eq!(names(&found), ["sub/b.txt", "sub/c.XML", "utf16.txt"]);
        assert_eq!(files, 3);

        // The text in the editor is used, not the old text on the disk.
        let (found, _) = search(root, "unsaved", "", &[("a.log", "\nunsaved")]);
        assert_eq!(names(&found), ["a.log"]);
        assert_eq!(found[0].1[0].line, 1);
        assert!(parse_file_filter("[").is_err());
    }

    #[test]
    fn long_lines_show_only_the_match() {
        let dir = tempfile::tempdir().unwrap();
        let text = format!("{}needle\t{}", "ñ".repeat(500), "ñ".repeat(500));
        fs::write(dir.path().join("a.json"), text).unwrap();
        let (found, _) = search(dir.path(), "needle", "", &[]);
        let hit = &found[0].1[0];
        assert_eq!(hit.column, 500);
        assert_eq!(&hit.preview[hit.ranges[0].clone()], "needle");
        assert!(hit.preview.starts_with("… ñ") && hit.preview.ends_with("ñ …"));
        assert!(!hit.preview.contains('\u{fffd}'));
    }

    #[test]
    fn stops_when_there_are_too_many_results() {
        let dir = tempfile::tempdir().unwrap();
        for n in 0..4 {
            fs::write(dir.path().join(format!("{n}.txt")), "x\n".repeat(6_000)).unwrap();
        }
        let (found, _) = search(dir.path(), "x", "", &[]);
        assert_eq!(
            found.iter().map(|(_, hits)| hits.len()).sum::<usize>(),
            MAX_HITS
        );
    }

    #[test]
    fn big_files_give_the_same_lines() {
        let dir = tempfile::tempdir().unwrap();
        let mut text = "some normal line\r\n".repeat(1_000_000);
        text.push_str("the needle");
        assert!(text.len() as u64 > text_file::MAX_EDITOR_BYTES);
        fs::write(dir.path().join("big.log"), text).unwrap();
        let (found, _) = search(dir.path(), "^the needle$", "", &[]);
        assert_eq!(found[0].1[0].line, 1_000_000);
    }
}
