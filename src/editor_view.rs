//! An editor tab: text, syntax colors, and JSON/XML checks while you type.

use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use gpui_kit::{
    component::{
        highlighter::{Diagnostic, DiagnosticSeverity},
        input::{Editor, EditorState, InputEvent, Position, RopeExt as _, TabSize},
        resizable::{h_resizable, resizable_panel},
    },
    prelude::*,
    *,
};

use crate::{
    csv_colors, document,
    format::{self, Issue},
    search::TextReader,
    session::{self, SavedEditor},
    text_file::{self, FileKind, TextFile, TextFormat},
    tree_view::{ShowInText, TreeView},
};

/// Wait this long after the last key before checking the text.
const CHECK_DELAY: Duration = Duration::from_millis(300);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FormatStyle {
    Pretty,
    Minified,
}

fn tab_size(kind: FileKind) -> TabSize {
    let (tab_size, hard_tabs) = kind.tab();
    TabSize {
        tab_size,
        hard_tabs,
    }
}

pub struct EditorView {
    /// Name of the backup file of this tab.
    id: String,
    /// The title when there is no file yet.
    name: String,
    /// Changes with every edit.
    revision: u64,
    state: Entity<EditorState>,
    path: Option<PathBuf>,
    kind: FileKind,
    /// The user chose the kind, so it does not follow the extension.
    chosen_kind: bool,
    format: TextFormat,
    /// The date of the file when we read it or saved it.
    modified: Option<SystemTime>,
    dirty: bool,
    soft_wrap: bool,
    issue: Option<Issue>,
    /// Some while the tree is visible.
    tree: Option<Entity<TreeView>>,
    _check: Task<()>,
    _events: Subscription,
}

impl EditorView {
    pub fn new(
        path: Option<PathBuf>,
        name: String,
        file: TextFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let kind = path.as_deref().map_or(FileKind::Text, FileKind::from_path);
        let state = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(kind.language())
                .line_number(true)
                .folding(true)
                .indent_guides(true)
                .searchable(true)
                .soft_wrap(false)
                .tab_size(tab_size(kind))
                .default_value(file.text)
        });
        Self::use_column_colors(&state, kind, cx);
        let _events = cx.subscribe(&state, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.dirty = true;
                this.revision += 1;
                this.check(cx);
                cx.notify();
            }
        });
        // Redraw the status bar when the cursor moves.
        cx.observe(&state, |_, _, cx| cx.notify()).detach();
        let mut this = Self {
            id: session::new_id(),
            name,
            revision: 0,
            state,
            path,
            kind,
            chosen_kind: false,
            format: file.format,
            modified: file.modified,
            dirty: false,
            soft_wrap: false,
            issue: None,
            tree: None,
            _check: Task::ready(()),
            _events,
        };
        this.check(cx);
        this
    }

    /// CSV has its own highlighter. The editor has no way to go back to the
    /// normal one, so ours also has simple colors for the other kinds.
    fn use_column_colors(state: &Entity<EditorState>, kind: FileKind, cx: &mut Context<Self>) {
        if kind == FileKind::Csv {
            state.update(cx, |state, cx| {
                state.set_highlighter_factory(csv_colors::factory(), cx)
            });
        }
    }

    /// Open a tab again with its unsaved text.
    pub fn restore(
        saved: SavedEditor,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let file = TextFile {
            text,
            format: saved.format,
            // The date from *before*, so we still notice if another program
            // changed the file while Evertpad was closed.
            modified: saved.modified,
        };
        let mut this = Self::new(saved.path, saved.name, file, window, cx);
        this.id = saved.id;
        this.dirty = true;
        this.chosen_kind = saved.chosen_kind;
        if this.kind != saved.kind {
            this.set_kind(saved.kind, cx);
        }
        this
    }

    pub fn to_saved(&self) -> SavedEditor {
        SavedEditor {
            id: self.id.clone(),
            path: self.path.clone(),
            name: self.name.clone(),
            kind: self.kind,
            chosen_kind: self.chosen_kind,
            unsaved: self.dirty,
            format: self.format,
            modified: self.modified,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn state(&self) -> &Entity<EditorState> {
        &self.state
    }

    /// A copy of the text now, for a background thread.
    pub fn text_reader(&self, cx: &App) -> TextReader {
        let text = self.state.read(cx).text().clone();
        let (format, modified) = (self.format, self.modified);
        document::reader(move || TextFile {
            text: text.to_string(),
            format,
            modified,
        })
    }

    /// The selected text, if it is part of one line.
    pub fn selected_words(&self, cx: &App) -> Option<String> {
        let text = self.state.read(cx).selected_value().to_string();
        let useful = !text.trim().is_empty() && !text.contains('\n');
        useful.then_some(text)
    }

    /// Nothing is lost if this tab is closed.
    pub fn is_blank(&self, cx: &App) -> bool {
        self.path.is_none() && self.state.read(cx).text().len() == 0
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn kind(&self) -> FileKind {
        self.kind
    }

    pub fn format(&self) -> TextFormat {
        self.format
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn set_dirty(&mut self, dirty: bool) {
        self.dirty = dirty;
    }

    pub fn issue(&self) -> Option<&Issue> {
        self.issue.as_ref()
    }

    pub fn soft_wrap(&self) -> bool {
        self.soft_wrap
    }

    /// The cursor position. Line and column start at 1.
    pub fn cursor(&self, cx: &App) -> (u32, u32) {
        let position = self.state.read(cx).cursor_position();
        (position.line + 1, position.character + 1)
    }

    pub fn toggle_soft_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.soft_wrap = !self.soft_wrap;
        self.state.update(cx, |state, cx| {
            state.set_soft_wrap(self.soft_wrap, window, cx);
        });
        cx.notify();
    }

    pub fn use_utf8(&mut self, cx: &mut Context<Self>) {
        if self.format.encoding != encoding_rs::UTF_8 {
            self.format.encoding = encoding_rs::UTF_8;
            self.format.bom = false;
            self.dirty = true;
            cx.notify();
        }
    }

    /// `line` and `column` start at 0.
    pub fn go_to(&mut self, line: u32, column: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.set_cursor_position(Position::new(line, column), window, cx);
            state.focus(window, cx);
        });
    }

    /// True if another program changed the file after we opened it.
    pub fn changed_on_disk(&self) -> bool {
        self.path.as_deref().is_some_and(|path| {
            let now = text_file::modified(path);
            now.is_some() && now != self.modified
        })
    }

    pub fn save_to(&mut self, path: &Path, cx: &mut Context<Self>) -> Result<()> {
        let text = self.state.read(cx).value();
        self.modified = text_file::save(path, &text, self.format)?;
        self.dirty = false;
        if self.path.as_deref() != Some(path) {
            self.path = Some(path.to_path_buf());
            let kind = FileKind::from_path(path);
            // "notes.txt" says nothing about the kind, so keep the chosen one.
            if kind != FileKind::Text || !self.chosen_kind {
                self.chosen_kind = false;
                self.set_kind(kind, cx);
            }
        }
        cx.notify();
        Ok(())
    }

    /// The user chose the kind in the menu. The file does not change.
    pub fn choose_kind(&mut self, kind: FileKind, window: &mut Window, cx: &mut Context<Self>) {
        self.chosen_kind = true;
        self.set_kind(kind, cx);
        if self.tree.is_some() && self.data_kind(cx).is_none() {
            self.tree = None;
        }
        self.state.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn set_kind(&mut self, kind: FileKind, cx: &mut Context<Self>) {
        self.kind = kind;
        Self::use_column_colors(&self.state, kind, cx);
        self.state.update(cx, |state, cx| {
            state.set_highlighter(kind.language(), cx);
            state.set_tab_size(tab_size(kind), cx);
        });
        self.check(cx);
    }

    /// JSON or XML. `None` for other kinds of text.
    fn data_kind(&self, cx: &App) -> Option<FileKind> {
        if matches!(self.kind, FileKind::Json | FileKind::Xml) {
            return Some(self.kind);
        }
        // HTML also starts with "<", but formatting it as XML would break it.
        if self.chosen_kind || !matches!(self.kind, FileKind::Text | FileKind::Log) {
            return None;
        }
        // For example, JSON that was pasted into a new file.
        let mut chars = self.state.read(cx).text().chars();
        match chars.find(|c| !c.is_whitespace()) {
            Some('{' | '[') => Some(FileKind::Json),
            Some('<') => Some(FileKind::Xml),
            _ => None,
        }
    }

    // ----- Tree -----

    pub fn toggle_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<()> {
        if self.tree.take().is_some() {
            self.state.focus_handle(cx).focus(window, cx);
            cx.notify();
            return Ok(());
        }
        let Some(kind) = self.data_kind(cx) else {
            anyhow::bail!("The tree is only for JSON and XML");
        };
        if kind != self.kind {
            self.set_kind(kind, cx);
        }
        let tree = cx.new(TreeView::new);
        cx.subscribe_in(
            &tree,
            window,
            |this, tree, event: &ShowInText, window, cx| {
                this.state.update(cx, |state, cx| {
                    let position = state.text().offset_to_position(event.0);
                    state.set_cursor_position(position, window, cx);
                });
                // The arrow keys must still move in the tree.
                tree.focus_handle(cx).focus(window, cx);
            },
        )
        .detach();
        tree.focus_handle(cx).focus(window, cx);
        self.tree = Some(tree);
        self.load_tree(cx);
        cx.notify();
        Ok(())
    }

    pub fn has_tree(&self) -> bool {
        self.tree.is_some()
    }

    fn load_tree(&self, cx: &mut Context<Self>) {
        if let Some(tree) = &self.tree {
            let text = self.state.read(cx).text().clone();
            let kind = self.kind;
            tree.update(cx, |tree, cx| tree.load(move || text.to_string(), kind, cx));
        }
    }

    /// Change the text as one edit, so Undo (Ctrl+Z) works.
    pub fn replace_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.state
            .update(cx, |state, cx| state.replace_all(text, window, cx));
    }

    /// Format or minify the text. Undo (Ctrl+Z) works after this.
    pub fn reformat(
        &mut self,
        style: FormatStyle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let text = self.state.read(cx).value();
        let Some(kind) = self.data_kind(cx) else {
            anyhow::bail!("Only JSON and XML can be formatted");
        };
        let result = match (kind, style) {
            (FileKind::Json, FormatStyle::Pretty) => format::pretty_json(&text),
            (FileKind::Json, FormatStyle::Minified) => format::minify_json(&text),
            (_, FormatStyle::Pretty) => format::pretty_xml(&text),
            (_, FormatStyle::Minified) => anyhow::bail!("Only JSON can be minified"),
        };
        let new_text = result.map_err(|issue| anyhow::anyhow!("{issue}"))?;
        if kind != self.kind {
            self.set_kind(kind, cx);
        }
        if new_text != text.as_ref() {
            self.replace_text(new_text, window, cx);
        }
        Ok(())
    }

    /// Look for JSON or XML errors in the background.
    fn check(&mut self, cx: &mut Context<Self>) {
        let checker = match self.kind {
            FileKind::Json => format::check_json,
            FileKind::Xml => format::check_xml,
            _ => {
                // An older check must not show its result now.
                self._check = Task::ready(());
                self.show_issue(None, cx);
                return;
            }
        };
        // Starting a new task stops the old one, so only the last edit counts.
        self._check = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CHECK_DELAY).await;
            let Ok(text) = this.read_with(cx, |this, cx| this.state.read(cx).text().clone()) else {
                return;
            };
            let issue = cx
                .background_spawn(async move {
                    let text = text.to_string();
                    let empty = text.trim().is_empty();
                    checker(&text).err().filter(|_| !empty)
                })
                .await;
            this.update(cx, |this, cx| {
                this.show_issue(issue, cx);
                this.load_tree(cx);
            })
            .ok();
        });
    }

    fn show_issue(&mut self, issue: Option<Issue>, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            let text = state.text().clone();
            if let Some(diagnostics) = state.diagnostics_mut() {
                diagnostics.reset(&text);
                if let Some(issue) = &issue {
                    let line = issue.line as u32 - 1;
                    let column = issue.column as u32 - 1;
                    let range = Position::new(line, column)..Position::new(line, column + 1);
                    diagnostics.push(
                        Diagnostic::new(range, issue.message.clone())
                            .with_severity(DiagnosticSeverity::Error),
                    );
                }
            }
            cx.notify();
        });
        self.issue = issue;
        cx.notify();
    }
}

impl Focusable for EditorView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.state.focus_handle(cx)
    }
}

impl Render for EditorView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let editor = Editor::new(&self.state)
            .bordered(false)
            .p_0()
            .h(relative(1.))
            .aria_label("Editor");
        let Some(tree) = self.tree.clone() else {
            return editor.into_any_element();
        };
        h_resizable("editor-and-tree")
            .child(resizable_panel().child(editor))
            .child(
                resizable_panel()
                    .size(px(380.))
                    .size_range(px(180.)..px(1200.))
                    .child(tree),
            )
            .into_any_element()
    }
}
