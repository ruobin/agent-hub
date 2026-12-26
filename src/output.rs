//! Command output on disk: the first part and the most recent part, never more than a cap.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

pub const HEAD: u64 = 1024 * 1024;
pub const TAIL: u64 = 7 * 1024 * 1024;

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
}
