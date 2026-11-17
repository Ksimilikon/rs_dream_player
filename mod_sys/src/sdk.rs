//! The mod side: implement [`ModEntry`] and call [`crate::export_mod!`].
//!
//! ```ignore
//! struct Lyrics;
//!
//! impl mod_sys::sdk::ModEntry for Lyrics {
//!     fn hello() -> Meta {
//!         Meta::new(c"lyrics", c"0.1.0")
//!     }
//!     fn init(host: Host) -> Result<(), ModStatus> {
//!         host.add_action(UiPlace::SongMenu, "Show lyrics", show, std::ptr::null_mut())?;
//!         Ok(())
//!     }
//!     fn stop() -> Result<(), ModStatus> {
//!         Ok(())
//!     }
//! }
//!
//! mod_sys::export_mod!(Lyrics);
//! ```
//!
//! the mod crate is built with `crate-type = ["cdylib", "rlib"]`: `cdylib`
//! for desktop, `rlib` to link it statically into a mobile frontend, which
//! registers `<mod_crate>::MOD` with `ModManager::add_static`.

use crate::{
    ModStatus, Tab, UiPlace,
    abi::{ABI_VERSION, ActionFn, ModHost, RawMeta},
};
use std::{
    ffi::{CStr, CString, c_void},
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
};

/// metadata of a mod (see [`RawMeta`]).
#[derive(Debug, Clone, Copy)]
pub struct Meta {
    pub name: &'static CStr,
    pub version: &'static CStr,
    pub author: Option<&'static CStr>,
    pub description: Option<&'static CStr>,
}

impl Meta {
    pub const fn new(name: &'static CStr, version: &'static CStr) -> Self {
        Self { name, version, author: None, description: None }
    }
}

/// the host as seen by a mod. `Copy`, may be kept (e.g. in a static) to
/// report failures from the mod's own threads.
#[derive(Debug, Clone, Copy)]
pub struct Host(ModHost);

// the host's functions are thread-safe by contract.
unsafe impl Send for Host {}
unsafe impl Sync for Host {}

impl Host {
    /// registers a UI action; only inside [`ModEntry::init`].
    /// `ctx` is never dereferenced by the host, only passed back to `action`.
    #[allow(clippy::not_unsafe_ptr_arg_deref, reason = "ctx is opaque to the host")]
    pub fn add_action(
        &self,
        place: UiPlace,
        title: &str,
        action: ActionFn,
        ctx: *mut c_void,
    ) -> Result<(), ModStatus> {
        let title = CString::new(title).map_err(|_| ModStatus::InvalidArg)?;
        let code = unsafe { (self.0.add_action)(self.0.ctx, place as u32, title.as_ptr(), action, ctx) };
        ModStatus::check(code)
    }

    /// registers a tab; only inside [`ModEntry::init`]. The tab is kept by
    /// reference (see [`crate::ui`]): it must live until `stop`, e.g. in a
    /// static. Returns nothing: ids are the registration order from `0`.
    pub fn add_tab(&self, tab: &'static Tab) -> Result<(), ModStatus> {
        ModStatus::check(unsafe { (self.0.add_tab)(self.0.ctx, tab) })
    }

    /// address of a core C ABI function by name (`c"idx_get_tracks"`), null
    /// if there is none. Cast it to the function's exact signature:
    ///
    /// ```ignore
    /// type GetSeek = unsafe extern "C" fn(*mut u64) -> u32;
    /// let f: GetSeek = unsafe { std::mem::transmute(host.get_api(c"engine_get_seek")) };
    /// ```
    ///
    /// Don't call `engine_*` from mods (see the crate docs).
    pub fn get_api(&self, name: &CStr) -> *const c_void {
        unsafe { (self.0.get_api)(name.as_ptr()) }
    }

    /// reports that the mod has failed; the host marks it failed and tells
    /// the frontend. Must not be called after `stop` returned `Ok`.
    pub fn report_error(&self, status: ModStatus, msg: &str) {
        let msg = CString::new(msg.replace('\0', " ")).unwrap_or_default();
        unsafe { (self.0.report_error)(self.0.ctx, status.code(), msg.as_ptr()) }
    }
}

/// a mod written in Rust. The functions are static: a mod keeps its state in
/// its own statics.
pub trait ModEntry {
    fn hello() -> Meta;
    fn init(host: Host) -> Result<(), ModStatus>;
    fn stop() -> Result<(), ModStatus>;
}

/// generates the entry points of a mod for a type implementing
/// [`sdk::ModEntry`](crate::sdk::ModEntry):
/// - `pub static MOD: ModVTable` — always, for static linking;
/// - `mod_hello` / `mod_init` / `mod_stop` exported symbols — on desktop only,
///   so several statically linked mods don't clash.
#[macro_export]
macro_rules! export_mod {
    ($ty:ty) => {
        /// entry points of this mod for `ModManager::add_static`.
        pub static MOD: $crate::abi::ModVTable = $crate::abi::ModVTable {
            hello: $crate::sdk::__hello::<$ty>,
            init: $crate::sdk::__init::<$ty>,
            stop: $crate::sdk::__stop::<$ty>,
        };

        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn mod_hello(out: *mut $crate::abi::RawMeta) -> u32 {
            unsafe { $crate::sdk::__hello::<$ty>(out) }
        }

        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn mod_init(host: *const $crate::abi::ModHost) -> u32 {
            unsafe { $crate::sdk::__init::<$ty>(host) }
        }

        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn mod_stop() -> u32 {
            unsafe { $crate::sdk::__stop::<$ty>() }
        }
    };
}

/// a panic must not cross `extern "C"` (it aborts the process).
fn guard(f: impl FnOnce() -> Result<(), ModStatus>) -> u32 {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(())) => ModStatus::Ok.code(),
        Ok(Err(e)) => e.code(),
        Err(_) => ModStatus::Panic.code(),
    }
}

fn opt(s: Option<&'static CStr>) -> *const std::ffi::c_char {
    s.map_or(ptr::null(), CStr::as_ptr)
}

#[doc(hidden)]
pub unsafe extern "C" fn __hello<M: ModEntry>(out: *mut RawMeta) -> u32 {
    guard(|| {
        if out.is_null() {
            return Err(ModStatus::InvalidArg);
        }
        let m = M::hello();
        let raw = RawMeta {
            abi: ABI_VERSION,
            name: m.name.as_ptr(),
            version: m.version.as_ptr(),
            author: opt(m.author),
            description: opt(m.description),
        };
        unsafe { out.write(raw) };
        Ok(())
    })
}

#[doc(hidden)]
pub unsafe extern "C" fn __init<M: ModEntry>(host: *const ModHost) -> u32 {
    guard(|| {
        if host.is_null() {
            return Err(ModStatus::InvalidArg);
        }
        let host = unsafe { *host };
        if host.abi != ABI_VERSION {
            return Err(ModStatus::AbiMismatch);
        }
        M::init(Host(host))
    })
}

#[doc(hidden)]
pub unsafe extern "C" fn __stop<M: ModEntry>() -> u32 {
    guard(M::stop)
}
