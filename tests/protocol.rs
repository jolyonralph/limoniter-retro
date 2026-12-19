//! Drives the helper through its real protocol with the test core (testcore/), so the whole thing is tested
//! without a real emulator. The test core is built first, with the same profile as this test.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn test_core() -> PathBuf {
    let helper = PathBuf::from(env!("CARGO_BIN_EXE_limoniter-retro"));
    let profile_dir = helper.parent().unwrap().to_path_buf();
    let release = profile_dir.file_name().is_some_and(|name| name == "release");
    let mut build = Command::new(env!("CARGO"));
    build.args(["build", "--offline", "-p", "limoniter-retro-testcore"]).current_dir(env!("CARGO_MANIFEST_DIR"));
    if release {
        build.arg("--release");
    }
    // Built with --target (as the release workflow builds), the helper is in target/<target>/<profile>, and the
    // test core has to be built for the same target to land beside it.
    if let Some(target) = profile_dir.parent().and_then(|dir| dir.file_name()).filter(|name| *name != "target") {
        build.arg("--target").arg(target);
    }
    assert!(build.status().unwrap().success(), "the test core didn't build");
    let name = format!("{}limoniter_retro_testcore{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
    profile_dir.join(name)
}

struct Helper {
    child: Child,
    stdin: ChildStdin,
    lines: mpsc::Receiver<Value>,
    frames: PathBuf,
    next_id: u64,
}

impl Helper {
    fn start(dir: &Path, extra: &[&str]) -> Helper {
        let frames = dir.join("frames");
        let mut child = Command::new(env!("CARGO_BIN_EXE_limoniter-retro"))
            .arg("--core")
            .arg(test_core())
            .arg("--frames")
            .arg(&frames)
            .arg("--silent")
            .args(extra)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (sender, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Ok(value) = serde_json::from_str::<Value>(&line) {
                    if sender.send(value).is_err() {
                        break;
                    }
                }
            }
        });
        Helper { child, stdin, lines, frames, next_id: 1 }
    }

    fn next(&self) -> Value {
        self.lines.recv_timeout(Duration::from_secs(10)).expect("the helper didn't answer")
    }

    fn ask(&mut self, mut command: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        command["id"] = json!(id);
        writeln!(self.stdin, "{command}").unwrap();
        loop {
            let reply = self.next();
            if reply["id"] == json!(id) {
                return reply;
            }
        }
    }

    /// The newest frame: its number, width, height and pixels.
    fn frame(&self) -> (u64, usize, usize, Vec<u8>) {
        let bytes = std::fs::read(&self.frames).unwrap();
        assert_eq!(&bytes[..8], b"LIMRETRO");
        let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        let capacity = u32_at(12);
        let number = u64::from_le_bytes(bytes[16..24].try_into().unwrap());
        let which = (number % 2) as usize;
        let (width, height) = (u32_at(24 + which * 8), u32_at(28 + which * 8));
        let at = 64 + capacity * which;
        (number, width, height, bytes[at..at + width * height * 4].to_vec())
    }

    fn ram(&mut self, offset: usize, length: usize) -> Vec<u8> {
        let reply = self.ask(json!({"cmd": "read_memory", "region": "system_ram", "offset": offset, "length": length}));
        assert_eq!(reply["ok"], json!(true), "{reply}");
        let data = reply["data"].as_str().unwrap();
        (0..data.len()).step_by(2).map(|i| u8::from_str_radix(&data[i..i + 2], 16).unwrap()).collect()
    }

    fn wait_frames(&self, frames: u64) {
        let start = self.frame().0;
        let until = Instant::now() + Duration::from_secs(10);
        while self.frame().0 < start + frames {
            assert!(Instant::now() < until, "frames stopped coming");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("limoniter-retro-test-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn the_whole_protocol_with_the_test_core() {
    let dir = scratch("protocol");
    let game = dir.join("game.bin");
    std::fs::write(&game, b"HELLO, LIMONITER").unwrap();
    let mut helper = Helper::start(&dir, &["--game", game.to_str().unwrap()]);
    let ready = helper.next();
    assert_eq!(ready["event"], "ready", "{ready}");
    assert_eq!(ready["core"], "Test core");
    assert_eq!(ready["version"], "1.0");
    assert_eq!(ready["helper"], env!("CARGO_PKG_VERSION"));
    assert_eq!(ready["loaded"], true);
    assert_eq!((ready["width"].as_u64(), ready["height"].as_u64()), (Some(160), Some(120)));
    assert_eq!(ready["fps"].as_f64(), Some(50.0));
    assert_eq!(ready["regions"], json!([{"name": "system_ram", "size": 65536}, {"name": "memory_map", "size": 0x20000}]));
    assert_eq!(ready["options"][0]["key"], "testcore_format");
    assert_eq!(ready["options"][0]["value"], "xrgb8888");

    // Frames arrive, change, and are the pattern.
    helper.wait_frames(3);
    let (first, width, height, pixels) = helper.frame();
    assert_eq!((width, height), (160, 120));
    let at = (2 * 160 + 20) * 4;
    assert_eq!(&pixels[at + 1..at + 4], &[20, 2, 255]);
    helper.wait_frames(2);
    assert!(helper.frame().0 > first);
    // The game's first bytes were handed over by data.
    assert_eq!(helper.ram(0x100, 16), b"HELLO, LIMONITER");

    // A joypad button whitens the top-left square; a key reaches the keyboard callback.
    assert_eq!(helper.ask(json!({"cmd": "joypad", "port": 0, "buttons": 1 << 8}))["ok"], true);
    helper.wait_frames(2);
    assert_eq!(&helper.frame().3[..4], &[255, 255, 255, 255]);
    assert_eq!(u16::from_le_bytes(helper.ram(10, 2).try_into().unwrap()), 1 << 8);
    helper.ask(json!({"cmd": "key", "code": 97, "down": true, "character": 97}));
    assert_eq!(helper.ram(8, 2), [97, 0]);
    assert_eq!(helper.ram(12, 2), [97, 0]);
    // The mouse: its movement is added up by the core, and the left button whitens the next square.
    helper.ask(json!({"cmd": "mouse", "dx": 5, "dy": -3, "buttons": 1}));
    helper.wait_frames(2);
    assert_eq!(i32::from_le_bytes(helper.ram(16, 4).try_into().unwrap()), 5);
    assert_eq!(i32::from_le_bytes(helper.ram(20, 4).try_into().unwrap()), -3);
    assert_eq!(&helper.frame().3[8 * 4..9 * 4], &[255, 255, 255, 255]);

    // Pausing stops frames; stepping runs exactly as many as asked.
    helper.ask(json!({"cmd": "pause"}));
    let paused = helper.frame().0;
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(helper.frame().0, paused);
    let stepped = helper.ask(json!({"cmd": "step", "frames": 3}));
    assert_eq!(stepped["frame"].as_u64(), Some(paused + 3));
    // The core has been told of a fiftieth of a second for each frame it's run.
    let number = |bytes: Vec<u8>| u64::from_le_bytes(bytes.try_into().unwrap());
    assert_eq!(number(helper.ram(24, 8)), number(helper.ram(0, 8)) * 20_000);

    // Memory written is read back.
    assert_eq!(helper.ask(json!({"cmd": "write_memory", "region": "system_ram", "offset": 0x2000, "data": "cafe"}))["ok"], true);
    assert_eq!(helper.ram(0x2000, 2), [0xca, 0xfe]);
    // The same memory through the memory map, at the machine's own addresses.
    let mapped = helper.ask(json!({"cmd": "read_memory", "region": "memory_map", "offset": 0x12000, "length": 2}));
    assert_eq!(mapped["data"], "cafe", "{mapped}");
    assert_eq!(helper.ask(json!({"cmd": "write_memory", "region": "memory_map", "offset": 0x12002, "data": "beef"}))["ok"], true);
    assert_eq!(helper.ram(0x2002, 2), [0xbe, 0xef]);
    assert_eq!(helper.ask(json!({"cmd": "write_memory", "region": "memory_map", "offset": 0x100, "data": "00"}))["ok"], false);
    let past = helper.ask(json!({"cmd": "write_memory", "region": "system_ram", "offset": 65535, "data": "0102"}));
    assert_eq!(past["ok"], false);
    assert_eq!(helper.ask(json!({"cmd": "read_memory", "region": "video_ram", "offset": 0, "length": 1}))["ok"], false);

    // A state saved and loaded comes back.
    let state = dir.join("state");
    let saved = helper.ask(json!({"cmd": "save_state", "path": state.to_str().unwrap()}));
    assert_eq!(saved["size"].as_u64(), Some(65536), "{saved}");
    let frame_count = helper.ram(0, 8);
    helper.ask(json!({"cmd": "write_memory", "region": "system_ram", "offset": 0x2000, "data": "0000"}));
    helper.ask(json!({"cmd": "step", "frames": 5}));
    assert_eq!(helper.ask(json!({"cmd": "load_state", "path": state.to_str().unwrap()}))["ok"], true);
    assert_eq!(helper.ram(0x2000, 2), [0xca, 0xfe]);
    assert_eq!(helper.ram(0, 8), frame_count);
    assert_eq!(helper.ask(json!({"cmd": "load_state", "path": dir.join("missing").to_str().unwrap()}))["ok"], false);

    // Errors are said in words, and the helper carries on.
    let unknown = helper.ask(json!({"cmd": "fly"}));
    assert_eq!(unknown["ok"], false);
    assert!(unknown["error"].as_str().unwrap().contains("fly"));
    writeln!(helper.stdin, "this isn't json").unwrap();
    let garbled = helper.next();
    assert_eq!(garbled["ok"], false);
    assert!(helper.ask(json!({"cmd": "options"}))["options"].is_array());

    // Quit ends it.
    assert_eq!(helper.ask(json!({"cmd": "quit"}))["ok"], true);
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = helper.child.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(Instant::now() < until, "the helper didn't quit");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn options_on_the_command_line_change_the_pixel_format() {
    for (format, expected) in [("rgb565", [0u8, 132, 16, 255]), ("0rgb1555", [0, 132, 16, 255])] {
        let dir = scratch(format);
        let mut helper = Helper::start(&dir, &["--option", &format!("testcore_format={format}")]);
        let ready = helper.next();
        assert_eq!(ready["loaded"], true, "the test core runs with no game: {ready}");
        assert_eq!(ready["options"][0]["value"], format);
        helper.ask(json!({"cmd": "pause"}));
        helper.ask(json!({"cmd": "reset"}));
        helper.ask(json!({"cmd": "step", "frames": 1}));
        let (_, _, _, pixels) = helper.frame();
        // Pixel (130, 16) in frame 1: red 1, green 130, blue 16, which five or six bits keep as 0, 130ish, 16.
        let at = (16 * 160 + 130) * 4;
        assert_eq!(pixels[at], expected[0]);
        assert!((i32::from(pixels[at + 1]) - 130).abs() <= 4, "{format}: {:?}", &pixels[at..at + 4]);
        assert_eq!(pixels[at + 2], expected[2]);
        assert_eq!(pixels[at + 3], 255);
        helper.ask(json!({"cmd": "quit"}));
        helper.child.wait().unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[test]
fn a_core_that_isnt_there_is_said_plainly() {
    let dir = scratch("missing");
    let output = Command::new(env!("CARGO_BIN_EXE_limoniter-retro"))
        .args(["--core", "/no/such/core.so", "--frames"])
        .arg(dir.join("frames"))
        .args(["--silent"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    let line: Value = serde_json::from_slice(output.stdout.split(|b| *b == b'\n').next().unwrap()).unwrap();
    assert_eq!(line["event"], "error");
    assert!(line["error"].as_str().unwrap().contains("couldn't be loaded"));
    std::fs::remove_dir_all(&dir).ok();
}
