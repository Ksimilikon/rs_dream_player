//! Mod system: loads third-party mods, manages their lifecycle and keeps the
//! UI they declare. Frontends never use this crate directly — the core owns
//! the [`ModManager`] (feature `modding`) and exposes it through the `mods_*`
//! functions of the C ABI (`api` crate).
//!
//! # how mods get into the process
//!
//! - **desktop** (linux / windows / macos): a mod is a dynamic library
//!   (`.so` / `.dll` / `.dylib`) in `<data>/mods`. The core scans it on
//!   `init`; [`ModManager::add`] loads one file, [`ModManager::rescan`] picks
//!   up new files.
//! - **mobile** (android / ios): dynamic loading is not available, mods are
//!   linked statically into the frontend binary and registered with
//!   [`ModManager::add_static`] (`mods_add_static`). The mod's code is the
//!   same: [`export_mod!`] generates both the exported `mod_*` symbols
//!   (desktop) and a [`abi::ModVTable`] static `MOD` (always). Management
//!   (start / stop / UI) works identically.
//!
//! # mod contract
//!
//! every mod provides three functions, each returns a [`ModStatus`] code
//! (`0` = ok):
//! - `mod_hello(out: *mut RawMeta)` — lightweight, without side effects:
//!   proves the mod can be called and describes it ([`abi::RawMeta`]). The
//!   host copies the data right after the call and owns the copy.
//! - `mod_init(host: *const ModHost)` — starts the mod. While `init` runs the
//!   mod registers its UI: menu actions ([`abi::ModHost::add_action`]) and
//!   tabs ([`abi::ModHost::add_tab`]). The host struct may be copied and kept
//!   to call the core and to report failures later
//!   ([`abi::ModHost::report_error`]) from any thread. On error the mod must
//!   leave nothing running.
//! - `mod_stop()` — stops the mod. Returning `Ok` means the mod has fully shut
//!   its runtime down (all threads joined) and the library may be unloaded.
//!
//! a stopped mod can be started again with `init` at any time.
//!
//! # access to the core
//!
//! a mod may use the whole C ABI of the core — through
//! [`abi::ModHost::get_api`], which returns the core's functions by name.
//! A mod must not link the core itself: it would get a second, separate copy
//! of it. Restrictions:
//! - **don't use `engine_*` from mods.** Playback belongs to the frontend: a
//!   mod changing the queue / position / volume behind its back breaks what
//!   the user sees. To get a song played, put it into an
//!   [`ui::Element::Info`] and let the frontend play it.
//! - `mods_*` and `init` are not available (a mod calling `mods_*` from an
//!   action or `init` would deadlock).
//!
//! # trust
//!
//! mods are trusted: they run in-process with full access, no isolation. A
//! crash of a mod (segfault / abort) is a crash of the whole process; only
//! failures the mod detects itself reach the error listener. UI actions and
//! tabs point into the mod and are only valid while the mod is running.

pub mod abi;
pub mod sdk;
mod status;
pub mod ui;

#[cfg(feature = "modding")]
mod manager;

#[cfg(feature = "modding")]
pub use manager::{LoadFailure, Mod, ModManager, ModMeta, ModState};
pub use status::ModStatus;
pub use ui::{Element, ModUIDesc, Tab, UiAction, UiPlace};
