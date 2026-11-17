//! C ABI of the mod system (feature `modding`): `mods_*`. Frontends manage
//! mods only through these functions; the mods themselves are described in
//! the `mod_sys` crate. Every function returns a [`ModStatus`] code.
//!
//! - which mods exist: [`mods_get_list`] (desktop mods are loaded from
//!   `<data>/mods` on `init`), [`mods_rescan`], [`mods_add`];
//!   statically linked mods (android / ios) are registered with
//!   [`mods_add_static`] after `init`;
//! - lifecycle: [`mods_start`] / [`mods_stop`] (+ `_all`), [`mods_remove`].
//!   Nothing is started automatically: which mods are enabled is the
//!   frontend's state;
//! - UI of a running mod: menu actions ([`mods_get_actions`] /
//!   [`mods_call_action`]) and tabs ([`mods_get_tab_count`] /
//!   [`mods_get_tab`] / [`mods_activate`]). Tabs are returned **by
//!   reference** into the mod's memory (`mod_sys::ui::Tab` / `Element`, C
//!   layout) and are valid only while the mod runs;
//! - failures reported by mods: [`mods_set_error_listener`].
//!
//! mods are identified by path (for static mods — the id given to
//! `mods_add_static`). Mod code runs inside these calls (`init`, `stop`,
//! actions) on the caller's thread.

use std::{
    ffi::{c_char, c_void},
    path::Path,
    ptr,
    sync::{Arc, Mutex, PoisonError},
};

pub use mod_sys::{Element, ModStatus, Tab, UiPlace, abi::ModVTable};
use mod_sys::{ModManager, ModState};

use crate::{
    CStrError,
    idx::{FFIStringList, opt_to_c, to_c, vec_to_raw},
    mem::idx_free_string,
    panic::{self, Status},
    ptr_to_path, with_out,
};

impl Status for ModStatus {
    const OK: Self = Self::Ok;
    const NULL_POINTER: Self = Self::NullPointer;
    const PANIC: Self = Self::Panic;
}

impl From<CStrError> for ModStatus {
    fn from(e: CStrError) -> Self {
        match e {
            CStrError::Null => Self::NullPointer,
            CStrError::InvalidUtf8 => Self::InvalidArg,
        }
    }
}

/// state of a mod. `repr(u32)`: never renumber, only append.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FFIModState {
    Stopped = 0,
    Running = 1,
    /// the mod reported a failure (see `error`); stop it before restarting.
    Failed = 2,
}

impl From<ModState> for FFIModState {
    fn from(s: ModState) -> Self {
        match s {
            ModState::Stopped => Self::Stopped,
            ModState::Running => Self::Running,
            ModState::Failed => Self::Failed,
        }
    }
}

/// one mod. Strings are owned by the list (freed by `mods_free_list`).
#[repr(C)]
pub struct FFIModInfo {
    /// identifier of the mod (file path / static id).
    pub path: *mut c_char,
    pub name: *mut c_char,
    pub version: *mut c_char,
    pub author: *mut c_char,      // maybe null
    pub description: *mut c_char, // maybe null
    pub state: FFIModState,
    pub is_static: bool,
    /// the last failure reported by the mod (`ModStatus` code, `0` — none).
    pub error: u32,
    pub error_msg: *mut c_char, // maybe null
}

#[repr(C)]
pub struct FFIModsList {
    pub ptr: *mut FFIModInfo,
    pub len: usize,
}

/// called when a mod reports a failure: its path, a `ModStatus` code, the
/// reason. Runs on the mod's thread; the strings live only during the call.
pub type FFIModErrorListener = unsafe extern "C" fn(path: *const c_char, code: u32, msg: *const c_char);

/// the manager handle, taken with the core lock released right away (mods
/// call the core while they run).
fn manager() -> Result<Arc<Mutex<ModManager>>, ModStatus> {
    Ok(crate::core().ok_or(ModStatus::NotInitialized)?.get_mods())
}

/// runs `f` under the manager lock (and NOT under the core lock).
fn with_mods<R>(f: impl FnOnce(&mut ModManager) -> Result<R, ModStatus>) -> Result<R, ModStatus> {
    let m = manager()?;
    let mut guard = m.lock().unwrap_or_else(PoisonError::into_inner);
    f(&mut guard)
}

fn status(r: Result<(), ModStatus>) -> ModStatus {
    r.err().unwrap_or(ModStatus::Ok)
}

/// a path → C string, the inverse of `ptr_to_path`.
fn path_to_c(p: &Path) -> *mut c_char {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::CString::new(p.as_os_str().as_bytes()).map_or(ptr::null_mut(), |s| s.into_raw())
    }
    #[cfg(not(unix))]
    {
        to_c(&p.to_string_lossy())
    }
}

// ───────────────────────────────── API ─────────────────────────────────────

/// every registered mod into `out`. Free with `mods_free_list`.
///
/// # Safety
/// `out` is a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mods_get_list(out: *mut FFIModsList) -> ModStatus {
    panic::guard(|| {
        let empty = FFIModsList { ptr: ptr::null_mut(), len: 0 };
        unsafe {
            with_out(out, empty, || {
                with_mods(|mm| {
                    let items: Vec<FFIModInfo> = mm
                        .mods()
                        .iter()
                        .map(|m| {
                            let err = m.last_error();
                            FFIModInfo {
                                path: path_to_c(m.path()),
                                name: to_c(&m.meta().name),
                                version: to_c(&m.meta().version),
                                author: opt_to_c(m.meta().author.as_deref()),
                                description: opt_to_c(m.meta().description.as_deref()),
                                state: m.state().into(),
                                is_static: m.is_static(),
                                error: err.as_ref().map_or(0, |(s, _)| s.code()),
                                error_msg: opt_to_c(err.as_ref().map(|(_, msg)| msg.as_str())),
                            }
                        })
                        .collect();
                    let (ptr, len) = vec_to_raw(items);
                    Ok(FFIModsList { ptr, len })
                })
            })
        }
    })
}

/// frees a list from `mods_get_list`.
///
/// # Safety
/// `list` comes from `mods_get_list` and wasn't freed yet.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mods_free_list(list: FFIModsList) {
    panic::guard_unit(|| {
        if list.ptr.is_null() {
            return;
        }
        let items = unsafe { Box::from_raw(ptr::slice_from_raw_parts_mut(list.ptr, list.len)) };
        for m in items.iter() {
            unsafe {
                idx_free_string(m.path);
                idx_free_string(m.name);
                idx_free_string(m.version);
                idx_free_string(m.author);
                idx_free_string(m.description);
                idx_free_string(m.error_msg);
            }
        }
    })
}

/// loads new files from `<data>/mods`; running mods are not touched. Files
/// that are not mods are skipped. Does nothing on android / ios.
#[unsafe(no_mangle)]
pub extern "C" fn mods_rescan() -> ModStatus {
    panic::guard(|| status(with_mods(|mm| mm.rescan().map(|_| ()))))
}

/// loads one mod from a dynamic library (`Unsupported` on android / ios).
///
/// # Safety
/// `path` is a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mods_add(path: *const c_char) -> ModStatus {
    panic::guard(|| status(ptr_to_path(path).map_err(ModStatus::from).and_then(|p| with_mods(|mm| mm.add(p)))))
}

/// registers a statically linked mod under `id` (`<mod_crate>::MOD`, or a
/// `ModVTable` filled by hand). Call after `init`.
///
/// # Safety
/// `id` is a valid C string, `vtable` points to a valid `ModVTable`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mods_add_static(id: *const c_char, vtable: *const ModVTable) -> ModStatus {
    panic::guard(|| {
        if vtable.is_null() {
            return ModStatus::NullPointer;
        }
        let vt = unsafe { *vtable };
        status(ptr_to_path(id).map_err(ModStatus::from).and_then(|id| with_mods(|mm| mm.add_static(id, vt))))
    })
}

/// stops (if needed) and unloads a mod.
///
/// # Safety
/// `path` is a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mods_remove(path: *const c_char) -> ModStatus {
    panic::guard(|| status(by_path(path, |mm, p| mm.remove(p))))
}

/// starts a mod (`mod_init`).
///
/// # Safety
/// `path` is a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mods_start(path: *const c_char) -> ModStatus {
    panic::guard(|| status(by_path(path, |mm, p| mm.start(p))))
}

/// stops a running / failed mod (`mod_stop`).
///
/// # Safety
/// `path` is a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mods_stop(path: *const c_char) -> ModStatus {
    panic::guard(|| status(by_path(path, |mm, p| mm.stop(p))))
}

/// starts every stopped mod; the status of the first failure, if any (the
/// rest are still tried — see `mods_get_list`).
#[unsafe(no_mangle)]
pub extern "C" fn mods_start_all() -> ModStatus {
    panic::guard(|| status(with_mods(|mm| mm.start_all().first().map_or(Ok(()), |(_, e)| Err(*e)))))
}

/// stops every running / failed mod; like `mods_start_all`.
#[unsafe(no_mangle)]
pub extern "C" fn mods_stop_all() -> ModStatus {
    panic::guard(|| status(with_mods(|mm| mm.stop_all().first().map_or(Ok(()), |(_, e)| Err(*e)))))
}

/// titles of the menu actions of a mod at `place` (`UiPlace`: 0 — main
/// menu, 1 — playlist menu, 2 — song menu), in order. Free with
/// `mods_free_strings`.
///
/// # Safety
/// `path` is a valid C string, `out` a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mods_get_actions(path: *const c_char, place: u32, out: *mut FFIStringList) -> ModStatus {
    panic::guard(|| {
        let empty = FFIStringList { ptr: ptr::null_mut(), len: 0 };
        unsafe {
            with_out(out, empty, || {
                let place = UiPlace::from_code(place).ok_or(ModStatus::InvalidArg)?;
                by_path(path, |mm, p| {
                    let m = mm.get(p).ok_or(ModStatus::NotFound)?;
                    let titles: Vec<*mut c_char> = m.ui().get(place).iter().map(|a| to_c(a.title())).collect();
                    let (ptr, len) = vec_to_raw(titles);
                    Ok(FFIStringList { ptr, len })
                })
            })
        }
    })
}

/// frees a list from `mods_get_actions`.
///
/// # Safety
/// `list` comes from `mods_get_actions` and wasn't freed yet.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mods_free_strings(list: FFIStringList) {
    panic::guard_unit(|| {
        if list.ptr.is_null() {
            return;
        }
        let items = unsafe { Box::from_raw(ptr::slice_from_raw_parts_mut(list.ptr, list.len)) };
        for s in items.iter() {
            unsafe { idx_free_string(*s) };
        }
    })
}

/// runs menu action `index` at `place` (see `mods_get_actions`). `target`:
/// playlist / song id for the context menus, `0` for the main menu.
///
/// # Safety
/// `path` is a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mods_call_action(path: *const c_char, place: u32, index: u32, target: u64) -> ModStatus {
    panic::guard(|| {
        let Some(place) = UiPlace::from_code(place) else {
            return ModStatus::InvalidArg;
        };
        status(by_path(path, |mm, p| {
            let m = mm.get(p).ok_or(ModStatus::NotFound)?;
            m.ui().get(place).get(index as usize).ok_or(ModStatus::InvalidArg)?.call(target)
        }))
    })
}

/// number of tabs of a running mod (`0` when stopped); ids are `0..count`.
///
/// # Safety
/// `path` is a valid C string, `out` a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mods_get_tab_count(path: *const c_char, out: *mut u32) -> ModStatus {
    panic::guard(|| unsafe {
        with_out(out, 0, || by_path(path, |mm, p| Ok(mm.get(p).ok_or(ModStatus::NotFound)?.ui().tab_count())))
    })
}

/// tab `id` of a running mod — a pointer into the mod's memory (not a copy,
/// nothing to free), valid until the mod is stopped. Re-read it to see the
/// mod's changes.
///
/// # Safety
/// `path` is a valid C string, `out` a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mods_get_tab(path: *const c_char, id: u32, out: *mut *const Tab) -> ModStatus {
    panic::guard(|| unsafe {
        with_out(out, ptr::null(), || {
            by_path(path, |mm, p| {
                let tab = mm.get(p).ok_or(ModStatus::NotFound)?.ui().tab(id).ok_or(ModStatus::InvalidArg)?;
                Ok(ptr::from_ref(tab))
            })
        })
    })
}

/// presses a `Button` (`target` ignored) or selects item `target` of a
/// `List` — an element of a tab of the running mod `path`.
///
/// # Safety
/// `path` is a valid C string; `element` points to an element of a tab of
/// that mod (from `mods_get_tab`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mods_activate(path: *const c_char, element: *const Element, target: u64) -> ModStatus {
    panic::guard(|| {
        if element.is_null() {
            return ModStatus::NullPointer;
        }
        status(by_path(path, |mm, p| {
            // under the manager lock: the mod can't be stopped meanwhile.
            if mm.get(p).ok_or(ModStatus::NotFound)?.state() == ModState::Stopped {
                return Err(ModStatus::NotRunning);
            }
            unsafe { &*element }.activate(target)
        }))
    })
}

/// sets the callback for failures reported by mods; null removes it.
#[unsafe(no_mangle)]
pub extern "C" fn mods_set_error_listener(listener: Option<FFIModErrorListener>) -> ModStatus {
    panic::guard(|| {
        status(with_mods(|mm| {
            mm.set_error_listener(move |path, status, msg| {
                let Some(f) = listener else { return };
                let path = path_to_c(path);
                let msg = to_c(msg);
                unsafe {
                    f(path, status.code(), msg);
                    idx_free_string(path);
                    idx_free_string(msg);
                }
            });
            Ok(())
        }))
    })
}

/// `path` argument → `f(manager, path)` under the manager lock.
fn by_path<R>(path: *const c_char, f: impl FnOnce(&mut ModManager, &Path) -> Result<R, ModStatus>) -> Result<R, ModStatus> {
    let p = ptr_to_path(path)?;
    with_mods(|mm| f(mm, &p))
}

// ──────────────────────── core C ABI for the mods ──────────────────────────

/// the core C ABI as seen by mods (`ModHost::get_api`): every exported
/// function except `mods_*` (a mod calling them from `init` / an action would
/// deadlock) and `init`. A test checks that nothing is forgotten.
macro_rules! api_table {
    ($($m:ident => [$($f:ident),* $(,)?]),* $(,)?) => {
        fn lookup(name: &[u8]) -> *const c_void {
            $($(
                if name == stringify!($f).as_bytes() {
                    return crate::$m::$f as *const c_void;
                }
            )*)*
            ptr::null()
        }
    };
}

api_table! {
    mem => [
        idx_free_string, idx_free_track_metadata, idx_free_tracks_list, engine_free_output_devices,
        idx_free_playlists_list, idx_free_bytes, cdc_free_bytes, cdc_free_packet, con_free_device,
        con_free_devices_list, con_free_paired_list, con_free_bytes, sync_free_bytes,
    ],
    panic => [core_panic_count, core_last_panic],
    idx => [
        idx_get_playlists, idx_get_tracks, idx_get_orphan_tracks, idx_set_track_ignore_orphan,
        idx_get_playlist_tracks, idx_get_track, idx_get_track_cover, idx_index_dir, idx_set_track_meta,
        idx_set_track_album, idx_set_track_genres, idx_set_track_cover, idx_embed_track_cover,
        idx_set_track_file_changed, idx_set_track_color, idx_set_track_label, idx_set_track_invalid,
        idx_set_tracks_invalid, idx_add_tracks, idx_set_track_volume, idx_set_track_path,
        idx_remove_track, idx_remove_invalid_tracks, idx_save_playlist, idx_set_playlist_cover,
        idx_remove_playlist,
    ],
    player => [
        engine_add_track_id, engine_add_track_path, engine_play_pause, engine_play, engine_pause,
        engine_stop, engine_set_speed, engine_set_seek, engine_get_seek, engine_get_duration,
        engine_is_pause, engine_is_empty, engine_set_volume_track, engine_set_volume_master,
        engine_get_volume_track, engine_get_volume_master, engine_get_output_devices,
        engine_get_output_device, engine_set_output_device,
    ],
    con => [
        con_get_pub_key, con_add, con_add_paired, con_remove, con_connect, con_disconnect, con_pair,
        con_fail_pairing, con_start_receiving, con_start_sending, con_finish, con_get_device,
        con_get_devices, con_encrypt, con_decrypt, con_get_paired, con_rename, con_forget,
    ],
    cdc => [
        cdc_encode, cdc_decode, cdc_pack_library, cdc_pack_tracks, cdc_pack_playlists,
        cdc_import_prepare, cdc_import_commit, cdc_import_cancel,
    ],
    sync => [
        sync_new, sync_new_send, sync_new_receive, sync_free, sync_feed, sync_take_output,
        sync_poll_event, sync_finished, sync_import_files, sync_import_done, sync_cancel,
    ],
}

/// [`mod_sys::abi::ApiResolver`] of the core, installed on `init`.
pub(crate) unsafe extern "C" fn resolve(name: *const c_char) -> *const c_void {
    if name.is_null() {
        return ptr::null();
    }
    panic::catch(|| lookup(unsafe { std::ffi::CStr::from_ptr(name) }.to_bytes())).unwrap_or(ptr::null())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// names of every `#[unsafe(no_mangle)]` function in `api/src`.
    fn exported() -> Vec<String> {
        fn walk(dir: &Path, out: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().is_some_and(|e| e == "rs") {
                    let src = std::fs::read_to_string(&p).unwrap();
                    let mut lines = src.lines();
                    while let Some(l) = lines.next() {
                        if l.trim() == "#[unsafe(no_mangle)]" {
                            let next = lines.next().unwrap();
                            let name = next.split("fn ").nth(1).unwrap().split('(').next().unwrap();
                            out.push(name.trim().to_owned());
                        }
                    }
                }
            }
        }
        let mut out = Vec::new();
        walk(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut out);
        out
    }

    #[test]
    fn resolver_covers_the_whole_api() {
        let names = exported();
        assert!(names.len() > 100, "the scan found the api: {}", names.len());
        for name in names {
            let c = std::ffi::CString::new(name.as_str()).unwrap();
            let p = unsafe { resolve(c.as_ptr()) };
            if name.starts_with("mods_") || name == "init" {
                assert!(p.is_null(), "{name} must not be available to mods");
            } else {
                assert!(!p.is_null(), "{name} is missing from api_table!");
            }
        }
        assert!(unsafe { resolve(c"no_such_fn".as_ptr()) }.is_null());
        assert!(unsafe { resolve(ptr::null()) }.is_null());
    }

    #[test]
    fn resolved_pointer_is_the_function() {
        let p = unsafe { resolve(c"core_panic_count".as_ptr()) };
        assert_eq!(p, crate::panic::core_panic_count as *const c_void);
    }

    #[test]
    fn calls_before_init() {
        assert_eq!(mods_rescan(), ModStatus::NotInitialized);
        let mut list = FFIModsList { ptr: ptr::dangling_mut(), len: 3 };
        assert_eq!(unsafe { mods_get_list(&mut list) }, ModStatus::NotInitialized);
        assert!(list.ptr.is_null() && list.len == 0);
        assert_eq!(unsafe { mods_start(ptr::null()) }, ModStatus::NullPointer);
        assert_eq!(unsafe { mods_get_list(ptr::null_mut()) }, ModStatus::NullPointer);
        assert_eq!(unsafe { mods_add_static(c"x".as_ptr(), ptr::null()) }, ModStatus::NullPointer);
    }
}
