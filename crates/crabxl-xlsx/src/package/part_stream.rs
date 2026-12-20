//! Buffered raw-deflate ZIP part reader with CRC32 and size verification.
//!
//! `zip::ZipArchive::by_name` wraps deflated entries in an internal 8 KiB
//! `BufReader` and per-read CRC wrapper. Reading deflated entries via
//! `by_name_raw` + `flate2::bufread::DeflateDecoder` with a larger compressed
//! input buffer (capped at `64 KiB` and bounded by `input_buffer_bytes`) avoids
//! small refill thrashing while preserving identical CRC32 and size checks.

use std::io::{self, BufReader, Read, Seek};
use zip::{CompressionMethod, ZipArchive, read::ZipFile, result::ZipResult};

const MAX_COMPRESSED_BUFFER_BYTES: usize = 64 * 1024;

pub(crate) enum PartStream<'a, R: Read> {
    Zip(ZipFile<'a, R>),
    Deflated {
        decoder: Box<flate2::bufread::DeflateDecoder<BufReader<ZipFile<'a, R>>>>,
        hasher: crc32fast::Hasher,
        expected_crc: u32,
        size: u64,
        read: u64,
        verified: bool,
    },
}

impl<'a, R: Read> PartStream<'a, R> {
    pub(crate) fn from_zip(file: ZipFile<'a, R>) -> Self {
        Self::Zip(file)
    }

    pub(crate) fn size(&self) -> u64 {
        match self {
            Self::Zip(file) => file.size(),
            Self::Deflated { size, .. } => *size,
        }
    }
}

impl<'a, R: Read + Seek> PartStream<'a, R> {
    pub(crate) fn open(
        archive: &'a mut ZipArchive<R>,
        name: &str,
        input_buffer_bytes: usize,
    ) -> ZipResult<Self> {
        let (use_deflated, expected_crc, size) = {
            let raw = archive.by_name_raw(name.as_bytes())?;
            (
                raw.compression() == CompressionMethod::Deflated && !raw.encrypted(),
                raw.crc32(),
                raw.size(),
            )
        };
        if !use_deflated {
            return Ok(Self::Zip(archive.by_name(name)?));
        }
        let raw = archive.by_name_raw(name.as_bytes())?;
        let compressed_cap = input_buffer_bytes.clamp(1, MAX_COMPRESSED_BUFFER_BYTES);
        let decoder = Box::new(flate2::bufread::DeflateDecoder::new(
            BufReader::with_capacity(compressed_cap, raw),
        ));
        Ok(Self::Deflated {
            decoder,
            hasher: crc32fast::Hasher::new(),
            expected_crc,
            size,
            read: 0,
            verified: false,
        })
    }
}

impl<R: Read> Read for PartStream<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Zip(file) => file.read(buf),
            Self::Deflated {
                decoder,
                hasher,
                expected_crc,
                size,
                read,
                verified,
            } => {
                if buf.is_empty() {
                    return Ok(0);
                }
                let n = decoder.read(buf)?;
                if n > 0 {
                    hasher.update(&buf[..n]);
                    *read = read.saturating_add(n as u64);
                    return Ok(n);
                }
                if !*verified {
                    *verified = true;
                    let actual = std::mem::take(hasher).finalize();
                    if actual != *expected_crc || *read != *size {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "Invalid checksum",
                        ));
                    }
                }
                Ok(0)
            }
        }
    }
}
