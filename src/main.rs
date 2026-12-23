//! limoniter-retro: a libretro frontend with no window of its own. Limoniter starts it, one for each machine it
//! shows, and draws the pictures it makes in Limoniter's own window.
//!
//! Copyright (C) 2026 Jolyon Ralph. This program is free software: you can redistribute it and/or modify it
//! under the terms of the GNU General Public License as published by the Free Software Foundation, either
//! version 3 of the License, or (at your option) any later version. See LICENSE.
//!
//! Started as `limoniter-retro --core CORE --frames FILE [--system DIR] [--saves DIR] [--game FILE]
//! [--option KEY=VALUE]... [--silent]`. Pictures go into FILE (laid out as frames.rs says). The control protocol
//! is JSON, one object a line:
//!
//! - Commands on stdin, each with an optional `id` that's given back in its reply:
//!   `{"cmd":"load","path":…}`, `unload`, `reset`, `pause`, `resume`, `{"cmd":"step","frames":n}` (while paused),
//!   `{"cmd":"joypad","port":p,"buttons":mask}` (bit n is libretro's joypad button n),
//!   `{"cmd":"key","code":c,"down":true,"character":u,"modifiers":m}` (libretro key codes),
//!   `{"cmd":"mouse","dx":x,"dy":y,"buttons":b}` (1 left, 2 right, 4 middle), `{"cmd":"device","port":p,"device":d}`,
//!   `{"cmd":"option","key":…,"value":…}`, `options`, `{"cmd":"mute","on":true}`,
//!   `{"cmd":"save_state","path":…}`, `{"cmd":"load_state","path":…}`, `regions`,
//!   `{"cmd":"read_memory","region":"system_ram","offset":o,"length":n}` (answered with `data` in hex),
//!   `{"cmd":"write_memory","region":…,"offset":o,"data":hex}`, `quit`,
//!   and since 0.1.3 `{"cmd":"pads","on":true}` (game controllers read and told of, as pads.rs says; answered with
//!   the pads there now, each as a `pad` event) and `fake_pad` (for tests, see pads.rs).
//! - On stdout: `{"event":"ready",…}` once the core is going (its name, version, the machine's geometry and fps,
//!   memory regions, options), a reply to every command `{"id":…,"ok":true,…}` or `{"id":…,"ok":false,"error":…}`,
//!   and events: `geometry` when the picture's size changes, `message` for the core's messages, `shutdown`.
//! - On stderr: the core's log, and the helper's own.
//!
//! Since 0.1.4 it changes disks, for cores that give libretro's disk control interface (PUAE, VICE, Hatari, Fuse
//! and others, with a list of disks from an `.m3u`): `disks` (answered with `count`, `index`, `ejected`, `ext` and
//! `images`, each with its `path` and `label` where the core gives them), `{"cmd":"eject","on":true}`,
//! `{"cmd":"disk_index","index":n}` (with the drive open), `{"cmd":"insert_disk","index":n}` (opens the drive, picks
//! the image and closes it again, as swapping a disk is), and `{"cmd":"add_disk","path":…,"insert":true}` (adds an
//! image to the core's list, and puts it in if asked; answered with its `added` index). `--disk-index N` starts with
//! image N of the game's list. The ready event says `"can_swap":true`, and it and the reply to load say
//! `disk_control` (whether the core gave the interface).
//!
//! `limoniter-retro --pads-only` runs no core: it only reads game controllers, for Limoniter's own built-in
//! machines. Its ready event says `"pads_only":true`, it takes `pads`, `fake_pad` and `quit`, and it sends the pad
//! events from the start.

mod audio;
mod frames;
mod libretro;
mod pads;

use libretro as lr;
use serde_json::{json, Value};
use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

const PROTOCOL: u32 = 1;
/// The biggest piece of memory one read_memory command answers with.
const MOST_READ: usize = 1 << 20;
/// How many key codes are kept track of (libretro's go up to about 330).
const KEYS: usize = 1024;

/// A piece of the machine's memory, as the core's memory map describes it: where it is in the core (as a number,
/// so the shared state can be sent between threads), where it is in the machine's address space, how long it
/// is, and whether it can be written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MapPiece {
    at: usize,
    start: usize,
    len: usize,
    constant: bool,
}

/// The name of the region made from the core's memory map: the machine's memory by its own addresses.
const MEMORY_MAP: &str = "memory_map";

/// One of the core's options: its key, what it's called, the values it can have, and the one it has.
struct CoreOption {
    key: String,
    description: String,
    values: Vec<String>,
    value: CString,
}

/// What the core's callbacks need. The callbacks have no way of being handed anything, so it lives in a
/// static, and the main thread never holds its lock while calling into the core.
struct Shared {
    pixel_format: i32,
    frames: Option<frames::FrameWriter>,
    frame_error: Option<String>,
    av: lr::SystemAvInfo,
    av_changed: bool,
    joypads: [u16; 8],
    keys: Vec<bool>,
    mouse_pending: (i32, i32),
    mouse_frame: (i32, i32),
    mouse_buttons: u8,
    samples: Vec<i16>,
    keyboard: Option<lr::KeyboardEventFn>,
    frame_time: Option<lr::FrameTimeFn>,
    options: Vec<CoreOption>,
    overrides: Vec<(String, CString)>,
    options_updated: bool,
    system_dir: CString,
    save_dir: CString,
    core_path: CString,
    support_no_game: bool,
    descriptors: Vec<Value>,
    shutdown: bool,
    messages: Vec<String>,
    memory_map: Vec<MapPiece>,
    /// The core's disk control interface, if it gave one, and whether it's the extended one.
    disk_control: Option<lr::DiskControl>,
    disk_ext: bool,
}

static SHARED: Mutex<Option<Shared>> = Mutex::new(None);

fn shared() -> MutexGuard<'static, Option<Shared>> {
    SHARED.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Runs `f` with the shared state, if it's there.
fn with<T: Default>(f: impl FnOnce(&mut Shared) -> T) -> T {
    shared().as_mut().map(f).unwrap_or_default()
}

fn text(pointer: *const c_char) -> String {
    if pointer.is_null() {
        String::new()
    } else {
        // SAFETY: the core hands over NUL-terminated strings.
        unsafe { CStr::from_ptr(pointer) }.to_string_lossy().into_owned()
    }
}

extern "C" {
    /// In src/log.c: formats a log message and passes it to limoniter_retro_log_line.
    fn limoniter_retro_log(level: c_int, format: *const c_char, ...);
}

#[no_mangle]
pub extern "C" fn limoniter_retro_log_line(level: c_int, line: *const c_char) {
    let level = ["debug", "info", "warning", "error"].get(level as usize).copied().unwrap_or("log");
    let line = text(line);
    eprintln!("[core {level}] {}", line.trim_end());
}

/// Parses SET_VARIABLES' "Description; first|second|third".
fn parse_option(key: &str, value: &str) -> CoreOption {
    let (description, values) = value.split_once("; ").unwrap_or((key, value));
    let values: Vec<String> = values.split('|').map(str::to_string).collect();
    let first = values.first().cloned().unwrap_or_default();
    CoreOption { key: key.to_string(), description: description.to_string(), values, value: CString::new(first).unwrap_or_default() }
}

unsafe fn set_path(data: *mut c_void, path: &CString) -> bool {
    if data.is_null() {
        return false;
    }
    *(data as *mut *const c_char) = path.as_ptr();
    true
}

unsafe extern "C" fn environment(cmd: c_uint, data: *mut c_void) -> bool {
    let cmd = cmd & !(lr::ENVIRONMENT_EXPERIMENTAL | lr::ENVIRONMENT_PRIVATE);
    let mut guard = shared();
    let Some(state) = guard.as_mut() else { return false };
    match cmd {
        lr::ENV_GET_CAN_DUPE => {
            if data.is_null() {
                return false;
            }
            *(data as *mut bool) = true;
            true
        }
        lr::ENV_SET_MESSAGE => {
            if let Some(message) = (data as *const lr::Message).as_ref() {
                state.messages.push(text(message.msg));
            }
            true
        }
        lr::ENV_SHUTDOWN => {
            state.shutdown = true;
            true
        }
        lr::ENV_SET_PERFORMANCE_LEVEL | lr::ENV_SET_CONTROLLER_INFO | lr::ENV_SET_SUPPORT_ACHIEVEMENTS | lr::ENV_SET_SERIALIZATION_QUIRKS | lr::ENV_SET_CORE_OPTIONS_DISPLAY => true,
        lr::ENV_GET_SYSTEM_DIRECTORY => set_path(data, &state.system_dir),
        lr::ENV_GET_SAVE_DIRECTORY => set_path(data, &state.save_dir),
        lr::ENV_GET_CORE_ASSETS_DIRECTORY => set_path(data, &state.system_dir),
        lr::ENV_GET_LIBRETRO_PATH => set_path(data, &state.core_path),
        lr::ENV_SET_PIXEL_FORMAT => {
            let Some(&format) = (data as *const i32).as_ref() else { return false };
            if !(0..=2).contains(&format) {
                return false;
            }
            state.pixel_format = format;
            true
        }
        lr::ENV_SET_INPUT_DESCRIPTORS => {
            state.descriptors.clear();
            let mut at = data as *const lr::InputDescriptor;
            while let Some(descriptor) = at.as_ref() {
                if descriptor.description.is_null() {
                    break;
                }
                state.descriptors.push(json!({"port": descriptor.port, "device": descriptor.device, "index": descriptor.index, "id": descriptor.id, "description": text(descriptor.description)}));
                at = at.add(1);
            }
            true
        }
        lr::ENV_SET_KEYBOARD_CALLBACK => {
            let Some(callback) = (data as *const lr::KeyboardCallback).as_ref() else { return false };
            state.keyboard = callback.callback;
            true
        }
        lr::ENV_SET_FRAME_TIME_CALLBACK => {
            let Some(callback) = (data as *const lr::FrameTimeCallback).as_ref() else { return false };
            state.frame_time = callback.callback;
            true
        }
        lr::ENV_SET_VARIABLES => {
            state.options.clear();
            let mut at = data as *const lr::Variable;
            while let Some(variable) = at.as_ref() {
                if variable.key.is_null() {
                    break;
                }
                let mut option = parse_option(&text(variable.key), &text(variable.value));
                if let Some((_, value)) = state.overrides.iter().find(|(key, _)| *key == option.key) {
                    option.value = value.clone();
                }
                state.options.push(option);
                at = at.add(1);
            }
            true
        }
        lr::ENV_GET_VARIABLE => {
            let Some(variable) = (data as *mut lr::Variable).as_mut() else { return false };
            let key = text(variable.key);
            if let Some(option) = state.options.iter().find(|option| option.key == key) {
                variable.value = option.value.as_ptr();
                true
            } else if let Some((_, value)) = state.overrides.iter().find(|(k, _)| *k == key) {
                variable.value = value.as_ptr();
                true
            } else {
                variable.value = std::ptr::null();
                false
            }
        }
        lr::ENV_GET_VARIABLE_UPDATE => {
            if data.is_null() {
                return false;
            }
            *(data as *mut bool) = std::mem::take(&mut state.options_updated);
            true
        }
        lr::ENV_SET_SUPPORT_NO_GAME => {
            state.support_no_game = (data as *const bool).as_ref().copied().unwrap_or(false);
            true
        }
        lr::ENV_GET_INPUT_DEVICE_CAPABILITIES => {
            if data.is_null() {
                return false;
            }
            *(data as *mut u64) = (1 << lr::DEVICE_JOYPAD) | (1 << lr::DEVICE_MOUSE) | (1 << lr::DEVICE_KEYBOARD) | (1 << lr::DEVICE_ANALOG);
            true
        }
        lr::ENV_GET_LOG_INTERFACE => {
            let Some(callback) = (data as *mut lr::LogCallback).as_mut() else { return false };
            callback.log = limoniter_retro_log as *const c_void;
            true
        }
        lr::ENV_SET_SYSTEM_AV_INFO => {
            let Some(av) = (data as *const lr::SystemAvInfo).as_ref() else { return false };
            state.av = *av;
            state.av_changed = true;
            true
        }
        lr::ENV_SET_MEMORY_MAPS => {
            let Some(map) = (data as *const lr::MemoryMap).as_ref() else { return false };
            state.memory_map.clear();
            for n in 0..map.num_descriptors as usize {
                let descriptor = &*map.descriptors.add(n);
                // Only plain pieces, at one place each: one mirrored by its select bits has no length of its own.
                if descriptor.ptr.is_null() || descriptor.len == 0 {
                    continue;
                }
                state.memory_map.push(MapPiece { at: descriptor.ptr as usize + descriptor.offset, start: descriptor.start, len: descriptor.len, constant: descriptor.flags & lr::MEMDESC_CONST != 0 });
            }
            true
        }
        lr::ENV_SET_GEOMETRY => {
            let Some(geometry) = (data as *const lr::GameGeometry).as_ref() else { return false };
            state.av.geometry = *geometry;
            state.av_changed = true;
            true
        }
        lr::ENV_GET_LANGUAGE => {
            if data.is_null() {
                return false;
            }
            *(data as *mut c_uint) = 0;
            true
        }
        lr::ENV_GET_AUDIO_VIDEO_ENABLE => {
            if data.is_null() {
                return false;
            }
            *(data as *mut c_int) = 3;
            true
        }
        lr::ENV_GET_INPUT_BITMASKS => true,
        lr::ENV_GET_DISK_CONTROL_INTERFACE_VERSION => {
            // Version 1: the extended interface, with labels and the image to start with, is understood.
            if data.is_null() {
                return false;
            }
            *(data as *mut c_uint) = 1;
            true
        }
        lr::ENV_SET_DISK_CONTROL_INTERFACE => {
            let Some(basic) = (data as *const lr::DiskControlBasic).as_ref() else { return false };
            state.disk_control = Some(lr::DiskControl::from_basic(basic));
            state.disk_ext = false;
            true
        }
        lr::ENV_SET_DISK_CONTROL_EXT_INTERFACE => {
            let Some(control) = (data as *const lr::DiskControl).as_ref() else { return false };
            state.disk_control = Some(*control);
            state.disk_ext = true;
            true
        }
        lr::ENV_GET_CORE_OPTIONS_VERSION => {
            // Version 0: the core gives its options the old way, as SET_VARIABLES, which is all this frontend reads.
            if data.is_null() {
                return false;
            }
            *(data as *mut c_uint) = 0;
            true
        }
        _ => {
            if std::env::var_os("LIMONITER_RETRO_TRACE").is_some() {
                eprintln!("limoniter-retro: the core asked for environment call {cmd}, which isn't supported");
            }
            false
        }
    }
}

unsafe extern "C" fn video_refresh(data: *const c_void, width: c_uint, height: c_uint, pitch: usize) {
    if data.is_null() || width == 0 || height == 0 {
        // A repeat of the last frame: there's nothing new to show.
        return;
    }
    let mut guard = shared();
    let Some(state) = guard.as_mut() else { return };
    let format = state.pixel_format;
    let (width, height) = (width as usize, height as usize);
    let row_bytes = width * frames::pixel_bytes(format);
    let Some(writer) = state.frames.as_mut() else { return };
    let result = writer.write(width, height, |buffer| {
        for y in 0..height {
            // SAFETY: the core's picture is height rows of pitch bytes.
            let row = std::slice::from_raw_parts((data as *const u8).add(y * pitch), row_bytes);
            frames::convert_row(format, row, &mut buffer[y * width * 4..(y + 1) * width * 4]);
        }
    });
    if let Err(error) = result {
        state.frame_error = Some(error.to_string());
    }
}

unsafe extern "C" fn audio_sample(left: i16, right: i16) {
    with(|state| state.samples.extend_from_slice(&[left, right]));
}

unsafe extern "C" fn audio_sample_batch(data: *const i16, frames: usize) -> usize {
    if data.is_null() {
        return 0;
    }
    let samples = std::slice::from_raw_parts(data, frames * 2);
    with(|state| state.samples.extend_from_slice(samples));
    frames
}

unsafe extern "C" fn input_poll() {
    with(|state| state.mouse_frame = std::mem::take(&mut state.mouse_pending));
}

unsafe extern "C" fn input_state(port: c_uint, device: c_uint, _index: c_uint, id: c_uint) -> i16 {
    with(|state| match device & lr::DEVICE_MASK {
        lr::DEVICE_JOYPAD => {
            let buttons = state.joypads.get(port as usize).copied().unwrap_or(0);
            if id == lr::JOYPAD_MASK {
                buttons as i16
            } else {
                i16::from(id < 16 && buttons & (1 << id) != 0)
            }
        }
        lr::DEVICE_KEYBOARD => i16::from(state.keys.get(id as usize).copied().unwrap_or(false)),
        lr::DEVICE_MOUSE if port == 0 => match id {
            lr::MOUSE_X => state.mouse_frame.0.clamp(-32768, 32767) as i16,
            lr::MOUSE_Y => state.mouse_frame.1.clamp(-32768, 32767) as i16,
            lr::MOUSE_LEFT => i16::from(state.mouse_buttons & 1 != 0),
            lr::MOUSE_RIGHT => i16::from(state.mouse_buttons & 2 != 0),
            lr::MOUSE_MIDDLE => i16::from(state.mouse_buttons & 4 != 0),
            _ => 0,
        },
        _ => 0,
    })
}

/// The core's functions.
struct Core {
    _library: libloading::Library,
    deinit: unsafe extern "C" fn(),
    get_system_av_info: unsafe extern "C" fn(*mut lr::SystemAvInfo),
    set_controller_port_device: unsafe extern "C" fn(c_uint, c_uint),
    reset: unsafe extern "C" fn(),
    run: unsafe extern "C" fn(),
    serialize_size: unsafe extern "C" fn() -> usize,
    serialize: unsafe extern "C" fn(*mut c_void, usize) -> bool,
    unserialize: unsafe extern "C" fn(*const c_void, usize) -> bool,
    load_game: unsafe extern "C" fn(*const lr::GameInfo) -> bool,
    unload_game: unsafe extern "C" fn(),
    get_memory_data: unsafe extern "C" fn(c_uint) -> *mut c_void,
    get_memory_size: unsafe extern "C" fn(c_uint) -> usize,
    name: String,
    version: String,
    extensions: String,
    need_fullpath: bool,
}

impl Core {
    /// Loads the core and starts it, with the environment handed over first as libretro asks.
    fn open(path: &Path) -> Result<Core, String> {
        // SAFETY: loading a libretro core runs its initialisers, which is what's wanted.
        let library = unsafe { libloading::Library::new(path) }.map_err(|e| format!("The core {} couldn't be loaded: {e}", path.display()))?;
        macro_rules! get {
            ($name:literal, $type:ty) => {
                // SAFETY: the symbol has this type in libretro's API.
                *unsafe { library.get::<$type>(concat!($name, "\0").as_bytes()) }.map_err(|e| format!("{} isn't a libretro core: it has no {} ({e}).", path.display(), $name))?
            };
        }
        let api_version = get!("retro_api_version", unsafe extern "C" fn() -> c_uint);
        // SAFETY: as all the calls into the core below, these are its API's functions, called in the order it
        // documents.
        let api = unsafe { api_version() };
        if api != lr::API_VERSION {
            return Err(format!("The core uses libretro API version {api}, and only version 1 is understood."));
        }
        let set_environment = get!("retro_set_environment", unsafe extern "C" fn(lr::EnvironmentFn));
        let set_video_refresh = get!("retro_set_video_refresh", unsafe extern "C" fn(lr::VideoRefreshFn));
        let set_audio_sample = get!("retro_set_audio_sample", unsafe extern "C" fn(lr::AudioSampleFn));
        let set_audio_sample_batch = get!("retro_set_audio_sample_batch", unsafe extern "C" fn(lr::AudioSampleBatchFn));
        let set_input_poll = get!("retro_set_input_poll", unsafe extern "C" fn(lr::InputPollFn));
        let set_input_state = get!("retro_set_input_state", unsafe extern "C" fn(lr::InputStateFn));
        let init = get!("retro_init", unsafe extern "C" fn());
        let get_system_info = get!("retro_get_system_info", unsafe extern "C" fn(*mut lr::SystemInfo));
        let mut core = Core {
            deinit: get!("retro_deinit", unsafe extern "C" fn()),
            get_system_av_info: get!("retro_get_system_av_info", unsafe extern "C" fn(*mut lr::SystemAvInfo)),
            set_controller_port_device: get!("retro_set_controller_port_device", unsafe extern "C" fn(c_uint, c_uint)),
            reset: get!("retro_reset", unsafe extern "C" fn()),
            run: get!("retro_run", unsafe extern "C" fn()),
            serialize_size: get!("retro_serialize_size", unsafe extern "C" fn() -> usize),
            serialize: get!("retro_serialize", unsafe extern "C" fn(*mut c_void, usize) -> bool),
            unserialize: get!("retro_unserialize", unsafe extern "C" fn(*const c_void, usize) -> bool),
            load_game: get!("retro_load_game", unsafe extern "C" fn(*const lr::GameInfo) -> bool),
            unload_game: get!("retro_unload_game", unsafe extern "C" fn()),
            get_memory_data: get!("retro_get_memory_data", unsafe extern "C" fn(c_uint) -> *mut c_void),
            get_memory_size: get!("retro_get_memory_size", unsafe extern "C" fn(c_uint) -> usize),
            name: String::new(),
            version: String::new(),
            extensions: String::new(),
            need_fullpath: false,
            _library: library,
        };
        unsafe {
            let mut info = lr::SystemInfo { library_name: std::ptr::null(), library_version: std::ptr::null(), valid_extensions: std::ptr::null(), need_fullpath: false, block_extract: false };
            get_system_info(&mut info);
            core.name = text(info.library_name);
            core.version = text(info.library_version);
            core.extensions = text(info.valid_extensions);
            core.need_fullpath = info.need_fullpath;
            set_environment(environment);
            init();
            set_video_refresh(video_refresh);
            set_audio_sample(audio_sample);
            set_audio_sample_batch(audio_sample_batch);
            set_input_poll(input_poll);
            set_input_state(input_state);
        }
        Ok(core)
    }

    fn av_info(&self) -> lr::SystemAvInfo {
        let mut av = lr::SystemAvInfo::default();
        unsafe { (self.get_system_av_info)(&mut av) };
        av
    }

    /// The memory regions the core lets be seen, with their sizes.
    fn regions(&self) -> Vec<(&'static str, c_uint, usize)> {
        [("save_ram", lr::MEMORY_SAVE_RAM), ("rtc", lr::MEMORY_RTC), ("system_ram", lr::MEMORY_SYSTEM_RAM), ("video_ram", lr::MEMORY_VIDEO_RAM)]
            .into_iter()
            .filter_map(|(name, id)| {
                let size = unsafe { (self.get_memory_size)(id) };
                let data = unsafe { (self.get_memory_data)(id) };
                (size > 0 && !data.is_null()).then_some((name, id, size))
            })
            .collect()
    }

    fn region(&self, name: &str) -> Result<&'static mut [u8], String> {
        let (_, id, size) = self.regions().into_iter().find(|(n, _, _)| *n == name).ok_or_else(|| format!("The core has no memory region called {name}."))?;
        // SAFETY: the core says it has size bytes there, for as long as the game is loaded; the slice is used and
        // dropped before anything else runs the core.
        Ok(unsafe { std::slice::from_raw_parts_mut((self.get_memory_data)(id) as *mut u8, size) })
    }
}

/// The piece of the memory map an address is in.
fn piece_at(pieces: &[MapPiece], address: usize) -> Option<&MapPiece> {
    pieces.iter().find(|piece| (piece.start..piece.start + piece.len).contains(&address))
}

/// Memory by the machine's addresses, through the core's memory map; addresses in no piece read as 0.
fn read_mapped(pieces: &[MapPiece], offset: usize, length: usize) -> Option<Vec<u8>> {
    let end = pieces.iter().map(|piece| piece.start + piece.len).max()?;
    if offset >= end {
        return None;
    }
    Some(
        (offset..(offset + length).min(end))
            .map(|address| {
                // SAFETY: the core said its memory is there, for as long as the game is loaded.
                piece_at(pieces, address).map_or(0, |piece| unsafe { *((piece.at + address - piece.start) as *const u8) })
            })
            .collect(),
    )
}

/// Writes memory by the machine's addresses, through the core's memory map: never into ROM or where there's nothing.
fn write_mapped(pieces: &[MapPiece], offset: usize, bytes: &[u8]) -> Result<(), String> {
    for address in offset..offset + bytes.len() {
        match piece_at(pieces, address) {
            Some(piece) if !piece.constant => {}
            Some(_) => return Err(format!("{address:#x} is ROM, which can't be written.")),
            None => return Err(format!("There's no memory at {address:#x}.")),
        }
    }
    for (n, byte) in bytes.iter().enumerate() {
        if let Some(piece) = piece_at(pieces, offset + n) {
            // SAFETY: as in read_mapped, and checked above to be writable.
            unsafe { *((piece.at + offset + n - piece.start) as *mut u8) = *byte };
        }
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 15)] as char);
    }
    out
}

fn unhex(text: &str) -> Result<Vec<u8>, String> {
    if !text.len().is_multiple_of(2) {
        return Err("The data must be an even number of hex digits.".into());
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(text.get(at..at + 2).unwrap_or("x"), 16).map_err(|_| "The data isn't hex.".to_string()))
        .collect()
}

struct Options {
    core: PathBuf,
    frames: PathBuf,
    system: PathBuf,
    saves: PathBuf,
    game: Option<PathBuf>,
    overrides: Vec<(String, String)>,
    silent: bool,
    pads_only: bool,
    /// The image of the game's list of disks to start with.
    disk_index: Option<u32>,
}

fn parse_arguments(mut arguments: impl Iterator<Item = String>) -> Result<Options, String> {
    let (mut core, mut frames, mut system, mut saves, mut game, mut overrides, mut silent, mut pads_only, mut disk_index) = (None, None, None, None, None, Vec::new(), false, false, None);
    while let Some(argument) = arguments.next() {
        let mut value = || arguments.next().ok_or_else(|| format!("{argument} needs a value after it."));
        match argument.as_str() {
            "--core" => core = Some(PathBuf::from(value()?)),
            "--frames" => frames = Some(PathBuf::from(value()?)),
            "--system" => system = Some(PathBuf::from(value()?)),
            "--saves" => saves = Some(PathBuf::from(value()?)),
            "--game" => game = Some(PathBuf::from(value()?)),
            "--option" => {
                let pair = value()?;
                let (key, value) = pair.split_once('=').ok_or("--option is given as KEY=VALUE.")?;
                overrides.push((key.to_string(), value.to_string()));
            }
            "--disk-index" => disk_index = Some(value()?.parse::<u32>().map_err(|_| "--disk-index is a number, counting from 0.".to_string())?),
            "--silent" => silent = true,
            "--pads-only" => pads_only = true,
            "--version" => {
                eprintln!("limoniter-retro {} (protocol {PROTOCOL})", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "--help" | "-h" => {
                eprintln!("limoniter-retro --core CORE --frames FILE [--system DIR] [--saves DIR] [--game FILE] [--option KEY=VALUE]... [--disk-index N] [--silent]\nlimoniter-retro --pads-only\nRuns a libretro core with no window, for Limoniter, or only reads game controllers. It's controlled by JSON lines on stdin.");
                std::process::exit(0);
            }
            other => return Err(format!("{other} isn't something limoniter-retro understands.")),
        }
    }
    if pads_only {
        return Ok(Options { core: PathBuf::new(), frames: PathBuf::new(), system: PathBuf::new(), saves: PathBuf::new(), game: None, overrides, silent, pads_only, disk_index });
    }
    let core = core.ok_or("Which core to run is given with --core.")?;
    let frames = frames.ok_or("The frame file is given with --frames.")?;
    let beside = frames.parent().map(Path::to_path_buf).unwrap_or_default();
    Ok(Options { system: system.unwrap_or_else(|| beside.clone()), saves: saves.unwrap_or(beside), core, frames, game, overrides, silent, pads_only, disk_index })
}

/// Where the protocol's answers go: stdout, kept for them alone. On Unix-like systems whatever the core prints
/// to stdout is sent to stderr instead, so it can't get mixed up with the answers.
fn protocol_output() -> Box<dyn Write + Send> {
    #[cfg(unix)]
    {
        use std::os::fd::FromRawFd;
        // SAFETY: plain descriptor juggling on this process's own stdout and stderr.
        unsafe {
            let kept = libc::dup(1);
            if kept >= 0 && libc::dup2(2, 1) >= 0 {
                return Box::new(std::fs::File::from_raw_fd(kept));
            }
        }
    }
    Box::new(std::io::stdout())
}

struct Frontend {
    core: Core,
    out: Box<dyn Write + Send>,
    audio: audio::Audio,
    loaded: bool,
    game_data: Option<Vec<u8>>,
    paused: bool,
    quit: bool,
    /// The game controllers, once Limoniter has asked for them.
    pads: Option<pads::Pads>,
    /// The disk to put in once the machine has run a frame, for a core that can't be told before it starts.
    initial_disk: Option<u32>,
}

impl Frontend {
    fn send(&mut self, value: Value) {
        send(&mut self.out, value);
    }

    /// Tells Limoniter what the pads have done, if they're being read.
    fn poll_pads(&mut self) {
        if let Some(pads) = self.pads.as_mut() {
            for event in pads.poll() {
                send(&mut self.out, event);
            }
        }
    }

    fn geometry(&self) -> Value {
        let av = with(|state| Some(state.av)).unwrap_or_default();
        let geometry = av.geometry;
        let aspect = if geometry.aspect_ratio > 0.0 {
            f64::from(geometry.aspect_ratio)
        } else if geometry.base_height > 0 {
            f64::from(geometry.base_width) / f64::from(geometry.base_height)
        } else {
            4.0 / 3.0
        };
        json!({
            "width": geometry.base_width, "height": geometry.base_height,
            "max_width": geometry.max_width, "max_height": geometry.max_height,
            "aspect": aspect, "fps": av.timing.fps, "sample_rate": av.timing.sample_rate,
        })
    }

    fn regions(&self) -> Value {
        if !self.loaded {
            return json!([]);
        }
        let mut regions: Vec<Value> = self.core.regions().into_iter().map(|(name, _, size)| json!({"name": name, "size": size})).collect();
        let mapped = with(|state| state.memory_map.iter().map(|piece| piece.start + piece.len).max());
        if let Some(size) = mapped {
            regions.push(json!({"name": MEMORY_MAP, "size": size}));
        }
        Value::Array(regions)
    }

    fn options(&self) -> Value {
        Value::Array(with(|state| {
            state.options.iter().map(|option| json!({"key": option.key, "description": option.description, "values": option.values, "value": option.value.to_string_lossy()})).collect()
        }))
    }

    /// The machine as it is now, for the ready event and the reply to load.
    fn describe(&self) -> Value {
        let mut value = self.geometry();
        let (descriptors, support_no_game) = with(|state| (state.descriptors.clone(), state.support_no_game));
        value["loaded"] = json!(self.loaded);
        value["regions"] = self.regions();
        value["options"] = self.options();
        value["descriptors"] = Value::Array(descriptors);
        value["support_no_game"] = json!(support_no_game);
        value["disk_control"] = json!(with(|state| state.disk_control.is_some()));
        value
    }

    /// The core's disk control interface, or why there's none.
    fn disk_control(&self) -> Result<lr::DiskControl, String> {
        with(|state| state.disk_control).ok_or_else(|| "The core can't change disks: it has no disk control interface.".to_string())
    }

    /// The core's disks: how many, which is in, whether the drive is open, and each one's path and label where the
    /// core says them.
    fn disks(&self) -> Result<Value, String> {
        let control = self.disk_control()?;
        let ext = with(|state| state.disk_ext);
        // SAFETY: the core's own functions, as its disk control interface gave them, called with no lock held.
        let count = control.get_num_images.map_or(0, |f| unsafe { f() });
        let index = control.get_image_index.map_or(0, |f| unsafe { f() });
        let ejected = control.get_eject_state.is_some_and(|f| unsafe { f() });
        let read = |get: Option<unsafe extern "C" fn(c_uint, *mut c_char, usize) -> bool>, n: c_uint| -> Option<String> {
            let get = get?;
            let mut buffer = vec![0 as c_char; 4096];
            // SAFETY: the buffer is as long as the core is told, and it writes a NUL-terminated string into it.
            unsafe { get(n, buffer.as_mut_ptr(), buffer.len()) }.then(|| text(buffer.as_ptr()))
        };
        let images: Vec<Value> = (0..count).map(|n| json!({"path": read(control.get_image_path, n), "label": read(control.get_image_label, n)})).collect();
        Ok(json!({"count": count, "index": index, "ejected": ejected, "ext": ext, "images": images}))
    }

    /// Opens or closes the drive.
    fn eject(control: &lr::DiskControl, on: bool) -> Result<(), String> {
        let set = control.set_eject_state.ok_or("The core can't open its drive.")?;
        if !unsafe { set(on) } {
            return Err(if on { "The core couldn't open its drive." } else { "The core couldn't close its drive." }.into());
        }
        Ok(())
    }

    /// Puts image `index` of the core's list in: the drive opened, the image picked, the drive closed.
    fn insert_disk(&self, index: u32) -> Result<(), String> {
        let control = self.disk_control()?;
        let count = control.get_num_images.map_or(0, |f| unsafe { f() });
        if index >= count {
            return Err(format!("The core has {count} disks, so there's no disk {index} (they count from 0)."));
        }
        let was_open = control.get_eject_state.is_some_and(|f| unsafe { f() });
        if !was_open {
            Frontend::eject(&control, true)?;
        }
        let picked = control.set_image_index.is_some_and(|f| unsafe { f(index) });
        // The drive's closed again whatever happened, so the machine isn't left with no disk.
        let closed = Frontend::eject(&control, false);
        if !picked {
            return Err(format!("The core wouldn't put disk {index} in."));
        }
        closed
    }

    /// Adds an image to the end of the core's list, giving its index.
    fn add_disk(&self, path: &str) -> Result<u32, String> {
        let control = self.disk_control()?;
        let (Some(add), Some(replace), Some(count)) = (control.add_image_index, control.replace_image_index, control.get_num_images) else {
            return Err("The core can't add disks to its list.".into());
        };
        let c_path = CString::new(path).map_err(|_| "The file's name can't be handed to the core.".to_string())?;
        if !unsafe { add() } {
            return Err("The core's list of disks is full.".into());
        }
        let index = unsafe { count() }.saturating_sub(1);
        // As RetroArch does, the core's given the path alone, and reads the image itself.
        let info = lr::GameInfo { path: c_path.as_ptr(), data: std::ptr::null(), size: 0, meta: std::ptr::null() };
        if !unsafe { replace(index, &info) } {
            return Err(format!("The core couldn't take {path}."));
        }
        Ok(index)
    }

    /// Tells the core which image of the game's list to start with, before the game's loaded. A core that can't be
    /// told has the disk put in once it's run a frame.
    fn tell_initial_disk(&mut self, path: &CString) {
        let Some(index) = self.initial_disk else { return };
        let told = with(|state| state.disk_control).and_then(|c| c.set_initial_image).is_some_and(|f| unsafe { f(index, path.as_ptr()) });
        if told {
            self.initial_disk = None;
        }
    }

    /// Puts the disk to start with in, for a core that couldn't be told before it started.
    fn initial_disk_late(&mut self) {
        let Some(index) = self.initial_disk.take() else { return };
        let Ok(control) = self.disk_control() else { return };
        if control.get_image_index.map_or(0, |f| unsafe { f() }) != index {
            if let Err(error) = self.insert_disk(index) {
                eprintln!("limoniter-retro: the disk to start with couldn't be put in: {error}");
            }
        }
    }

    fn take_av(&mut self) {
        let av = with(|state| std::mem::take(&mut state.av_changed).then_some(state.av));
        if let Some(av) = av {
            self.audio.set_rate(av.timing.sample_rate);
            let mut event = self.geometry();
            event["event"] = json!("geometry");
            self.send(event);
        }
    }

    fn unload(&mut self) {
        // The memory map goes with the game: the core gives a new one with the next.
        with(|state| state.memory_map.clear());
        if self.loaded {
            unsafe { (self.core.unload_game)() };
            self.loaded = false;
            self.game_data = None;
        }
    }

    fn load(&mut self, path: &Path) -> Result<(), String> {
        self.unload();
        let c_path = CString::new(path.to_string_lossy().as_bytes()).map_err(|_| "The file's name can't be handed to the core.".to_string())?;
        self.tell_initial_disk(&c_path);
        self.game_data = if self.core.need_fullpath { None } else { Some(std::fs::read(path).map_err(|e| format!("{} couldn't be read: {e}", path.display()))?) };
        let info = lr::GameInfo {
            path: c_path.as_ptr(),
            data: self.game_data.as_ref().map_or(std::ptr::null(), |data| data.as_ptr() as *const c_void),
            size: self.game_data.as_ref().map_or(0, Vec::len),
            meta: std::ptr::null(),
        };
        if !unsafe { (self.core.load_game)(&info) } {
            self.game_data = None;
            return Err(format!("The core couldn't load {}.", path.display()));
        }
        self.loaded = true;
        self.after_load();
        Ok(())
    }

    /// Starts with no game, for cores that can.
    fn load_nothing(&mut self) {
        if with(|state| state.support_no_game) {
            self.loaded = unsafe { (self.core.load_game)(std::ptr::null()) };
            if self.loaded {
                self.after_load();
            }
        }
    }

    fn after_load(&mut self) {
        let av = self.core.av_info();
        with(|state| {
            state.av = av;
            state.av_changed = false;
        });
        self.audio.set_rate(av.timing.sample_rate);
    }

    fn run_frame(&mut self) {
        // A core that asks how long each frame is runs its machine for just that: ep128emu's stands still without it.
        // It's always a whole frame, as a frame here is, however late or early it's run.
        let (frame_time, fps) = with(|state| (state.frame_time, state.av.timing.fps));
        if let Some(callback) = frame_time {
            let fps = if fps > 0.0 { fps } else { 60.0 };
            unsafe { callback((1_000_000.0 / fps).round() as i64) };
        }
        unsafe { (self.core.run)() };
        self.initial_disk_late();
        let (samples, messages, error, shutdown) = with(|state| (std::mem::take(&mut state.samples), std::mem::take(&mut state.messages), state.frame_error.take(), state.shutdown));
        self.audio.push(&samples);
        for message in messages {
            self.send(json!({"event": "message", "text": message}));
        }
        if let Some(error) = error {
            eprintln!("limoniter-retro: the frame file couldn't be written: {error}");
        }
        self.take_av();
        if shutdown {
            self.send(json!({"event": "shutdown"}));
            self.quit = true;
        }
    }

    /// Carries out one command, returning what goes in its reply.
    fn command(&mut self, command: &Value) -> Result<Value, String> {
        let name = command["cmd"].as_str().ok_or("A command needs a \"cmd\".")?;
        let number = |field: &str| command[field].as_u64().ok_or_else(|| format!("{name} needs a number for \"{field}\"."));
        let string = |field: &str| command[field].as_str().ok_or_else(|| format!("{name} needs \"{field}\"."));
        let ok = json!({});
        match name {
            "load" => {
                self.load(Path::new(string("path")?))?;
                Ok(self.describe())
            }
            "unload" => {
                self.unload();
                Ok(ok)
            }
            "reset" => {
                unsafe { (self.core.reset)() };
                Ok(ok)
            }
            "pause" => {
                self.paused = true;
                self.audio.clear();
                Ok(ok)
            }
            "resume" => {
                self.paused = false;
                Ok(ok)
            }
            "step" => {
                if !self.loaded {
                    return Err("There's nothing loaded to run.".into());
                }
                for _ in 0..command["frames"].as_u64().unwrap_or(1).min(10_000) {
                    self.run_frame();
                }
                Ok(json!({"frame": with(|state| state.frames.as_ref().map(frames::FrameWriter::frame))}))
            }
            "joypad" => {
                let port = number("port")? as usize;
                let buttons = number("buttons")? as u16;
                with(|state| state.joypads.get_mut(port).map(|pad| *pad = buttons)).ok_or("There are only eight joypad ports.")?;
                Ok(ok)
            }
            "key" => {
                let code = number("code")? as usize;
                let down = command["down"].as_bool().ok_or("key needs \"down\", true or false.")?;
                let character = command["character"].as_u64().unwrap_or(0) as u32;
                let modifiers = command["modifiers"].as_u64().unwrap_or(0) as u16;
                if code >= KEYS {
                    return Err(format!("{code} isn't a libretro key code."));
                }
                let callback = with(|state| {
                    state.keys[code] = down;
                    state.keyboard
                });
                if let Some(callback) = callback {
                    unsafe { callback(down, code as c_uint, character, modifiers) };
                }
                Ok(ok)
            }
            "mouse" => {
                let dx = command["dx"].as_i64().unwrap_or(0) as i32;
                let dy = command["dy"].as_i64().unwrap_or(0) as i32;
                let buttons = command["buttons"].as_u64().map(|b| b as u8);
                with(|state| {
                    state.mouse_pending.0 += dx;
                    state.mouse_pending.1 += dy;
                    if let Some(buttons) = buttons {
                        state.mouse_buttons = buttons;
                    }
                });
                Ok(ok)
            }
            "device" => {
                unsafe { (self.core.set_controller_port_device)(number("port")? as c_uint, number("device")? as c_uint) };
                Ok(ok)
            }
            "option" => {
                let key = string("key")?.to_string();
                let value = CString::new(string("value")?).map_err(|_| "An option's value can't have a NUL in it.".to_string())?;
                with(|state| {
                    if let Some(option) = state.options.iter_mut().find(|option| option.key == key) {
                        option.value = value.clone();
                    }
                    state.overrides.retain(|(k, _)| *k != key);
                    state.overrides.push((key, value));
                    state.options_updated = true;
                });
                Ok(ok)
            }
            "options" => Ok(json!({"options": self.options()})),
            "mute" => {
                self.audio.muted = command["on"].as_bool().unwrap_or(true);
                self.audio.clear();
                Ok(ok)
            }
            "regions" => Ok(json!({"regions": self.regions()})),
            "save_state" => {
                let path = string("path")?;
                let size = unsafe { (self.core.serialize_size)() };
                if size == 0 {
                    return Err("The core can't save its state (or can't yet).".into());
                }
                let mut state = vec![0u8; size];
                if !unsafe { (self.core.serialize)(state.as_mut_ptr() as *mut c_void, size) } {
                    return Err("The core couldn't save its state.".into());
                }
                std::fs::write(path, &state).map_err(|e| format!("The state couldn't be written to {path}: {e}"))?;
                Ok(json!({"size": size}))
            }
            "load_state" => {
                let path = string("path")?;
                let state = std::fs::read(path).map_err(|e| format!("The state couldn't be read from {path}: {e}"))?;
                if !unsafe { (self.core.unserialize)(state.as_ptr() as *const c_void, state.len()) } {
                    return Err("The core couldn't load that state: it may be from another core or version.".into());
                }
                Ok(ok)
            }
            "read_memory" if command["region"] == MEMORY_MAP => {
                let offset = number("offset")? as usize;
                let length = (number("length")? as usize).min(MOST_READ);
                let pieces = with(|state| state.memory_map.clone());
                let bytes = read_mapped(&pieces, offset, length).ok_or("The core has no memory map, or that's past its end.")?;
                Ok(json!({"offset": offset, "data": hex(&bytes)}))
            }
            "write_memory" if command["region"] == MEMORY_MAP => {
                let offset = number("offset")? as usize;
                let bytes = unhex(string("data")?)?;
                let pieces = with(|state| state.memory_map.clone());
                write_mapped(&pieces, offset, &bytes)?;
                Ok(ok)
            }
            "read_memory" => {
                if !self.loaded {
                    return Err("There's nothing loaded, so there's no memory to read.".into());
                }
                let region = self.core.region(string("region")?)?;
                let offset = number("offset")? as usize;
                let length = (number("length")? as usize).min(MOST_READ);
                let end = offset.saturating_add(length).min(region.len());
                let bytes = region.get(offset..end).ok_or_else(|| format!("The region is only {} bytes long.", region.len()))?;
                Ok(json!({"offset": offset, "data": hex(bytes)}))
            }
            "write_memory" => {
                if !self.loaded {
                    return Err("There's nothing loaded, so there's no memory to write.".into());
                }
                let region = self.core.region(string("region")?)?;
                let offset = number("offset")? as usize;
                let bytes = unhex(string("data")?)?;
                let length = region.len();
                let target = region.get_mut(offset..offset.saturating_add(bytes.len())).ok_or_else(|| format!("That goes past the end of the region, which is {length} bytes long."))?;
                target.copy_from_slice(&bytes);
                Ok(ok)
            }
            "quit" => {
                self.quit = true;
                Ok(ok)
            }
            "disks" => self.disks(),
            "eject" => {
                Frontend::eject(&self.disk_control()?, command["on"].as_bool().unwrap_or(true))?;
                self.disks()
            }
            "disk_index" => {
                let index = number("index")? as u32;
                let control = self.disk_control()?;
                if !control.set_image_index.is_some_and(|f| unsafe { f(index) }) {
                    return Err(format!("The core wouldn't pick disk {index}."));
                }
                self.disks()
            }
            "insert_disk" => {
                self.insert_disk(number("index")? as u32)?;
                self.disks()
            }
            "add_disk" => {
                let added = self.add_disk(string("path")?)?;
                if command["insert"].as_bool() == Some(true) {
                    self.insert_disk(added)?;
                }
                let mut value = self.disks()?;
                value["added"] = json!(added);
                Ok(value)
            }
            "pads" | "fake_pad" => pads_command(&mut self.pads, command),
            other => Err(format!("\"{other}\" isn't a command limoniter-retro knows.")),
        }
    }

    fn line(&mut self, line: &str) {
        if line.trim().is_empty() {
            return;
        }
        let (id, result) = match serde_json::from_str::<Value>(line) {
            Ok(command) => (command.get("id").cloned().unwrap_or(Value::Null), self.command(&command)),
            Err(error) => (Value::Null, Err(format!("That command isn't JSON: {error}"))),
        };
        let reply = match result {
            Ok(mut value) => {
                if !value.is_object() {
                    value = json!({});
                }
                value["ok"] = json!(true);
                value["id"] = id;
                value
            }
            Err(error) => json!({"id": id, "ok": false, "error": error}),
        };
        self.send(reply);
    }
}

/// Writes one line of the protocol. If Limoniter has gone, there's no one to tell.
fn send(out: &mut Box<dyn Write + Send>, value: Value) {
    let mut line = value.to_string();
    line.push('\n');
    let _ = out.write_all(line.as_bytes()).and_then(|()| out.flush());
}

/// The commands about pads, the same with a core or without: `pads` switches reading them on or off (answered with
/// those there now), and `fake_pad` moves a pad that isn't there.
fn pads_command(pads: &mut Option<pads::Pads>, command: &Value) -> Result<Value, String> {
    if command["cmd"] == "fake_pad" {
        pads.as_mut().ok_or("Pads aren't being read: send pads first.")?.fake(command)?;
        return Ok(json!({}));
    }
    if command["on"].as_bool() == Some(false) {
        *pads = None;
        return Ok(json!({"pads": []}));
    }
    let pads = pads.get_or_insert_with(pads::Pads::open);
    // Those already there are told of in the reply (what they were doing meanwhile isn't); any found later come as
    // events.
    pads.poll();
    Ok(json!({"pads": pads.describe(), "source": pads.source_name(), "problem": pads.problem}))
}

/// Only the pads, with no core: for Limoniter's built-in machines.
fn pads_only(mut out: Box<dyn Write + Send>) {
    let mut pads = Some(pads::Pads::open());
    let (source, problem) = pads.as_ref().map(|p| (p.source_name(), p.problem.clone())).unwrap_or_default();
    send(&mut out, json!({"event": "ready", "protocol": PROTOCOL, "helper": env!("CARGO_PKG_VERSION"), "pads_only": true, "source": source, "problem": problem}));
    let (sender, commands) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    loop {
        if let Some(pads) = pads.as_mut() {
            for event in pads.poll() {
                send(&mut out, event);
            }
        }
        match commands.recv_timeout(Duration::from_millis(8)) {
            Ok(line) if line.trim().is_empty() => {}
            Ok(line) => {
                let command = serde_json::from_str::<Value>(&line).map_err(|error| format!("That command isn't JSON: {error}"));
                let id = command.as_ref().ok().and_then(|c| c.get("id").cloned()).unwrap_or(Value::Null);
                let result = command.and_then(|command| match command["cmd"].as_str() {
                    Some("quit") => Err(String::new()),
                    Some("pads" | "fake_pad") => pads_command(&mut pads, &command),
                    _ => Err("Only pads, fake_pad and quit are known with --pads-only.".into()),
                });
                match result {
                    Err(error) if error.is_empty() => {
                        send(&mut out, json!({"id": id, "ok": true}));
                        return;
                    }
                    Ok(mut value) => {
                        value["ok"] = json!(true);
                        value["id"] = id;
                        send(&mut out, value);
                    }
                    Err(error) => send(&mut out, json!({"id": id, "ok": false, "error": error})),
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn fail(out: &mut Box<dyn Write + Send>, error: String) -> ! {
    eprintln!("limoniter-retro: {error}");
    let _ = writeln!(out, "{}", json!({"event": "error", "error": error}));
    let _ = out.flush();
    std::process::exit(1);
}

fn main() {
    let options = match parse_arguments(std::env::args().skip(1)) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("limoniter-retro: {error}");
            std::process::exit(2);
        }
    };
    let mut out = protocol_output();
    if options.pads_only {
        pads_only(out);
        return;
    }
    let writer = match frames::FrameWriter::create(&options.frames, frames::MOST_PIXELS) {
        Ok(writer) => writer,
        Err(error) => fail(&mut out, format!("The frame file {} couldn't be made: {error}", options.frames.display())),
    };
    let c = |path: &Path| CString::new(path.to_string_lossy().as_bytes()).unwrap_or_default();
    *shared() = Some(Shared {
        pixel_format: lr::PIXEL_0RGB1555,
        frames: Some(writer),
        frame_error: None,
        av: lr::SystemAvInfo::default(),
        av_changed: false,
        joypads: [0; 8],
        keys: vec![false; KEYS],
        mouse_pending: (0, 0),
        mouse_frame: (0, 0),
        mouse_buttons: 0,
        samples: Vec::new(),
        keyboard: None,
        frame_time: None,
        options: Vec::new(),
        overrides: options.overrides.iter().map(|(key, value)| (key.clone(), CString::new(value.as_str()).unwrap_or_default())).collect(),
        options_updated: false,
        system_dir: c(&options.system),
        save_dir: c(&options.saves),
        core_path: c(&options.core),
        support_no_game: false,
        descriptors: Vec::new(),
        shutdown: false,
        messages: Vec::new(),
        memory_map: Vec::new(),
        disk_control: None,
        disk_ext: false,
    });
    let core = match Core::open(&options.core) {
        Ok(core) => core,
        Err(error) => fail(&mut out, error),
    };
    let mut frontend = Frontend { audio: audio::Audio::open(44100.0, options.silent), core, out, loaded: false, game_data: None, paused: false, quit: false, pads: None, initial_disk: options.disk_index };
    let load_error = match &options.game {
        Some(game) => frontend.load(game).err(),
        None => {
            frontend.load_nothing();
            None
        }
    };
    let mut ready = frontend.describe();
    ready["event"] = json!("ready");
    ready["protocol"] = json!(PROTOCOL);
    ready["helper"] = json!(env!("CARGO_PKG_VERSION"));
    ready["core"] = json!(frontend.core.name);
    ready["version"] = json!(frontend.core.version);
    ready["extensions"] = json!(frontend.core.extensions);
    ready["need_fullpath"] = json!(frontend.core.need_fullpath);
    // Since 0.1.4: disks can be changed while the machine runs (when the core lets them be).
    ready["can_swap"] = json!(true);
    if let Some(error) = load_error {
        ready["error"] = json!(error);
    }
    frontend.send(ready);

    // Commands arrive on their own thread, so the core keeps time while none are coming. When stdin closes,
    // Limoniter has gone, and the channel closing says so.
    let (sender, commands) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if sender.send(line).is_err() {
                break;
            }
        }
    });

    let mut deadline = Instant::now();
    while !frontend.quit {
        let running = frontend.loaded && !frontend.paused;
        frontend.poll_pads();
        let now = Instant::now();
        if running && now >= deadline {
            frontend.run_frame();
            let fps = with(|state| Some(state.av.timing.fps)).unwrap_or(50.0);
            let period = Duration::from_secs_f64(1.0 / if fps > 1.0 && fps < 1000.0 { fps } else { 50.0 });
            deadline += period;
            // Too far behind (the computer was busy, or the core slow): keep time again from now.
            if deadline + Duration::from_millis(250) < now {
                deadline = now + period;
            }
            // Commands that have come in are dealt with between frames.
            while let Ok(line) = commands.try_recv() {
                frontend.line(&line);
            }
            continue;
        }
        let mut wait = if running { deadline - now } else { Duration::from_millis(100) };
        // Pads are read often enough that a button pressed between frames isn't late.
        if frontend.pads.is_some() {
            wait = wait.min(Duration::from_millis(8));
        }
        match commands.recv_timeout(wait) {
            Ok(line) => {
                frontend.line(&line);
                if !running {
                    deadline = Instant::now();
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    frontend.unload();
    unsafe { (frontend.core.deinit)() };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_read_with_their_first_value_as_default() {
        let option = parse_option("fuse_machine", "Model; Spectrum 48K|Spectrum 128K");
        assert_eq!(option.description, "Model");
        assert_eq!(option.values, ["Spectrum 48K", "Spectrum 128K"]);
        assert_eq!(option.value.to_str().unwrap(), "Spectrum 48K");
    }

    #[test]
    fn memory_is_reached_through_the_memory_map() {
        let mut rom = [1u8, 2, 3, 4];
        let mut ram = [0u8; 4];
        let pieces = [MapPiece { at: rom.as_mut_ptr() as usize, start: 0, len: 4, constant: true }, MapPiece { at: ram.as_mut_ptr() as usize, start: 8, len: 4, constant: false }];
        assert_eq!(read_mapped(&pieces, 2, 8).unwrap(), [3, 4, 0, 0, 0, 0, 0, 0]);
        write_mapped(&pieces, 9, &[7, 8]).unwrap();
        assert_eq!(ram, [0, 7, 8, 0]);
        assert!(write_mapped(&pieces, 0, &[9]).is_err(), "ROM isn't written");
        assert!(write_mapped(&pieces, 5, &[9]).is_err(), "nor nothing");
        assert_eq!(rom, [1, 2, 3, 4]);
        assert!(read_mapped(&pieces, 12, 1).is_none());
        assert!(read_mapped(&[], 0, 1).is_none());
    }

    #[test]
    fn hex_goes_both_ways() {
        assert_eq!(hex(&[0, 0xab, 0x10]), "00ab10");
        assert_eq!(unhex("00ab10").unwrap(), [0, 0xab, 0x10]);
        assert!(unhex("abc").is_err());
        assert!(unhex("zz").is_err());
    }

    #[test]
    fn arguments() {
        let options = parse_arguments(["--core", "c.so", "--frames", "/x/f", "--option", "a=b"].into_iter().map(String::from)).unwrap();
        assert_eq!(options.system, Path::new("/x"));
        assert_eq!(options.overrides, [("a".to_string(), "b".to_string())]);
        assert!(parse_arguments(["--frames", "f"].into_iter().map(String::from)).is_err());
        assert!(parse_arguments(["--core"].into_iter().map(String::from)).is_err());
        let options = parse_arguments(["--core", "c.so", "--frames", "f", "--disk-index", "2"].into_iter().map(String::from)).unwrap();
        assert_eq!(options.disk_index, Some(2));
        assert!(parse_arguments(["--core", "c.so", "--frames", "f", "--disk-index", "two"].into_iter().map(String::from)).is_err());
    }
}
