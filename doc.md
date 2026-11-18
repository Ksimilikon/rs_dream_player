# Mods

Enabled by the `modding` feature (`cargo build --features modding`). Details: `mod_sys` crate (`mod_sys/src/lib.rs`).

## For frontends: `mods_*` C ABI (`api/src/mods.rs`)

The core owns the mods; frontends manage them only through `mods_*`:
list / add / remove, start / stop (nothing starts automatically — enabled mods are the frontend's state),
menu actions, tabs (returned by reference into the mod's memory), error listener.

Desktop: dynamic mods are loaded from `<data>/mods` on `init`.
Android / iOS: mods are linked statically into the frontend and registered with `mods_add_static` after `init`.

## For mods

A mod exports three C functions, each returns a `ModStatus` code (`0` = ok):

- `mod_hello(out: *mut RawMeta)` — lightweight check that the mod can run; fills its metadata.
- `mod_init(host: *const ModHost)` — starts the mod (its own threads, if needed), registers menu actions and tabs.
- `mod_stop()` — stops the mod; `Ok` means its runtime is fully shut down and the library may be unloaded.

The whole core C ABI is available through `ModHost::get_api(name)`; a mod must not link the core itself.
Where to keep files: `core_get_dir(kind, out)` (0 cache, 1 config, 2 data, 3 music; free with `idx_free_string`).
To put a downloaded song into the library: `idx_add_tracks`.
Don't use `engine_*` from mods — playback belongs to the frontend; to get a song played, put it into an `Info` element.

Tab elements (`mod_sys::ui::Element`): text, image, input, button, list, box, info, toggle, select.
The mod owns the state of `Toggle` (`on`) and `Select` (`selected`): the frontend calls `mods_activate` with the requested state / index, the mod writes it.
Mod ABI version: 2 (`mod_sys::abi::ABI_VERSION`).

Rust mods implement `mod_sys::sdk::ModEntry` and call `mod_sys::export_mod!`.
