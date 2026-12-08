//! VOL archives (`data/<World>/*.vol`).
//!
//! Layout: the 8-byte signature `RESLIST\0`, then entries until the end
//! of the file. Each entry is a 20-byte zero-terminated ASCII name, a
//! little-endian `u32` holding the file offset of the next entry, and the
//! file's bytes compressed with PKWARE DCL "implode" up to that offset.

use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

const SIGNATURE: &[u8; 8] = b"RESLIST\0";
const NAME_LEN: usize = 20;
const HEADER_LEN: usize = NAME_LEN + 4;

#[derive(Debug)]
pub enum VolError {
    Io(io::Error),
    NotAVol,
    BadEntry { offset: usize },
    Decompress { name: String, reason: String },
}

impl fmt::Display for VolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VolError::Io(e) => write!(f, "I/O error: {e}"),
            VolError::NotAVol => write!(f, "not a VOL archive (missing RESLIST signature)"),
            VolError::BadEntry { offset } => write!(f, "damaged VOL entry at offset {offset:#x}"),
            VolError::Decompress { name, reason } => write!(f, "cannot unpack {name}: {reason}"),
        }
    }
}

impl std::error::Error for VolError {}

impl From<io::Error> for VolError {
    fn from(e: io::Error) -> Self {
        VolError::Io(e)
    }
}

/// One file inside an archive.
#[derive(Debug, Clone)]
pub struct VolEntry {
    /// Name as stored (case preserved).
    pub name: String,
    start: usize,
    end: usize,
}

impl VolEntry {
    pub fn packed_len(&self) -> usize {
        self.end - self.start
    }
}

/// A whole archive in memory; entries are unpacked on request.
pub struct Vol {
    bytes: Vec<u8>,
    entries: Vec<VolEntry>,
}

impl Vol {
    pub fn open(path: &Path) -> Result<Self, VolError> {
        Self::from_bytes(fs::read(path)?)
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, VolError> {
        if !bytes.starts_with(SIGNATURE) {
            return Err(VolError::NotAVol);
        }
        let mut entries = Vec::new();
        let mut offset = SIGNATURE.len();
        while offset < bytes.len() {
            let header = bytes
                .get(offset..offset + HEADER_LEN)
                .ok_or(VolError::BadEntry { offset })?;
            let name_len = header[..NAME_LEN]
                .iter()
                .position(|&b| b == 0)
                .ok_or(VolError::BadEntry { offset })?;
            let name_bytes = &header[..name_len];
            if name_bytes.is_empty() || !name_bytes.iter().all(|b| (0x20..0x7f).contains(b)) {
                return Err(VolError::BadEntry { offset });
            }
            let next = u32::from_le_bytes([header[20], header[21], header[22], header[23]]) as usize;
            let start = offset + HEADER_LEN;
            if next <= start || next > bytes.len() {
                return Err(VolError::BadEntry { offset });
            }
            entries.push(VolEntry {
                name: String::from_utf8_lossy(name_bytes).into_owned(),
                start,
                end: next,
            });
            offset = next;
        }
        Ok(Vol { bytes, entries })
    }

    pub fn entries(&self) -> &[VolEntry] {
        &self.entries
    }

    /// Unpacks the entry at `index`.
    pub fn unpack(&self, index: usize) -> Result<Vec<u8>, VolError> {
        let entry = &self.entries[index];
        unpack_stream(&self.bytes[entry.start..entry.end]).map_err(|reason| VolError::Decompress {
            name: entry.name.clone(),
            reason,
        })
    }
}

/// Decompresses one implode stream. Bytes after the stream's end marker
/// (padding) are ignored.
fn unpack_stream(packed: &[u8]) -> Result<Vec<u8>, String> {
    let mut state = explode::Explode::new();
    let mut window = [0u8; 4096];
    let mut buf = state.with_buffer(&mut window);
    let mut out = Vec::with_capacity(packed.len() * 3);
    let mut i = 0;
    while i < packed.len() {
        match buf.feed(packed[i]) {
            Ok(()) => {
                out.extend_from_slice(buf.get());
                if buf.done() {
                    return Ok(out);
                }
                buf.reset();
            }
            Err(explode::Error::IncompleteInput) => i += 1,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("compressed data ends early".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny() -> Vec<u8> {
        // The implode stream for "AIAIAIAIAIAIA" from the `explode` crate docs.
        let packed = [0x00, 0x04, 0x82, 0x24, 0x25, 0x8f, 0x80, 0x7f];
        let mut v = SIGNATURE.to_vec();
        let mut name = [0u8; NAME_LEN];
        name[..7].copy_from_slice(b"Hi.TXT\0");
        v.extend_from_slice(&name);
        let next = (v.len() + 4 + packed.len()) as u32;
        v.extend_from_slice(&next.to_le_bytes());
        v.extend_from_slice(&packed);
        v
    }

    #[test]
    fn lists_and_unpacks() {
        let vol = Vol::from_bytes(tiny()).unwrap();
        assert_eq!(vol.entries().len(), 1);
        assert_eq!(vol.entries()[0].name, "Hi.TXT");
        assert_eq!(vol.unpack(0).unwrap(), b"AIAIAIAIAIAIA");
    }

    #[test]
    fn rejects_other_files() {
        assert!(matches!(Vol::from_bytes(b"hello".to_vec()), Err(VolError::NotAVol)));
    }
}
