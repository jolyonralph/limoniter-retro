//! The parts of the libretro API this frontend uses, written out by hand from the documented ABI in
//! `libretro.h` (which is MIT-licensed: Copyright (C) 2010-2024 The RetroArch team). Only what's used is here.

#![allow(dead_code)]

use std::ffi::{c_char, c_uint, c_void};

pub const API_VERSION: c_uint = 1;

// Input devices. A device number may have a subclass in its upper bits; the lowest eight bits are the class.
pub const DEVICE_NONE: c_uint = 0;
pub const DEVICE_JOYPAD: c_uint = 1;
pub const DEVICE_MOUSE: c_uint = 2;
pub const DEVICE_KEYBOARD: c_uint = 3;
pub const DEVICE_LIGHTGUN: c_uint = 4;
pub const DEVICE_ANALOG: c_uint = 5;
pub const DEVICE_POINTER: c_uint = 6;
pub const DEVICE_MASK: c_uint = 0xff;

// Joypad buttons, which are also the bits of a port's button mask in the control protocol.
pub const JOYPAD_B: c_uint = 0;
pub const JOYPAD_Y: c_uint = 1;
pub const JOYPAD_SELECT: c_uint = 2;
pub const JOYPAD_START: c_uint = 3;
pub const JOYPAD_UP: c_uint = 4;
pub const JOYPAD_DOWN: c_uint = 5;
pub const JOYPAD_LEFT: c_uint = 6;
pub const JOYPAD_RIGHT: c_uint = 7;
pub const JOYPAD_A: c_uint = 8;
pub const JOYPAD_X: c_uint = 9;
/// Asking for this id gets every button at once, as a bit mask, when the core has been told it may.
pub const JOYPAD_MASK: c_uint = 256;

// Mouse.
pub const MOUSE_X: c_uint = 0;
pub const MOUSE_Y: c_uint = 1;
pub const MOUSE_LEFT: c_uint = 2;
pub const MOUSE_RIGHT: c_uint = 3;
pub const MOUSE_WHEELUP: c_uint = 4;
pub const MOUSE_WHEELDOWN: c_uint = 5;
pub const MOUSE_MIDDLE: c_uint = 6;

// Memory regions a core may let its frontend see.
pub const MEMORY_SAVE_RAM: c_uint = 0;
pub const MEMORY_RTC: c_uint = 1;
pub const MEMORY_SYSTEM_RAM: c_uint = 2;
pub const MEMORY_VIDEO_RAM: c_uint = 3;

// Pixel formats.
pub const PIXEL_0RGB1555: i32 = 0;
pub const PIXEL_XRGB8888: i32 = 1;
pub const PIXEL_RGB565: i32 = 2;

// Environment calls. Some are marked experimental or private with a flag in their upper bits; those flags are
// taken off before they're matched.
pub const ENVIRONMENT_EXPERIMENTAL: c_uint = 0x10000;
pub const ENVIRONMENT_PRIVATE: c_uint = 0x20000;
pub const ENV_SET_ROTATION: c_uint = 1;
pub const ENV_GET_OVERSCAN: c_uint = 2;
pub const ENV_GET_CAN_DUPE: c_uint = 3;
pub const ENV_SET_MESSAGE: c_uint = 6;
pub const ENV_SHUTDOWN: c_uint = 7;
pub const ENV_SET_PERFORMANCE_LEVEL: c_uint = 8;
pub const ENV_GET_SYSTEM_DIRECTORY: c_uint = 9;
pub const ENV_SET_PIXEL_FORMAT: c_uint = 10;
pub const ENV_SET_INPUT_DESCRIPTORS: c_uint = 11;
pub const ENV_SET_KEYBOARD_CALLBACK: c_uint = 12;
pub const ENV_SET_DISK_CONTROL_INTERFACE: c_uint = 13;
pub const ENV_GET_VARIABLE: c_uint = 15;
pub const ENV_SET_VARIABLES: c_uint = 16;
pub const ENV_GET_VARIABLE_UPDATE: c_uint = 17;
pub const ENV_SET_SUPPORT_NO_GAME: c_uint = 18;
pub const ENV_GET_LIBRETRO_PATH: c_uint = 19;
pub const ENV_SET_FRAME_TIME_CALLBACK: c_uint = 21;
pub const ENV_GET_INPUT_DEVICE_CAPABILITIES: c_uint = 24;
pub const ENV_GET_LOG_INTERFACE: c_uint = 27;
pub const ENV_GET_CORE_ASSETS_DIRECTORY: c_uint = 30;
pub const ENV_GET_SAVE_DIRECTORY: c_uint = 31;
pub const ENV_SET_SYSTEM_AV_INFO: c_uint = 32;
pub const ENV_SET_CONTROLLER_INFO: c_uint = 35;
pub const ENV_SET_MEMORY_MAPS: c_uint = 36;
pub const ENV_SET_GEOMETRY: c_uint = 37;
pub const ENV_GET_LANGUAGE: c_uint = 39;
pub const ENV_SET_SUPPORT_ACHIEVEMENTS: c_uint = 42;
pub const ENV_SET_SERIALIZATION_QUIRKS: c_uint = 44;
pub const ENV_GET_AUDIO_VIDEO_ENABLE: c_uint = 47;
pub const ENV_GET_INPUT_BITMASKS: c_uint = 51;
pub const ENV_GET_CORE_OPTIONS_VERSION: c_uint = 52;
pub const ENV_SET_CORE_OPTIONS_DISPLAY: c_uint = 55;
pub const ENV_GET_DISK_CONTROL_INTERFACE_VERSION: c_uint = 57;
pub const ENV_SET_DISK_CONTROL_EXT_INTERFACE: c_uint = 58;

pub type EnvironmentFn = unsafe extern "C" fn(cmd: c_uint, data: *mut c_void) -> bool;
pub type VideoRefreshFn = unsafe extern "C" fn(data: *const c_void, width: c_uint, height: c_uint, pitch: usize);
pub type AudioSampleFn = unsafe extern "C" fn(left: i16, right: i16);
pub type AudioSampleBatchFn = unsafe extern "C" fn(data: *const i16, frames: usize) -> usize;
pub type InputPollFn = unsafe extern "C" fn();
pub type InputStateFn = unsafe extern "C" fn(port: c_uint, device: c_uint, index: c_uint, id: c_uint) -> i16;
pub type KeyboardEventFn = unsafe extern "C" fn(down: bool, keycode: c_uint, character: u32, modifiers: u16);

#[repr(C)]
pub struct SystemInfo {
    pub library_name: *const c_char,
    pub library_version: *const c_char,
    pub valid_extensions: *const c_char,
    pub need_fullpath: bool,
    pub block_extract: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct GameGeometry {
    pub base_width: c_uint,
    pub base_height: c_uint,
    pub max_width: c_uint,
    pub max_height: c_uint,
    pub aspect_ratio: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemTiming {
    pub fps: f64,
    pub sample_rate: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemAvInfo {
    pub geometry: GameGeometry,
    pub timing: SystemTiming,
}

#[repr(C)]
pub struct GameInfo {
    pub path: *const c_char,
    pub data: *const c_void,
    pub size: usize,
    pub meta: *const c_char,
}

#[repr(C)]
pub struct Variable {
    pub key: *const c_char,
    pub value: *const c_char,
}

#[repr(C)]
pub struct InputDescriptor {
    pub port: c_uint,
    pub device: c_uint,
    pub index: c_uint,
    pub id: c_uint,
    pub description: *const c_char,
}

/// Told before each frame how many microseconds have passed.
pub type FrameTimeFn = unsafe extern "C" fn(microseconds: i64);

#[repr(C)]
pub struct FrameTimeCallback {
    pub callback: Option<FrameTimeFn>,
    pub reference: i64,
}

#[repr(C)]
pub struct KeyboardCallback {
    pub callback: Option<KeyboardEventFn>,
}

#[repr(C)]
pub struct Message {
    pub msg: *const c_char,
    pub frames: c_uint,
}

/// The log interface's one member is a printf-like function, which Rust can't define, so it's a small C
/// function (src/log.c) that formats the message and hands it to `log_line` in main.rs.
#[repr(C)]
pub struct LogCallback {
    pub log: *const c_void,
}

/// A memory descriptor's flag for memory that can't be written (ROM).
pub const MEMDESC_CONST: u64 = 1;

#[repr(C)]
pub struct MemoryDescriptor {
    pub flags: u64,
    pub ptr: *mut c_void,
    pub offset: usize,
    pub start: usize,
    pub select: usize,
    pub disconnect: usize,
    pub len: usize,
    pub addrspace: *const c_char,
}

#[repr(C)]
pub struct MemoryMap {
    pub descriptors: *const MemoryDescriptor,
    pub num_descriptors: c_uint,
}

/// The disk control interface as SET_DISK_CONTROL_INTERFACE (13) gives it: how a frontend opens the drive, picks
/// one of the core's list of disk images, and adds to the list.
#[repr(C)]
pub struct DiskControlBasic {
    pub set_eject_state: Option<unsafe extern "C" fn(ejected: bool) -> bool>,
    pub get_eject_state: Option<unsafe extern "C" fn() -> bool>,
    pub get_image_index: Option<unsafe extern "C" fn() -> c_uint>,
    pub set_image_index: Option<unsafe extern "C" fn(index: c_uint) -> bool>,
    pub get_num_images: Option<unsafe extern "C" fn() -> c_uint>,
    pub replace_image_index: Option<unsafe extern "C" fn(index: c_uint, info: *const GameInfo) -> bool>,
    pub add_image_index: Option<unsafe extern "C" fn() -> bool>,
}

/// The extended interface, SET_DISK_CONTROL_EXT_INTERFACE (58): the same seven, then the image to start with and
/// each image's path and label. Any of them may be missing (PUAE gives no set_initial_image), so each is optional.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DiskControl {
    pub set_eject_state: Option<unsafe extern "C" fn(ejected: bool) -> bool>,
    pub get_eject_state: Option<unsafe extern "C" fn() -> bool>,
    pub get_image_index: Option<unsafe extern "C" fn() -> c_uint>,
    pub set_image_index: Option<unsafe extern "C" fn(index: c_uint) -> bool>,
    pub get_num_images: Option<unsafe extern "C" fn() -> c_uint>,
    pub replace_image_index: Option<unsafe extern "C" fn(index: c_uint, info: *const GameInfo) -> bool>,
    pub add_image_index: Option<unsafe extern "C" fn() -> bool>,
    pub set_initial_image: Option<unsafe extern "C" fn(index: c_uint, path: *const c_char) -> bool>,
    pub get_image_path: Option<unsafe extern "C" fn(index: c_uint, path: *mut c_char, len: usize) -> bool>,
    pub get_image_label: Option<unsafe extern "C" fn(index: c_uint, label: *mut c_char, len: usize) -> bool>,
}

impl DiskControl {
    /// The extended interface made from the basic one, with the three it lacks missing.
    pub fn from_basic(basic: &DiskControlBasic) -> DiskControl {
        DiskControl {
            set_eject_state: basic.set_eject_state,
            get_eject_state: basic.get_eject_state,
            get_image_index: basic.get_image_index,
            set_image_index: basic.set_image_index,
            get_num_images: basic.get_num_images,
            replace_image_index: basic.replace_image_index,
            add_image_index: basic.add_image_index,
            ..DiskControl::default()
        }
    }
}
