# limoniter-retro

A small libretro frontend with no window of its own. [Limoniter](https://github.com/jolyonralph/limoniter)
starts it to run an emulator core (Fuse for the Spectrum, VICE for the C64, PUAE for the Amiga, Genesis Plus GX,
PicoDrive, Stella and others) and shows the pictures it makes in a panel inside Limoniter's own window, which
works the same on Windows, macOS, Linux (X11 and Wayland) and the BSDs.

It's a separate program, and GPL-3.0-or-later, so that the emulators' GPL code stays apart from Limoniter, which
is Apache-2.0. You don't normally run it yourself: Limoniter's Get an emulator downloads it, and Limoniter starts
it.

## How it works

`limoniter-retro --core CORE --frames FILE [--system DIR] [--saves DIR] [--game FILE] [--option KEY=VALUE]... [--disk-index N] [--silent]`

- It loads the core, and the game if one is given.
- Each frame goes, as RGBA, into FILE, a memory-mapped file with a small header and two buffers, so a frame is
  never read half-written. The layout is described in `src/frames.rs`.
- It's controlled by JSON lines on stdin (load, reset, pause, joypads, keys, the mouse, core options, save and
  load states, read and write memory, quit) and answers on stdout. The commands are listed at the top of
  `src/main.rs`. The core's log goes to stderr.
- Since 0.1.4 it changes disks while the machine runs, through libretro's disk control interface (the basic one
  and the extended one, with labels and the disk to start with), for cores that have one: PUAE, VICE, Hatari, Fuse
  and others given a list of disks in an `.m3u`. Limoniter asks for the list, puts another disk in, or adds one;
  `--disk-index N` starts on disk N of the list. Its ready message says `"can_swap":true`.
- It plays the core's sound through the computer's sound device; with none, it carries on silently.
- Since 0.1.3 it reads game controllers too (through gilrs-core, which reads evdev on Linux and IOKit on macOS,
  and on Windows through WinMM's joystick functions, which see plain HID and DirectInput pads as well as XInput
  ones and, unlike Windows.Gaming.Input, keep reading while another program's window is in front), and tells
  Limoniter of every pad's buttons, sticks and hats by number, assuming nothing about their layout.
  `limoniter-retro --pads-only` runs no core and only reads pads, for Limoniter's own built-in machines. With
  `LIMONITER_RETRO_FAKE_PADS` set, no real pad is read, and the `fake_pad` command makes and moves pretend ones,
  for tests.

## Building and testing

    cargo build --release
    cargo test --release

The tests build `testcore/`, a tiny libretro core that draws a pattern, and drive the helper with it through
the real protocol, so nothing needs downloading. Releases are built by `.github/workflows/release.yml` when a tag
like `v0.1.0` is pushed.

## Licence

GPL-3.0-or-later: see LICENSE. The libretro API's types are written from `libretro.h`'s documented ABI, which is
MIT-licensed.
