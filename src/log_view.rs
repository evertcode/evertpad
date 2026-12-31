//! The log viewer tab: filters, the list of lines and the details panel.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    time::Duration,
};

use gpui_kit::{
    assets::IconName as Lucide,
    component::{
        ActiveTheme as _, Disableable as _, ElementExt as _, Icon, IconName, Selectable as _,
        Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Editor, EditorState, Input, InputEvent, InputState},
        menu::{ContextMenuExt as _, PopupMenuItem},
        notification::Notification,
        resizable::{resizable_panel, v_resizable},
        scroll::{ScrollableElement as _, ScrollbarAxis},
        v_flex,
    },
    prelude::*,
    *,
};
use regex::bytes::{Regex, RegexBuilder};

use crate::{
    format,
    log_file::{self, Level, LogFile, Position, Query},
    log_scroll::LogScroll,
    log_source::Producer,
    log_time::{Moment, TimeFilter},
    zoom,
};

actions!(
    log_view,
    [
        SelectUp,
        SelectDown,
        ExtendUp,
        ExtendDown,
        PageUp,
        PageDown,
        First,
        Last,
        SelectAllLines,
        CopyLines,
        FocusFilter,
        ClearFilter,
        ToggleBookmark,
        NextBookmark,
        PreviousBookmark
    ]
);

const CONTEXT: &str = "LogView";
const BOOKMARK_KEY: &str = if cfg!(target_os = "macos") {
    "Cmd+F2"
} else {
    "Ctrl+F2"
};
/// The space for the bookmark icon, in pixels.
const MARK_WIDTH: f32 = 18.;
/// The longest name in the column with the names of joined logs.
const MAX_NAME: usize = 24;
/// Look for the time of a stack trace in this many lines above.
const MAX_LINES_ABOVE: usize = 1000;
/// How often we look for new lines in the file.
const REFRESH: Duration = Duration::from_millis(500);
/// The same, while another thread is writing the lines.
const FAST_REFRESH: Duration = Duration::from_millis(50);
/// In the list, only the first part of a very long line is drawn.
const MAX_ROW_BYTES: usize = 2_000;
const MAX_DETAIL_BYTES: usize = 1024 * 1024;
const MAX_COPY_BYTES: usize = 64 * 1024 * 1024;

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", SelectUp, Some(CONTEXT)),
        KeyBinding::new("down", SelectDown, Some(CONTEXT)),
        KeyBinding::new("shift-up", ExtendUp, Some(CONTEXT)),
        KeyBinding::new("shift-down", ExtendDown, Some(CONTEXT)),
        KeyBinding::new("pageup", PageUp, Some(CONTEXT)),
        KeyBinding::new("pagedown", PageDown, Some(CONTEXT)),
        KeyBinding::new("home", First, Some(CONTEXT)),
        KeyBinding::new("end", Last, Some(CONTEXT)),
        KeyBinding::new(main_key!("a"), SelectAllLines, Some(CONTEXT)),
        KeyBinding::new(main_key!("c"), CopyLines, Some(CONTEXT)),
        KeyBinding::new(main_key!("f"), FocusFilter, Some(CONTEXT)),
        KeyBinding::new("escape", ClearFilter, Some(CONTEXT)),
        KeyBinding::new(main_key!("f2"), ToggleBookmark, Some(CONTEXT)),
        KeyBinding::new("f2", NextBookmark, Some(CONTEXT)),
        KeyBinding::new("shift-f2", PreviousBookmark, Some(CONTEXT)),
    ]);
}

/// The selected lines (line numbers, so they stay correct when the filter
/// changes). `head` is the line that moves with the arrow keys.
#[derive(Clone, Copy)]
struct Selection {
    anchor: usize,
    head: usize,
}

impl Selection {
    fn contains(&self, line: usize) -> bool {
        (self.anchor.min(self.head)..=self.anchor.max(self.head)).contains(&line)
    }
}

/// The bookmarks changed, so the session must be saved.
pub struct BookmarksChanged;

impl EventEmitter<BookmarksChanged> for LogView {}

pub struct LogView {
    /// More than one path if this tab shows several logs together.
    paths: Vec<PathBuf>,
    /// The names of joined logs, for the first column.
    names: Vec<SharedString>,
    log: LogFile,
    /// Some if the lines come from a compressed file or from several files.
    producer: Option<Producer>,
    bookmarks: BTreeSet<usize>,
    /// True while the user chooses a file, or while it is being written.
    exporting: bool,
    loading: bool,
    error: Option<SharedString>,

    filter: Entity<InputState>,
    hide: Entity<InputState>,
    from: Entity<InputState>,
    to: Entity<InputState>,
    /// The text of `from` and `to` is not a time.
    time_errors: [bool; 2],
    use_regex: bool,
    match_case: bool,
    query: Query,
    query_error: Option<SharedString>,
    /// Lines that pass the filter. Used only when the query is not empty.
    matches: Vec<u32>,
    search_position: Position,
    /// Some while a search is running. Dropping the task stops the search.
    search: Option<Task<()>>,
    /// Keep this line on the screen while the search results arrive.
    keep_visible: Option<usize>,

    scroll: LogScroll,
    selection: Option<Selection>,
    /// Go to this line when the file is read up to there.
    pending_line: Option<usize>,
    detail: Entity<EditorState>,
    focus_handle: FocusHandle,
    _refresh: Task<()>,
    _filter_events: [Subscription; 4],
}

impl LogView {
    pub fn new(
        paths: Vec<PathBuf>,
        (log, producer): (LogFile, Option<Producer>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut input =
            |text: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(text));
        let filter = input("Filter lines…");
        let hide = input("Hide lines with…");
        let from = input("From 10:00");
        let to = input("To 10:15");
        let detail = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("text")
                .line_number(false)
                .searchable(true)
                .soft_wrap(true)
        });
        let _filter_events = [&filter, &hide, &from, &to].map(|input| {
            cx.subscribe_in(input, window, |this, _, event, window, cx| match event {
                InputEvent::Change => this.update_query(cx),
                InputEvent::PressEnter { .. } => this.focus_handle.focus(window, cx),
                _ => {}
            })
        });
        let names = if paths.len() > 1 {
            short_names(&paths)
        } else {
            Vec::new()
        };
        Self {
            paths,
            names,
            log,
            producer,
            bookmarks: BTreeSet::new(),
            exporting: false,
            loading: true,
            error: None,
            filter,
            hide,
            from,
            to,
            time_errors: [false; 2],
            use_regex: false,
            match_case: false,
            query: Query::default(),
            query_error: None,
            matches: Vec::new(),
            search_position: Position::default(),
            search: None,
            keep_visible: None,
            scroll: LogScroll::default(),
            selection: None,
            pending_line: None,
            detail,
            focus_handle: cx.focus_handle(),
            _refresh: Self::watch(window, cx),
            _filter_events,
        }
    }

    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    /// `None` if this tab shows several files.
    pub fn path(&self) -> Option<&Path> {
        match &*self.paths {
            [path] => Some(path),
            _ => None,
        }
    }

    pub fn title(&self) -> SharedString {
        match &*self.names {
            [] => file_name(&self.paths[0]).into(),
            [a, b] => format!("{a} + {b}").into(),
            [a, others @ ..] => format!("{a} + {} logs", others.len()).into(),
        }
    }

    /// True if this is a normal file, so the editor can open it too.
    pub fn is_plain_file(&self) -> bool {
        self.producer.is_none()
    }

    pub fn bookmarks(&self) -> Vec<usize> {
        self.bookmarks.iter().copied().collect()
    }

    pub fn set_bookmarks(&mut self, lines: Vec<usize>) {
        self.bookmarks = lines.into_iter().collect();
    }

    pub fn status(&self) -> String {
        let total = self.log.line_count();
        let mut text = if self.query.is_empty() {
            count(total, "line")
        } else {
            let found = with_commas(self.matches.len());
            format!("{found} of {}", count(total, "line"))
        };
        if self.loading {
            text.push_str(" — reading…");
        } else if self.search.is_some() {
            text.push_str(" — searching…");
        }
        if !self.bookmarks.is_empty() {
            text.push_str(&format!(" — {}", count(self.bookmarks.len(), "bookmark")));
        }
        if let Some(error) = self.producer.as_ref().and_then(Producer::error) {
            text.push_str(&format!(" — not complete: {error}"));
        }
        text
    }

    /// Read the file step by step, then keep looking for new lines.
    fn watch(window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                // `writing` is true if another thread is adding lines, and
                // `fixed` if there will be no more lines.
                let Ok((file, position, writing, fixed)) = this.read_with(cx, |this, _| {
                    let done = this.producer.as_ref().map(Producer::is_done);
                    let (writing, fixed) = (done == Some(false), done == Some(true));
                    let position = this.log.position();
                    (this.log.file.clone(), position, writing, fixed)
                }) else {
                    return; // The tab was closed.
                };
                let step = cx
                    .background_spawn(async move { log_file::index_step(&file, position) })
                    .await;
                let more = matches!(step, Ok(Some(_)));
                let updated = this.update_in(cx, |this, window, cx| {
                    this.indexed(step, writing, cx);
                    this.go_to_pending_line(window, cx);
                });
                if updated.is_err() {
                    return;
                }
                if more {
                    continue;
                }

                if fixed {
                    return;
                }
                if writing {
                    cx.background_executor().timer(FAST_REFRESH).await;
                    continue;
                }

                cx.background_executor().timer(REFRESH).await;
                let Ok((path, file, scanned)) = this.read_with(cx, |this, _| {
                    let scanned = this.log.scanned_bytes();
                    (this.paths[0].clone(), this.log.file.clone(), scanned)
                }) else {
                    return;
                };
                let new_log = cx
                    .background_spawn(async move {
                        // If the file is missing, keep showing the old lines:
                        // a rotated log usually comes back in a moment.
                        match log_file::was_replaced(&path, &file, scanned) {
                            Ok(true) => LogFile::open(&path).ok(),
                            _ => None,
                        }
                    })
                    .await;
                if let Some(log) = new_log {
                    this.update(cx, |this, cx| {
                        this.log = log;
                        this.selection = None;
                        this.bookmarks.clear();
                        cx.emit(BookmarksChanged);
                        this.restart_search(cx);
                    })
                    .ok();
                }
            }
        })
    }

    fn indexed(
        &mut self,
        step: std::io::Result<Option<log_file::IndexStep>>,
        writing: bool,
        cx: &mut Context<Self>,
    ) {
        match step {
            Ok(Some(step)) => {
                self.log.apply(step);
                self.continue_search(cx);
                cx.notify();
            }
            Ok(None) if writing => {}
            Ok(None) => {
                if self.loading || self.error.is_some() {
                    self.loading = false;
                    self.error = None;
                    cx.notify();
                }
            }
            Err(error) => {
                self.loading = false;
                self.error = Some(format!("Cannot read the file: {error}").into());
                cx.notify();
            }
        }
    }

    // ----- Filter -----

    fn update_query(&mut self, cx: &mut Context<Self>) {
        self.query_error = None;
        let mut pattern = |input: &Entity<InputState>| {
            let text = input.read(cx).value();
            if text.is_empty() {
                return None;
            }
            let pattern = build_pattern(&text, self.use_regex, self.match_case);
            if pattern.is_err() {
                self.query_error = Some("This regular expression is not valid".into());
            }
            pattern.ok()
        };
        self.query.pattern = pattern(&self.filter);
        self.query.exclude = pattern(&self.hide);
        let (from, to) = (self.from.read(cx).value(), self.to.read(cx).value());
        self.time_errors = [
            TimeFilter::parse(&from, "").is_none(),
            TimeFilter::parse("", &to).is_none(),
        ];
        let time = TimeFilter::parse(&from, &to);
        // While the user is typing a time, the old filter stays.
        self.query.time = time.unwrap_or(self.query.time);
        self.restart_search(cx);
    }

    fn restart_search(&mut self, cx: &mut Context<Self>) {
        // Keep the same place in the file when the filter changes.
        self.keep_visible = match self.selection {
            _ if self.scroll.follow() => None,
            Some(selection) => Some(selection.head),
            None => {
                let first = self.scroll.visible_rows().start;
                self.line_at(first).filter(|line| *line > 0)
            }
        };
        self.search = None;
        self.matches.clear();
        self.search_position = Position::default();
        self.continue_search(cx);
        self.scroll_to_kept_line();
        cx.notify();
    }

    fn continue_search(&mut self, cx: &mut Context<Self>) {
        if self.query.is_empty() || self.search.is_some() {
            return;
        }
        let query = self.query.clone();
        self.search = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok((file, from, until)) = this.read_with(cx, |this, _| {
                    let until = this.log.scanned_bytes();
                    (this.log.file.clone(), this.search_position.clone(), until)
                }) else {
                    return;
                };
                let first_line = from.line;
                let query = query.clone();
                let step = cx
                    .background_spawn(
                        async move { log_file::search_step(&file, &query, from, until) },
                    )
                    .await;
                let finished = this.update(cx, |this, cx| {
                    cx.notify();
                    let Ok(step) = step else {
                        this.search = None;
                        return true;
                    };
                    // The unfinished last line is searched again when it grows.
                    let known =
                        (this.matches).partition_point(|line| (*line as usize) < first_line);
                    this.matches.truncate(known);
                    this.matches.extend(step.matches);
                    this.search_position = step.position;
                    this.scroll_to_kept_line();
                    let finished = step.done && this.log.scanned_bytes() == until;
                    if finished {
                        this.search = None;
                        this.keep_visible = None;
                    }
                    finished
                });
                if finished.unwrap_or(true) {
                    return;
                }
            }
        }));
    }

    fn scroll_to_kept_line(&mut self) {
        if let Some(line) = self.keep_visible {
            self.scroll.set_content(self.row_count(), f32::MAX);
            self.scroll.center(self.row_of(line));
        }
    }

    fn clear_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for input in [&self.filter, &self.hide, &self.from, &self.to] {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.query.hidden_levels = 0;
        self.update_query(cx);
    }

    // ----- Rows and lines. A "row" is a position in the filtered list. -----

    fn row_count(&self) -> usize {
        if self.query.is_empty() {
            self.log.line_count()
        } else {
            self.matches.len()
        }
    }

    fn line_at(&self, row: usize) -> Option<usize> {
        if self.query.is_empty() {
            (row < self.log.line_count()).then_some(row)
        } else {
            self.matches.get(row).map(|line| *line as usize)
        }
    }

    /// The row of this line, or of the next line that is visible.
    fn row_of(&self, line: usize) -> usize {
        let row = if self.query.is_empty() {
            line
        } else {
            self.matches.partition_point(|m| (*m as usize) < line)
        };
        row.min(self.row_count().saturating_sub(1))
    }

    // ----- Selection -----

    fn select(&mut self, line: usize, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        let anchor = match self.selection {
            Some(selection) if extend => selection.anchor,
            _ => line,
        };
        self.selection = Some(Selection { anchor, head: line });
        self.keep_visible = None;

        let (text, _) = (self.log.read_line(line, MAX_DETAIL_BYTES)).unwrap_or_default();
        let (language, text) = format::pretty_log_line(&text).unwrap_or(("text", text));
        self.detail.update(cx, |detail, cx| {
            detail.set_highlighter(language, cx);
            detail.set_value(text, window, cx);
        });
        cx.notify();
    }

    fn move_by(&mut self, rows: isize, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        let row = match self.selection {
            Some(selection) => self.row_of(selection.head).saturating_add_signed(rows),
            None => self.scroll.visible_rows().start,
        };
        let row = row.min(self.row_count().saturating_sub(1));
        if let Some(line) = self.line_at(row) {
            self.select(line, extend, window, cx);
            self.scroll.reveal(row);
        }
    }

    /// Show a line, even if the filter hides it now.
    pub fn show_line(&mut self, line: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.query.is_empty() && self.line_at(self.row_of(line)) != Some(line) {
            self.clear_filter(window, cx);
        }
        self.go_to_line(line, window, cx);
    }

    fn go_to_pending_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.log.line_count();
        if let Some(line) = self.pending_line
            && (line < count || !self.loading)
        {
            self.pending_line = None;
            self.go_to_line(line, window, cx);
        }
    }

    /// Select a line. `line` starts at 0. If the filter hides it, go to the
    /// next visible line.
    pub fn go_to_line(&mut self, line: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading && line >= self.log.line_count() {
            self.pending_line = Some(line);
            return;
        }
        let row = self.row_of(line);
        if let Some(line) = self.line_at(row) {
            self.select(line, false, window, cx);
            // New lines may have arrived after the last drawing.
            self.scroll.set_content(self.row_count(), f32::MAX);
            self.scroll.center(row);
        }
    }

    // ----- Bookmarks -----

    fn toggle_bookmark(&mut self, line: usize, cx: &mut Context<Self>) {
        if !self.bookmarks.remove(&line) {
            self.bookmarks.insert(line);
        }
        cx.emit(BookmarksChanged);
        cx.notify();
    }

    fn go_to_bookmark(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.selection.map(|selection| selection.head);
        let lines: Vec<_> = (self.bookmarks.iter().copied())
            .filter(|line| self.line_at(self.row_of(*line)) == Some(*line))
            .collect();
        // After the last one, start again.
        let next = if forward {
            let next = lines
                .iter()
                .find(|line| current.is_none_or(|at| **line > at));
            next.or(lines.first())
        } else {
            let next = lines
                .iter()
                .rfind(|line| current.is_none_or(|at| **line < at));
            next.or(lines.last())
        };
        match next {
            Some(line) => self.go_to_line(*line, window, cx),
            None if self.bookmarks.is_empty() => window.push_notification(
                format!("There are no bookmarks. Add one with {}.", BOOKMARK_KEY),
                cx,
            ),
            None => window.push_notification("The filter hides all the bookmarks.", cx),
        }
    }

    // ----- Export -----

    /// Save the visible lines in a new file.
    fn export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = &self.paths[0];
        let folder = path.parent().unwrap_or(Path::new("")).to_path_buf();
        let name = file_name(path);
        let name = name.strip_suffix(".gz").unwrap_or(&name);
        let name = match name.rsplit_once('.') {
            Some((name, extension)) => format!("{name}-part.{extension}"),
            None => format!("{name}-part.log"),
        };
        let new_path = cx.prompt_for_new_path(&folder, Some(&name));
        self.exporting = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = match new_path.await {
                Ok(Ok(Some(path))) => {
                    let work = this.read_with(cx, |this, _| {
                        let filtered = !this.query.is_empty();
                        let lines = filtered.then_some(&*this.matches);
                        let ranges = this.log.ranges(lines);
                        let (count, sources) = (this.row_count(), this.paths.clone());
                        (this.log.file.clone(), ranges, count, sources)
                    });
                    let Ok((file, ranges, count, sources)) = work else {
                        return;
                    };
                    let write = cx.background_spawn(async move {
                        let same = |source| log_file::is_same_file(source, &path);
                        if sources.iter().any(|source| same(source)) {
                            return Err("Choose another name: this is the original log".into());
                        }
                        let result = log_file::export(&file, &ranges, &path);
                        result
                            .map(|()| (count, file_name(&path)))
                            .map_err(|error| format!("Cannot save the lines: {error}"))
                    });
                    Some(write.await)
                }
                Ok(Err(error)) => Some(Err(error.to_string())),
                _ => None, // The user closed the dialog.
            };
            this.update_in(cx, |this, window, cx| {
                this.exporting = false;
                cx.notify();
                match result {
                    Some(Ok((lines, name))) => {
                        let text = format!("{} saved in {name}", count(lines, "line"));
                        window.push_notification(Notification::success(text), cx);
                    }
                    Some(Err(error)) => window.push_notification(Notification::error(error), cx),
                    None => {}
                }
            })
            .ok();
        })
        .detach();
    }

    // ----- Menu -----

    /// Copy the time of the selected line to the filter.
    fn use_time(&mut self, start: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(selection) = self.selection else {
            return;
        };
        let (first, last) = (
            selection.anchor.min(selection.head),
            selection.anchor.max(selection.head),
        );
        // A line of a stack trace has the time of a line above it.
        let line = if start { first } else { last };
        let above = (line.saturating_sub(MAX_LINES_ABOVE)..=line).rev();
        let mut times = above.filter_map(|line| {
            let (text, _) = self.log.read_line(line, 512).ok()?;
            Moment::find(text.as_bytes())
        });
        let Some(time) = times.next() else {
            window.push_notification("This line has no time.", cx);
            return;
        };
        let input = if start { &self.from } else { &self.to };
        input.update(cx, |input, cx| input.set_value(time.to_text(), window, cx));
        self.update_query(cx);
    }

    fn select_all(&mut self, _: &SelectAllLines, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(last) = self.log.line_count().checked_sub(1) {
            self.selection = Some(Selection {
                anchor: 0,
                head: last,
            });
            cx.notify();
        }
    }

    fn copy(&mut self, _: &CopyLines, window: &mut Window, cx: &mut Context<Self>) {
        let Some(selection) = self.selection else {
            return;
        };
        let first = selection.anchor.min(selection.head);
        let mut text = String::new();
        let mut count = 0;
        let mut row = self.row_of(first);
        while let Some(line) = self.line_at(row).filter(|line| selection.contains(*line)) {
            let Ok((line, _)) = self.log.read_line(line, MAX_COPY_BYTES) else {
                break;
            };
            if text.len() + line.len() > MAX_COPY_BYTES {
                let message = format!("Too much text: only {count} lines were copied.");
                window.push_notification(message, cx);
                break;
            }
            text.push_str(&line);
            text.push('\n');
            count += 1;
            row += 1;
        }
        if count == 1 {
            text.pop();
        }
        if count > 0 {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    // ----- Drawing -----

    fn level_color(level: Level, cx: &App) -> Hsla {
        let theme = cx.theme();
        match level {
            Level::Error => theme.danger,
            Level::Warn => theme.warning,
            Level::Info => theme.info,
            Level::Debug => theme.success,
            Level::Trace | Level::Other => theme.muted_foreground,
        }
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let levels = Level::ALL.map(|level| {
            let count = self.log.level_count(level);
            let shown = self.query.shows(level);
            h_flex()
                .id(("level", level as usize))
                .role(Role::CheckBox)
                .aria_label(level.label())
                .test_support()
                .gap_1()
                .px_1p5()
                .py_0p5()
                .rounded(cx.theme().radius)
                .cursor_pointer()
                .hover(|this| this.bg(cx.theme().accent))
                .when(!shown, |this| this.opacity(0.4))
                .child(
                    div()
                        .size_2()
                        .rounded_full()
                        .bg(Self::level_color(level, cx)),
                )
                .child(level.label())
                .child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child(with_commas(count)),
                )
                .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                    if event.modifiers().alt {
                        // Alt+click: show only this level.
                        this.query.hidden_levels = !(1 << level as u8);
                    } else {
                        this.query.toggle(level);
                    }
                    this.restart_search(cx);
                }))
        });

        h_flex()
            .w_full()
            .flex_none()
            .gap_1()
            .px_2()
            .pt_1()
            .text_xs()
            .child(
                div().flex_1().min_w(px(160.)).child(
                    Input::new(&self.filter)
                        .small()
                        .prefix(IconName::Search)
                        .cleanable(true)
                        .aria_label("Filter lines"),
                ),
            )
            .child(
                Button::new("match-case")
                    .ghost()
                    .small()
                    .icon(IconName::CaseSensitive)
                    .tooltip("Match upper and lower case")
                    .selected(self.match_case)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.match_case = !this.match_case;
                        this.update_query(cx);
                    })),
            )
            .child(
                Button::new("use-regex")
                    .ghost()
                    .small()
                    .icon(IconName::Regex)
                    .tooltip("Use a regular expression")
                    .selected(self.use_regex)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.use_regex = !this.use_regex;
                        this.update_query(cx);
                    })),
            )
            .children(levels)
    }

    fn render_second_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = !self.loading && self.search.is_none() && !self.exporting;
        let time = |state: &Entity<InputState>, name: &'static str, error: bool| {
            div().w(px(195.)).flex_none().child(
                Input::new(state)
                    .small()
                    .cleanable(true)
                    .aria_label(name)
                    .when(error, |this| this.border_color(cx.theme().danger)),
            )
        };
        h_flex()
            .w_full()
            .flex_none()
            .gap_1()
            .px_2()
            .py_1()
            .text_xs()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div().flex_1().min_w(px(120.)).child(
                    Input::new(&self.hide)
                        .small()
                        .prefix(IconName::EyeOff)
                        .cleanable(true)
                        .aria_label("Hide lines"),
                ),
            )
            .child(time(&self.from, "From time", self.time_errors[0]))
            .child(time(&self.to, "To time", self.time_errors[1]))
            .when(self.time_errors != [false; 2], |this| {
                this.child(
                    div()
                        .text_color(cx.theme().danger)
                        .child("Write 10:15 or 2026-01-31 10:15"),
                )
            })
            .child(
                Button::new("bookmark")
                    .ghost()
                    .small()
                    .icon(Lucide::Bookmark)
                    .tooltip(format!("Add or remove a bookmark ({BOOKMARK_KEY})"))
                    .disabled(self.selection.is_none())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(selection) = this.selection {
                            this.toggle_bookmark(selection.head, cx);
                        }
                    })),
            )
            .child(
                Button::new("next-bookmark")
                    .ghost()
                    .small()
                    .icon(Lucide::BookmarkCheck)
                    .tooltip("Next bookmark (F2)")
                    .disabled(self.bookmarks.is_empty())
                    .on_click(
                        cx.listener(|this, _, window, cx| this.go_to_bookmark(true, window, cx)),
                    ),
            )
            .child(
                Button::new("export")
                    .ghost()
                    .small()
                    .icon(Lucide::Download)
                    .label("Export")
                    .tooltip("Save these lines in a new file")
                    .disabled(!ready || self.row_count() == 0)
                    .on_click(cx.listener(|this, _, window, cx| this.export(window, cx))),
            )
            .child(
                Button::new("follow")
                    .ghost()
                    .small()
                    .icon(IconName::ArrowDown)
                    .label("Follow")
                    .tooltip("Stay at the end when new lines arrive")
                    .selected(self.scroll.follow())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.scroll.set_follow(!this.scroll.follow());
                        cx.notify();
                    })),
            )
    }

    fn render_row(
        &self,
        row: usize,
        line: usize,
        (gutter, source_width): (Pixels, Pixels),
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let row_height = zoom::row_height(cx);
        let marked = self.bookmarks.contains(&line);
        let source = self.producer.as_ref().and_then(|p| p.source_of(line));
        let source = source.and_then(|ix| Some((ix, self.names.get(ix)?.clone())));
        let level = self.log.level(line);
        let color = Self::level_color(level, cx);
        let (text, cut) = match self.log.read_line(line, MAX_ROW_BYTES) {
            Ok(line) => line,
            Err(error) => (format!("<cannot read this line: {error}>"), false),
        };
        let mut text = log_file::clean_for_display(&text);
        let highlights = self.highlights(&text, cx);
        if cut {
            text.push_str(" …");
        }
        let selected = self.selection.is_some_and(|s| s.contains(line));

        h_flex()
            .id(("row", row))
            .absolute()
            .top(self.scroll.row_offset(row))
            .left_0()
            .w_full()
            .h(row_height)
            .line_height(row_height)
            .when(selected, |this| this.bg(cx.theme().selection))
            .when(!selected && level == Level::Error, |this| {
                this.bg(color.opacity(0.08))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.focus_handle.focus(window, cx);
                    this.select(line, event.modifiers.shift, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _, window, cx| {
                    this.focus_handle.focus(window, cx);
                    if !selected {
                        this.select(line, false, window, cx);
                    }
                }),
            )
            .on_mouse_move(
                cx.listener(move |this, event: &MouseMoveEvent, window, cx| {
                    let moved = this.selection.is_some_and(|s| s.head != line);
                    if event.pressed_button == Some(MouseButton::Left) && moved {
                        this.select(line, true, window, cx);
                    }
                }),
            )
            .child(
                h_flex()
                    .flex_none()
                    .h_full()
                    .w(gutter)
                    .pr_3()
                    .justify_end()
                    .border_l_2()
                    .border_color(match level {
                        Level::Other => transparent_black(),
                        _ => color,
                    })
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        div()
                            .id(("mark", row))
                            .flex_none()
                            .w(px(MARK_WIDTH))
                            .h_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(marked, |this| {
                                this.child(
                                    Icon::new(Lucide::Bookmark)
                                        .size_3()
                                        .text_color(cx.theme().primary),
                                )
                            })
                            .when(!marked, |this| {
                                this.hover(|this| this.bg(cx.theme().accent))
                            })
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_bookmark(line, cx);
                                }),
                            ),
                    )
                    .child(div().flex_1())
                    .child((line + 1).to_string()),
            )
            .when_some(source, |this, (ix, name)| {
                let theme = cx.theme();
                let colors = [
                    theme.blue,
                    theme.green,
                    theme.magenta,
                    theme.cyan,
                    theme.yellow,
                ];
                this.child(
                    div()
                        .flex_none()
                        .w(source_width)
                        .pr_2()
                        .truncate()
                        .text_color(colors[ix % colors.len()])
                        .child(name),
                )
            })
            .child(
                div().flex_1().h_full().overflow_hidden().child(
                    div()
                        .ml(-self.scroll.left())
                        .whitespace_nowrap()
                        .when(matches!(level, Level::Error | Level::Warn), |this| {
                            this.text_color(color)
                        })
                        .when(matches!(level, Level::Debug | Level::Trace), |this| {
                            this.text_color(cx.theme().muted_foreground)
                        })
                        .child(StyledText::new(text).with_highlights(highlights)),
                ),
            )
    }

    fn highlights(&self, text: &str, cx: &App) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
        let Some(pattern) = &self.query.pattern else {
            return Vec::new();
        };
        let style = HighlightStyle {
            background_color: Some(cx.theme().warning.opacity(0.35)),
            ..Default::default()
        };
        pattern
            .find_iter(text.as_bytes())
            .map(|found| found.range())
            .filter(|range| {
                // `text.get` is None if the pattern cut a character in two.
                !range.is_empty() && text.get(range.clone()).is_some()
            })
            .take(100)
            .map(|range| (range, style))
            .collect()
    }

    fn render_list(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let font_size = cx.theme().mono_font_size;
        let font = font(cx.theme().mono_font_family.clone());
        let text_system = window.text_system();
        let digit = text_system
            .ch_advance(text_system.resolve_font(&font), font_size)
            .unwrap_or(font_size);
        let digits = self.log.line_count().max(1000).to_string().len();
        let gutter = digit * digits as f32 + px(18. + MARK_WIDTH);
        let name = self.names.iter().map(|name| name.chars().count()).max();
        let source = match name {
            Some(name) => digit * name.min(MAX_NAME) as f32 + px(12.),
            None => px(0.),
        };
        self.scroll.set_row_height(zoom::row_height(cx));
        let longest = self.log.longest_line().min(MAX_ROW_BYTES as u64 + 2);
        let width = gutter + source + digit * longest as f32 + px(24.);
        self.scroll.set_content(self.row_count(), width.as_f32());

        let rows: Vec<_> = self
            .scroll
            .visible_rows()
            .filter_map(|row| Some((row, self.line_at(row)?)))
            .map(|(row, line)| self.render_row(row, line, (gutter, source), cx))
            .collect();

        let message: Option<SharedString> = if let Some(error) = &self.error {
            Some(error.clone())
        } else if let Some(error) = &self.query_error {
            Some(error.clone())
        } else if self.row_count() > 0 || self.loading || self.search.is_some() {
            None
        } else if self.query.is_empty() {
            Some("This file is empty".into())
        } else {
            Some("No lines match the filter".into())
        };

        let scroll = self.scroll.clone();
        let view = cx.entity_id();
        let row_height = zoom::row_height(cx);
        let menu_view = cx.weak_entity();
        div()
            .id("log-lines")
            .role(Role::List)
            .aria_label("Log lines")
            .test_support()
            .relative()
            .size_full()
            .overflow_hidden()
            .font(font)
            .text_size(font_size)
            .on_prepaint(move |bounds, window, _| {
                if scroll.set_bounds(bounds) {
                    // The size changed: draw again with the right number of rows.
                    window.on_next_frame(move |_, cx| cx.notify(view));
                }
            })
            .on_scroll(cx.listener(move |this, event: &ScrollEvent, _, cx| {
                let mut delta = event.delta.pixel_delta(row_height);
                if event.modifiers.shift && delta.x == px(0.) {
                    delta = point(delta.y, px(0.));
                }
                this.keep_visible = None;
                this.scroll.scroll_by(delta);
                cx.notify();
            }))
            .children(rows)
            .when_some(message, |this, message| {
                this.child(
                    div()
                        .absolute()
                        .top_4()
                        .w_full()
                        .text_center()
                        .text_color(cx.theme().muted_foreground)
                        .child(message),
                )
            })
            .scrollbar(&self.scroll, ScrollbarAxis::Both)
            .context_menu(move |menu, _, _| {
                let item =
                    |label: &'static str, run: fn(&mut Self, &mut Window, &mut Context<Self>)| {
                        let view = menu_view.clone();
                        PopupMenuItem::new(label).on_click(move |_, window, cx| {
                            view.update(cx, |this, cx| run(this, window, cx)).ok();
                        })
                    };
                menu.item(item("Copy", |this, window, cx| {
                    this.copy(&CopyLines, window, cx)
                }))
                .item(item("Add or remove bookmark", |this, _, cx| {
                    if let Some(selection) = this.selection {
                        this.toggle_bookmark(selection.head, cx);
                    }
                }))
                .separator()
                .item(item("Show from this time", |this, window, cx| {
                    this.use_time(true, window, cx)
                }))
                .item(item("Show until this time", |this, window, cx| {
                    this.use_time(false, window, cx)
                }))
            })
    }
}

impl Focusable for LogView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for LogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = self.scroll.page_rows() as isize;
        v_flex()
            .size_full()
            .key_context(CONTEXT)
            .on_action(cx.listener(|this, _: &FocusFilter, window, cx| {
                this.filter.focus_handle(cx).focus(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ClearFilter, window, cx| {
                this.clear_filter(window, cx);
                this.focus_handle.focus(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleBookmark, _, cx| {
                if let Some(selection) = this.selection {
                    this.toggle_bookmark(selection.head, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NextBookmark, window, cx| {
                this.go_to_bookmark(true, window, cx)
            }))
            .on_action(cx.listener(|this, _: &PreviousBookmark, window, cx| {
                this.go_to_bookmark(false, window, cx)
            }))
            .child(self.render_toolbar(cx))
            .child(self.render_second_toolbar(cx))
            .child(
                div().flex_1().min_h_0().child(
                    v_resizable("log-panels")
                        .child(
                            resizable_panel().child(
                                div()
                                    .size_full()
                                    // Only the list uses these keys. In the filter
                                    // and in the details they edit or select text.
                                    .track_focus(&self.focus_handle)
                                    .on_action(cx.listener(|this, _: &SelectUp, window, cx| {
                                        this.move_by(-1, false, window, cx)
                                    }))
                                    .on_action(cx.listener(|this, _: &SelectDown, window, cx| {
                                        this.move_by(1, false, window, cx)
                                    }))
                                    .on_action(cx.listener(|this, _: &ExtendUp, window, cx| {
                                        this.move_by(-1, true, window, cx)
                                    }))
                                    .on_action(cx.listener(|this, _: &ExtendDown, window, cx| {
                                        this.move_by(1, true, window, cx)
                                    }))
                                    .on_action(cx.listener(move |this, _: &PageUp, window, cx| {
                                        this.move_by(-page, false, window, cx)
                                    }))
                                    .on_action(cx.listener(
                                        move |this, _: &PageDown, window, cx| {
                                            this.move_by(page, false, window, cx)
                                        },
                                    ))
                                    .on_action(cx.listener(|this, _: &First, window, cx| {
                                        this.go_to_line(0, window, cx)
                                    }))
                                    .on_action(cx.listener(|this, _: &Last, window, cx| {
                                        let last = this.log.line_count().saturating_sub(1);
                                        this.go_to_line(last, window, cx)
                                    }))
                                    .on_action(cx.listener(Self::select_all))
                                    .on_action(cx.listener(Self::copy))
                                    .child(self.render_list(window, cx)),
                            ),
                        )
                        .child(
                            resizable_panel()
                                .size(px(200.))
                                .size_range(px(60.)..px(1000.))
                                .visible(self.selection.is_some())
                                .child(
                                    Editor::new(&self.detail)
                                        .readonly(true)
                                        .bordered(false)
                                        .h(relative(1.))
                                        .aria_label("Line details"),
                                ),
                        ),
                ),
            )
    }
}

fn file_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned()
}

/// The names of the files. If two are equal, add the folder.
fn short_names(paths: &[PathBuf]) -> Vec<SharedString> {
    let names: Vec<_> = paths.iter().map(|path| file_name(path)).collect();
    let name = |(ix, path): (usize, &PathBuf)| {
        let equal = names.iter().filter(|name| **name == names[ix]).count() > 1;
        match path.parent().filter(|_| equal) {
            Some(folder) => format!("{}/{}", file_name(folder), names[ix]).into(),
            None => names[ix].clone().into(),
        }
    };
    paths.iter().enumerate().map(name).collect()
}

pub fn build_pattern(text: &str, use_regex: bool, match_case: bool) -> Result<Regex, regex::Error> {
    let text = if use_regex {
        text.to_string()
    } else {
        regex::escape(text)
    };
    RegexBuilder::new(&text)
        .case_insensitive(!match_case)
        .build()
}

/// "1 line", "2,000 lines".
pub fn count(number: usize, name: &str) -> String {
    let end = if number == 1 { "" } else { "s" };
    format!("{} {name}{end}", with_commas(number))
}

pub fn with_commas(number: usize) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (ix, digit) in digits.chars().enumerate() {
        if ix > 0 && (digits.len() - ix).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // `gpui_kit::*` also exports a `test` macro, so we name Rust's own.
    #[core::prelude::v1::test]
    fn numbers_are_easy_to_read() {
        assert_eq!(with_commas(0), "0");
        assert_eq!(with_commas(999), "999");
        assert_eq!(with_commas(1234567), "1,234,567");
    }

    #[core::prelude::v1::test]
    fn equal_names_show_the_folder() {
        let paths = ["/a/app.log", "/b/app.log", "/b/db.log"].map(PathBuf::from);
        assert_eq!(short_names(&paths), ["a/app.log", "b/app.log", "db.log"]);
    }

    #[core::prelude::v1::test]
    fn plain_filter_is_not_a_regex() {
        let plain = build_pattern("a.b(", false, false).unwrap();
        assert!(plain.is_match(b"xA.B(x"));
        assert!(!plain.is_match(b"axb("));
        assert!(build_pattern("a.b(", true, false).is_err());
        assert!(!build_pattern("a", true, true).unwrap().is_match(b"A"));
    }
}
