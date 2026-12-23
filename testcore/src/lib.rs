//! A tiny libretro core for testing limoniter-retro without a real emulator. It draws a pattern from its frame
//! count, shows the input it's given, has 64 KB of system RAM, and saves and loads its state.
//!
//! What it does, which the tests rely on:
//! - The picture is 160 × 120 at 50 frames a second. Pixel (x, y) is red = frame count, green = x, blue = y,
//!   except the 8 × 8 square at the top left, which is white while any joypad button on port 0 is held, and the
//!   one beside it, white while the mouse's left button is down.
//! - The pixel format is the core option `testcore_format` (xrgb8888, rgb565 or 0rgb1555), read when the game is
//!   loaded.
//! - System RAM: bytes 0-7 the frame count (little-endian), 8-9 the last key code pressed (through the keyboard
//!   callback), 10-11 port 0's buttons, 12-13 the last character typed, 14 the number of input polls (wrapping),
//!   16-19 and 20-23 the mouse's x and y added up, 24-31 the microseconds it's been told have passed, added up (the
//!   frame time callback); the rest is left for the tests to write to.
//! - Its state is all 64 KB of RAM.
//! - It runs with no game too, and when given one, puts its first 16 bytes at RAM 0x100.
//! - Its memory map has the RAM at addresses 0x10000 to 0x1FFFF.
//! - It has a list of disks, as a disk-based machine's core does: the game, or each line of a game ending `.m3u`
//!   (`FILE|LABEL`, lines starting `#` skipped). The core option `testcore_disks` says which disk control interface it
//!   gives: `ext` (the extended one, asked for when the frontend says it knows version 1), `basic`, or `none`. RAM 32
//!   is the disk in (its index), 33 is 1 while the drive's open, 34 the number of disks, 35 how many times a disk has
//!   been picked, and 36 the disk the frontend said to start with (0xFF if none).
//!
//! Part of limoniter-retro, GPL-3.0-or-later. The libretro types are written from libretro.h's documented ABI
//! (MIT-licensed).

#![allow(clippy::missing_safety_doc)]

use std::ffi::{c_char, c_uint, c_void, CStr};
use std::sync::Mutex;

type Environment = unsafe extern "C" fn(c_uint, *mut c_void) -> bool;
type VideoRefresh = unsafe extern "C" fn(*const c_void, c_uint, c_uint, usize);
type AudioSampleBatch = unsafe extern "C" fn(*const i16, usize) -> usize;
type InputPoll = unsafe extern "C" fn();
type InputState = unsafe extern "C" fn(c_uint, c_uint, c_uint, c_uint) -> i16;
type KeyboardEvent = unsafe extern "C" fn(bool, c_uint, u32, u16);

const WIDTH: usize = 160;
const HEIGHT: usize = 120;
const RAM: usize = 64 * 1024;

#[repr(C)]
pub struct SystemInfo {
    library_name: *const c_char,
    library_version: *const c_char,
    valid_extensions: *const c_char,
    need_fullpath: bool,
    block_extract: bool,
}

#[repr(C)]
pub struct SystemAvInfo {
    base_width: c_uint,
    base_height: c_uint,
    max_width: c_uint,
    max_height: c_uint,
    aspect_ratio: f32,
    fps: f64,
    sample_rate: f64,
}

#[repr(C)]
pub struct GameInfo {
    path: *const c_char,
    data: *const c_void,
    size: usize,
    meta: *const c_char,
}

#[repr(C)]
struct MemoryDescriptor {
    flags: u64,
    ptr: *mut c_void,
    offset: usize,
    start: usize,
    select: usize,
    disconnect: usize,
    len: usize,
    addrspace: *const c_char,
}

#[repr(C)]
struct MemoryMap {
    descriptors: *const MemoryDescriptor,
    num_descriptors: c_uint,
}

#[repr(C)]
struct Variable {
    key: *const c_char,
    value: *const c_char,
}

struct Disks {
    images: Vec<(String, String)>,
    index: u32,
    ejected: bool,
    picks: u8,
    initial: Option<(u32, String)>,
}

static DISKS: Mutex<Disks> = Mutex::new(Disks { images: Vec::new(), index: 0, ejected: false, picks: 0, initial: None });

fn disks() -> std::sync::MutexGuard<'static, Disks> {
    DISKS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

unsafe extern "C" fn set_eject_state(ejected: bool) -> bool {
    disks().ejected = ejected;
    true
}

unsafe extern "C" fn get_eject_state() -> bool {
    disks().ejected
}

unsafe extern "C" fn get_image_index() -> c_uint {
    disks().index
}

unsafe extern "C" fn set_image_index(index: c_uint) -> bool {
    let mut disks = disks();
    // As libretro asks, a disk is only picked with the drive open.
    if !disks.ejected || index as usize >= disks.images.len() {
        return false;
    }
    disks.index = index;
    disks.picks = disks.picks.wrapping_add(1);
    true
}

unsafe extern "C" fn get_num_images() -> c_uint {
    disks().images.len() as c_uint
}

unsafe extern "C" fn replace_image_index(index: c_uint, info: *const GameInfo) -> bool {
    let mut disks = disks();
    let Some(image) = disks.images.get_mut(index as usize) else { return false };
    match info.as_ref() {
        Some(info) if !info.path.is_null() => {
            let path = CStr::from_ptr(info.path).to_string_lossy().into_owned();
            let label = path.rsplit(['/', '\\']).next().unwrap_or("").to_string();
            *image = (path, label);
        }
        _ => *image = (String::new(), String::new()),
    }
    true
}

unsafe extern "C" fn add_image_index() -> bool {
    disks().images.push((String::new(), String::new()));
    true
}

unsafe extern "C" fn set_initial_image(index: c_uint, path: *const c_char) -> bool {
    let path = if path.is_null() { String::new() } else { CStr::from_ptr(path).to_string_lossy().into_owned() };
    disks().initial = Some((index, path));
    true
}

unsafe fn copy_out(text: &str, out: *mut c_char, len: usize) -> bool {
    if out.is_null() || len == 0 || text.is_empty() {
        return false;
    }
    let bytes = text.as_bytes();
    let n = bytes.len().min(len - 1);
    std::ptr::copy_nonoverlapping(bytes.as_ptr() as *const c_char, out, n);
    *out.add(n) = 0;
    true
}

unsafe extern "C" fn get_image_path(index: c_uint, out: *mut c_char, len: usize) -> bool {
    let disks = disks();
    disks.images.get(index as usize).is_some_and(|(path, _)| copy_out(path, out, len))
}

unsafe extern "C" fn get_image_label(index: c_uint, out: *mut c_char, len: usize) -> bool {
    let disks = disks();
    disks.images.get(index as usize).is_some_and(|(_, label)| copy_out(label, out, len))
}

type SetEject = unsafe extern "C" fn(bool) -> bool;
type GetEject = unsafe extern "C" fn() -> bool;
type GetIndex = unsafe extern "C" fn() -> c_uint;
type SetIndex = unsafe extern "C" fn(c_uint) -> bool;
type Replace = unsafe extern "C" fn(c_uint, *const GameInfo) -> bool;
type SetInitial = unsafe extern "C" fn(c_uint, *const c_char) -> bool;
type GetText = unsafe extern "C" fn(c_uint, *mut c_char, usize) -> bool;

/// libretro.h's retro_disk_control_ext_callback; the basic one is its first seven members.
#[repr(C)]
struct DiskControl {
    set_eject_state: SetEject,
    get_eject_state: GetEject,
    get_image_index: GetIndex,
    set_image_index: SetIndex,
    get_num_images: GetIndex,
    replace_image_index: Replace,
    add_image_index: GetEject,
    set_initial_image: SetInitial,
    get_image_path: GetText,
    get_image_label: GetText,
}

static DISK_CONTROL: DiskControl = DiskControl {
    set_eject_state,
    get_eject_state,
    get_image_index,
    set_image_index,
    get_num_images,
    replace_image_index,
    add_image_index,
    set_initial_image,
    get_image_path,
    get_image_label,
};

/// The disk control interface asked for by the option `testcore_disks`, given to the frontend.
unsafe fn give_disk_control(environment: Environment) {
    let mut variable = Variable { key: c"testcore_disks".as_ptr(), value: std::ptr::null() };
    let kind = if environment(15, &mut variable as *mut Variable as *mut c_void) && !variable.value.is_null() { CStr::from_ptr(variable.value).to_bytes().to_vec() } else { b"ext".to_vec() };
    let control = &DISK_CONTROL as *const DiskControl as *mut c_void;
    let mut version: c_uint = 0;
    match kind.as_slice() {
        b"none" => {}
        b"ext" if environment(57, &mut version as *mut c_uint as *mut c_void) && version >= 1 => {
            environment(58, control);
        }
        _ => {
            environment(13, control);
        }
    }
}

/// The game's disks: the lines of an .m3u, or the game itself.
fn disk_list(path: &str) -> Vec<(String, String)> {
    let base = path.rsplit_once(['/', '\\']).map_or("", |(base, _)| base);
    if path.to_ascii_lowercase().ends_with(".m3u") {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        return text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(|line| {
                let (file, label) = line.split_once('|').unwrap_or((line, ""));
                let file = if file.starts_with('/') || base.is_empty() { file.to_string() } else { format!("{base}/{file}") };
                (file, label.to_string())
            })
            .collect();
    }
    vec![(path.to_string(), String::new())]
}

/// The disks as the RAM shows them.
fn show_disks(ram: &mut [u8]) {
    let disks = disks();
    ram[32] = disks.index as u8;
    ram[33] = u8::from(disks.ejected);
    ram[34] = disks.images.len() as u8;
    ram[35] = disks.picks;
    ram[36] = disks.initial.as_ref().map_or(0xFF, |(index, _)| *index as u8);
}

struct Core {
    environment: Option<Environment>,
    video: Option<VideoRefresh>,
    audio: Option<AudioSampleBatch>,
    poll: Option<InputPoll>,
    input: Option<InputState>,
    ram: Vec<u8>,
    format: i32,
}

static CORE: Mutex<Core> = Mutex::new(Core { environment: None, video: None, audio: None, poll: None, input: None, ram: Vec::new(), format: 1 });

fn core() -> std::sync::MutexGuard<'static, Core> {
    CORE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

unsafe extern "C" fn keyboard(down: bool, keycode: c_uint, character: u32, _modifiers: u16) {
    if down {
        let mut core = core();
        core.ram[8..10].copy_from_slice(&(keycode as u16).to_le_bytes());
        if character != 0 {
            core.ram[12..14].copy_from_slice(&(character as u16).to_le_bytes());
        }
    }
}

#[no_mangle]
pub extern "C" fn retro_api_version() -> c_uint {
    1
}

#[no_mangle]
pub unsafe extern "C" fn retro_set_environment(environment: Environment) {
    core().environment = Some(environment);
    let mut no_game = true;
    environment(18, &mut no_game as *mut bool as *mut c_void);
    let variables = [
        Variable { key: c"testcore_format".as_ptr(), value: c"Pixel format; xrgb8888|rgb565|0rgb1555".as_ptr() },
        Variable { key: c"testcore_disks".as_ptr(), value: c"Disk control; ext|basic|none".as_ptr() },
        Variable { key: std::ptr::null(), value: std::ptr::null() },
    ];
    environment(16, variables.as_ptr() as *mut c_void);
}

#[no_mangle]
pub unsafe extern "C" fn retro_set_video_refresh(callback: VideoRefresh) {
    core().video = Some(callback);
}

#[no_mangle]
pub unsafe extern "C" fn retro_set_audio_sample(_callback: *const c_void) {}

#[no_mangle]
pub unsafe extern "C" fn retro_set_audio_sample_batch(callback: AudioSampleBatch) {
    core().audio = Some(callback);
}

#[no_mangle]
pub unsafe extern "C" fn retro_set_input_poll(callback: InputPoll) {
    core().poll = Some(callback);
}

#[no_mangle]
pub unsafe extern "C" fn retro_set_input_state(callback: InputState) {
    core().input = Some(callback);
}

/// The libretro.h struct: the function, then how long a frame is when nobody's measuring.
#[repr(C)]
struct FrameTime {
    callback: Option<unsafe extern "C" fn(i64)>,
    reference: i64,
}

unsafe extern "C" fn frame_time(microseconds: i64) {
    let mut core = core();
    let total = i64::from_le_bytes(core.ram[24..32].try_into().unwrap()) + microseconds;
    core.ram[24..32].copy_from_slice(&total.to_le_bytes());
}

#[no_mangle]
pub unsafe extern "C" fn retro_init() {
    core().ram = vec![0; RAM];
    let callback: KeyboardEvent = keyboard;
    let environment = core().environment;
    if let Some(environment) = environment {
        let mut holder = Some(callback);
        environment(12, &mut holder as *mut Option<KeyboardEvent> as *mut c_void);
        let mut time = FrameTime { callback: Some(frame_time), reference: 20_000 };
        environment(21, &mut time as *mut FrameTime as *mut c_void);
        give_disk_control(environment);
    }
}

#[no_mangle]
pub extern "C" fn retro_deinit() {}

#[no_mangle]
pub unsafe extern "C" fn retro_get_system_info(info: *mut SystemInfo) {
    *info = SystemInfo { library_name: c"Test core".as_ptr(), library_version: c"1.0".as_ptr(), valid_extensions: c"bin|tst".as_ptr(), need_fullpath: false, block_extract: false };
}

#[no_mangle]
pub unsafe extern "C" fn retro_get_system_av_info(info: *mut SystemAvInfo) {
    *info = SystemAvInfo { base_width: WIDTH as c_uint, base_height: HEIGHT as c_uint, max_width: WIDTH as c_uint, max_height: HEIGHT as c_uint, aspect_ratio: 4.0 / 3.0, fps: 50.0, sample_rate: 22050.0 };
}

#[no_mangle]
pub extern "C" fn retro_set_controller_port_device(_port: c_uint, _device: c_uint) {}

#[no_mangle]
pub extern "C" fn retro_reset() {
    core().ram[..8].fill(0);
}

#[no_mangle]
pub unsafe extern "C" fn retro_load_game(game: *const GameInfo) -> bool {
    let environment = core().environment;
    let Some(environment) = environment else { return false };
    let mut variable = Variable { key: c"testcore_format".as_ptr(), value: std::ptr::null() };
    let format = if environment(15, &mut variable as *mut Variable as *mut c_void) && !variable.value.is_null() {
        match CStr::from_ptr(variable.value).to_bytes() {
            b"rgb565" => 2,
            b"0rgb1555" => 0,
            _ => 1,
        }
    } else {
        1
    };
    let mut asked = format;
    if !environment(10, &mut asked as *mut i32 as *mut c_void) {
        return false;
    }
    // The memory map: the RAM at addresses 0x10000 to 0x1FFFF, as a machine might have it.
    let ram = core().ram.as_mut_ptr();
    let descriptors = [MemoryDescriptor { flags: 0, ptr: ram as *mut c_void, offset: 0, start: 0x10000, select: 0, disconnect: 0, len: RAM, addrspace: std::ptr::null() }];
    let map = MemoryMap { descriptors: descriptors.as_ptr(), num_descriptors: 1 };
    environment(36, &map as *const MemoryMap as *mut c_void);
    if let Some(game) = game.as_ref().filter(|game| !game.path.is_null()) {
        let mut disks = disks();
        disks.images = disk_list(&CStr::from_ptr(game.path).to_string_lossy());
        // The disk the frontend said to start with, if it's the list's and its path is the game's, as libretro says.
        disks.index = match &disks.initial {
            Some((index, path)) if (*index as usize) < disks.images.len() && *path == CStr::from_ptr(game.path).to_string_lossy() => *index,
            _ => 0,
        };
    }
    let mut core = core();
    core.format = format;
    if let Some(game) = game.as_ref() {
        if !game.data.is_null() {
            let data = std::slice::from_raw_parts(game.data as *const u8, game.size.min(16));
            core.ram[0x100..0x100 + data.len()].copy_from_slice(data);
        }
    }
    true
}

#[no_mangle]
pub extern "C" fn retro_load_game_special(_type: c_uint, _info: *const GameInfo, _count: usize) -> bool {
    false
}

#[no_mangle]
pub extern "C" fn retro_unload_game() {}

#[no_mangle]
pub extern "C" fn retro_get_region() -> c_uint {
    0
}

fn pixel(format: i32, (r, g, b): (u8, u8, u8), out: &mut Vec<u8>) {
    let (r5, g5, g6, b5) = (u16::from(r >> 3), u16::from(g >> 3), u16::from(g >> 2), u16::from(b >> 3));
    match format {
        1 => out.extend_from_slice(&(u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)).to_le_bytes()),
        2 => out.extend_from_slice(&(r5 << 11 | g6 << 5 | b5).to_le_bytes()),
        _ => out.extend_from_slice(&(r5 << 10 | g5 << 5 | b5).to_le_bytes()),
    }
}

#[no_mangle]
pub unsafe extern "C" fn retro_run() {
    let (poll, input) = {
        let core = core();
        (core.poll, core.input)
    };
    if let Some(poll) = poll {
        poll();
    }
    let (mut buttons, mut mouse_x, mut mouse_y, mut left) = (0u16, 0i16, 0i16, false);
    if let Some(input) = input {
        for id in 0..16 {
            if input(0, 1, 0, id) != 0 {
                buttons |= 1 << id;
            }
        }
        mouse_x = input(0, 2, 0, 0);
        mouse_y = input(0, 2, 0, 1);
        left = input(0, 2, 0, 2) != 0;
    }
    let (video, audio, format, picture) = {
        let mut core = core();
        let frame = u64::from_le_bytes(core.ram[..8].try_into().unwrap()) + 1;
        core.ram[..8].copy_from_slice(&frame.to_le_bytes());
        core.ram[10..12].copy_from_slice(&buttons.to_le_bytes());
        core.ram[14] = core.ram[14].wrapping_add(1);
        show_disks(&mut core.ram);
        let x = i32::from_le_bytes(core.ram[16..20].try_into().unwrap()) + i32::from(mouse_x);
        let y = i32::from_le_bytes(core.ram[20..24].try_into().unwrap()) + i32::from(mouse_y);
        core.ram[16..20].copy_from_slice(&x.to_le_bytes());
        core.ram[20..24].copy_from_slice(&y.to_le_bytes());
        let format = core.format;
        let bytes = if format == 1 { 4 } else { 2 };
        let mut picture = Vec::with_capacity(WIDTH * HEIGHT * bytes);
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let white = (y < 8 && x < 8 && buttons != 0) || (y < 8 && (8..16).contains(&x) && left);
                let colour = if white { (255, 255, 255) } else { (frame as u8, x as u8, y as u8) };
                pixel(format, colour, &mut picture);
            }
        }
        (core.video, core.audio, format, picture)
    };
    if let Some(video) = video {
        let pitch = WIDTH * if format == 1 { 4 } else { 2 };
        video(picture.as_ptr() as *const c_void, WIDTH as c_uint, HEIGHT as c_uint, pitch);
    }
    if let Some(audio) = audio {
        // A frame's worth of a quiet square wave.
        let samples: Vec<i16> = (0..441 * 2).map(|i| if (i / 2) % 50 < 25 { 1000 } else { -1000 }).collect();
        audio(samples.as_ptr(), 441);
    }
}

#[no_mangle]
pub extern "C" fn retro_serialize_size() -> usize {
    RAM
}

#[no_mangle]
pub unsafe extern "C" fn retro_serialize(data: *mut c_void, size: usize) -> bool {
    if size < RAM {
        return false;
    }
    std::ptr::copy_nonoverlapping(core().ram.as_ptr(), data as *mut u8, RAM);
    true
}

#[no_mangle]
pub unsafe extern "C" fn retro_unserialize(data: *const c_void, size: usize) -> bool {
    if size != RAM {
        return false;
    }
    std::ptr::copy_nonoverlapping(data as *const u8, core().ram.as_mut_ptr(), RAM);
    true
}

#[no_mangle]
pub extern "C" fn retro_cheat_reset() {}

#[no_mangle]
pub extern "C" fn retro_cheat_set(_index: c_uint, _enabled: bool, _code: *const c_char) {}

#[no_mangle]
pub extern "C" fn retro_get_memory_data(id: c_uint) -> *mut c_void {
    if id == 2 {
        core().ram.as_mut_ptr() as *mut c_void
    } else {
        std::ptr::null_mut()
    }
}

#[no_mangle]
pub extern "C" fn retro_get_memory_size(id: c_uint) -> usize {
    if id == 2 {
        RAM
    } else {
        0
    }
}
