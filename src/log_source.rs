//! Logs that need some work before we can show them: compressed files, and
//! several files joined in one.
//!
//! The viewer needs a normal file, so a background thread writes one in the
//! Evertpad folder. The viewer shows the lines while they are being written. The
//! system deletes that file when the tab is closed, or if Evertpad crashes.

use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context as _, Result, bail};
use flate2::read::MultiGzDecoder;

use crate::{
    log_file::{LogFile, write_full_at},
    log_time::Moment,
    session,
};

const BUFFER_BYTES: usize = 1 << 20;
/// A longer line is written in several parts, so it does not fill the memory.
const MAX_LINE_PART: u64 = 64 * 1024 * 1024;
/// We look for the first time of a file in this many lines.
const PROBE_LINES: usize = 1000;

pub fn is_gzip(path: &Path) -> bool {
    let mut head = [0; 2];
    let read = File::open(path).and_then(|mut file| file.read_exact(&mut head));
    read.is_ok() && head == [0x1f, 0x8b]
}

/// Open a file for reading. Compressed files are decompressed.
pub fn open_reader(path: &Path) -> io::Result<Box<dyn BufRead + Send>> {
    let file = File::open(path)?;
    Ok(if is_gzip(path) {
        let decoder = MultiGzDecoder::new(BufReader::new(file));
        Box::new(BufReader::with_capacity(BUFFER_BYTES, decoder))
    } else {
        Box::new(BufReader::with_capacity(BUFFER_BYTES, file))
    })
}

/// Open one log, or join several.
pub fn open(paths: &[PathBuf]) -> Result<(LogFile, Option<Producer>)> {
    let producer = match paths {
        [path] => {
            let error = || format!("Cannot open {}", path.display());
            if !is_gzip(path) {
                return Ok((LogFile::open(path).with_context(error)?, None));
            }
            unpack(path).with_context(error)?
        }
        _ => join(paths)?,
    };
    Ok((LogFile::new(producer.file.clone()), Some(producer)))
}

#[derive(Default)]
struct Shared {
    cancel: AtomicBool,
    done: AtomicBool,
    error: Mutex<Option<String>>,
    /// For joined logs: the number of the file of each line.
    sources: Mutex<Vec<u8>>,
}

/// A file that a background thread is writing. Dropping this stops the thread.
pub struct Producer {
    pub file: Arc<File>,
    shared: Arc<Shared>,
}

impl Drop for Producer {
    fn drop(&mut self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
    }
}

impl Producer {
    fn start(
        work: impl FnOnce(&mut Output) -> io::Result<()> + Send + 'static,
    ) -> io::Result<Self> {
        let folder = session::default_folder().unwrap_or_else(std::env::temp_dir);
        fs::create_dir_all(&folder)?;
        let file = Arc::new(tempfile::tempfile_in(folder)?);
        let shared = Arc::new(Shared::default());
        let mut output = Output {
            file: file.clone(),
            shared: shared.clone(),
            written: 0,
            buffer: Vec::with_capacity(BUFFER_BYTES * 2),
            sources: Vec::new(),
        };
        std::thread::spawn(move || {
            // If the end of the file is damaged, keep the good part.
            let result = work(&mut output);
            if let Err(error) = result.and(output.flush()) {
                output.flush().ok();
                *output.shared.error.lock().unwrap() = Some(error.to_string());
            }
            output.shared.done.store(true, Ordering::Release);
        });
        Ok(Self { file, shared })
    }

    /// Read this *before* looking for new lines. If it is true, there will be
    /// no more lines.
    pub fn is_done(&self) -> bool {
        self.shared.done.load(Ordering::Acquire)
    }

    pub fn error(&self) -> Option<String> {
        self.shared.error.lock().unwrap().clone()
    }

    pub fn source_of(&self, line: usize) -> Option<usize> {
        let sources = self.shared.sources.lock().unwrap();
        sources.get(line).map(|source| *source as usize)
    }
}

struct Output {
    file: Arc<File>,
    shared: Arc<Shared>,
    written: u64,
    buffer: Vec<u8>,
    sources: Vec<u8>,
}

impl Output {
    fn flush(&mut self) -> io::Result<()> {
        // First the sources: the viewer must never see a line without one.
        let sources = std::mem::take(&mut self.sources);
        self.shared.sources.lock().unwrap().extend(sources);
        write_full_at(&self.file, &self.buffer, self.written)?;
        self.written += self.buffer.len() as u64;
        self.buffer.clear();
        Ok(())
    }

    /// Returns false when the work must stop.
    fn flush_if_full(&mut self) -> io::Result<bool> {
        if self.buffer.len() >= BUFFER_BYTES {
            self.flush()?;
        }
        Ok(!self.shared.cancel.load(Ordering::Relaxed))
    }
}

/// Decompress a `.gz` file.
pub fn unpack(path: &Path) -> io::Result<Producer> {
    let mut reader = open_reader(path)?;
    Producer::start(move |output| {
        while output.flush_if_full()? {
            let bytes = reader.fill_buf()?;
            if bytes.is_empty() {
                break;
            }
            let size = bytes.len();
            output.buffer.extend_from_slice(bytes);
            reader.consume(size);
        }
        Ok(())
    })
}

/// One of the files to join. `line` is its next line.
struct Input {
    reader: Box<dyn BufRead + Send>,
    line: Vec<u8>,
    key: Option<i64>,
}

impl Input {
    /// Returns false at the end of the file.
    fn advance(&mut self) -> io::Result<bool> {
        self.line.clear();
        let mut part = (&mut self.reader).take(MAX_LINE_PART);
        part.read_until(b'\n', &mut self.line)?;
        self.key = Moment::find(&self.line).map(|moment| moment.sort_key());
        Ok(!self.line.is_empty())
    }
}

/// Join several logs in time order. Lines with no time, like a stack trace,
/// stay after the line above them.
pub fn join(paths: &[PathBuf]) -> Result<Producer> {
    let mut with_date = 0;
    let mut inputs = Vec::new();
    for path in paths {
        let name = path.display();
        let first = first_time(path).with_context(|| format!("Cannot read {name}"))?;
        let Some(first) = first else {
            bail!("{name} has no times, so it cannot be joined");
        };
        with_date += first.day.is_some() as usize;
        inputs.push(Input {
            reader: open_reader(path)?,
            line: Vec::new(),
            key: None,
        });
    }
    if with_date != 0 && with_date != paths.len() {
        bail!("Some of these logs have dates and others have only hours, so they cannot be joined");
    }
    if paths.len() > u8::MAX as usize {
        bail!("Too many files");
    }
    let producer = Producer::start(move |output| {
        // (number of the file, file)
        let mut open = Vec::new();
        for (ix, mut input) in inputs.into_iter().enumerate() {
            if input.advance()? {
                // Lines before the first time go at the start.
                input.key = input.key.or(Some(i64::MIN));
                open.push((ix, input));
            }
        }
        while let Some(next) = (0..open.len()).min_by_key(|ix| open[*ix].1.key) {
            let (source, input) = &mut open[next];
            loop {
                output.buffer.extend_from_slice(&input.line);
                if input.line.ends_with(b"\n") {
                    output.sources.push(*source as u8);
                }
                let last_byte = input.line.last().copied();
                let more = input.advance()?;
                if !more {
                    if last_byte != Some(b'\n') {
                        output.buffer.push(b'\n');
                        output.sources.push(*source as u8);
                    }
                    open.remove(next);
                    break;
                }
                if !output.flush_if_full()? {
                    return Ok(());
                }
                if input.key.is_some() {
                    break;
                }
            }
        }
        Ok(())
    })?;
    Ok(producer)
}

fn first_time(path: &Path) -> io::Result<Option<Moment>> {
    let mut input = Input {
        reader: open_reader(path)?,
        line: Vec::new(),
        key: None,
    };
    for _ in 0..PROBE_LINES {
        if !input.advance()? {
            break;
        }
        if input.key.is_some() {
            return Ok(Moment::find(&input.line));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log_file::{LogFile, index_step};
    use std::{io::Write as _, time::Duration};

    fn gzip(text: &str) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), Default::default());
        encoder.write_all(text.as_bytes()).unwrap();
        encoder.finish().unwrap()
    }

    /// Wait for the thread, and read all the lines.
    fn lines(producer: &Producer) -> Vec<String> {
        while !producer.is_done() {
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut log = LogFile::new(producer.file.clone());
        while let Some(step) = index_step(&log.file, log.position()).unwrap() {
            log.apply(step);
        }
        let lines = 0..log.line_count();
        lines
            .map(|line| log.read_line(line, 1000).unwrap().0)
            .collect()
    }

    #[test]
    fn unpacks_gzip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.log.gz");
        // Two compressed files, one after the other, are also a valid file.
        fs::write(&path, [gzip("one\n"), gzip("two\nthree")].concat()).unwrap();
        assert!(is_gzip(&path));
        let producer = unpack(&path).unwrap();
        assert_eq!(lines(&producer), ["one", "two", "three"]);
        assert_eq!(producer.error(), None);
    }

    #[test]
    fn a_damaged_file_shows_the_good_part() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.log.gz");
        let text: String = (0..200_000).map(|n| format!("line {n}\n")).collect();
        let mut bytes = gzip(&text);
        bytes.truncate(bytes.len() / 2);
        fs::write(&path, bytes).unwrap();
        let producer = unpack(&path).unwrap();
        let lines = lines(&producer);
        assert!(lines.len() > 1000 && lines[1000] == "line 1000");
        assert!(producer.error().is_some());
    }

    #[test]
    fn joins_logs_in_time_order() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.log");
        let b = dir.path().join("b.log.gz");
        fs::write(
            &a,
            "title\n2026-01-31 10:00:00 a1\n  at trace\n2026-01-31 10:00:02 a2",
        )
        .unwrap();
        fs::write(&b, gzip("2026-01-31 10:00:01 b1\n2026-01-31 10:00:03 b2\n")).unwrap();
        let producer = join(&[a.clone(), b]).unwrap();
        assert_eq!(
            lines(&producer),
            [
                "title",
                "2026-01-31 10:00:00 a1",
                "  at trace",
                "2026-01-31 10:00:01 b1",
                "2026-01-31 10:00:02 a2",
                "2026-01-31 10:00:03 b2",
            ]
        );
        let sources: Vec<_> = (0..7).map(|line| producer.source_of(line)).collect();
        let expected = [Some(0), Some(0), Some(0), Some(1), Some(0), Some(1), None];
        assert_eq!(sources, expected);

        let c = dir.path().join("c.log");
        fs::write(&c, "no time here\n").unwrap();
        assert!(join(&[a.clone(), c.clone()]).is_err());
        fs::write(&c, "10:00:00 only hours\n").unwrap();
        assert!(join(&[a, c]).is_err());
    }
}
