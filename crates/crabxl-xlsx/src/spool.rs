use std::{
    io,
    path::{Path, PathBuf},
};

#[cfg(not(target_arch = "wasm32"))]
pub(crate) type AnonymousSpool = std::fs::File;
#[cfg(target_arch = "wasm32")]
pub(crate) type AnonymousSpool = io::Cursor<Vec<u8>>;

pub(crate) fn anonymous(directory: Option<&Path>) -> io::Result<AnonymousSpool> {
    #[cfg(not(target_arch = "wasm32"))]
    match directory {
        Some(directory) => tempfile::tempfile_in(directory),
        None => tempfile::tempfile(),
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = directory;
        Ok(io::Cursor::default())
    }
}

pub(crate) fn into_payload(spool: AnonymousSpool) -> io::Result<crabxl_core::BinaryPayload> {
    #[cfg(not(target_arch = "wasm32"))]
    return crabxl_core::BinaryPayload::from_file(spool);
    #[cfg(target_arch = "wasm32")]
    Ok(spool.into_inner().into())
}

#[cfg(not(target_arch = "wasm32"))]
const MEMORY_SPOOL_LIMIT: usize = 64 * 1024 * 1024;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) enum NamedSpool {
    Memory(io::Cursor<Vec<u8>>),
    File(tempfile::NamedTempFile),
}

#[cfg(not(target_arch = "wasm32"))]
impl NamedSpool {
    fn spill(&mut self) -> io::Result<&mut tempfile::NamedTempFile> {
        if let Self::Memory(cursor) = self {
            use io::{Seek, Write};
            let pos = cursor.position();
            let mut file = tempfile::NamedTempFile::new()?;
            file.write_all(cursor.get_ref())?;
            file.seek(io::SeekFrom::Start(pos))?;
            *self = Self::File(file);
        }
        match self {
            Self::File(file) => Ok(file),
            Self::Memory(_) => unreachable!(),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl io::Read for NamedSpool {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Memory(cursor) => cursor.read(buf),
            Self::File(file) => file.read(buf),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl io::Write for NamedSpool {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Memory(cursor) => {
                let end = cursor.position().saturating_add(buf.len() as u64);
                if end > MEMORY_SPOOL_LIMIT as u64 {
                    self.spill()?.write(buf)
                } else {
                    cursor.write(buf)
                }
            }
            Self::File(file) => file.write(buf),
        }
    }
    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        match self {
            Self::Memory(cursor) => {
                let end = cursor.position().saturating_add(buf.len() as u64);
                if end > MEMORY_SPOOL_LIMIT as u64 {
                    self.spill()?.write_all(buf)
                } else {
                    cursor.write_all(buf)
                }
            }
            Self::File(file) => file.write_all(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Memory(cursor) => cursor.flush(),
            Self::File(file) => file.flush(),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl io::Seek for NamedSpool {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        match self {
            Self::Memory(cursor) => cursor.seek(pos),
            Self::File(file) => file.seek(pos),
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) type NamedSpool = io::Cursor<Vec<u8>>;

pub(crate) fn named(directory: Option<&Path>, prefix: Option<&str>) -> io::Result<NamedSpool> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if directory.is_none() {
            return Ok(NamedSpool::Memory(io::Cursor::new(Vec::new())));
        }
        let mut builder = tempfile::Builder::new();
        if let Some(prefix) = prefix {
            builder.prefix(prefix);
        }
        let file = match directory {
            Some(directory) => builder.tempfile_in(directory)?,
            None => builder.tempfile()?,
        };
        Ok(NamedSpool::File(file))
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (directory, prefix);
        Ok(io::Cursor::default())
    }
}

pub(crate) trait NamedSpoolExt {
    fn path_bytes(&self) -> usize;
    fn spool_len(&self) -> io::Result<u64>;
    fn set_spool_len(&mut self, len: u64) -> io::Result<()>;
    fn as_memory_slice(&self) -> Option<&[u8]>;
    fn remove(self) -> Result<(), (PathBuf, io::Error)>;
}

#[cfg(not(target_arch = "wasm32"))]
impl NamedSpoolExt for NamedSpool {
    fn path_bytes(&self) -> usize {
        match self {
            Self::Memory(_) => 0,
            Self::File(file) => file.path().as_os_str().len(),
        }
    }
    fn spool_len(&self) -> io::Result<u64> {
        match self {
            Self::Memory(cursor) => Ok(cursor.get_ref().len() as u64),
            Self::File(file) => Ok(file.as_file().metadata()?.len()),
        }
    }
    fn set_spool_len(&mut self, len: u64) -> io::Result<()> {
        match self {
            Self::Memory(cursor) => {
                if len > MEMORY_SPOOL_LIMIT as u64 {
                    self.spill()?.as_file().set_len(len)
                } else {
                    let len = usize::try_from(len).map_err(|_| io::ErrorKind::FileTooLarge)?;
                    let bytes = cursor.get_mut();
                    bytes.try_reserve(len.saturating_sub(bytes.len()))?;
                    bytes.resize(len, 0);
                    Ok(())
                }
            }
            Self::File(file) => file.as_file().set_len(len),
        }
    }
    fn as_memory_slice(&self) -> Option<&[u8]> {
        match self {
            Self::Memory(cursor) => Some(cursor.get_ref()),
            Self::File(_) => None,
        }
    }
    fn remove(self) -> Result<(), (PathBuf, io::Error)> {
        match self {
            Self::Memory(_) => Ok(()),
            Self::File(file) => {
                let path = file.path().to_owned();
                match file.close() {
                    Err(error) if error.kind() != io::ErrorKind::NotFound => Err((path, error)),
                    _ => Ok(()),
                }
            }
        }
    }
}

#[cfg(any(target_arch = "wasm32", test))]
impl NamedSpoolExt for io::Cursor<Vec<u8>> {
    fn path_bytes(&self) -> usize {
        0
    }
    fn spool_len(&self) -> io::Result<u64> {
        Ok(self.get_ref().len() as u64)
    }
    fn set_spool_len(&mut self, len: u64) -> io::Result<()> {
        let len = usize::try_from(len).map_err(|_| io::ErrorKind::FileTooLarge)?;
        let bytes = self.get_mut();
        bytes.try_reserve(len.saturating_sub(bytes.len()))?;
        bytes.resize(len, 0);
        Ok(())
    }
    fn as_memory_slice(&self) -> Option<&[u8]> {
        Some(self.get_ref())
    }
    fn remove(self) -> Result<(), (PathBuf, io::Error)> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, Write};

    #[test]
    fn memory_spool_rewrites_and_truncates_without_a_path() -> io::Result<()> {
        let mut spool = io::Cursor::new(Vec::new());
        assert_eq!(spool.path_bytes(), 0);
        assert_eq!(spool.spool_len()?, 0);
        spool.write_all(b"long header")?;
        spool.rewind()?;
        spool.write_all(b"new")?;
        spool.set_spool_len(3)?;
        assert_eq!(spool.position(), 3);
        assert_eq!(spool.spool_len()?, 3);
        spool.rewind()?;
        let mut output = Vec::new();
        spool.read_to_end(&mut output)?;
        assert_eq!(output, b"new");
        assert_eq!(
            spool
                .set_spool_len(u64::MAX)
                .err()
                .map(|error| error.kind()),
            Some(if usize::BITS == 64 {
                io::ErrorKind::OutOfMemory
            } else {
                io::ErrorKind::FileTooLarge
            })
        );
        assert!(spool.remove().is_ok());
        Ok(())
    }
}
