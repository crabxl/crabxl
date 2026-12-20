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
pub(crate) type NamedSpool = tempfile::NamedTempFile;
#[cfg(target_arch = "wasm32")]
pub(crate) type NamedSpool = io::Cursor<Vec<u8>>;

pub(crate) fn named(directory: Option<&Path>, prefix: Option<&str>) -> io::Result<NamedSpool> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut builder = tempfile::Builder::new();
        if let Some(prefix) = prefix {
            builder.prefix(prefix);
        }
        match directory {
            Some(directory) => builder.tempfile_in(directory),
            None => builder.tempfile(),
        }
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
    fn remove(self) -> Result<(), (PathBuf, io::Error)>;
}

#[cfg(not(target_arch = "wasm32"))]
impl NamedSpoolExt for NamedSpool {
    fn path_bytes(&self) -> usize {
        self.path().as_os_str().len()
    }
    fn spool_len(&self) -> io::Result<u64> {
        Ok(self.as_file().metadata()?.len())
    }
    fn set_spool_len(&mut self, len: u64) -> io::Result<()> {
        self.as_file().set_len(len)
    }
    fn remove(self) -> Result<(), (PathBuf, io::Error)> {
        let path = self.path().to_owned();
        match self.close() {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err((path, error)),
            _ => Ok(()),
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
