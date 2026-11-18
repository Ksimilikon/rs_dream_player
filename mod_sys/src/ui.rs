//! UI a mod declares for frontends; each frontend renders it its own way.
//!
//! - menu actions ([`UiAction`]): main menu, playlist / song context menus —
//!   the titles are copied by the host;
//! - tabs ([`Tab`]): pages built from [`Element`]s (text, image, input,
//!   button, list, box, info, toggle, select). Tabs are kept **by
//!   reference**: the mod owns the memory, changes it in place whenever it
//!   wants, the frontend re-reads it (e.g. on every render). There is no
//!   synchronization — the mod is trusted.

use crate::{ModStatus, abi::ActionFn};
use std::ffi::{CStr, c_char, c_void};

/// where a menu action is shown.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UiPlace {
    /// main menu; the action gets `target = 0`.
    Menu = 0,
    /// context menu of a playlist; `target` = playlist id.
    PlaylistMenu = 1,
    /// context menu of a song; `target` = song id.
    SongMenu = 2,
}

impl UiPlace {
    pub const fn from_code(code: u32) -> Option<Self> {
        match code {
            0 => Some(Self::Menu),
            1 => Some(Self::PlaylistMenu),
            2 => Some(Self::SongMenu),
            _ => None,
        }
    }
}

/// a page of a mod. Owned by the mod (see the module docs).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Tab {
    pub title: *const c_char,
    pub elements: *const Element,
    pub len: usize,
}

/// one element of a tab. C layout: `struct { uint32_t kind; union { ... } }`.
/// Strings are nul-terminated UTF-8, owned by the mod.
#[repr(C, u32)]
#[derive(Debug, Clone, Copy)]
pub enum Element {
    /// a label.
    Text { text: *const c_char } = 0,
    /// an encoded picture (png / jpeg / ...).
    Image { data: *const u8, len: usize } = 1,
    /// a text field. The frontend writes what the user typed into `buf` (the
    /// mod's buffer of `cap` bytes, always nul-terminated); the mod reads it
    /// when it needs it.
    Input { hint: *const c_char, buf: *mut c_char, cap: usize } = 2,
    /// a button; pressing calls `action(ctx, 0)`.
    Button { title: *const c_char, action: ActionFn, ctx: *mut c_void } = 3,
    /// a list of strings; selecting an item calls `on_select(ctx, index)`, if
    /// set.
    List { items: *const *const c_char, len: usize, on_select: Option<ActionFn>, ctx: *mut c_void } = 4,
    /// a container of other elements: a row (`horizontal`) or a column.
    Box { children: *const Element, len: usize, horizontal: bool } = 5,
    /// not displayed: strings for the frontend, e.g. paths of songs it can
    /// play (`engine_add_track_path`). The meaning is a convention between
    /// the mod and the frontend.
    Info { strings: *const *const c_char, len: usize } = 6,
    /// an on / off switch (checkbox). The mod owns `on`: switching calls
    /// `action(ctx, target)` with `target` = the requested state (`1` on,
    /// `0` off); the mod stores the new state into `on` itself (or keeps the
    /// old one to refuse). The frontend never writes `on`, only reads it.
    Toggle { title: *const c_char, on: bool, action: ActionFn, ctx: *mut c_void } = 7,
    /// a choice of one of `items` (dropdown / radio group). The mod owns
    /// `selected` — the index of the current item, `>= len` = none.
    /// Choosing calls `on_select(ctx, index)`; the mod stores the index into
    /// `selected` itself. The frontend never writes `selected`.
    Select {
        title: *const c_char,
        items: *const *const c_char,
        len: usize,
        selected: usize,
        on_select: ActionFn,
        ctx: *mut c_void,
    } = 8,
}

// the mod owns the memory behind the pointers and declares it readable from
// any thread (see the module docs); this also lets Rust mods keep tabs in
// statics.
unsafe impl Send for Tab {}
unsafe impl Sync for Tab {}
unsafe impl Send for Element {}
unsafe impl Sync for Element {}

/// `(ptr, len)` → slice; null → empty.
///
/// SAFETY (of callers): the mod keeps `ptr[..len]` valid while it runs.
unsafe fn slice<'a, T>(ptr: *const T, len: usize) -> &'a [T] {
    if ptr.is_null() || len == 0 { &[] } else { unsafe { std::slice::from_raw_parts(ptr, len) } }
}

/// nul-terminated string → `&CStr`; null → `None`.
unsafe fn cstr<'a>(p: *const c_char) -> Option<&'a CStr> {
    if p.is_null() { None } else { Some(unsafe { CStr::from_ptr(p) }) }
}

impl Tab {
    pub fn title(&self) -> Option<&CStr> {
        unsafe { cstr(self.title) }
    }

    pub fn elements(&self) -> &[Element] {
        unsafe { slice(self.elements, self.len) }
    }
}

impl Element {
    /// children of a [`Element::Box`]; empty for everything else.
    pub fn children(&self) -> &[Element] {
        match *self {
            Element::Box { children, len, .. } => unsafe { slice(children, len) },
            _ => &[],
        }
    }

    /// strings of a [`Element::List`] / [`Element::Info`] /
    /// [`Element::Select`]; empty for everything else. Null items are
    /// skipped.
    pub fn strings(&self) -> impl Iterator<Item = &CStr> {
        let items = match *self {
            Element::List { items, len, .. } | Element::Select { items, len, .. } => unsafe { slice(items, len) },
            Element::Info { strings, len } => unsafe { slice(strings, len) },
            _ => &[],
        };
        items.iter().filter_map(|&p| unsafe { cstr(p) })
    }

    /// the title of a [`Element::Button`] / [`Element::Toggle`] /
    /// [`Element::Select`], the text of a [`Element::Text`]; `None` for
    /// everything else or a null pointer.
    pub fn title(&self) -> Option<&CStr> {
        match *self {
            Element::Text { text: t }
            | Element::Button { title: t, .. }
            | Element::Toggle { title: t, .. }
            | Element::Select { title: t, .. } => unsafe { cstr(t) },
            _ => None,
        }
    }

    /// acts on an element, as the user would:
    /// - [`Element::Button`]: presses it, `target` ignored;
    /// - [`Element::List`]: selects item `target`;
    /// - [`Element::Toggle`]: asks for state `target` (`0` / `1`);
    /// - [`Element::Select`]: chooses item `target`.
    ///
    /// Other elements, a list without `on_select`, an index out of range or
    /// a toggle state other than `0` / `1` → [`ModStatus::InvalidArg`].
    /// Only while the mod is running.
    pub fn activate(&self, target: u64) -> Result<(), ModStatus> {
        let code = match *self {
            Element::Button { action, ctx, .. } => unsafe { action(ctx, 0) },
            Element::List { len, on_select: Some(f), ctx, .. } if target < len as u64 => unsafe { f(ctx, target) },
            Element::Toggle { action, ctx, .. } if target <= 1 => unsafe { action(ctx, target) },
            Element::Select { len, on_select, ctx, .. } if target < len as u64 => unsafe { on_select(ctx, target) },
            _ => return Err(ModStatus::InvalidArg),
        };
        ModStatus::check(code)
    }
}

/// a menu item: a title and the mod's function behind it.
pub struct UiAction {
    title: String,
    func: ActionFn,
    ctx: *mut c_void,
}

// the mod declares its actions callable from the frontend's thread (see the
// contract in the crate docs); `ctx` is owned by the mod.
unsafe impl Send for UiAction {}
unsafe impl Sync for UiAction {}

impl UiAction {
    #[cfg(feature = "modding")]
    pub(crate) fn new(title: String, func: ActionFn, ctx: *mut c_void) -> Self {
        Self { title, func, ctx }
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    /// runs the action. `target` — playlist / song id, `0` for the main menu.
    pub fn call(&self, target: u64) -> Result<(), ModStatus> {
        // SAFETY: an action is reachable only through `Mod::ui`, which is
        // cleared before the mod is stopped, so the mod is running here.
        ModStatus::check(unsafe { (self.func)(self.ctx, target) })
    }
}

impl std::fmt::Debug for UiAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UiAction").field("title", &self.title).finish_non_exhaustive()
    }
}

/// a tab registered by a mod: a reference into the mod's memory.
#[derive(Debug, Clone, Copy)]
struct TabRef(*const Tab);

// see the `Send` / `Sync` of `Tab`.
unsafe impl Send for TabRef {}
unsafe impl Sync for TabRef {}

/// all UI of one mod.
#[derive(Debug, Default)]
pub struct ModUIDesc {
    menu: Vec<UiAction>,
    playlist_menu: Vec<UiAction>,
    song_menu: Vec<UiAction>,
    tabs: Vec<TabRef>,
}

impl ModUIDesc {
    pub fn menu(&self) -> &[UiAction] {
        &self.menu
    }

    pub fn playlist_menu(&self) -> &[UiAction] {
        &self.playlist_menu
    }

    pub fn song_menu(&self) -> &[UiAction] {
        &self.song_menu
    }

    pub fn get(&self, place: UiPlace) -> &[UiAction] {
        match place {
            UiPlace::Menu => &self.menu,
            UiPlace::PlaylistMenu => &self.playlist_menu,
            UiPlace::SongMenu => &self.song_menu,
        }
    }

    /// number of tabs; ids are `0..tab_count()`.
    pub fn tab_count(&self) -> u32 {
        // `push_tab` keeps the count within `u32`.
        self.tabs.len() as u32
    }

    /// the tab by id (registration order). The reference points into the
    /// mod's memory: valid only while the mod is running.
    pub fn tab(&self, id: u32) -> Option<&Tab> {
        // SAFETY: the mod keeps registered tabs valid until `stop`, and the
        // UI is cleared before `stop` (see `ModHost::add_tab`).
        self.tabs.get(id as usize).map(|t| unsafe { &*t.0 })
    }

    pub fn tabs(&self) -> impl ExactSizeIterator<Item = &Tab> {
        self.tabs.iter().map(|t| unsafe { &*t.0 })
    }

    pub fn is_empty(&self) -> bool {
        self.menu.is_empty() && self.playlist_menu.is_empty() && self.song_menu.is_empty() && self.tabs.is_empty()
    }

    #[cfg(feature = "modding")]
    pub(crate) fn push(&mut self, place: UiPlace, action: UiAction) {
        match place {
            UiPlace::Menu => self.menu.push(action),
            UiPlace::PlaylistMenu => self.playlist_menu.push(action),
            UiPlace::SongMenu => self.song_menu.push(action),
        }
    }

    /// up to `u32::MAX` tabs; `tab` is not null.
    #[cfg(feature = "modding")]
    pub(crate) fn push_tab(&mut self, tab: *const Tab) -> Result<(), ModStatus> {
        if self.tabs.len() >= u32::MAX as usize {
            return Err(ModStatus::InvalidArg);
        }
        self.tabs.push(TabRef(tab));
        Ok(())
    }
}
