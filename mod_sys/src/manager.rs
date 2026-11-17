use crate::{
    ModStatus, ModUIDesc, Tab, UiAction, UiPlace,
    abi::{ABI_VERSION, ActionFn, ApiResolver, ModHost, ModVTable, RawMeta},
};
use std::{
    ffi::{CStr, c_char, c_void},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock},
};

#[cfg(not(any(target_os = "android", target_os = "ios")))]
type Library = libloading::Library;

/// called when a mod reports a failure: path of the mod, status, reason.
/// Runs on the mod's thread.
type ErrorListener = dyn Fn(&Path, ModStatus, &str) + Send + Sync;
type ListenerSlot = Arc<RwLock<Option<Box<ErrorListener>>>>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModState {
    Stopped,
    Running,
    /// the mod reported a failure; it has to be stopped before it can be
    /// started again.
    Failed,
}

/// metadata of a mod, copied from `mod_hello`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModMeta {
    pub name: String,
    pub version: String,
    pub author: Option<String>,
    pub description: Option<String>,
}

/// a file in the mods directory that could not be loaded as a mod.
#[derive(Debug, Clone)]
pub struct LoadFailure {
    pub path: PathBuf,
    pub status: ModStatus,
    pub reason: String,
}

/// state reachable from the mod through `ModHost::ctx` (possibly from the
/// mod's threads).
struct Shared {
    path: PathBuf,
    state: Mutex<ModState>,
    last_error: Mutex<Option<(ModStatus, String)>>,
    /// `Some` only while `init` runs: the actions the mod registers.
    building: Mutex<Option<ModUIDesc>>,
    listener: ListenerSlot,
}

/// one registered mod.
pub struct Mod {
    meta: ModMeta,
    vt: ModVTable,
    shared: Arc<Shared>,
    ui: ModUIDesc,
    is_static: bool,
    // the last field: dropped after everything that points into the library.
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    lib: Option<Library>,
}

impl Mod {
    /// identifier of the mod: the file path (desktop) or the id given to
    /// `add_static`.
    pub fn path(&self) -> &Path {
        &self.shared.path
    }

    pub fn meta(&self) -> &ModMeta {
        &self.meta
    }

    pub fn name(&self) -> &str {
        &self.meta.name
    }

    pub fn state(&self) -> ModState {
        *lock(&self.shared.state)
    }

    /// the last failure reported by the mod (cleared on start).
    pub fn last_error(&self) -> Option<(ModStatus, String)> {
        lock(&self.shared.last_error).clone()
    }

    /// actions of the mod; empty while it is stopped.
    pub fn ui(&self) -> &ModUIDesc {
        &self.ui
    }

    pub fn is_static(&self) -> bool {
        self.is_static
    }

    fn start(&mut self, get_api: ApiResolver) -> Result<(), ModStatus> {
        match self.state() {
            ModState::Stopped => {}
            ModState::Running | ModState::Failed => return Err(ModStatus::AlreadyRunning),
        }
        *lock(&self.shared.last_error) = None;
        *lock(&self.shared.building) = Some(ModUIDesc::default());
        // set before `init`: a failure reported during `init` wins.
        *lock(&self.shared.state) = ModState::Running;

        let host = ModHost {
            abi: ABI_VERSION,
            ctx: Arc::as_ptr(&self.shared).cast_mut().cast(),
            add_action: host_add_action,
            add_tab: host_add_tab,
            report_error: host_report_error,
            get_api,
        };
        // no lock is held here: the mod calls back into `Shared`.
        let res = ModStatus::check(unsafe { (self.vt.init)(&host) });
        let ui = lock(&self.shared.building).take().unwrap_or_default();

        match res {
            Ok(()) => {
                self.ui = ui;
                Ok(())
            }
            Err(e) => {
                // by contract a failed `init` leaves nothing running.
                *lock(&self.shared.state) = ModState::Stopped;
                Err(e)
            }
        }
    }

    fn stop(&mut self) -> Result<(), ModStatus> {
        if self.state() == ModState::Stopped {
            return Err(ModStatus::NotRunning);
        }
        ModStatus::check(unsafe { (self.vt.stop)() })?;
        self.ui = ModUIDesc::default();
        *lock(&self.shared.state) = ModState::Stopped;
        Ok(())
    }
}

impl Drop for Mod {
    fn drop(&mut self) {
        if self.state() == ModState::Stopped || self.stop().is_ok() {
            return;
        }
        // the mod refused to stop: its code may still run, so neither the
        // library nor `Shared` (its `ctx`) may be freed — leak both.
        std::mem::forget(Arc::clone(&self.shared));
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        std::mem::forget(self.lib.take());
    }
}

impl std::fmt::Debug for Mod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mod")
            .field("path", &self.path())
            .field("meta", &self.meta)
            .field("state", &self.state())
            .field("is_static", &self.is_static)
            .finish_non_exhaustive()
    }
}

/// holds the mods and controls them.
pub struct ModManager {
    dir: Option<PathBuf>,
    mods: Vec<Mod>,
    skipped: Vec<LoadFailure>,
    listener: ListenerSlot,
    get_api: ApiResolver,
}

impl Default for ModManager {
    fn default() -> Self {
        Self::empty()
    }
}

impl ModManager {
    /// a manager without a directory: mods are added with [`Self::add`] /
    /// [`Self::add_static`].
    pub fn empty() -> Self {
        Self {
            dir: None,
            mods: Vec::new(),
            skipped: Vec::new(),
            listener: Arc::default(),
            get_api: no_api,
        }
    }

    /// scans `dir` and loads every dynamic library in it. Files that are not
    /// mods are skipped, see [`Self::skipped`]. On android / ios there is no
    /// dynamic loading: the manager starts empty.
    pub fn new(dir: impl Into<PathBuf>) -> Result<Self, ModStatus> {
        let mut m = Self::empty();
        m.dir = Some(dir.into());
        m.rescan()?;
        Ok(m)
    }

    /// loads the files of the directory that are not registered yet; running
    /// mods are not touched. Returns the files that could not be loaded.
    pub fn rescan(&mut self) -> Result<&[LoadFailure], ModStatus> {
        self.skipped.clear();
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        if let Some(dir) = &self.dir {
            let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
                .map_err(|_| ModStatus::Io)?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == std::env::consts::DLL_EXTENSION))
                .collect();
            files.sort();
            for path in files {
                match self.load(&path) {
                    Ok(()) | Err((ModStatus::AlreadyAdded, _)) => {}
                    Err((status, reason)) => self.skipped.push(LoadFailure { path, status, reason }),
                }
            }
        }
        Ok(&self.skipped)
    }

    /// files of the last scan that could not be loaded.
    pub fn skipped(&self) -> &[LoadFailure] {
        &self.skipped
    }

    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// loads one mod from a dynamic library. Unsupported on android / ios.
    pub fn add(&mut self, path: impl AsRef<Path>) -> Result<(), ModStatus> {
        self.load(path.as_ref()).map_err(|(s, _)| s)
    }

    /// registers a statically linked mod (`<mod_crate>::MOD`) under `id`.
    pub fn add_static(&mut self, id: impl Into<PathBuf>, vt: ModVTable) -> Result<(), ModStatus> {
        let id = id.into();
        if self.position(&id).is_some() {
            return Err(ModStatus::AlreadyAdded);
        }
        let meta = hello(&vt).map_err(|(s, _)| s)?;
        self.push(id, meta, vt, true, #[cfg(not(any(target_os = "android", target_os = "ios")))] None);
        Ok(())
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn load(&mut self, path: &Path) -> Result<(), (ModStatus, String)> {
        let path = path.canonicalize().map_err(|e| (ModStatus::NotFound, e.to_string()))?;
        if self.position(&path).is_some() {
            return Err((ModStatus::AlreadyAdded, String::new()));
        }
        // SAFETY: loading a library runs its initializers — mods are trusted.
        let lib = unsafe { Library::new(&path) }.map_err(|e| (ModStatus::LoadFailed, e.to_string()))?;
        let sym = |name: &CStr| (ModStatus::SymbolMissing, format!("{} not found", name.to_string_lossy()));
        // SAFETY: the signatures are the mod ABI; the pointers are kept only
        // together with `lib`.
        let vt = unsafe {
            ModVTable {
                hello: *lib.get(crate::abi::SYM_HELLO).map_err(|_| sym(crate::abi::SYM_HELLO))?,
                init: *lib.get(crate::abi::SYM_INIT).map_err(|_| sym(crate::abi::SYM_INIT))?,
                stop: *lib.get(crate::abi::SYM_STOP).map_err(|_| sym(crate::abi::SYM_STOP))?,
            }
        };
        let meta = hello(&vt)?;
        self.push(path, meta, vt, false, Some(lib));
        Ok(())
    }

    #[cfg(any(target_os = "android", target_os = "ios"))]
    fn load(&mut self, _path: &Path) -> Result<(), (ModStatus, String)> {
        Err((ModStatus::Unsupported, "dynamic mods are not supported on this platform".into()))
    }

    fn push(
        &mut self,
        path: PathBuf,
        meta: ModMeta,
        vt: ModVTable,
        is_static: bool,
        #[cfg(not(any(target_os = "android", target_os = "ios")))] lib: Option<Library>,
    ) {
        let shared = Arc::new(Shared {
            path,
            state: Mutex::new(ModState::Stopped),
            last_error: Mutex::new(None),
            building: Mutex::new(None),
            listener: Arc::clone(&self.listener),
        });
        self.mods.push(Mod {
            meta,
            vt,
            shared,
            ui: ModUIDesc::default(),
            is_static,
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            lib,
        });
    }

    /// stops (if needed) and unloads a mod. If it refuses to stop, it stays.
    pub fn remove(&mut self, path: impl AsRef<Path>) -> Result<(), ModStatus> {
        let i = self.position(path.as_ref()).ok_or(ModStatus::NotFound)?;
        let m = &mut self.mods[i];
        if m.state() != ModState::Stopped {
            m.stop()?;
        }
        self.mods.remove(i);
        Ok(())
    }

    pub fn mods(&self) -> &[Mod] {
        &self.mods
    }

    pub fn get(&self, path: impl AsRef<Path>) -> Option<&Mod> {
        self.position(path.as_ref()).map(|i| &self.mods[i])
    }

    pub fn start(&mut self, path: impl AsRef<Path>) -> Result<(), ModStatus> {
        let get_api = self.get_api;
        self.get_mut(path.as_ref())?.start(get_api)
    }

    pub fn stop(&mut self, path: impl AsRef<Path>) -> Result<(), ModStatus> {
        self.get_mut(path.as_ref())?.stop()
    }

    /// starts every stopped mod; returns the ones that failed.
    pub fn start_all(&mut self) -> Vec<(PathBuf, ModStatus)> {
        let get_api = self.get_api;
        self.mods
            .iter_mut()
            .filter(|m| m.state() == ModState::Stopped)
            .filter_map(|m| m.start(get_api).err().map(|e| (m.path().to_owned(), e)))
            .collect()
    }

    /// stops every running / failed mod; returns the ones that refused.
    pub fn stop_all(&mut self) -> Vec<(PathBuf, ModStatus)> {
        self.mods
            .iter_mut()
            .filter(|m| m.state() != ModState::Stopped)
            .filter_map(|m| m.stop().err().map(|e| (m.path().to_owned(), e)))
            .collect()
    }

    /// sets the callback for failures reported by mods (see
    /// [`crate::abi::ModHost::report_error`]). Runs on the mod's thread.
    pub fn set_error_listener(&self, f: impl Fn(&Path, ModStatus, &str) + Send + Sync + 'static) {
        *self.listener.write().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(f));
    }

    /// sets how mods reach the core C ABI ([`ModHost::get_api`]); applies to
    /// mods started afterwards. Without it every lookup returns null.
    pub fn set_api_resolver(&mut self, f: ApiResolver) {
        self.get_api = f;
    }

    fn position(&self, path: &Path) -> Option<usize> {
        self.mods.iter().position(|m| m.path() == path)
    }

    fn get_mut(&mut self, path: &Path) -> Result<&mut Mod, ModStatus> {
        let i = self.position(path).ok_or(ModStatus::NotFound)?;
        Ok(&mut self.mods[i])
    }
}

impl Drop for ModManager {
    fn drop(&mut self) {
        // stop in reverse order of loading; `Mod::drop` handles refusals.
        while let Some(m) = self.mods.pop() {
            drop(m);
        }
    }
}

impl std::fmt::Debug for ModManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModManager").field("dir", &self.dir).field("mods", &self.mods).finish_non_exhaustive()
    }
}

/// `null` → `Ok(None)`, invalid UTF-8 → `Err`.
unsafe fn copy_str(p: *const c_char) -> Result<Option<String>, ()> {
    if p.is_null() {
        return Ok(None);
    }
    unsafe { CStr::from_ptr(p) }.to_str().map(|s| Some(s.to_owned())).map_err(|_| ())
}

fn hello(vt: &ModVTable) -> Result<ModMeta, (ModStatus, String)> {
    let mut raw = RawMeta::empty();
    ModStatus::check(unsafe { (vt.hello)(&mut raw) }).map_err(|e| (e, "mod_hello failed".into()))?;
    if raw.abi != ABI_VERSION {
        return Err((ModStatus::AbiMismatch, format!("mod abi {}, host abi {ABI_VERSION}", raw.abi)));
    }
    let bad = |what: &str| (ModStatus::InvalidMeta, format!("invalid {what}"));
    // SAFETY: by contract the strings stay valid until the next call into
    // the mod; they are copied here.
    unsafe {
        Ok(ModMeta {
            name: copy_str(raw.name).map_err(|_| bad("name"))?.ok_or_else(|| bad("name"))?,
            version: copy_str(raw.version).map_err(|_| bad("version"))?.unwrap_or_default(),
            author: copy_str(raw.author).map_err(|_| bad("author"))?,
            description: copy_str(raw.description).map_err(|_| bad("description"))?,
        })
    }
}

unsafe extern "C" fn host_add_action(
    ctx: *mut c_void,
    place: u32,
    title: *const c_char,
    action: ActionFn,
    action_ctx: *mut c_void,
) -> u32 {
    let r = catch_unwind(AssertUnwindSafe(|| -> Result<(), ModStatus> {
        // SAFETY: `ctx` is `Arc::as_ptr` of a live `Shared` (see `ModHost`).
        let shared = unsafe { &*ctx.cast::<Shared>() };
        let place = UiPlace::from_code(place).ok_or(ModStatus::InvalidArg)?;
        let title = unsafe { copy_str(title) }.ok().flatten().ok_or(ModStatus::InvalidArg)?;
        let mut building = lock(&shared.building);
        let ui = building.as_mut().ok_or(ModStatus::UiClosed)?;
        ui.push(place, UiAction::new(title, action, action_ctx));
        Ok(())
    }));
    match r {
        Ok(Ok(())) => ModStatus::Ok.code(),
        Ok(Err(e)) => e.code(),
        Err(_) => ModStatus::Panic.code(),
    }
}

unsafe extern "C" fn host_add_tab(ctx: *mut c_void, tab: *const Tab) -> u32 {
    let r = catch_unwind(AssertUnwindSafe(|| -> Result<(), ModStatus> {
        // SAFETY: see `host_add_action`.
        let shared = unsafe { &*ctx.cast::<Shared>() };
        if tab.is_null() {
            return Err(ModStatus::NullPointer);
        }
        lock(&shared.building).as_mut().ok_or(ModStatus::UiClosed)?.push_tab(tab)
    }));
    match r {
        Ok(Ok(())) => ModStatus::Ok.code(),
        Ok(Err(e)) => e.code(),
        Err(_) => ModStatus::Panic.code(),
    }
}

/// the resolver until [`ModManager::set_api_resolver`] is called.
unsafe extern "C" fn no_api(_name: *const c_char) -> *const c_void {
    std::ptr::null()
}

unsafe extern "C" fn host_report_error(ctx: *mut c_void, code: u32, msg: *const c_char) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: see `host_add_action`.
        let shared = unsafe { &*ctx.cast::<Shared>() };
        let status = match ModStatus::from_code(code) {
            ModStatus::Ok => ModStatus::Crashed,
            s => s,
        };
        let msg = if msg.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(msg) }.to_string_lossy().into_owned()
        };
        *lock(&shared.state) = ModState::Failed;
        *lock(&shared.last_error) = Some((status, msg.clone()));
        if let Some(f) = shared.listener.read().unwrap_or_else(PoisonError::into_inner).as_ref() {
            f(&shared.path, status, &msg);
        }
    }));
}
