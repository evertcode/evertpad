//! Reading and writing text files without damaging them.
//!
//! We remember the encoding, the byte order mark (BOM) and the line ending, so
//! a file that is opened and saved with no edits stays the same, byte by byte.

use std::{fs, io::Read as _, path::Path, time::SystemTime};

use anyhow::{Context as _, Result, bail};
use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1252};
use serde::{Deserialize, Serialize};

use crate::log_source;

/// Files bigger than this open in the read-only viewer, not in the editor.
pub const MAX_EDITOR_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileKind {
    Json,
    Xml,
    Yaml,
    Toml,
    Sql,
    Ini,
    Properties,
    Csv,
    Text,
    /// Logs and "one JSON per line" files. These open in the log viewer.
    Log,
}

impl FileKind {
    /// The kinds that a person can choose, in the order of the menu.
    pub const ALL: [Self; 10] = [
        Self::Text,
        Self::Json,
        Self::Xml,
        Self::Yaml,
        Self::Toml,
        Self::Sql,
        Self::Ini,
        Self::Properties,
        Self::Csv,
        Self::Log,
    ];

    /// The usual extension, to suggest a name for a new file.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Text => "txt",
            Self::Log => "log",
            other => other.language(),
        }
    }

    pub fn from_path(path: &Path) -> Self {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        // Rotated logs: app.log.1, app.log.2026-01-31
        if name.contains(".log.") {
            return Self::Log;
        }
        // .env.local
        if name.starts_with(".env") {
            return Self::Properties;
        }
        match name.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("") {
            "json" | "geojson" | "webmanifest" => Self::Json,
            "xml" | "xsd" | "xsl" | "xslt" | "svg" | "wsdl" | "xhtml" | "plist" | "csproj"
            | "config" | "pom" => Self::Xml,
            "yaml" | "yml" => Self::Yaml,
            "toml" => Self::Toml,
            "sql" | "ddl" | "dml" | "psql" | "plsql" => Self::Sql,
            "ini" | "cfg" | "conf" | "inf" | "reg" | "service" | "desktop" | "editorconfig"
            | "gitconfig" => Self::Ini,
            "properties" | "env" => Self::Properties,
            "csv" | "tsv" | "psv" => Self::Csv,
            "log" | "jsonl" | "ndjson" | "out" | "err" | "trace" => Self::Log,
            _ => Self::Text,
        }
    }

    /// The name of the syntax highlighter for this kind of file.
    pub fn language(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Xml => "xml",
            Self::Yaml => "yaml",
            Self::Toml => "toml",
            Self::Sql => "sql",
            Self::Ini => "ini",
            Self::Properties => "properties",
            Self::Csv => "csv",
            Self::Text | Self::Log => "text",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Json => "JSON",
            Self::Xml => "XML",
            Self::Yaml => "YAML",
            Self::Toml => "TOML",
            Self::Sql => "SQL",
            Self::Ini => "INI",
            Self::Properties => "Properties",
            Self::Csv => "CSV",
            Self::Text => "Plain Text",
            Self::Log => "Log",
        }
    }
}

/// How the text is stored on disk.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TextFormat {
    pub encoding: &'static Encoding,
    pub bom: bool,
    pub crlf: bool,
}

impl Default for TextFormat {
    fn default() -> Self {
        Self {
            encoding: UTF_8,
            bom: false,
            crlf: false,
        }
    }
}

#[derive(Debug)]
pub struct TextFile {
    pub text: String,
    pub format: TextFormat,
    pub modified: Option<SystemTime>,
}

pub fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// True if the file should open in the read-only viewer: it is a log, it is
/// very big, or it is not text.
pub fn wants_viewer(path: &Path) -> Result<bool> {
    let meta = fs::metadata(path).with_context(|| format!("Cannot open {}", path.display()))?;
    if !meta.is_file() {
        bail!("{} is not a regular file", path.display());
    }
    let mut head = Vec::new();
    fs::File::open(path)
        .with_context(|| format!("Cannot open {}", path.display()))?
        .take(8192)
        .read_to_end(&mut head)?;
    if log_source::is_gzip(path) {
        return Ok(true);
    }
    // The viewer reads bytes line by line, so it does not support UTF-16.
    if let Some((encoding, _)) = Encoding::for_bom(&head)
        && encoding != UTF_8
    {
        if meta.len() > MAX_EDITOR_BYTES {
            bail!("Large UTF-16 files are not supported yet");
        }
        return Ok(false);
    }
    Ok(FileKind::from_path(path) == FileKind::Log
        || meta.len() > MAX_EDITOR_BYTES
        || head.contains(&0))
}

/// Read all the text. Compressed files are decompressed.
pub fn load(path: &Path) -> Result<TextFile> {
    let modified = modified(path);
    let error = || format!("Cannot read {}", path.display());
    let bytes = if log_source::is_gzip(path) {
        // A small compressed file can be huge inside.
        let mut bytes = Vec::new();
        let reader = log_source::open_reader(path).with_context(error)?;
        let mut reader = reader.take(MAX_EDITOR_BYTES + 1);
        reader.read_to_end(&mut bytes).with_context(error)?;
        if bytes.len() as u64 > MAX_EDITOR_BYTES {
            bail!("{} is too big", path.display());
        }
        bytes
    } else {
        fs::read(path).with_context(error)?
    };
    let (text, format) = decode(&bytes);
    Ok(TextFile {
        text,
        format,
        modified,
    })
}

pub fn save(path: &Path, text: &str, format: TextFormat) -> Result<Option<SystemTime>> {
    // Encode first: if this fails, the file on disk is not touched.
    let bytes = encode(text, format)?;
    fs::write(path, bytes).with_context(|| format!("Cannot write {}", path.display()))?;
    Ok(modified(path))
}

fn decode(bytes: &[u8]) -> (String, TextFormat) {
    let (encoding, bom_len) = match Encoding::for_bom(bytes) {
        Some(found) => found,
        None if std::str::from_utf8(bytes).is_ok() => (UTF_8, 0),
        // Not valid UTF-8: Windows-1252 maps every byte, so nothing is lost.
        None => (WINDOWS_1252, 0),
    };
    let text = encoding.decode_without_bom_handling(&bytes[bom_len..]).0;

    // Use "\n" inside the editor, but only if *all* the lines end in "\r\n".
    // Files with mixed line endings are kept as they are.
    let newlines = memchr::memchr_iter(b'\n', text.as_bytes()).count();
    let crlf = newlines > 0 && text.matches("\r\n").count() == newlines;
    let text = if crlf {
        text.replace("\r\n", "\n")
    } else {
        text.into_owned()
    };
    let format = TextFormat {
        encoding,
        bom: bom_len > 0,
        crlf,
    };
    (text, format)
}

fn encode(text: &str, format: TextFormat) -> Result<Vec<u8>> {
    let converted;
    let text = if format.crlf {
        converted = text.replace("\r\n", "\n").replace('\n', "\r\n");
        &converted
    } else {
        text
    };

    // encoding_rs can read UTF-16 but does not write it, so we do it here.
    let utf16 = |to_bytes: fn(u16) -> [u8; 2]| -> Vec<u8> {
        let bom = format.bom.then_some(0xFEFF);
        bom.into_iter()
            .chain(text.encode_utf16())
            .flat_map(to_bytes)
            .collect()
    };
    if format.encoding == UTF_16LE {
        return Ok(utf16(u16::to_le_bytes));
    }
    if format.encoding == UTF_16BE {
        return Ok(utf16(u16::to_be_bytes));
    }

    let (bytes, _, has_unmappable) = format.encoding.encode(text);
    if has_unmappable {
        bail!(
            "Some characters do not exist in {}. Click the encoding in the status bar to use UTF-8.",
            format.encoding.name()
        );
    }
    let mut out = Vec::with_capacity(bytes.len() + 3);
    if format.bom {
        out.extend_from_slice(b"\xEF\xBB\xBF");
    }
    out.extend_from_slice(&bytes);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_file_kinds() {
        for (name, kind) in [
            ("a.JSON", FileKind::Json),
            ("pom.xml", FileKind::Xml),
            ("notes.txt", FileKind::Text),
            ("README", FileKind::Text),
            ("app.log", FileKind::Log),
            ("app.log.3", FileKind::Log),
            ("events.jsonl", FileKind::Log),
        ] {
            assert_eq!(FileKind::from_path(Path::new(name)), kind, "{name}");
        }
        for kind in FileKind::ALL {
            let name = format!("untitled.{}", kind.extension());
            assert_eq!(FileKind::from_path(Path::new(&name)), kind, "{name}");
        }
    }

    #[test]
    fn unedited_files_stay_identical() {
        let every_byte: Vec<u8> = (0..=255).collect();
        let samples: &[&[u8]] = &[
            b"",
            b"plain\nlines\n",
            b"windows\r\nlines\r\n",
            b"mixed\r\nline\nendings\r",
            b"\xEF\xBB\xBFwith bom\r\n",
            b"caf\xe9 latin-1\n",
            b"\xFF\xFEh\0i\0\r\0\n\0",
            b"\xFE\xFF\0h\0i",
            &every_byte,
        ];
        for bytes in samples {
            let (text, format) = decode(bytes);
            assert_eq!(&encode(&text, format).unwrap(), bytes, "{format:?}");
        }
    }

    #[test]
    fn refuses_to_lose_characters() {
        let (_, format) = decode(b"caf\xe9");
        assert!(encode("日本", format).is_err());
    }

    #[test]
    fn viewer_is_for_logs_and_binary() {
        let dir = tempfile::tempdir().unwrap();
        let check = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            fs::write(&path, bytes).unwrap();
            wants_viewer(&path).unwrap()
        };
        assert!(check("a.log", b"x"));
        assert!(check("a.bin", b"x\0y"));
        assert!(!check("a.json", b"{}"));
        assert!(!check("utf16.log", b"\xFF\xFEh\0"));
        assert!(wants_viewer(dir.path()).is_err());
    }
}
