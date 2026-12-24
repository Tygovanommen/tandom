//! Go to Definition and Find Usages in the editors: Cmd+hover underlines a name that is defined
//! in the worktree and a click goes there; Cmd+B and Alt+F7 do it for the name at the cursor.
//! The looking up is `tandom_core::search` (by the text, without a language server), the list of
//! several places is the search popup's Usages tab.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::input::{DefinitionProvider, EditorState, Rope, RopeExt as _};
use gpui_kit::*;
use tandom_core::search::{self, TextHit};

/// The pointer has to stay this long on a name before it is looked up.
const HOVER_DELAY: Duration = Duration::from_millis(80);
/// A name that was looked up is not looked up again for this long.
const FRESH: Duration = Duration::from_secs(5);

/// A name in a file, to be looked up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbol {
    pub name: String,
    /// The file it stands in, and its 1-based line.
    pub path: PathBuf,
    pub line: usize,
}

/// Where Go to Definition leads.
pub enum Leads {
    To(PathBuf, (usize, usize)),
    /// Several places, none, or the name is its own definition: the list of its usages.
    ToList,
}

impl Symbol {
    /// The name at the cursor of `editor`, which shows `path`.
    pub fn at_cursor(editor: &Entity<EditorState>, path: &Path, cx: &App) -> Option<Symbol> {
        let editor = editor.read(cx);
        Self::at(editor.text(), editor.cursor(), path)
    }

    fn at(text: &Rope, offset: usize, path: &Path) -> Option<Symbol> {
        let name = text.word_at(offset);
        let line = text.offset_to_position(offset).line as usize + 1;
        search::is_symbol(&name).then(|| Symbol { name, path: path.to_path_buf(), line })
    }

    pub fn leads(&self, definitions: &[TextHit]) -> Leads {
        match definitions {
            [one] if one.path != self.path || one.line != self.line => Leads::To(one.path.clone(), (one.line, one.column)),
            _ => Leads::ToList,
        }
    }
}

/// Stops a lookup whose answer nobody waits for any more (the pointer moved on).
pub struct StopOnDrop(pub Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// The definitions of a name, looked up in the background.
pub fn definitions(symbol: Symbol, roots: Vec<PathBuf>, cx: &App) -> Task<Vec<TextHit>> {
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = StopOnDrop(cancel.clone());
    let found = cx.background_spawn(async move { search::find_definitions(&roots, &symbol.name, &symbol.path, &cancel) });
    cx.spawn(async move |_| {
        let _stop = stop;
        found.await
    })
}

struct Found {
    symbol: Symbol,
    at: Instant,
    definitions: Vec<TextHit>,
}

struct Provider {
    path: PathBuf,
    roots: Vec<PathBuf>,
    /// The last name looked up: the pointer moves over it many times, and a click needs it.
    found: Rc<RefCell<Option<Found>>>,
}

/// The editor only asks whether there is a place, and hands it back when it is clicked; the
/// real one is in [`Provider::found`].
fn link() -> lsp_types::LocationLink {
    lsp_types::LocationLink {
        origin_selection_range: None,
        target_uri: "tandom:definition".parse().expect("a valid address"),
        target_range: Default::default(),
        target_selection_range: Default::default(),
    }
}

impl DefinitionProvider for Provider {
    fn definitions(&self, text: &Rope, offset: usize, _: &mut Window, cx: &mut App) -> Task<anyhow::Result<Vec<lsp_types::LocationLink>>> {
        let Some(symbol) = Symbol::at(text, offset, &self.path) else {
            return Task::ready(Ok(Vec::new()));
        };
        let links = |found: &[TextHit]| if found.is_empty() { Vec::new() } else { vec![link()] };
        if let Some(found) = self.found.borrow().as_ref().filter(|found| found.symbol == symbol && found.at.elapsed() < FRESH) {
            return Task::ready(Ok(links(&found.definitions)));
        }
        let (roots, keep) = (self.roots.clone(), self.found.clone());
        cx.spawn(async move |cx| {
            cx.background_executor().timer(HOVER_DELAY).await;
            let definitions = cx.update(|cx| definitions(symbol.clone(), roots, cx)).await;
            let links = links(&definitions);
            *keep.borrow_mut() = Some(Found { symbol, at: Instant::now(), definitions });
            Ok(links)
        })
    }
}

/// Makes the names in `editor`, which shows `path`, lead to their definitions under `roots` with
/// Cmd+click; `go` is called with the name and where it leads.
pub fn attach(
    editor: &Entity<EditorState>,
    path: PathBuf,
    roots: Vec<PathBuf>,
    go: impl Fn(Symbol, Leads, &mut Window, &mut App) + 'static,
    cx: &mut App,
) {
    let found: Rc<RefCell<Option<Found>>> = Rc::default();
    let go = Rc::new(go);
    editor.update(cx, |editor, _| {
        let lsp = editor.lsp_mut();
        lsp.definition_provider = Some(Rc::new(Provider { path, roots, found: found.clone() }));
        lsp.show_document = Some(Rc::new(move |_, window, cx| {
            if let Some((symbol, leads)) = found.borrow().as_ref().map(|found| (found.symbol.clone(), found.symbol.leads(&found.definitions))) {
                // the editor is in the middle of its own update, and the place can be in it
                let go = go.clone();
                window.defer(cx, move |window, cx| go(symbol, leads, window, cx));
            }
            true
        }));
    });
}
