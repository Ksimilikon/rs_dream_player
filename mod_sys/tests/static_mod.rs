//! a mod linked into the test binary and registered with `add_static` — the
//! way mobile frontends use mods.

use mod_sys::{
    Element, ModManager, ModState, ModStatus, Tab, UiPlace,
    sdk::{Host, Meta, ModEntry},
};
use std::{
    ffi::c_void,
    sync::{
        Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

static HOST: Mutex<Option<Host>> = Mutex::new(None);
static ELEMENTS: [Element; 1] = [Element::Text { text: c"hello".as_ptr() }];
static TAB: Tab = Tab { title: c"Main".as_ptr(), elements: &ELEMENTS as *const Element, len: 1 };
static INITS: AtomicUsize = AtomicUsize::new(0);
static LAST_TARGET: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" fn on_song(_ctx: *mut c_void, target: u64) -> u32 {
    LAST_TARGET.store(target, Ordering::SeqCst);
    0
}

struct TestMod;

impl ModEntry for TestMod {
    fn hello() -> Meta {
        Meta { author: Some(c"me"), ..Meta::new(c"test mod", c"1.2.3") }
    }

    fn init(host: Host) -> Result<(), ModStatus> {
        INITS.fetch_add(1, Ordering::SeqCst);
        host.add_action(UiPlace::Menu, "Settings", on_song, std::ptr::null_mut())?;
        host.add_action(UiPlace::SongMenu, "Find lyrics", on_song, std::ptr::null_mut())?;
        host.add_tab(&TAB)?;
        // no resolver installed in this test
        assert!(host.get_api(c"idx_get_tracks").is_null());
        *HOST.lock().unwrap() = Some(host);
        Ok(())
    }

    fn stop() -> Result<(), ModStatus> {
        *HOST.lock().unwrap() = None;
        Ok(())
    }
}

mod_sys::export_mod!(TestMod);

fn host() -> Host {
    HOST.lock().unwrap().expect("mod is running")
}

#[test]
fn static_mod_lifecycle() {
    let mut mm = ModManager::empty();
    mm.add_static("test", MOD).unwrap();
    assert_eq!(mm.add_static("test", MOD), Err(ModStatus::AlreadyAdded));

    let m = mm.get("test").unwrap();
    assert_eq!(m.name(), "test mod");
    assert_eq!(m.meta().version, "1.2.3");
    assert_eq!(m.meta().author.as_deref(), Some("me"));
    assert_eq!(m.meta().description, None);
    assert!(m.is_static());
    assert_eq!(m.state(), ModState::Stopped);
    assert!(m.ui().is_empty());
    assert_eq!(mm.stop("test"), Err(ModStatus::NotRunning));
    assert_eq!(mm.start("nope"), Err(ModStatus::NotFound));

    // start: the UI declared in init appears
    assert!(mm.start_all().is_empty());
    assert_eq!(INITS.load(Ordering::SeqCst), 1);
    assert_eq!(mm.start("test"), Err(ModStatus::AlreadyRunning));
    let m = mm.get("test").unwrap();
    assert_eq!(m.state(), ModState::Running);
    assert_eq!(m.ui().menu()[0].title(), "Settings");
    assert!(m.ui().playlist_menu().is_empty());
    let song = &m.ui().get(UiPlace::SongMenu)[0];
    assert_eq!(song.title(), "Find lyrics");
    song.call(42).unwrap();
    assert_eq!(LAST_TARGET.load(Ordering::SeqCst), 42);

    assert_eq!(m.ui().tab_count(), 1);
    let tab = m.ui().tab(0).unwrap();
    assert_eq!(tab.title(), Some(c"Main"));
    assert!(matches!(tab.elements(), [Element::Text { .. }]));
    assert!(m.ui().tab(1).is_none());

    // the UI is closed after init
    assert_eq!(host().add_tab(&TAB), Err(ModStatus::UiClosed));
    assert_eq!(
        host().add_action(UiPlace::Menu, "late", on_song, std::ptr::null_mut()),
        Err(ModStatus::UiClosed)
    );

    // failure reported from another thread reaches the listener
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = Mutex::new(tx);
    mm.set_error_listener(move |path, status, msg| {
        tx.lock().unwrap().send((path.to_owned(), status, msg.to_owned())).unwrap();
    });
    let h = host();
    std::thread::spawn(move || h.report_error(ModStatus::Crashed, "disk is gone")).join().unwrap();
    let (path, status, msg) = rx.recv().unwrap();
    assert_eq!((path.to_str().unwrap(), status, msg.as_str()), ("test", ModStatus::Crashed, "disk is gone"));
    let m = mm.get("test").unwrap();
    assert_eq!(m.state(), ModState::Failed);
    assert_eq!(m.last_error(), Some((ModStatus::Crashed, "disk is gone".into())));
    // a failed mod must be stopped before restart
    assert_eq!(mm.start("test"), Err(ModStatus::AlreadyRunning));

    // stop, then start again
    assert!(mm.stop_all().is_empty());
    assert_eq!(mm.get("test").unwrap().state(), ModState::Stopped);
    assert!(mm.get("test").unwrap().ui().is_empty());
    assert_eq!(mm.get("test").unwrap().ui().tab_count(), 0);
    mm.start("test").unwrap();
    assert_eq!(INITS.load(Ordering::SeqCst), 2);
    assert_eq!(mm.get("test").unwrap().last_error(), None);

    // remove stops a running mod
    mm.remove("test").unwrap();
    assert!(HOST.lock().unwrap().is_none());
    assert!(mm.mods().is_empty());
}

#[test]
fn missing_dir() {
    assert_eq!(ModManager::new("/definitely/not/here").err(), Some(ModStatus::Io));
}

#[test]
fn status_codes_roundtrip() {
    for s in [ModStatus::Ok, ModStatus::AbiMismatch, ModStatus::Panic, ModStatus::Unknown] {
        assert_eq!(ModStatus::from_code(s.code()), s);
    }
    assert_eq!(ModStatus::from_code(777), ModStatus::Unknown);
    assert_eq!(ModStatus::check(0), Ok(()));
    assert_eq!(ModStatus::check(101), Err(ModStatus::StopFailed));
}

static TOGGLED: AtomicU64 = AtomicU64::new(u64::MAX);
static CHOSEN: AtomicU64 = AtomicU64::new(u64::MAX);

unsafe extern "C" fn on_toggle(_ctx: *mut c_void, target: u64) -> u32 {
    TOGGLED.store(target, Ordering::SeqCst);
    0
}

unsafe extern "C" fn on_choose(_ctx: *mut c_void, target: u64) -> u32 {
    CHOSEN.store(target, Ordering::SeqCst);
    0
}

#[test]
fn toggle_and_select() {
    let toggle = Element::Toggle { title: c"Loud".as_ptr(), on: false, action: on_toggle, ctx: std::ptr::null_mut() };
    assert_eq!(toggle.title(), Some(c"Loud"));
    toggle.activate(1).unwrap();
    assert_eq!(TOGGLED.load(Ordering::SeqCst), 1);
    toggle.activate(0).unwrap();
    assert_eq!(TOGGLED.load(Ordering::SeqCst), 0);
    assert_eq!(toggle.activate(2), Err(ModStatus::InvalidArg));
    assert_eq!(toggle.strings().count(), 0);

    let items = [c"mp3".as_ptr(), c"flac".as_ptr()];
    let select = Element::Select {
        title: c"Format".as_ptr(),
        items: items.as_ptr(),
        len: items.len(),
        selected: 0,
        on_select: on_choose,
        ctx: std::ptr::null_mut(),
    };
    assert_eq!(select.title(), Some(c"Format"));
    assert_eq!(select.strings().collect::<Vec<_>>(), [c"mp3", c"flac"]);
    select.activate(1).unwrap();
    assert_eq!(CHOSEN.load(Ordering::SeqCst), 1);
    assert_eq!(select.activate(2), Err(ModStatus::InvalidArg));

    assert_eq!(Element::Info { strings: std::ptr::null(), len: 0 }.title(), None);
}
