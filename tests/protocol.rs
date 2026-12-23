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
        let mut arguments = vec!["--core".to_string(), test_core().display().to_string(), "--frames".to_string(), frames.display().to_string(), "--silent".to_string()];
        arguments.extend(extra.iter().map(|a| a.to_string()));
        Helper::spawn(&arguments, frames, false)
    }

    /// Starts the helper with these arguments, with its pads fake ones if asked.
    fn spawn(arguments: &[String], frames: PathBuf, fake_pads: bool) -> Helper {
        let mut command = Command::new(env!("CARGO_BIN_EXE_limoniter-retro"));
        if fake_pads {
            command.env("LIMONITER_RETRO_FAKE_PADS", "1");
        }
        let mut child = command
            .args(arguments)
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

/// The next event of this kind, passing over others (replies, and pad events not asked for).
fn next_event(helper: &Helper, event: &str) -> Value {
    loop {
        let value = helper.next();
        if value["event"] == event {
            return value;
        }
    }
}

#[test]
fn pads_only_reads_fake_pads_and_tells_of_every_change() {
    let mut helper = Helper::spawn(&["--pads-only".to_string()], PathBuf::new(), true);
    let ready = helper.next();
    assert_eq!(ready["event"], "ready", "{ready}");
    assert_eq!(ready["pads_only"], true);
    assert_eq!(ready["source"], "fake");
    assert_eq!(ready["helper"], env!("CARGO_PKG_VERSION"));
    let reply = helper.ask(json!({"cmd": "fake_pad", "pad": 0, "name": "USB Gamepad", "buttons": 12, "axes": 4, "hats": 1}));
    assert_eq!(reply["ok"], true, "{reply}");
    let pad = next_event(&helper, "pad");
    assert_eq!(pad, json!({"event": "pad", "pad": 0, "name": "USB Gamepad", "buttons": 12, "axes": 4, "hats": 1}));
    helper.ask(json!({"cmd": "fake_pad", "pad": 0, "button": 9, "down": true}));
    assert_eq!(next_event(&helper, "pad_button"), json!({"event": "pad_button", "pad": 0, "button": 9, "down": true}));
    helper.ask(json!({"cmd": "fake_pad", "pad": 0, "axis": 2, "value": 0.25}));
    assert_eq!(next_event(&helper, "pad_axis"), json!({"event": "pad_axis", "pad": 0, "axis": 2, "value": 0.25}));
    helper.ask(json!({"cmd": "fake_pad", "pad": 0, "hat": 0, "x": 1, "y": 1}));
    assert_eq!(next_event(&helper, "pad_hat"), json!({"event": "pad_hat", "pad": 0, "hat": 0, "x": 1, "y": 1}));
    let reply = helper.ask(json!({"cmd": "pads"}));
    assert_eq!(reply["pads"], json!([pad]));
    let reply = helper.ask(json!({"cmd": "load", "path": "x"}));
    assert_eq!(reply["ok"], false, "there's no core to load into");
    helper.ask(json!({"cmd": "fake_pad", "pad": 0, "gone": true}));
    assert_eq!(next_event(&helper, "pad_gone"), json!({"event": "pad_gone", "pad": 0}));
    helper.ask(json!({"cmd": "quit"}));
    assert!(helper.child.wait().unwrap().success());
}

#[test]
fn a_core_running_reads_pads_once_asked() {
    let dir = scratch("pads");
    let frames = dir.join("frames");
    let arguments: Vec<String> = ["--core".to_string(), test_core().display().to_string(), "--frames".to_string(), frames.display().to_string(), "--silent".to_string()].into();
    let mut helper = Helper::spawn(&arguments, frames, true);
    assert_eq!(helper.next()["event"], "ready");
    let reply = helper.ask(json!({"cmd": "fake_pad", "pad": 0, "name": "Pad", "buttons": 2}));
    assert_eq!(reply["ok"], false, "pads aren't read until asked: {reply}");
    let reply = helper.ask(json!({"cmd": "pads", "on": true}));
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["pads"], json!([]));
    helper.ask(json!({"cmd": "fake_pad", "pad": 0, "name": "Pad", "buttons": 2}));
    assert_eq!(next_event(&helper, "pad")["buttons"], 2);
    helper.ask(json!({"cmd": "fake_pad", "pad": 0, "button": 1, "down": true}));
    assert_eq!(next_event(&helper, "pad_button")["button"], 1);
    helper.ask(json!({"cmd": "quit"}));
    std::fs::remove_dir_all(&dir).ok();
}

/// Three disks in an .m3u, as a disk set is given to a core, with a label on each.
fn three_disks(dir: &Path) -> PathBuf {
    for n in 1..=3 {
        std::fs::write(dir.join(format!("disk{n}.adf")), [n as u8; 16]).unwrap();
    }
    let list = dir.join("set.m3u");
    std::fs::write(&list, "# a set\ndisk1.adf|Disk 1 of 3\ndisk2.adf|Disk 2 of 3\ndisk3.adf|Disk 3 of 3\n").unwrap();
    list
}

#[test]
fn disks_are_listed_swapped_and_added_through_the_extended_interface() {
    let dir = scratch("disks");
    let list = three_disks(&dir);
    let mut helper = Helper::start(&dir, &["--game", list.to_str().unwrap()]);
    let ready = helper.next();
    assert_eq!(ready["can_swap"], true, "{ready}");
    assert_eq!(ready["disk_control"], true);
    let disks = helper.ask(json!({"cmd": "disks"}));
    assert_eq!((disks["count"].as_u64(), disks["index"].as_u64(), disks["ejected"].as_bool(), disks["ext"].as_bool()), (Some(3), Some(0), Some(false), Some(true)), "{disks}");
    assert_eq!(disks["images"][1]["label"], "Disk 2 of 3");
    assert!(disks["images"][2]["path"].as_str().unwrap().ends_with("disk3.adf"));
    assert_eq!(helper.ram(36, 1), [0xFF], "nothing was said about which disk to start with");

    // Disk 3 in: the drive opened, the disk picked and the drive closed, as the core sees it.
    let swapped = helper.ask(json!({"cmd": "insert_disk", "index": 2}));
    assert_eq!((swapped["index"].as_u64(), swapped["ejected"].as_bool()), (Some(2), Some(false)), "{swapped}");
    helper.wait_frames(2);
    assert_eq!(helper.ram(32, 4), [2, 0, 3, 1], "disk 3 in, drive shut, three disks, one pick");
    // One that isn't there is refused, and the disk in stays.
    let refused = helper.ask(json!({"cmd": "insert_disk", "index": 7}));
    assert_eq!(refused["ok"], false);
    assert!(refused["error"].as_str().unwrap().contains("3 disks"), "{refused}");

    // The drive by hand: open, pick, shut.
    assert_eq!(helper.ask(json!({"cmd": "eject", "on": true}))["ejected"], true);
    assert_eq!(helper.ask(json!({"cmd": "disk_index", "index": 1}))["index"], 1);
    assert_eq!(helper.ask(json!({"cmd": "eject", "on": false}))["ejected"], false);

    // A fourth disk added to the list, and put in.
    let extra = dir.join("extra.adf");
    std::fs::write(&extra, [9u8; 16]).unwrap();
    let added = helper.ask(json!({"cmd": "add_disk", "path": extra.to_str().unwrap(), "insert": true}));
    assert_eq!((added["added"].as_u64(), added["count"].as_u64(), added["index"].as_u64()), (Some(3), Some(4), Some(3)), "{added}");
    assert_eq!(added["images"][3]["label"], "extra.adf");
    helper.wait_frames(2);
    assert_eq!(helper.ram(32, 3), [3, 0, 4]);
    helper.ask(json!({"cmd": "quit"}));
    helper.child.wait().unwrap();
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_disk_to_start_with_is_told_to_the_core_before_it_loads() {
    let dir = scratch("initial");
    let list = three_disks(&dir);
    let mut helper = Helper::start(&dir, &["--game", list.to_str().unwrap(), "--disk-index", "1"]);
    helper.next();
    assert_eq!(helper.ask(json!({"cmd": "disks"}))["index"], 1);
    helper.wait_frames(2);
    assert_eq!(helper.ram(35, 2), [0, 1], "told before loading, so no swap was needed");
    helper.ask(json!({"cmd": "quit"}));
    helper.child.wait().unwrap();
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_core_with_the_basic_interface_swaps_and_starts_on_the_disk_asked_late() {
    let dir = scratch("basic");
    let list = three_disks(&dir);
    let mut helper = Helper::start(&dir, &["--game", list.to_str().unwrap(), "--option", "testcore_disks=basic", "--disk-index", "2"]);
    helper.next();
    helper.wait_frames(3);
    // The basic interface can't be told before loading: the disk's put in once a frame has run.
    let disks = helper.ask(json!({"cmd": "disks"}));
    assert_eq!((disks["index"].as_u64(), disks["ext"].as_bool()), (Some(2), Some(false)), "{disks}");
    assert_eq!(disks["images"][0]["label"], Value::Null, "the basic interface has no labels");
    assert_eq!(helper.ram(36, 1), [0xFF]);
    assert_eq!(helper.ask(json!({"cmd": "insert_disk", "index": 0}))["index"], 0);
    helper.ask(json!({"cmd": "quit"}));
    helper.child.wait().unwrap();
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_core_with_no_disk_control_says_so() {
    let dir = scratch("nodisks");
    let list = three_disks(&dir);
    let mut helper = Helper::start(&dir, &["--game", list.to_str().unwrap(), "--option", "testcore_disks=none"]);
    let ready = helper.next();
    assert_eq!((ready["can_swap"].as_bool(), ready["disk_control"].as_bool()), (Some(true), Some(false)), "{ready}");
    let reply = helper.ask(json!({"cmd": "insert_disk", "index": 1}));
    assert_eq!(reply["ok"], false);
    assert!(reply["error"].as_str().unwrap().contains("disk control"), "{reply}");
    helper.ask(json!({"cmd": "quit"}));
    helper.child.wait().unwrap();
    std::fs::remove_dir_all(&dir).ok();
}
