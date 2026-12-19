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
