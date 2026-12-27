//! Command output on disk: the first part and the most recent part, never more than a cap.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

pub const HEAD: u64 = 1024 * 1024;
pub const TAIL: u64 = 7 * 1024 * 1024;

/// The files being written, by item. Only the store's thread uses them, so that reading one
/// falls exactly between two events.
pub type Outputs = Arc<Mutex<HashMap<String, OutputFile>>>;

pub struct OutputFile {
    file: File,
    head: u64,
    tail: u64,
    written: u64,
}

impl OutputFile {
    pub fn create(path: &Path) -> std::io::Result<Self> {
        Self::with_limits(path, HEAD, TAIL)
    }

    fn with_limits(path: &Path, head: u64, tail: u64) -> std::io::Result<Self> {
        let file = File::options().read(true).write(true).create(true).truncate(true).open(path)?;
        Ok(Self { file, head, tail, written: 0 })
    }

    /// Past the head, the rest of the file is a ring that overwrites its oldest bytes.
    pub fn write(&mut self, mut bytes: &[u8]) -> std::io::Result<()> {
        while !bytes.is_empty() {
            let (at, room) = if self.written < self.head {
                (self.written, self.head - self.written)
            } else {
                let offset = (self.written - self.head) % self.tail;
                (self.head + offset, self.tail - offset)
            };
            let n = bytes.len().min(room as usize);
            self.file.seek(SeekFrom::Start(at))?;
            self.file.write_all(&bytes[..n])?;
            self.written += n as u64;
            bytes = &bytes[n..];
        }
        Ok(())
    }

    /// The last `max` bytes written, or fewer, and whether that is everything.
    pub fn end(&mut self, max: u64) -> std::io::Result<(Vec<u8>, bool)> {
        if self.written <= self.head + self.tail {
            return read_end(&mut self.file, self.written, max);
        }
        let max = max.min(self.tail);
        let at = (self.written - self.head) % self.tail;
        let new = max.min(at);
        let old = max - new;
        let mut bytes = read_at(&mut self.file, self.head + self.tail - old, old)?;
        bytes.extend(read_at(&mut self.file, self.head + at - new, new)?);
        Ok((bytes, false))
    }

    /// Put the ring back in order and say what was dropped.
    pub fn finish(mut self) -> std::io::Result<()> {
        if self.written <= self.head + self.tail {
            return Ok(());
        }
        let dropped = self.written - self.head - self.tail;
        let mut ring = vec![0; self.tail as usize];
        self.file.seek(SeekFrom::Start(self.head))?;
        self.file.read_exact(&mut ring)?;
        ring.rotate_left(((self.written - self.head) % self.tail) as usize);
        self.file.seek(SeekFrom::Start(self.head))?;
        write!(self.file, "\n[agent-hub: {dropped} bytes dropped]\n")?;
        self.file.write_all(&ring)
    }
}

fn read_at(file: &mut File, at: u64, len: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = vec![0; len as usize];
    file.seek(SeekFrom::Start(at))?;
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn read_end(file: &mut File, len: u64, max: u64) -> std::io::Result<(Vec<u8>, bool)> {
    let n = len.min(max);
    Ok((read_at(file, len - n, n)?, n == len))
}

/// The end of a finished file.
pub fn end_of(path: &Path, max: u64) -> std::io::Result<(Vec<u8>, bool)> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    read_end(&mut file, len, max)
}

/// The cut may have fallen inside a character, whose rest is dropped.
pub fn text((bytes, whole): (Vec<u8>, bool)) -> (String, bool) {
    let cut = if whole { 0 } else { bytes.iter().take(3).take_while(|b| **b & 0xC0 == 0x80).count() };
    (String::from_utf8_lossy(&bytes[cut..]).into_owned(), whole)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(input: &str) -> String {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("o");
        let mut f = OutputFile::with_limits(&path, 4, 6).unwrap();
        for part in input.as_bytes().chunks(3) {
            f.write(part).unwrap();
        }
        f.finish().unwrap();
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn keeps_short_output_whole() {
        assert_eq!(run("0123456789"), "0123456789");
    }

    #[test]
    fn keeps_the_start_and_the_end() {
        assert_eq!(run("0123456789abcdefg"), "0123\n[agent-hub: 7 bytes dropped]\nbcdefg");
    }

    #[test]
    fn the_end_is_in_order_while_it_grows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("o");
        let all: String = ('a'..='z').collect();
        for len in 0..all.len() {
            for max in 0..8 {
                let mut f = OutputFile::with_limits(&path, 4, 6).unwrap();
                for part in all.as_bytes()[..len].chunks(3) {
                    f.write(part).unwrap();
                }
                let (end, whole) = f.end(max).unwrap();
                // Past the cap, only the ring is sure to follow on.
                let n = len.min(max as usize).min(if len > 10 { 6 } else { 10 });
                assert_eq!((String::from_utf8(end).unwrap(), whole), (all[len - n..len].into(), n == len));
                // Reading must not disturb what comes next.
                f.write(b"!").unwrap();
                f.finish().unwrap();
                assert!(std::fs::read_to_string(&path).unwrap().ends_with('!'));
            }
        }
        std::fs::write(&path, "aé").unwrap();
        assert_eq!(text(end_of(&path, 1).unwrap()), ("".into(), false));
        assert_eq!(text(end_of(&path, 2).unwrap()), ("é".into(), false));
        assert_eq!(text(end_of(&path, 9).unwrap()), ("aé".into(), true));
    }
}
