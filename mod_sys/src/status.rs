use std::fmt;

/// every error of the mod system: of the host, of the mods and of the
/// `mods_*` C ABI. Crosses the ABI as a plain `u32` (`0` = ok); discriminants
/// are part of the ABI — never renumber, only append.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModStatus {
    Ok = 0,

    // host
    /// the path does not exist / no mod with this path is registered.
    NotFound = 1,
    /// the dynamic library could not be loaded.
    LoadFailed = 2,
    /// the library lacks one of `mod_hello` / `mod_init` / `mod_stop`.
    SymbolMissing = 3,
    /// the mod was built against another ABI version.
    AbiMismatch = 4,
    /// `hello` returned no name or non-UTF-8 strings.
    InvalidMeta = 5,
    /// a mod with this path is already registered.
    AlreadyAdded = 6,
    /// the mod is running (or failed and was not stopped yet).
    AlreadyRunning = 7,
    /// the mod is not running.
    NotRunning = 8,
    /// UI can be added only during `init`.
    UiClosed = 9,
    /// a null / non-UTF-8 string, an unknown UI place, an index out of
    /// range, an element without an action, etc.
    InvalidArg = 10,
    /// the operation is not available on this platform (dynamic loading on
    /// android / ios).
    Unsupported = 11,
    /// the mods directory could not be read.
    Io = 12,
    /// a required pointer (argument or out-parameter) is null.
    NullPointer = 13,
    /// the core `init` hasn't succeeded yet.
    NotInitialized = 14,

    // mod
    InitFailed = 100,
    StopFailed = 101,
    ActionFailed = 102,
    /// the mod reported it has crashed.
    Crashed = 103,
    /// a panic was caught at the ABI boundary.
    Panic = 104,

    /// a code the host does not know.
    Unknown = u32::MAX,
}

impl ModStatus {
    pub const fn code(self) -> u32 {
        self as u32
    }

    /// unknown codes become [`ModStatus::Unknown`].
    pub const fn from_code(code: u32) -> Self {
        use ModStatus::*;
        match code {
            0 => Ok,
            1 => NotFound,
            2 => LoadFailed,
            3 => SymbolMissing,
            4 => AbiMismatch,
            5 => InvalidMeta,
            6 => AlreadyAdded,
            7 => AlreadyRunning,
            8 => NotRunning,
            9 => UiClosed,
            10 => InvalidArg,
            11 => Unsupported,
            12 => Io,
            13 => NullPointer,
            14 => NotInitialized,
            100 => InitFailed,
            101 => StopFailed,
            102 => ActionFailed,
            103 => Crashed,
            104 => Panic,
            _ => Unknown,
        }
    }

    /// `0` → `Ok(())`, anything else → `Err(status)`.
    pub const fn check(code: u32) -> Result<(), ModStatus> {
        match Self::from_code(code) {
            ModStatus::Ok => Ok(()),
            e => Err(e),
        }
    }
}

impl fmt::Display for ModStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl std::error::Error for ModStatus {}
