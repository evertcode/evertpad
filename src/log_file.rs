//! Fast, read-only access to big log files.
//!
//! The file is never loaded into memory. We scan it once and remember only
//! where each line starts and its level. Then the UI reads just the lines that
//! are on the screen.
//!
//! All the work is done in steps of [`STEP_BYTES`], so the UI can show the
//! first lines at once, and a search can be stopped in the middle.

use std::{
    fs::File,
    io::{self, Write as _},
    ops::Range,
    path::Path,
    sync::Arc,
};

use memchr::memchr;
use regex::bytes::Regex;

use crate::log_time::{Moment, TimeFilter};

pub const STEP_BYTES: u64 = 32 * 1024 * 1024;
const READ_BYTES: usize = 1024 * 1024;
/// We look for the level only at the start of each line.
const HEAD_BYTES: usize = 256;
/// In a longer line, only this many bytes are searched.
const MAX_SEARCH_LINE: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Level {
    /// No level was found.
    #[default]
    Other,
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    pub const ALL: [Level; 6] = [
        Level::Error,
        Level::Warn,
        Level::Info,
        Level::Debug,
        Level::Trace,
        Level::Other,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Other => "Other",
            Self::Trace => "Trace",
            Self::Debug => "Debug",
            Self::Info => "Info",
            Self::Warn => "Warn",
            Self::Error => "Error",
        }
    }

    fn from_word(word: &[u8]) -> Option<Self> {
        const WORDS: &[(&str, Level)] = &[
            ("ERROR", Level::Error),
            ("ERR", Level::Error),
            ("FATAL", Level::Error),
            ("PANIC", Level::Error),
            ("CRITICAL", Level::Error),
            ("CRIT", Level::Error),
            ("SEVERE", Level::Error),
            ("EMERG", Level::Error),
            ("ALERT", Level::Error),
            ("WARN", Level::Warn),
            ("WARNING", Level::Warn),
            ("INFO", Level::Info),
            ("INFORMATION", Level::Info),
            ("NOTICE", Level::Info),
            ("DEBUG", Level::Debug),
            ("DBG", Level::Debug),
            ("FINE", Level::Debug),
            ("TRACE", Level::Trace),
            ("VERBOSE", Level::Trace),
            ("FINER", Level::Trace),
            ("FINEST", Level::Trace),
        ];
        if !(3..=11).contains(&word.len()) {
            return None;
        }
        WORDS
            .iter()
            .find(|(name, _)| word.eq_ignore_ascii_case(name.as_bytes()))
            .map(|(_, level)| *level)
    }

    /// Find the level of a line. `previous` is the level of the line before:
    /// the lines of a stack trace take the level of the error above them.
    fn detect(line: &[u8], previous: Level) -> Level {
        let head = &line[..line.len().min(HEAD_BYTES)];
        let mut i = 0;
        while i < head.len() {
            if !head[i].is_ascii_alphabetic() {
                i += 1;
                continue;
            }
            let start = i;
            while i < head.len() && (head[i].is_ascii_alphanumeric() || head[i] == b'_') {
                i += 1;
            }
            let word = &head[start..i];
            let Some(level) = Self::from_word(word) else {
                continue;
            };
            // "ERROR" is always a level. "error" is a level only in places like
            // [error], level=error, "error" or error: — not in normal sentences.
            let before = start.checked_sub(1).map(|ix| head[ix]);
            let after = head.get(i);
            // A JSON key such as {"error": ...} is not a level.
            let is_json_key = after == Some(&b'"') && head.get(i + 1) == Some(&b':');
            let marked = matches!(before, Some(b'[' | b'"' | b'=' | b'<' | b'(' | b'|'))
                || matches!(after, Some(b']' | b':' | b'|'));
            if word.iter().all(u8::is_ascii_uppercase) || (marked && !is_json_key) {
                return level;
            }
        }
        let continues = matches!(head.first(), Some(b' ' | b'\t'))
            || head.starts_with(b"Caused by")
            || head.starts_with(b"Traceback");
        if continues { previous } else { Level::Other }
    }
}

/// A place in the file where a scan can stop and continue later.
#[derive(Clone, Debug, Default)]
pub struct Position {
    /// Number of complete lines before this point.
    pub line: usize,
    /// Where the current line starts, in bytes.
    line_start: u64,
    /// Bytes read so far. It is after `line_start` if the last line has no "\n".
    scanned: u64,
    /// The start of the current line.
    head: Vec<u8>,
    previous: Level,
    /// The time of the last line that has one. Used only by a search.
    time: Option<Moment>,
}

impl Position {
    /// Go back to the start of the current line, to read all of it again.
    fn rewind(&mut self) {
        self.scanned = self.line_start;
        self.head.clear();
    }
}

/// The result of one indexing step. Give it to [`LogFile::apply`].
pub struct IndexStep {
    ends: Vec<u64>,
    levels: Vec<Level>,
    position: Position,
    longest: u64,
}

/// The result of one search step.
pub struct SearchStep {
    pub matches: Vec<u32>,
    pub position: Position,
    /// True when there is nothing more to search.
    pub done: bool,
}

/// What lines to show.
#[derive(Clone, Debug, Default)]
pub struct Query {
    pub pattern: Option<Regex>,
    /// Hide the lines with this text.
    pub exclude: Option<Regex>,
    pub time: TimeFilter,
    /// Hidden levels, one bit for each [`Level`].
    pub hidden_levels: u8,
}

impl Query {
    pub fn is_empty(&self) -> bool {
        self.pattern.is_none()
            && self.exclude.is_none()
            && self.time.is_empty()
            && self.hidden_levels == 0
    }

    pub fn shows(&self, level: Level) -> bool {
        self.hidden_levels & (1 << level as u8) == 0
    }

    pub fn toggle(&mut self, level: Level) {
        self.hidden_levels ^= 1 << level as u8;
    }

    /// `time` is the time of the last line that had one. This line can be the
    /// next one, for example in a stack trace.
    fn accepts(&self, line: &[u8], level: Level, time: &mut Option<Moment>) -> bool {
        if !self.time.is_empty() {
            *time = Moment::find(line).or(*time);
            if !time.is_some_and(|time| self.time.accepts(time)) {
                return false;
            }
        }
        self.shows(level)
            && self.pattern.as_ref().is_none_or(|re| re.is_match(line))
            && !self.exclude.as_ref().is_some_and(|re| re.is_match(line))
    }
}

pub struct LogFile {
    pub file: Arc<File>,
    /// The end of each complete line, after its "\n".
    ends: Vec<u64>,
    levels: Vec<Level>,
    position: Position,
    longest: u64,
    counts: [usize; 6],
}

impl LogFile {
    pub fn open(path: &Path) -> io::Result<Self> {
        Ok(Self::new(Arc::new(File::open(path)?)))
    }

    pub fn new(file: Arc<File>) -> Self {
        Self {
            file,
            ends: Vec::new(),
            levels: Vec::new(),
            position: Position::default(),
            longest: 0,
            counts: [0; 6],
        }
    }

    pub fn position(&self) -> Position {
        self.position.clone()
    }

    pub fn scanned_bytes(&self) -> u64 {
        self.position.scanned
    }

    pub fn apply(&mut self, step: IndexStep) {
        for level in &step.levels {
            self.counts[*level as usize] += 1;
        }
        self.ends.extend(step.ends);
        self.levels.extend(step.levels);
        self.longest = self.longest.max(step.longest);
        self.position = step.position;
    }

    fn has_partial_line(&self) -> bool {
        self.position.scanned > self.position.line_start
    }

    /// Number of lines, with the last one even if it has no "\n" yet.
    pub fn line_count(&self) -> usize {
        self.ends.len() + self.has_partial_line() as usize
    }

    /// Length in bytes of the longest line.
    pub fn longest_line(&self) -> u64 {
        self.longest
            .max(self.position.scanned - self.position.line_start)
    }

    pub fn level(&self, line: usize) -> Level {
        self.levels
            .get(line)
            .copied()
            .unwrap_or_else(|| Level::detect(&self.position.head, self.position.previous))
    }

    pub fn level_count(&self, level: Level) -> usize {
        let partial = self.has_partial_line() && self.level(self.ends.len()) == level;
        self.counts[level as usize] + partial as usize
    }

    fn line_range(&self, line: usize) -> Range<u64> {
        let start = match line {
            0 => 0,
            n => self.ends[n - 1],
        };
        let end = self.ends.get(line).copied();
        start..end.unwrap_or(self.position.scanned)
    }

    /// Where these lines are in the file. Lines that are together make one
    /// range. `None` means all the lines.
    pub fn ranges(&self, lines: Option<&[u32]>) -> Vec<Range<u64>> {
        let Some(lines) = lines else {
            return std::iter::once(0..self.position.scanned).collect();
        };
        let mut ranges: Vec<Range<u64>> = Vec::new();
        for line in lines {
            let range = self.line_range(*line as usize);
            match ranges.last_mut() {
                Some(last) if last.end == range.start => last.end = range.end,
                _ => ranges.push(range),
            }
        }
        ranges
    }

    /// Read one line, without "\r\n". Reads at most `max_bytes`; the flag is
    /// true if the line was longer.
    pub fn read_line(&self, line: usize, max_bytes: usize) -> io::Result<(String, bool)> {
        let range = self.line_range(line);
        let size = (range.end - range.start).min(max_bytes as u64) as usize;
        let mut bytes = vec![0; size];
        let read = read_full_at(&self.file, &mut bytes, range.start)?;
        bytes.truncate(read);
        let cut = range.start + (size as u64) < range.end;
        if !cut {
            while matches!(bytes.last(), Some(b'\n' | b'\r')) {
                bytes.pop();
            }
        }
        let mut text = &bytes[..];
        if line == 0 {
            text = text.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(text);
        }
        Ok((String::from_utf8_lossy(text).into_owned(), cut))
    }
}

/// Read the next part of the file and find its lines. Returns `None` at the
/// end of the file. Slow: call it from a background thread.
pub fn index_step(file: &File, from: Position) -> io::Result<Option<IndexStep>> {
    let before = from.scanned;
    let mut step = IndexStep {
        ends: Vec::new(),
        levels: Vec::new(),
        position: from,
        longest: 0,
    };
    let IndexStep {
        ends,
        levels,
        position,
        longest,
    } = &mut step;
    let mut start = position.line_start;
    let stop = before + STEP_BYTES;
    scan(file, position, stop..u64::MAX, false, |_, level, end| {
        ends.push(end);
        levels.push(level);
        *longest = (*longest).max(end - start);
        start = end;
    })?;
    Ok((step.position.scanned > before).then_some(step))
}

/// Search the next part of the file, up to byte `until`. Slow: call it from a
/// background thread.
pub fn search_step(
    file: &File,
    query: &Query,
    mut from: Position,
    until: u64,
) -> io::Result<SearchStep> {
    let mut matches = Vec::new();
    let mut line = from.line as u32;
    let mut time = from.time;
    from.rewind();
    let stop = until.min(from.scanned + STEP_BYTES);
    let (last_line, end_of_file) = scan(file, &mut from, stop..until, true, |text, level, _| {
        if query.accepts(text, level, &mut time) {
            matches.push(line);
        }
        line += 1;
    })?;
    from.time = time;
    // The file can become shorter while we read it: then we are done too.
    let done = end_of_file || from.scanned >= until;
    // At the end, also check the last line, that has no "\n" yet.
    if done && !last_line.is_empty() {
        let level = Level::detect(&last_line, from.previous);
        // `from.time` does not change: this line is searched again if it grows.
        if query.accepts(&last_line, level, &mut time) {
            matches.push(line);
        }
    }
    Ok(SearchStep {
        matches,
        position: from,
        done,
    })
}

/// Call `on_line(text, level, end)` for each complete line after `position`.
/// Stops soon after byte `limits.start`, and never goes past `limits.end`.
///
/// With `whole_lines`, the scan finishes at least one line, even a very long
/// one. Without it, `text` can be only the start of the line (to save memory).
///
/// Returns the text of the unfinished last line, and true at the end of the file.
fn scan(
    file: &File,
    position: &mut Position,
    limits: Range<u64>,
    whole_lines: bool,
    mut on_line: impl FnMut(&[u8], Level, u64),
) -> io::Result<(Vec<u8>, bool)> {
    let keep = if whole_lines {
        MAX_SEARCH_LINE
    } else {
        HEAD_BYTES
    };
    let first_line = position.line;
    let mut end_of_file = false;
    let mut buffer = vec![0; READ_BYTES];
    let mut carry = std::mem::take(&mut position.head);
    while position.scanned < limits.start
        || (whole_lines && position.line == first_line && position.scanned < limits.end)
    {
        let left = limits.end - position.scanned;
        let size = left.min(READ_BYTES as u64) as usize;
        let read = read_full_at(file, &mut buffer[..size], position.scanned)?;
        if read == 0 {
            end_of_file = true;
            break;
        }
        let mut rest = &buffer[..read];
        while let Some(ix) = memchr(b'\n', rest) {
            let (text, tail) = rest.split_at(ix + 1);
            let end = position.scanned + text.len() as u64;
            let text = &text[..ix];
            let text = text.strip_suffix(b"\r").unwrap_or(text);
            let level = if carry.is_empty() {
                let level = Level::detect(text, position.previous);
                on_line(text, level, end);
                level
            } else {
                let room = keep.saturating_sub(carry.len()).min(text.len());
                carry.extend_from_slice(&text[..room]);
                let level = Level::detect(&carry, position.previous);
                on_line(&carry, level, end);
                carry.clear();
                level
            };
            position.previous = level;
            position.line += 1;
            position.line_start = end;
            position.scanned = end;
            rest = tail;
        }
        let room = keep.saturating_sub(carry.len()).min(rest.len());
        carry.extend_from_slice(&rest[..room]);
        position.scanned += rest.len() as u64;
    }
    position.head = carry[..carry.len().min(HEAD_BYTES)].to_vec();
    Ok((carry, end_of_file))
}

/// True if both paths are the same file on disk.
pub fn is_same_file(a: &Path, b: &Path) -> bool {
    match (dunce::canonicalize(a), dunce::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Copy parts of the file to a new file. Slow: call it from a background thread.
pub fn export(file: &File, ranges: &[Range<u64>], path: &Path) -> io::Result<()> {
    let mut out = io::BufWriter::with_capacity(READ_BYTES, File::create(path)?);
    let mut buffer = vec![0; READ_BYTES];
    for range in ranges {
        let mut at = range.start;
        let mut last = b'\n';
        while at < range.end {
            let size = (range.end - at).min(READ_BYTES as u64) as usize;
            let read = read_full_at(file, &mut buffer[..size], at)?;
            if read == 0 {
                break; // The file is shorter now.
            }
            out.write_all(&buffer[..read])?;
            last = buffer[read - 1];
            at += read as u64;
        }
        if last != b'\n' {
            out.write_all(b"\n")?;
        }
    }
    out.flush()
}

/// Write at a position. Other threads can read the file at the same time.
pub fn write_full_at(file: &File, mut buffer: &[u8], mut offset: u64) -> io::Result<()> {
    while !buffer.is_empty() {
        #[cfg(unix)]
        let written = std::os::unix::fs::FileExt::write_at(file, buffer, offset)?;
        #[cfg(windows)]
        let written = std::os::windows::fs::FileExt::seek_write(file, buffer, offset)?;
        if written == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        buffer = &buffer[written..];
        offset += written as u64;
    }
    Ok(())
}

fn read_full_at(file: &File, mut buffer: &mut [u8], mut offset: u64) -> io::Result<usize> {
    let mut total = 0;
    while !buffer.is_empty() {
        #[cfg(unix)]
        let result = std::os::unix::fs::FileExt::read_at(file, buffer, offset);
        #[cfg(windows)]
        let result = std::os::windows::fs::FileExt::seek_read(file, buffer, offset);
        match result {
            Ok(0) => break,
            Ok(read) => {
                total += read;
                offset += read as u64;
                buffer = &mut buffer[read..];
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(total)
}

/// Tells if the path now points to a different or shorter file. This happens
/// when a program "rotates" its log.
pub fn was_replaced(path: &Path, file: &File, scanned: u64) -> io::Result<bool> {
    let now = std::fs::metadata(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let old = file.metadata()?;
        if (old.dev(), old.ino()) != (now.dev(), now.ino()) {
            return Ok(true);
        }
    }
    #[cfg(not(unix))]
    let _ = file;
    Ok(now.len() < scanned)
}

/// Remove terminal colors and control characters, so a line is safe to draw.
pub fn clean_for_display(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\t' => out.push_str("    "),
            '\u{1b}' => {
                // A color code looks like ESC [ 31 m
                if chars.next_if_eq(&'[').is_some() {
                    while chars.next_if(|c| !('@'..='~').contains(c)).is_some() {}
                    chars.next();
                }
            }
            c if c.is_control() => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    /// How fast is a search? `cargo test --release speed -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn speed() {
        let mut file = tempfile::tempfile().unwrap();
        let mut text = String::new();
        for n in 0..1_000_000 {
            let (minute, second, ms) = (n / 60_000 % 60, n / 1000 % 60, n % 1000);
            text +=
                &format!("2026-01-31 10:{minute:02}:{second:02}.{ms:03} INFO  request {n} ok\n");
        }
        file.write_all(text.as_bytes()).unwrap();
        let time = TimeFilter::parse("10:05", "10:06").unwrap();
        let pattern = Some(Regex::new("(?i)request 1").unwrap());
        for query in [
            Query {
                time,
                ..Query::default()
            },
            Query {
                pattern,
                ..Query::default()
            },
        ] {
            let start = std::time::Instant::now();
            let (mut position, mut found) = (Position::default(), 0);
            loop {
                let step = search_step(&file, &query, position, text.len() as u64).unwrap();
                found += step.matches.len();
                position = step.position;
                if step.done {
                    break;
                }
            }
            println!("{found} of 1,000,000 lines in {:?}", start.elapsed());
        }
    }

    use super::*;

    fn index_all(log: &mut LogFile) {
        while let Some(step) = index_step(&log.file, log.position()).unwrap() {
            log.apply(step);
        }
    }

    fn search_all(log: &LogFile, query: &Query) -> Vec<u32> {
        let until = log.scanned_bytes();
        let mut position = Position::default();
        let mut found = Vec::new();
        loop {
            let step = search_step(&log.file, query, position, until).unwrap();
            found.extend(&step.matches);
            if step.done {
                return found;
            }
            position = step.position;
        }
    }

    fn log_with(bytes: &[u8]) -> (tempfile::NamedTempFile, LogFile) {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(bytes).unwrap();
        let mut log = LogFile::open(file.path()).unwrap();
        index_all(&mut log);
        (file, log)
    }

    fn pattern(text: &str) -> Query {
        Query {
            pattern: Some(Regex::new(text).unwrap()),
            ..Default::default()
        }
    }

    #[test]
    fn detects_levels() {
        for (line, level) in [
            ("2026-01-01 12:00:00 ERROR boom", Level::Error),
            ("2026-01-01 [warn] slow", Level::Warn),
            (r#"{"level":"info","msg":"x"}"#, Level::Info),
            (r#"{"error":null,"level":"debug"}"#, Level::Debug),
            ("time=1 level=trace msg=x", Level::Trace),
            ("error: cannot open", Level::Error),
            ("no error was found", Level::Other),
            ("INFORMAL text", Level::Other),
            ("", Level::Other),
        ] {
            assert_eq!(
                Level::detect(line.as_bytes(), Level::Other),
                level,
                "{line}"
            );
        }
        let stack = b"\tat com.example.Main(Main.java:1)";
        assert_eq!(Level::detect(stack, Level::Error), Level::Error);
    }

    #[test]
    fn reads_lines_and_partial_last_line() {
        let (_file, log) = log_with(b"\xEF\xBB\xBFone\r\n\nthree\nlast");
        assert_eq!(log.line_count(), 4);
        let lines: Vec<_> = (0..4).map(|n| log.read_line(n, 100).unwrap().0).collect();
        assert_eq!(lines, ["one", "", "three", "last"]);
        assert_eq!(log.read_line(2, 2).unwrap(), ("th".to_string(), true));
        assert_eq!(log_with(b"").1.line_count(), 0);
        assert_eq!(log_with(b"a\n").1.line_count(), 1);
    }

    #[test]
    fn follows_a_growing_file() {
        let (mut file, mut log) = log_with(b"INFO a\nERR");
        assert_eq!(log.line_count(), 2);
        file.write_all(b"OR b\n\tat x\n").unwrap();
        index_all(&mut log);
        assert_eq!(log.line_count(), 3);
        assert_eq!(log.read_line(1, 100).unwrap().0, "ERROR b");
        assert_eq!(log.level_count(Level::Error), 2);
        assert_eq!(log.level_count(Level::Info), 1);
        assert!(!was_replaced(file.path(), &log.file, log.scanned_bytes()).unwrap());
        file.as_file().set_len(0).unwrap();
        assert!(was_replaced(file.path(), &log.file, log.scanned_bytes()).unwrap());
    }

    #[test]
    fn search_continues_after_new_text() {
        let (mut file, mut log) = log_with(b"apple\npear\nap");
        let query = pattern("^apple$");
        let until = log.scanned_bytes();
        let step = search_step(&log.file, &query, Position::default(), until).unwrap();
        assert_eq!(step.matches, [0]);
        assert!(step.done);
        assert_eq!(step.position.line, 2);
        file.write_all(b"ple\napple").unwrap();
        index_all(&mut log);
        let until = log.scanned_bytes();
        let step = search_step(&log.file, &query, step.position, until).unwrap();
        assert_eq!(step.matches, [2, 3]);
    }

    /// Lines longer than one read and files longer than one step.
    #[test]
    fn big_files_match_a_simple_reader() {
        let mut bytes = Vec::new();
        for n in 0..700_000 {
            let level = ["INFO", "WARN", "ERROR", "DEBUG"][n % 4];
            writeln!(
                bytes,
                "2026-01-01T00:00:00 {level} request number {n} took 12 ms"
            )
            .unwrap();
            if n % 200_000 == 7 {
                bytes.extend(std::iter::repeat_n(b'x', 3 * READ_BYTES));
                bytes.extend_from_slice(b" needle\n");
            }
        }
        assert!(bytes.len() as u64 > STEP_BYTES);
        let (_file, log) = log_with(&bytes);
        let text = String::from_utf8(bytes).unwrap();
        let expected: Vec<&str> = text.lines().collect();
        assert_eq!(log.line_count(), expected.len());
        for n in (0..expected.len()).step_by(9_973) {
            assert_eq!(log.read_line(n, usize::MAX).unwrap().0, expected[n]);
        }
        let find = |needle: &str| -> Vec<u32> {
            (0u32..)
                .zip(&expected)
                .filter(|(_, line)| line.contains(needle))
                .map(|(n, _)| n)
                .collect()
        };
        assert_eq!(search_all(&log, &pattern("needle")), find("needle"));
        assert_eq!(
            search_all(&log, &pattern("number 6999")),
            find("number 6999")
        );

        let mut only_errors = Query::default();
        for level in Level::ALL {
            if level != Level::Error {
                only_errors.toggle(level);
            }
        }
        assert_eq!(search_all(&log, &only_errors), find(" ERROR "));
    }

    /// These two cases must not loop forever.
    #[test]
    fn search_handles_huge_lines_and_shorter_files() {
        let mut bytes = b"first\n".to_vec();
        bytes.extend(std::iter::repeat_n(
            b'x',
            STEP_BYTES as usize + READ_BYTES + 5,
        ));
        bytes.extend_from_slice(b"needle\nneedle 2");
        let (file, log) = log_with(&bytes);
        assert_eq!(search_all(&log, &pattern("needle")), [1, 2]);
        file.as_file().set_len(10).unwrap();
        assert_eq!(search_all(&log, &pattern("needle")), [] as [u32; 0]);
    }

    #[test]
    fn cleans_control_characters() {
        assert_eq!(
            clean_for_display("\u{1b}[1;31mred\u{1b}[0m\tok\u{0}"),
            "red    ok\u{fffd}"
        );
    }
}
