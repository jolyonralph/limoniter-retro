//! The shared frame file, which Limoniter names on the command line and reads each picture from.
//!
//! Layout (protocol version 1). Every number is little-endian; the same description is in Limoniter's
//! `src/retro.rs`, and the two must be changed together.
//!
//! | offset | size | what                                                                    |
//! |--------|------|-------------------------------------------------------------------------|
//! | 0      | 8    | the magic, `LIMRETRO`                                                   |
//! | 8      | 4    | the protocol version, 1                                                 |
//! | 12     | 4    | each buffer's size in bytes (its capacity)                              |
//! | 16     | 8    | the number of the newest whole frame, 0 before the first; written last |
//! | 24     | 4    | buffer 0's width in pixels                                              |
//! | 28     | 4    | buffer 0's height in pixels                                             |
//! | 32     | 4    | buffer 1's width in pixels                                              |
//! | 36     | 4    | buffer 1's height in pixels                                             |
//! | 40     | 24   | kept for later, zero                                                    |
//! | 64     | cap  | buffer 0: RGBA, four bytes a pixel, rows one after another, no padding  |
//! | 64+cap | cap  | buffer 1, the same                                                      |
//!
//! Frame number n (from 1) is written into buffer n % 2, then its width and height, and only then is the
//! frame number set to n. A reader reads the frame number, copies that frame's buffer, and reads the frame
//! number again: if it has moved on by two or more, the buffer may have been written over while it was copied,
//! and the reader tries again. The writer never touches the buffer of the newest frame.
//!
//! When the core's picture outgrows the buffers, the file is made bigger and the capacity changed; a reader
//! whose mapping is too small for the capacity maps the file again.

use memmap2::MmapMut;
use std::fs::{File, OpenOptions};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

pub const MAGIC: &[u8; 8] = b"LIMRETRO";
pub const VERSION: u32 = 1;
pub const HEADER: usize = 64;
const CAPACITY_AT: usize = 12;
const FRAME_AT: usize = 16;
const SIZES_AT: usize = 24;

pub struct FrameWriter {
    file: File,
    map: MmapMut,
    capacity: usize,
    frame: u64,
}

impl FrameWriter {
    /// Makes the file afresh, with room for pictures of this many pixels.
    pub fn create(path: &Path, pixels: usize) -> std::io::Result<FrameWriter> {
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(path)?;
        let capacity = (pixels.max(1) * 4).next_multiple_of(64);
        file.set_len((HEADER + capacity * 2) as u64)?;
        // SAFETY: the file is ours, made just now; Limoniter only reads it.
        let mut map = unsafe { MmapMut::map_mut(&file)? };
        map[..8].copy_from_slice(MAGIC);
        map[8..12].copy_from_slice(&VERSION.to_le_bytes());
        map[CAPACITY_AT..CAPACITY_AT + 4].copy_from_slice(&(capacity as u32).to_le_bytes());
        Ok(FrameWriter { file, map, capacity, frame: 0 })
    }

    /// The newest frame's number.
    pub fn frame(&self) -> u64 {
        self.frame
    }

    fn frame_number(&self) -> &AtomicU64 {
        // SAFETY: the mapping starts on a page boundary, so offset 16 is aligned for a u64, and it lives as long
        // as self does.
        unsafe { AtomicU64::from_ptr(self.map.as_ptr().add(FRAME_AT) as *mut u64) }
    }

    /// Makes the buffers big enough for pictures of this many pixels, keeping the newest frame.
    fn grow(&mut self, pixels: usize) -> std::io::Result<()> {
        let capacity = (pixels * 4).next_multiple_of(64);
        if capacity <= self.capacity {
            return Ok(());
        }
        let old = self.capacity;
        let newest = self.map[HEADER + old * (self.frame as usize % 2)..][..old].to_vec();
        self.map.flush()?;
        self.file.set_len((HEADER + capacity * 2) as u64)?;
        // SAFETY: as in create.
        self.map = unsafe { MmapMut::map_mut(&self.file)? };
        let at = HEADER + capacity * (self.frame as usize % 2);
        self.map[at..at + old].copy_from_slice(&newest);
        self.map[CAPACITY_AT..CAPACITY_AT + 4].copy_from_slice(&(capacity as u32).to_le_bytes());
        self.capacity = capacity;
        Ok(())
    }

    /// Writes a frame, the picture handed over by `fill`, which is given the buffer to fill with exactly
    /// width × height RGBA pixels.
    pub fn write(&mut self, width: usize, height: usize, fill: impl FnOnce(&mut [u8])) -> std::io::Result<()> {
        let bytes = width * height * 4;
        if bytes > self.capacity {
            self.grow(width * height)?;
        }
        let next = self.frame + 1;
        let which = (next % 2) as usize;
        let at = HEADER + self.capacity * which;
        fill(&mut self.map[at..at + bytes]);
        let sizes = SIZES_AT + which * 8;
        self.map[sizes..sizes + 4].copy_from_slice(&(width as u32).to_le_bytes());
        self.map[sizes + 4..sizes + 8].copy_from_slice(&(height as u32).to_le_bytes());
        // The frame number last, with a release ordering so a reader that sees it sees the picture too.
        self.frame_number().store(next, Ordering::Release);
        self.frame = next;
        Ok(())
    }
}

/// Converts one row of the core's pixels to RGBA.
pub fn convert_row(format: i32, from: &[u8], to: &mut [u8]) {
    match format {
        crate::libretro::PIXEL_XRGB8888 => {
            for (pixel, out) in from.as_chunks::<4>().0.iter().zip(to.as_chunks_mut::<4>().0) {
                let value = u32::from_le_bytes(*pixel);
                *out = [(value >> 16) as u8, (value >> 8) as u8, value as u8, 255];
            }
        }
        crate::libretro::PIXEL_RGB565 => {
            for (pixel, out) in from.as_chunks::<2>().0.iter().zip(to.as_chunks_mut::<4>().0) {
                let value = u16::from_le_bytes(*pixel);
                let (r, g, b) = ((value >> 11) & 31, (value >> 5) & 63, value & 31);
                *out = [(r << 3 | r >> 2) as u8, (g << 2 | g >> 4) as u8, (b << 3 | b >> 2) as u8, 255];
            }
        }
        _ => {
            for (pixel, out) in from.as_chunks::<2>().0.iter().zip(to.as_chunks_mut::<4>().0) {
                let value = u16::from_le_bytes(*pixel);
                let (r, g, b) = ((value >> 10) & 31, (value >> 5) & 31, value & 31);
                *out = [(r << 3 | r >> 2) as u8, (g << 3 | g >> 2) as u8, (b << 3 | b >> 2) as u8, 255];
            }
        }
    }
}

/// How many bytes a pixel takes in this format.
pub fn pixel_bytes(format: i32) -> usize {
    if format == crate::libretro::PIXEL_XRGB8888 {
        4
    } else {
        2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u32_at(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
    }

    /// The bytes on disk are read back, by the layout above, as they were written.
    #[test]
    fn layout_is_as_documented() {
        let dir = std::env::temp_dir().join(format!("limoniter-retro-frames-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("frames");
        let mut writer = FrameWriter::create(&path, 4).unwrap();
        writer.write(2, 2, |buffer| buffer.copy_from_slice(&[1; 16])).unwrap();
        writer.write(3, 1, |buffer| buffer.copy_from_slice(&[2; 12])).unwrap();
        // Bigger than the first capacity, so the file grows.
        writer.write(5, 4, |buffer| buffer.copy_from_slice(&[3; 80])).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..8], b"LIMRETRO");
        assert_eq!(u32_at(&bytes, 8), 1);
        let capacity = u32_at(&bytes, 12) as usize;
        assert_eq!(capacity, 128);
        assert_eq!(bytes.len(), 64 + capacity * 2);
        assert_eq!(u64::from_le_bytes(bytes[16..24].try_into().unwrap()), 3);
        // Frame 3 is in buffer 1, 5 × 4; frame 2 in buffer 0, 3 × 1, kept across the growing.
        assert_eq!((u32_at(&bytes, 32), u32_at(&bytes, 36)), (5, 4));
        assert_eq!(&bytes[64 + capacity..64 + capacity + 80], &[3; 80]);
        assert_eq!((u32_at(&bytes, 24), u32_at(&bytes, 28)), (3, 1));
        assert_eq!(&bytes[64..64 + 12], &[2; 12]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn pixel_formats_become_rgba() {
        let mut out = [0u8; 4];
        convert_row(crate::libretro::PIXEL_XRGB8888, &0x00ff8040u32.to_le_bytes(), &mut out);
        assert_eq!(out, [0xff, 0x80, 0x40, 255]);
        convert_row(crate::libretro::PIXEL_RGB565, &0xf800u16.to_le_bytes(), &mut out);
        assert_eq!(out, [255, 0, 0, 255]);
        convert_row(crate::libretro::PIXEL_RGB565, &0x07e0u16.to_le_bytes(), &mut out);
        assert_eq!(out, [0, 255, 0, 255]);
        convert_row(crate::libretro::PIXEL_0RGB1555, &0x001fu16.to_le_bytes(), &mut out);
        assert_eq!(out, [0, 0, 255, 255]);
        convert_row(crate::libretro::PIXEL_0RGB1555, &0x7c00u16.to_le_bytes(), &mut out);
        assert_eq!(out, [255, 0, 0, 255]);
    }
}
