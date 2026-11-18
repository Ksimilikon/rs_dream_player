//! the directories the core was started with (`init`), for frontends and
//! mods (`core_get_dir`).

use std::ffi::c_char;

use crate::{core, idx::FFIIdxStatus, path_to_c, with_out};

/// directory of the core for [`core_get_dir`]. `repr(u32)`: never renumber,
/// only append.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FFICoreDir {
    Cache = 0,
    Config = 1,
    Data = 2,
    Music = 3,
}

/// one of the directories passed to `init` (`kind` — a [`FFICoreDir`] code)
/// into `out`, as given (not created, not canonicalized). Free with
/// `idx_free_string`. Mods use it to find where to keep their files and
/// where the user's music lives. An unknown `kind` -> `InvalidArgument`.
///
/// # Safety
/// `out` is a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn core_get_dir(kind: u32, out: *mut *mut c_char) -> FFIIdxStatus {
    unsafe {
        with_out(out, std::ptr::null_mut(), || {
            let core = core().ok_or(FFIIdxStatus::NotInitialized)?;
            let dirs = core.get_dirs();
            let dir = match kind {
                k if k == FFICoreDir::Cache as u32 => &dirs.cache,
                k if k == FFICoreDir::Config as u32 => &dirs.config,
                k if k == FFICoreDir::Data as u32 => &dirs.data,
                k if k == FFICoreDir::Music as u32 => &dirs.music_dir,
                _ => return Err(FFIIdxStatus::InvalidArgument),
            };
            match path_to_c(dir) {
                p if p.is_null() => Err(FFIIdxStatus::InvalidUtf8),
                p => Ok(p),
            }
        })
    }
}
