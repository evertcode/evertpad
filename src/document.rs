//! A file or an open tab that can be searched or compared.

use std::{path::PathBuf, sync::Arc};

use anyhow::{Result, bail};
use gpui_kit::{App, SharedString, WeakEntity};

use crate::{
    editor_view::EditorView,
    search::TextReader,
    text_file::{self, FileKind, TextFile},
};

#[derive(Clone)]
pub struct Document {
    pub title: SharedString,
    pub path: Option<PathBuf>,
    /// The tab with the text. `None` means: use the file on the disk.
    pub editor: Option<WeakEntity<EditorView>>,
}

impl Document {
    pub fn from_path(path: PathBuf) -> Self {
        let name = path.file_name().unwrap_or(path.as_os_str());
        Self {
            title: name.to_string_lossy().into_owned().into(),
            path: Some(path),
            editor: None,
        }
    }

    /// The text in the editor. `None` if there is no editor, or it was closed.
    pub fn open_text(&self, cx: &App) -> Option<TextReader> {
        let editor = self.editor.as_ref()?.upgrade()?;
        Some(editor.read(cx).text_reader(cx))
    }

    pub fn kind(&self, cx: &App) -> FileKind {
        match self.editor.as_ref().and_then(|editor| editor.upgrade()) {
            Some(editor) => editor.read(cx).kind(),
            None => (self.path.as_deref()).map_or(FileKind::Text, FileKind::from_path),
        }
    }

    /// A function that reads the text. It can be slow: call it from a
    /// background thread.
    pub fn loader(&self, cx: &App) -> impl FnOnce() -> Result<TextFile> + Send + use<> {
        let open = self.open_text(cx);
        let path = self.path.clone();
        let title = self.title.clone();
        move || match (open, path) {
            (Some(read), _) => Ok(read()),
            (None, Some(path)) => {
                if std::fs::metadata(&path)?.len() > text_file::MAX_EDITOR_BYTES {
                    bail!("{title} is too big to compare");
                }
                text_file::load(&path)
            }
            (None, None) => bail!("The tab {title} was closed"),
        }
    }
}

/// Makes a [`TextReader`] from a function.
pub fn reader(read: impl Fn() -> TextFile + Send + Sync + 'static) -> TextReader {
    Arc::new(read)
}
