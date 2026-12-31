//! The panel with the structure of a JSON or XML text.

use std::{collections::HashSet, sync::Arc};

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        scroll::ScrollableElement as _,
        v_flex,
    },
    prelude::*,
    *,
};

use crate::{
    text_file::FileKind,
    tree::{Kind, Tree},
    zoom,
};

actions!(
    tree_view,
    [
        SelectUp, SelectDown, OpenNode, CloseNode, ToggleNode, CopyPath
    ]
);

const CONTEXT: &str = "TreeView";
const INDENT: f32 = 14.;
/// Deeper nodes do not move more to the right.
const MAX_INDENTS: u32 = 40;

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", SelectUp, Some(CONTEXT)),
        KeyBinding::new("down", SelectDown, Some(CONTEXT)),
        KeyBinding::new("right", OpenNode, Some(CONTEXT)),
        KeyBinding::new("left", CloseNode, Some(CONTEXT)),
        KeyBinding::new("enter", ToggleNode, Some(CONTEXT)),
        KeyBinding::new("space", ToggleNode, Some(CONTEXT)),
        KeyBinding::new(main_key!("c"), CopyPath, Some(CONTEXT)),
    ]);
}

/// The user chose a node. It starts at this byte of the text.
pub struct ShowInText(pub usize);

pub struct TreeView {
    tree: Arc<Tree>,
    expanded: Arc<HashSet<usize>>,
    /// The visible nodes.
    rows: Vec<usize>,
    /// A node, not a row.
    selected: Option<usize>,
    /// The path of the selected node.
    path: SharedString,
    /// The text has an error now. The tree is from before the error.
    outdated: bool,
    scroll: UniformListScrollHandle,
    focus_handle: FocusHandle,
    _load: Task<()>,
}

impl EventEmitter<ShowInText> for TreeView {}

impl TreeView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            tree: Arc::default(),
            expanded: Arc::default(),
            rows: Vec::new(),
            selected: None,
            path: SharedString::default(),
            outdated: false,
            scroll: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            _load: Task::ready(()),
        }
    }

    /// Read the text again, in the background. Open nodes stay open.
    pub fn load(
        &mut self,
        text: impl FnOnce() -> String + Send + 'static,
        kind: FileKind,
        cx: &mut Context<Self>,
    ) {
        self._load = cx.spawn(async move |this, cx| {
            let Ok((old, expanded)) =
                this.read_with(cx, |this, _| (this.tree.clone(), this.expanded.clone()))
            else {
                return;
            };
            let old_expanded = expanded.clone();
            let result = cx
                .background_spawn(async move {
                    let tree = match kind {
                        FileKind::Xml => Tree::parse_xml(text()),
                        _ => Tree::parse_json(text()),
                    };
                    tree.map(|tree| {
                        let same = tree.same_nodes(&old, &expanded);
                        (tree, same)
                    })
                })
                .await;
            this.update(cx, |this, cx| {
                match result {
                    Ok((tree, same)) => {
                        let first_time = this.tree.len() == 0;
                        // Nodes can open or close while we were reading.
                        let changed = !Arc::ptr_eq(&this.expanded, &old_expanded);
                        let same = if changed {
                            tree.same_nodes(&this.tree, &this.expanded)
                        } else {
                            same
                        };
                        let mut open: HashSet<usize> = (this.expanded.iter())
                            .filter_map(|ix| same.get(ix))
                            .copied()
                            .collect();
                        if first_time && tree.len() > 0 {
                            open.insert(0);
                        }
                        this.selected = this.selected.and_then(|ix| same.get(&ix)).copied();
                        this.expanded = Arc::new(open);
                        this.tree = Arc::new(tree);
                        this.outdated = false;
                        this.update_rows(cx);
                    }
                    Err(_) => this.outdated = true,
                }
                cx.notify();
            })
            .ok();
        });
    }

    fn update_rows(&mut self, cx: &mut Context<Self>) {
        self.rows = self.tree.visible(&self.expanded);
        self.path = match self.selected {
            Some(ix) => self.tree.path(ix).into(),
            None => SharedString::default(),
        };
        cx.notify();
    }

    fn row_of(&self, node: usize) -> Option<usize> {
        self.rows.binary_search(&node).ok()
    }

    fn select(&mut self, node: usize, cx: &mut Context<Self>) {
        self.selected = Some(node);
        self.path = self.tree.path(node).into();
        if let Some(row) = self.row_of(node) {
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
        if !self.outdated {
            cx.emit(ShowInText(self.tree.offset(node)));
        }
        cx.notify();
    }

    fn move_by(&mut self, rows: isize, cx: &mut Context<Self>) {
        let row = match self.selected.and_then(|node| self.row_of(node)) {
            Some(row) => row.saturating_add_signed(rows),
            None => 0,
        };
        if let Some(node) = self.rows.get(row.min(self.rows.len().saturating_sub(1))) {
            self.select(*node, cx);
        }
    }

    fn set_open(&mut self, node: usize, open: bool, cx: &mut Context<Self>) {
        let expanded = Arc::make_mut(&mut self.expanded);
        if open {
            if self.tree.has_children(node) {
                expanded.insert(node);
            }
        } else {
            expanded.remove(&node);
        }
        self.update_rows(cx);
    }

    fn toggle(&mut self, node: usize, cx: &mut Context<Self>) {
        self.set_open(node, !self.expanded.contains(&node), cx);
    }

    fn open_node(&mut self, _: &OpenNode, _: &mut Window, cx: &mut Context<Self>) {
        match self.selected {
            Some(node) if !self.expanded.contains(&node) && self.tree.has_children(node) => {
                self.set_open(node, true, cx)
            }
            _ => self.move_by(1, cx),
        }
    }

    fn close_node(&mut self, _: &CloseNode, _: &mut Window, cx: &mut Context<Self>) {
        let Some(node) = self.selected else {
            return;
        };
        if self.expanded.contains(&node) {
            self.set_open(node, false, cx);
        } else if let Some(parent) = self.tree.parent(node) {
            self.select(parent, cx);
        }
    }

    fn open_all(&mut self, cx: &mut Context<Self>) {
        let nodes = (0..self.tree.len()).filter(|ix| self.tree.has_children(*ix));
        self.expanded = Arc::new(nodes.collect());
        self.update_rows(cx);
    }

    fn close_all(&mut self, cx: &mut Context<Self>) {
        self.expanded = Arc::new(HashSet::from([0]));
        // The selected node can be hidden now.
        self.selected = self.selected.filter(|node| {
            let parent = self.tree.parent(*node);
            parent.is_none_or(|parent| parent == 0)
        });
        self.update_rows(cx);
    }

    fn copy_path(&mut self, cx: &mut Context<Self>) {
        if self.selected.is_some() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.path.to_string()));
        }
    }

    fn copy_value(&mut self, cx: &mut Context<Self>) {
        if let Some(node) = self.selected {
            cx.write_to_clipboard(ClipboardItem::new_string(self.tree.value(node)));
        }
    }

    // ----- Drawing -----

    fn render_row(&self, row: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let ix = self.rows[row];
        let node = self.tree.node(ix);
        let theme = cx.theme();
        let icon = match self.expanded.contains(&ix) {
            true => IconName::ChevronDown,
            false => IconName::ChevronRight,
        };
        let name = self.tree.name(ix);
        let color = match node.kind {
            Kind::Attribute => theme.magenta,
            _ => theme.blue,
        };
        h_flex()
            .id(("node", row))
            .w_full()
            .h(zoom::row_height(cx))
            .gap_1()
            .pr_2()
            .pl(px(4. + node.depth.min(MAX_INDENTS) as f32 * INDENT))
            .whitespace_nowrap()
            .cursor_pointer()
            .hover(|this| this.bg(theme.accent))
            .when(self.selected == Some(ix), |this| this.bg(theme.selection))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.focus_handle.focus(window, cx);
                this.select(ix, cx);
                if event.click_count() == 2 {
                    this.toggle(ix, cx);
                }
            }))
            .child(div().id(("open-node", row)).flex_none().size_4().when(
                self.tree.has_children(ix),
                |this| {
                    this.child(icon)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.focus_handle.focus(window, cx);
                            this.toggle(ix, cx);
                        }))
                },
            ))
            .when(!name.is_empty(), |this| {
                this.child(div().flex_none().text_color(color).child(name))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(matches!(node.kind, Kind::Object | Kind::Array), |this| {
                        this.text_color(theme.muted_foreground)
                    })
                    .child(self.tree.preview(ix)),
            )
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let button =
            |id: &'static str, label: &'static str| Button::new(id).ghost().xsmall().label(label);
        let nothing = self.selected.is_none();
        let path = match self.selected {
            _ if self.outdated => "The text has an error".into(),
            Some(_) if self.path.is_empty() => "(all the text)".into(),
            Some(_) => self.path.clone(),
            None => "Click a line to see its path".into(),
        };
        v_flex()
            .flex_none()
            .w_full()
            .px_2()
            .py_1()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .text_xs()
                    .truncate()
                    .when(nothing || self.outdated, |this| {
                        this.text_color(cx.theme().muted_foreground)
                    })
                    .child(path),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        button("copy-path", "Copy path")
                            .disabled(nothing)
                            .on_click(cx.listener(|this, _, _, cx| this.copy_path(cx))),
                    )
                    .child(
                        button("copy-value", "Copy value")
                            .disabled(nothing)
                            .on_click(cx.listener(|this, _, _, cx| this.copy_value(cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        button("open-all", "Open all")
                            .on_click(cx.listener(|this, _, _, cx| this.open_all(cx))),
                    )
                    .child(
                        button("close-all", "Close all")
                            .on_click(cx.listener(|this, _, _, cx| this.close_all(cx))),
                    ),
            )
    }
}

impl Focusable for TreeView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TreeView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &SelectUp, _, cx| this.move_by(-1, cx)))
            .on_action(cx.listener(|this, _: &SelectDown, _, cx| this.move_by(1, cx)))
            .on_action(cx.listener(Self::open_node))
            .on_action(cx.listener(Self::close_node))
            .on_action(cx.listener(|this, _: &ToggleNode, _, cx| {
                if let Some(node) = this.selected {
                    this.toggle(node, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CopyPath, _, cx| this.copy_path(cx)))
            .child(self.render_header(cx))
            .child(
                div()
                    .id("tree")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(cx.theme().mono_font_size)
                    .child(
                        uniform_list(
                            "nodes",
                            self.rows.len(),
                            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                                range.map(|row| this.render_row(row, cx)).collect()
                            }),
                        )
                        .size_full()
                        .track_scroll(&self.scroll),
                    )
                    .vertical_scrollbar(&self.scroll),
            )
    }
}
