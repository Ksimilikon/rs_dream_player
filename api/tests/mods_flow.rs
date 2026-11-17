//! the mod system end to end through the C ABI: a statically linked mod (as on
//! mobile) that calls the core back through `ModHost::get_api`.

use api::{
    idx::{FFIIdxStatus, FFIStringList, FFITracksList},
    mods::*,
};
use mod_sys::sdk::{Host, Meta, ModEntry};
use std::{
    ffi::{CStr, c_char, c_void},
    ptr,
    sync::{
        Mutex,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
};

/// the status `idx_get_tracks` returned when called from the mod.
static FROM_INIT: AtomicU32 = AtomicU32::new(u32::MAX);
static FROM_ACTION: AtomicU32 = AtomicU32::new(u32::MAX);
static PRESSED: AtomicU32 = AtomicU32::new(0);
static SELECTED: AtomicU64 = AtomicU64::new(u64::MAX);
static HOST: Mutex<Option<Host>> = Mutex::new(None);

type GetTracks = unsafe extern "C" fn(*mut FFITracksList) -> FFIIdxStatus;
type FreeTracks = unsafe extern "C" fn(FFITracksList);

/// calls `idx_get_tracks` of the core the mod runs in.
fn call_core(host: &Host) -> u32 {
    let get = host.get_api(c"idx_get_tracks");
    let free = host.get_api(c"idx_free_tracks_list");
    assert!(!get.is_null() && !free.is_null());
    assert!(host.get_api(c"mods_start").is_null(), "mods_* are hidden from mods");
    let get = unsafe { std::mem::transmute::<*const c_void, GetTracks>(get) };
    let free = unsafe { std::mem::transmute::<*const c_void, FreeTracks>(free) };
    let mut list = FFITracksList { ptr: ptr::null_mut(), len: 0 };
    let status = unsafe { get(&mut list) };
    unsafe { free(list) };
    status as u32
}

unsafe extern "C" fn press(_: *mut c_void, _: u64) -> u32 {
    PRESSED.fetch_add(1, Ordering::SeqCst);
    // core calls from an action must not deadlock
    let host = HOST.lock().unwrap().unwrap();
    FROM_ACTION.store(call_core(&host), Ordering::SeqCst);
    0
}

unsafe extern "C" fn select(_: *mut c_void, i: u64) -> u32 {
    SELECTED.store(i, Ordering::SeqCst);
    0
}

fn leak<T>(v: Vec<T>) -> &'static [T] {
    Box::leak(v.into_boxed_slice())
}

struct Radio;

impl ModEntry for Radio {
    fn hello() -> Meta {
        Meta { description: Some(c"plays radio"), ..Meta::new(c"radio", c"0.3") }
    }

    fn init(host: Host) -> Result<(), ModStatus> {
        FROM_INIT.store(call_core(&host), Ordering::SeqCst);
        host.add_action(UiPlace::SongMenu, "Similar songs", select, ptr::null_mut())?;

        let items = leak(vec![c"Jazz".as_ptr(), c"Rock".as_ptr()]);
        let info = leak(vec![c"/music/jazz.flac".as_ptr()]);
        let row = leak(vec![Element::Text { text: c"left".as_ptr() }, Element::Text { text: c"right".as_ptr() }]);
        let elements = leak(vec![
            Element::Text { text: c"Stations".as_ptr() },
            Element::List { items: items.as_ptr(), len: items.len(), on_select: Some(select), ctx: ptr::null_mut() },
            Element::Button { title: c"Refresh".as_ptr(), action: press, ctx: ptr::null_mut() },
            Element::Box { children: row.as_ptr(), len: row.len(), horizontal: true },
            Element::Info { strings: info.as_ptr(), len: info.len() },
        ]);
        let tab: &'static Tab =
            Box::leak(Box::new(Tab { title: c"Radio".as_ptr(), elements: elements.as_ptr(), len: elements.len() }));
        host.add_tab(tab)?;
        *HOST.lock().unwrap() = Some(host);
        Ok(())
    }

    fn stop() -> Result<(), ModStatus> {
        *HOST.lock().unwrap() = None;
        Ok(())
    }
}

mod_sys::export_mod!(Radio);

static ERRORS: Mutex<Vec<(String, u32, String)>> = Mutex::new(Vec::new());

unsafe extern "C" fn on_error(path: *const c_char, code: u32, msg: *const c_char) {
    let s = |p| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
    ERRORS.lock().unwrap().push((s(path), code, s(msg)));
}

#[test]
fn mods_through_the_c_abi() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = |n: &str| {
        let p = tmp.path().join(n);
        std::fs::create_dir_all(&p).unwrap();
        std::ffi::CString::new(p.to_str().unwrap()).unwrap()
    };
    let (cache, config, data, music) = (dir("cache"), dir("config"), dir("data"), dir("music"));
    match unsafe { api::init(cache.as_ptr(), config.as_ptr(), data.as_ptr(), music.as_ptr(), true) } {
        api::FFIInitStatus::Ok => {}
        api::FFIInitStatus::AudioFailed => {
            eprintln!("no audio output — skipped");
            return;
        }
        e => panic!("init: {e:?}"),
    }
    assert!(tmp.path().join("data/mods").is_dir(), "the mods dir is created on init");
    assert_eq!(mods_rescan(), ModStatus::Ok);

    let id = c"radio";
    assert_eq!(unsafe { mods_add_static(id.as_ptr(), &MOD) }, ModStatus::Ok);
    assert_eq!(unsafe { mods_add_static(id.as_ptr(), &MOD) }, ModStatus::AlreadyAdded);

    // list
    let mut list = FFIModsList { ptr: ptr::null_mut(), len: 0 };
    assert_eq!(unsafe { mods_get_list(&mut list) }, ModStatus::Ok);
    assert_eq!(list.len, 1);
    let m = unsafe { &*list.ptr };
    let s = |p: *mut c_char| unsafe { CStr::from_ptr(p) }.to_str().unwrap().to_owned();
    assert_eq!((s(m.path), s(m.name), s(m.version)), ("radio".into(), "radio".into(), "0.3".into()));
    assert_eq!(s(m.description), "plays radio");
    assert!(m.author.is_null() && m.is_static && m.error == 0);
    assert_eq!(m.state, FFIModState::Stopped);
    unsafe { mods_free_list(list) };

    // nothing while stopped
    let mut count = 7;
    assert_eq!(unsafe { mods_get_tab_count(id.as_ptr(), &mut count) }, ModStatus::Ok);
    assert_eq!(count, 0);

    // start: the mod called the same core from init
    assert_eq!(unsafe { mods_start(id.as_ptr()) }, ModStatus::Ok);
    assert_eq!(FROM_INIT.load(Ordering::SeqCst), FFIIdxStatus::Ok as u32);

    // menu actions
    let mut titles = FFIStringList { ptr: ptr::null_mut(), len: 0 };
    assert_eq!(unsafe { mods_get_actions(id.as_ptr(), UiPlace::SongMenu as u32, &mut titles) }, ModStatus::Ok);
    assert_eq!(titles.len, 1);
    assert_eq!(s(unsafe { *titles.ptr }), "Similar songs");
    unsafe { mods_free_strings(titles) };
    assert_eq!(unsafe { mods_call_action(id.as_ptr(), UiPlace::SongMenu as u32, 0, 99) }, ModStatus::Ok);
    assert_eq!(SELECTED.load(Ordering::SeqCst), 99);
    assert_eq!(unsafe { mods_call_action(id.as_ptr(), UiPlace::Menu as u32, 0, 0) }, ModStatus::InvalidArg);
    assert_eq!(unsafe { mods_call_action(id.as_ptr(), 9, 0, 0) }, ModStatus::InvalidArg);

    // the tab, by reference
    assert_eq!(unsafe { mods_get_tab_count(id.as_ptr(), &mut count) }, ModStatus::Ok);
    assert_eq!(count, 1);
    let mut tab: *const Tab = ptr::null();
    assert_eq!(unsafe { mods_get_tab(id.as_ptr(), 0, &mut tab) }, ModStatus::Ok);
    assert_eq!(unsafe { mods_get_tab(id.as_ptr(), 1, &mut tab) }, ModStatus::InvalidArg);
    assert!(tab.is_null(), "out is reset on error");
    assert_eq!(unsafe { mods_get_tab(id.as_ptr(), 0, &mut tab) }, ModStatus::Ok);
    let tab = unsafe { &*tab };
    assert_eq!(tab.title(), Some(c"Radio"));
    let el = tab.elements();
    assert_eq!(el.len(), 5);
    assert!(matches!(el[0], Element::Text { .. }));
    assert_eq!(el[1].strings().collect::<Vec<_>>(), [c"Jazz", c"Rock"]);
    assert_eq!(el[3].children().len(), 2);
    assert_eq!(el[4].strings().collect::<Vec<_>>(), [c"/music/jazz.flac"]);

    // elements: button calls the core from inside the action
    assert_eq!(unsafe { mods_activate(id.as_ptr(), &el[2], 0) }, ModStatus::Ok);
    assert_eq!(PRESSED.load(Ordering::SeqCst), 1);
    assert_eq!(FROM_ACTION.load(Ordering::SeqCst), FFIIdxStatus::Ok as u32);
    assert_eq!(unsafe { mods_activate(id.as_ptr(), &el[1], 1) }, ModStatus::Ok);
    assert_eq!(SELECTED.load(Ordering::SeqCst), 1);
    assert_eq!(unsafe { mods_activate(id.as_ptr(), &el[1], 2) }, ModStatus::InvalidArg, "index out of range");
    assert_eq!(unsafe { mods_activate(id.as_ptr(), &el[0], 0) }, ModStatus::InvalidArg, "text has no action");

    // a failure reported by the mod reaches the frontend
    assert_eq!(mods_set_error_listener(Some(on_error)), ModStatus::Ok);
    HOST.lock().unwrap().unwrap().report_error(ModStatus::Crashed, "stream lost");
    assert_eq!(*ERRORS.lock().unwrap(), [("radio".into(), ModStatus::Crashed.code(), "stream lost".into())]);
    let mut list = FFIModsList { ptr: ptr::null_mut(), len: 0 };
    assert_eq!(unsafe { mods_get_list(&mut list) }, ModStatus::Ok);
    let m = unsafe { &*list.ptr };
    assert_eq!((m.state, m.error, s(m.error_msg)), (FFIModState::Failed, ModStatus::Crashed.code(), "stream lost".into()));
    unsafe { mods_free_list(list) };

    // stop: the UI is gone
    assert_eq!(mods_stop_all(), ModStatus::Ok);
    assert_eq!(unsafe { mods_get_tab_count(id.as_ptr(), &mut count) }, ModStatus::Ok);
    assert_eq!(count, 0);
    assert_eq!(unsafe { mods_activate(id.as_ptr(), &el[2], 0) }, ModStatus::NotRunning);
    assert_eq!(unsafe { mods_stop(id.as_ptr()) }, ModStatus::NotRunning);

    // restart and remove
    assert_eq!(mods_start_all(), ModStatus::Ok);
    assert_eq!(unsafe { mods_remove(id.as_ptr()) }, ModStatus::Ok);
    assert!(HOST.lock().unwrap().is_none(), "remove stopped the mod");
    assert_eq!(unsafe { mods_start(id.as_ptr()) }, ModStatus::NotFound);
}
