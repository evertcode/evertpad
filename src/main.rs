//! Evertpad: a text editor and log viewer built with Rust and GPUI.

// On Windows, do not open a console window behind Evertpad.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

/// A shortcut with the main key of this system: Cmd on macOS, Ctrl elsewhere.
macro_rules! main_key {
    ($key:literal) => {
        if cfg!(target_os = "macos") {
            concat!("cmd-", $key)
        } else {
            concat!("ctrl-", $key)
        }
    };
}

mod compare_view;
mod csv_colors;
mod diff;
mod document;
mod editor_view;
mod folder;
mod folder_panel;
mod format;
mod log_file;
mod log_scroll;
mod log_source;
mod log_time;
mod log_view;
mod search;
mod search_view;
mod session;
mod text_file;
mod tree;
mod tree_view;
mod workspace;
mod zoom;

use std::path::PathBuf;

use gpui_kit::{
    assets::{Assets, icon_assets},
    component::{
        Theme, TitleBar,
        highlighter::{LanguageConfig, LanguageRegistry},
        scroll::ScrollbarMode,
    },
    prelude::*,
    *,
};

// The icons that are not in the normal set of GPUI Kit.
icon_assets!(MoreIcons, [Bookmark, BookmarkCheck, Clock, Download, Merge]);

struct Icons;

/// The icon of the program, as PNG.
pub const ICON: &[u8] = include_bytes!("../assets/evertpad.png");

impl AssetSource for Icons {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<std::borrow::Cow<'static, [u8]>>> {
        match MoreIcons.load(path)? {
            Some(icon) => Ok(Some(icon)),
            None => Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<SharedString>> {
        let mut names = Assets.list(path)?;
        names.extend(MoreIcons.list(path)?);
        Ok(names)
    }
}

/// Colors for the file types that GPUI Kit does not know.
fn register_languages() {
    let languages = [
        (
            "xml",
            tree_sitter_xml::LANGUAGE_XML,
            tree_sitter_xml::XML_HIGHLIGHT_QUERY,
        ),
        (
            "ini",
            tree_sitter_ini::LANGUAGE,
            tree_sitter_ini::HIGHLIGHTS_QUERY,
        ),
        (
            "properties",
            tree_sitter_properties::LANGUAGE,
            tree_sitter_properties::HIGHLIGHTS_QUERY,
        ),
    ];
    for (name, grammar, colors) in languages {
        let config = LanguageConfig::new(name, grammar.into(), vec![], colors, "", "");
        LanguageRegistry::singleton().register(name, &config);
    }
}

fn main() {
    let paths: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();

    gpui_kit::application().with_assets(Icons).run(move |cx| {
        gpui_kit::init(cx);
        Theme::set_scrollbar_mode(ScrollbarMode::Always, cx);
        register_languages();
        workspace::init(cx);
        log_view::init(cx);
        compare_view::init(cx);
        search_view::init(cx);
        folder_panel::init(cx);
        tree_view::init(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(None, size(px(1100.), px(720.)), cx)),
            window_min_size: Some(size(px(640.), px(400.))),
            app_id: Some("evertpad".into()),
            // For X11. The other systems use the icon of the installed program.
            icon: image::load_from_memory(ICON)
                .ok()
                .map(|icon| icon.into_rgba8().into()),
            ..TitleBar::window_options()
        };
        gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| workspace::Workspace::new(paths, window, cx))
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
