//! Direct-to-ZIP streaming writer using local headers with data descriptors (bit 3)
//! so sequential worksheets deflate straight into the output file without a temp-file spool copy.
#![cfg(not(target_arch = "wasm32"))]

use flate2::{Compress, Compression, FlushCompress, Status};
use std::{
    fs::File,
    io::{self, BufWriter, Read, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

const LOCAL_HEADER_SIG: u32 = 0x0403_4b50;
const DATA_DESCRIPTOR_SIG: u32 = 0x0807_4b50;
const CENTRAL_HEADER_SIG: u32 = 0x0201_4b50;
const ZIP64_EOCD_SIG: u32 = 0x0606_4b50;
const ZIP64_LOCATOR_SIG: u32 = 0x0706_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;
const ZIP64_EXTRA_ID: u16 = 0x0001;

const FLAG_DATA_DESCRIPTOR: u16 = 0x0008;
const METHOD_STORED: u16 = 0;
const METHOD_DEFLATED: u16 = 8;
const DOS_TIME: u16 = 0;
const DOS_DATE: u16 = 0x0021; // 1980-01-01
const U32_MAX_U64: u64 = u32::MAX as u64;

#[derive(Clone, Debug)]
pub(crate) struct DirectZipEntry {
    pub(crate) name: String,
    pub(crate) method: u16,
    pub(crate) flags: u16,
    pub(crate) crc32: u32,
    pub(crate) compressed_size: u64,
    pub(crate) uncompressed_size: u64,
    pub(crate) local_header_offset: u64,
}

/// Sequential ZIP writer backed by an atomic staging file in the target directory.
/// Dropping without `finish()` removes the staging file and leaves `target` untouched.
pub(crate) struct DirectZip {
    writer: BufWriter<NamedTempFile>,
    target: PathBuf,
    offset: u64,
    entries: Vec<DirectZipEntry>,
    scratch: Vec<u8>,
    comment: Vec<u8>,
    existing_permissions: Option<std::fs::Permissions>,
}

impl DirectZip {
    pub(crate) fn create(target: impl AsRef<Path>, buffer_bytes: usize) -> io::Result<Self> {
        let target = target.as_ref().to_path_buf();
        let parent = target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let existing_permissions = std::fs::metadata(&target)
            .ok()
            .map(|metadata| metadata.permissions());
        let mut builder = tempfile::Builder::new();
        builder.prefix(".crabxl-save-").suffix(".tmp");
        #[cfg(unix)]
        if existing_permissions.is_none() {
            use std::os::unix::fs::PermissionsExt;
            // Requested at creation so the process umask applies as for any new file.
            builder.permissions(std::fs::Permissions::from_mode(0o666));
        }
        let staging = builder.tempfile_in(parent)?;
        Ok(Self {
            writer: BufWriter::with_capacity(buffer_bytes.max(256 * 1024), staging),
            target,
            offset: 0,
            entries: Vec::with_capacity(16),
            scratch: Vec::with_capacity(8 * 1024),
            comment: Vec::new(),
            existing_permissions,
        })
    }

    pub(crate) fn set_raw_comment(&mut self, comment: Vec<u8>) {
        self.comment = comment;
    }

    pub(crate) fn path_bytes(&self) -> usize {
        self.target.as_os_str().len()
    }

    fn write_bytes(&mut self, data: &[u8]) -> io::Result<()> {
        self.writer.write_all(data)?;
        self.offset = self.offset.saturating_add(data.len() as u64);
        Ok(())
    }

    /// Write large deflate/stored chunks straight to the staging file, skipping
    /// `BufWriter`'s internal buffer copy while preserving ordering with headers.
    fn write_large_bytes(&mut self, data: &[u8]) -> io::Result<()> {
        if data.len() >= 16 * 1024 {
            self.writer.flush()?;
            self.writer.get_mut().write_all(data)?;
            self.offset = self.offset.saturating_add(data.len() as u64);
            Ok(())
        } else {
            self.write_bytes(data)
        }
    }

    /// Begin streaming a worksheet entry directly into the output ZIP using a local
    /// file header with general-purpose bit 3 (data descriptor).
    pub(crate) fn start_stream(mut self, name: String, level: u8) -> io::Result<DirectSheetStream> {
        let local_header_offset = self.offset;
        let method = if level == 0 {
            METHOD_STORED
        } else {
            METHOD_DEFLATED
        };
        let zip64_local = local_header_offset >= U32_MAX_U64;
        write_local_header(
            &mut self,
            &name,
            method,
            FLAG_DATA_DESCRIPTOR,
            0,
            0,
            0,
            zip64_local,
        )?;
        let compress =
            (level != 0).then(|| Compress::new(Compression::new(u32::from(level)), false));
        Ok(DirectSheetStream {
            zip: self,
            name,
            level,
            method,
            local_header_offset,
            zip64_local,
            compress,
            in_buf: Vec::with_capacity(256 * 1024),
            out_buf: Vec::with_capacity(128 * 1024),
            crc: crc32fast::Hasher::new(),
            uncompressed: 0,
            compressed: 0,
        })
    }

    /// Write a small in-memory part (metadata XML, rels, styles, etc.) with exact header sizes.
    pub(crate) fn write_part_bytes(
        &mut self,
        name: &str,
        level: u8,
        data: &[u8],
    ) -> io::Result<()> {
        let local_header_offset = self.offset;
        let crc32 = crc32fast::hash(data);
        let uncompressed_size = data.len() as u64;
        let (method, payload): (u16, &[u8]) = if level == 0 {
            (METHOD_STORED, data)
        } else {
            self.scratch.clear();
            let mut compressor = Compress::new(Compression::new(u32::from(level)), false);
            let mut input = data;
            loop {
                if self.scratch.capacity() - self.scratch.len() < 4096 {
                    self.scratch.reserve(4096);
                }
                let before_in = compressor.total_in();
                let status = compressor
                    .compress_vec(input, &mut self.scratch, FlushCompress::Finish)
                    .map_err(io::Error::other)?;
                let consumed = (compressor.total_in() - before_in) as usize;
                input = &input[consumed..];
                if status == Status::StreamEnd {
                    break;
                }
            }
            (METHOD_DEFLATED, &self.scratch)
        };
        let compressed_size = payload.len() as u64;
        let zip64_local = uncompressed_size >= U32_MAX_U64 || compressed_size >= U32_MAX_U64;
        // Clone payload slice out of self.scratch when deflated so we can borrow &mut self.
        if method == METHOD_STORED {
            write_local_header(
                self,
                name,
                method,
                0,
                crc32,
                compressed_size,
                uncompressed_size,
                zip64_local,
            )?;
            self.write_bytes(data)?;
        } else {
            let compressed = std::mem::take(&mut self.scratch);
            let res = (|| {
                write_local_header(
                    self,
                    name,
                    method,
                    0,
                    crc32,
                    compressed_size,
                    uncompressed_size,
                    zip64_local,
                )?;
                self.write_bytes(&compressed)
            })();
            self.scratch = compressed;
            res?;
        }
        self.entries.push(DirectZipEntry {
            name: name.to_owned(),
            method,
            flags: 0,
            crc32,
            compressed_size,
            uncompressed_size,
            local_header_offset,
        });
        Ok(())
    }

    /// Copy an already-compressed or stored payload directly from `reader` into the ZIP.
    pub(crate) fn write_raw_entry(
        &mut self,
        name: &str,
        method: u16,
        crc32: u32,
        compressed_size: u64,
        uncompressed_size: u64,
        reader: &mut dyn Read,
    ) -> io::Result<()> {
        let local_header_offset = self.offset;
        let zip64_local = uncompressed_size >= U32_MAX_U64 || compressed_size >= U32_MAX_U64;
        write_local_header(
            self,
            name,
            method,
            0,
            crc32,
            compressed_size,
            uncompressed_size,
            zip64_local,
        )?;
        let mut buf = [0u8; 64 * 1024];
        let mut remaining = compressed_size;
        while remaining > 0 {
            let want = (remaining as usize).min(buf.len());
            let n = reader.read(&mut buf[..want])?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Truncated raw ZIP entry during direct copy",
                ));
            }
            self.write_large_bytes(&buf[..n])?;
            remaining -= n as u64;
        }
        self.entries.push(DirectZipEntry {
            name: name.to_owned(),
            method,
            flags: 0,
            crc32,
            compressed_size,
            uncompressed_size,
            local_header_offset,
        });
        Ok(())
    }

    /// Write an already-compressed or stored in-memory payload directly into the ZIP.
    pub(crate) fn write_raw_bytes(
        &mut self,
        name: &str,
        method: u16,
        crc32: u32,
        uncompressed_size: u64,
        payload: &[u8],
    ) -> io::Result<()> {
        let compressed_size = payload.len() as u64;
        let local_header_offset = self.offset;
        let zip64_local = uncompressed_size >= U32_MAX_U64 || compressed_size >= U32_MAX_U64;
        write_local_header(
            self,
            name,
            method,
            0,
            crc32,
            compressed_size,
            uncompressed_size,
            zip64_local,
        )?;
        self.write_large_bytes(payload)?;
        self.entries.push(DirectZipEntry {
            name: name.to_owned(),
            method,
            flags: 0,
            crc32,
            compressed_size,
            uncompressed_size,
            local_header_offset,
        });
        Ok(())
    }

    /// Copy an already-compressed or stored payload directly from `file` (positioned at
    /// the start of the payload) into the staging file, using `io::copy` (`copy_file_range`
    /// on Linux) with zero user-space buffer copy.
    pub(crate) fn write_raw_file(
        &mut self,
        name: &str,
        method: u16,
        crc32: u32,
        compressed_size: u64,
        uncompressed_size: u64,
        file: &mut std::fs::File,
    ) -> io::Result<()> {
        let local_header_offset = self.offset;
        let zip64_local = uncompressed_size >= U32_MAX_U64 || compressed_size >= U32_MAX_U64;
        write_local_header(
            self,
            name,
            method,
            0,
            crc32,
            compressed_size,
            uncompressed_size,
            zip64_local,
        )?;
        self.writer.flush()?;
        let copied = io::copy(
            &mut std::io::Read::take(file, compressed_size),
            self.writer.get_mut().as_file_mut(),
        )?;
        if copied != compressed_size {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Truncated raw ZIP entry during direct file copy",
            ));
        }
        self.offset = self.offset.saturating_add(copied);
        self.entries.push(DirectZipEntry {
            name: name.to_owned(),
            method,
            flags: 0,
            crc32,
            compressed_size,
            uncompressed_size,
            local_header_offset,
        });
        Ok(())
    }

    /// Write a spooled uncompressed reader by streaming it into the ZIP at `level`.
    pub(crate) fn write_streamed_reader(
        self,
        name: String,
        level: u8,
        reader: &mut dyn Read,
    ) -> io::Result<Self> {
        let mut stream = self.start_stream(name, level)?;
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            stream.write_all(&buf[..n])?;
        }
        let (zip, _) = stream.finish()?;
        Ok(zip)
    }

    /// Retain only central-directory entries matching `keep` (e.g. drop worksheets removed before finish).
    pub(crate) fn retain_entries(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.entries.retain(|entry| keep(&entry.name));
    }

    /// Write the Central Directory, optional Zip64 EOCD/Locator, and EOCD, then
    /// atomically persist the staging file to `target`.
    pub(crate) fn finish(mut self) -> io::Result<()> {
        let cd_bytes = encode_central_directory(&self.entries, self.offset, &self.comment);
        self.write_bytes(&cd_bytes)?;
        self.writer.flush()?;
        let staging = self
            .writer
            .into_inner()
            .map_err(io::IntoInnerError::into_error)?;
        let file: &File = staging.as_file();
        if let Some(permissions) = std::fs::metadata(&self.target)
            .ok()
            .map(|metadata| metadata.permissions())
            .or(self.existing_permissions)
        {
            file.set_permissions(permissions)?;
        }
        staging.persist(&self.target).map_err(|err| err.error)?;
        Ok(())
    }

    /// Finalize the archive in the staging file and stream it into `output` without
    /// persisting to `target` (supports `Writer::create` finalized via `finish_into`).
    pub(crate) fn finish_into_writer<W: Write>(mut self, mut output: W) -> io::Result<W> {
        let cd_bytes = encode_central_directory(&self.entries, self.offset, &self.comment);
        self.write_bytes(&cd_bytes)?;
        self.writer.flush()?;
        let mut staging = self
            .writer
            .into_inner()
            .map_err(io::IntoInnerError::into_error)?;
        io::Seek::rewind(staging.as_file_mut())?;
        let mut reader = io::BufReader::with_capacity(256 * 1024, staging.as_file_mut());
        io::copy(&mut reader, &mut output)?;
        output.flush()?;
        Ok(output)
    }
}

/// Active worksheet streaming directly into `DirectZip` with a local header + data descriptor.
pub(crate) struct DirectSheetStream {
    zip: DirectZip,
    name: String,
    level: u8,
    method: u16,
    local_header_offset: u64,
    zip64_local: bool,
    compress: Option<Compress>,
    in_buf: Vec<u8>,
    out_buf: Vec<u8>,
    crc: crc32fast::Hasher,
    uncompressed: u64,
    compressed: u64,
}

impl DirectSheetStream {
    const IN_CHUNK: usize = 256 * 1024;

    pub(crate) fn level(&self) -> u8 {
        self.level
    }

    pub(crate) fn path_bytes(&self) -> usize {
        self.zip.path_bytes()
    }

    pub(crate) fn capacity(&self) -> usize {
        self.in_buf.capacity() + self.out_buf.capacity()
    }

    /// Ensure at least `min_spare` bytes of spare capacity in `in_buf` and take it for direct
    /// zero-copy row encoding. Always pair with [`Self::restore_in_buf`].
    pub(crate) fn take_in_buf(&mut self, min_spare: usize) -> io::Result<Vec<u8>> {
        if self.in_buf.capacity() - self.in_buf.len() < min_spare {
            self.flush_in_buf()?;
        }
        Ok(std::mem::take(&mut self.in_buf))
    }

    pub(crate) fn restore_in_buf(&mut self, buf: Vec<u8>) {
        self.in_buf = buf;
    }

    pub(crate) fn commit_in_buf_bytes(&mut self, added: u64) -> io::Result<()> {
        self.uncompressed = self.uncompressed.saturating_add(added);
        if self.in_buf.len() >= Self::IN_CHUNK {
            self.flush_in_buf()?;
        }
        Ok(())
    }

    fn flush_in_buf(&mut self) -> io::Result<()> {
        if self.in_buf.is_empty() {
            return Ok(());
        }
        let data = std::mem::take(&mut self.in_buf);
        self.crc.update(&data);
        let result = if self.compress.is_some() {
            self.pump(&data, FlushCompress::None)
        } else {
            self.compressed = self.compressed.saturating_add(data.len() as u64);
            self.zip.write_large_bytes(&data)
        };
        self.in_buf = data;
        self.in_buf.clear();
        result
    }

    fn pump(&mut self, mut input: &[u8], flush: FlushCompress) -> io::Result<()> {
        let Some(compress) = self.compress.as_mut() else {
            return Ok(());
        };
        loop {
            let before_in = compress.total_in();
            let status = compress
                .compress_vec(input, &mut self.out_buf, flush)
                .map_err(io::Error::other)?;
            let consumed = (compress.total_in() - before_in) as usize;
            input = &input[consumed..];
            if self.out_buf.len() >= self.out_buf.capacity() - 1024
                || (flush == FlushCompress::Finish && !self.out_buf.is_empty())
            {
                self.compressed = self.compressed.saturating_add(self.out_buf.len() as u64);
                self.zip.write_large_bytes(&self.out_buf)?;
                self.out_buf.clear();
            }
            let done = match flush {
                FlushCompress::Finish => status == Status::StreamEnd,
                _ => input.is_empty() && (consumed == 0 || status == Status::Ok),
            };
            if done {
                return Ok(());
            }
        }
    }

    /// Finish the compressed stream, write the data descriptor, record the entry,
    /// and return ownership of `DirectZip` back to the workbook writer.
    pub(crate) fn finish(mut self) -> io::Result<(DirectZip, String)> {
        self.flush_in_buf()?;
        if self.compress.is_some() {
            self.pump(&[], FlushCompress::Finish)?;
            if !self.out_buf.is_empty() {
                self.compressed = self.compressed.saturating_add(self.out_buf.len() as u64);
                self.zip.write_bytes(&self.out_buf)?;
                self.out_buf.clear();
            }
        }
        let crc32 = self.crc.finalize();
        let zip64_dd =
            self.zip64_local || self.compressed >= U32_MAX_U64 || self.uncompressed >= U32_MAX_U64;
        if zip64_dd {
            let mut dd = [0u8; 24];
            dd[0..4].copy_from_slice(&DATA_DESCRIPTOR_SIG.to_le_bytes());
            dd[4..8].copy_from_slice(&crc32.to_le_bytes());
            dd[8..16].copy_from_slice(&self.compressed.to_le_bytes());
            dd[16..24].copy_from_slice(&self.uncompressed.to_le_bytes());
            self.zip.write_bytes(&dd)?;
        } else {
            let mut dd = [0u8; 16];
            dd[0..4].copy_from_slice(&DATA_DESCRIPTOR_SIG.to_le_bytes());
            dd[4..8].copy_from_slice(&crc32.to_le_bytes());
            dd[8..12].copy_from_slice(&(self.compressed as u32).to_le_bytes());
            dd[12..16].copy_from_slice(&(self.uncompressed as u32).to_le_bytes());
            self.zip.write_bytes(&dd)?;
        }
        let part_name = self.name;
        self.zip.entries.push(DirectZipEntry {
            name: part_name.clone(),
            method: self.method,
            flags: FLAG_DATA_DESCRIPTOR,
            crc32,
            compressed_size: self.compressed,
            uncompressed_size: self.uncompressed,
            local_header_offset: self.local_header_offset,
        });
        Ok((self.zip, part_name))
    }
}

impl Write for DirectSheetStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.write_all(buf)?;
        Ok(buf.len())
    }
    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        if buf.is_empty() {
            return Ok(());
        }
        self.uncompressed = self.uncompressed.saturating_add(buf.len() as u64);
        if self.in_buf.len() + buf.len() <= Self::IN_CHUNK {
            self.in_buf.extend_from_slice(buf);
            return Ok(());
        }
        self.flush_in_buf()?;
        if buf.len() < Self::IN_CHUNK {
            self.in_buf.extend_from_slice(buf);
            return Ok(());
        }
        self.crc.update(buf);
        if self.compress.is_some() {
            self.pump(buf, FlushCompress::None)
        } else {
            self.compressed = self.compressed.saturating_add(buf.len() as u64);
            self.zip.write_bytes(buf)
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        self.flush_in_buf()?;
        if !self.out_buf.is_empty() {
            self.compressed = self.compressed.saturating_add(self.out_buf.len() as u64);
            self.zip.write_bytes(&self.out_buf)?;
            self.out_buf.clear();
        }
        self.zip.writer.flush()
    }
}

#[allow(clippy::too_many_arguments)]
fn write_local_header(
    zip: &mut DirectZip,
    name: &str,
    method: u16,
    flags: u16,
    crc32: u32,
    compressed_size: u64,
    uncompressed_size: u64,
    zip64: bool,
) -> io::Result<()> {
    let name_bytes = name.as_bytes();
    let mut header = Vec::with_capacity(30 + name_bytes.len() + if zip64 { 20 } else { 0 });
    header.extend_from_slice(&LOCAL_HEADER_SIG.to_le_bytes());
    header.extend_from_slice(&(if zip64 { 45u16 } else { 20u16 }).to_le_bytes());
    header.extend_from_slice(&flags.to_le_bytes());
    header.extend_from_slice(&method.to_le_bytes());
    header.extend_from_slice(&DOS_TIME.to_le_bytes());
    header.extend_from_slice(&DOS_DATE.to_le_bytes());
    header.extend_from_slice(&crc32.to_le_bytes());
    let (comp_field, uncomp_field, extra_len) = if zip64 {
        (u32::MAX, u32::MAX, 20u16)
    } else {
        (compressed_size as u32, uncompressed_size as u32, 0u16)
    };
    header.extend_from_slice(&comp_field.to_le_bytes());
    header.extend_from_slice(&uncomp_field.to_le_bytes());
    header.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
    header.extend_from_slice(&extra_len.to_le_bytes());
    header.extend_from_slice(name_bytes);
    if zip64 {
        header.extend_from_slice(&ZIP64_EXTRA_ID.to_le_bytes());
        header.extend_from_slice(&16u16.to_le_bytes());
        header.extend_from_slice(&uncompressed_size.to_le_bytes());
        header.extend_from_slice(&compressed_size.to_le_bytes());
    }
    zip.write_bytes(&header)
}

pub(crate) fn encode_central_directory(
    entries: &[DirectZipEntry],
    cd_offset: u64,
    comment: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(entries.len() * 80 + 128);
    for entry in entries {
        let need_uncomp = entry.uncompressed_size >= U32_MAX_U64;
        let need_comp = entry.compressed_size >= U32_MAX_U64;
        let need_offset = entry.local_header_offset >= U32_MAX_U64;
        let zip64 = need_uncomp || need_comp || need_offset;
        let mut extra = Vec::new();
        if zip64 {
            let mut body = Vec::with_capacity(24);
            if need_uncomp {
                body.extend_from_slice(&entry.uncompressed_size.to_le_bytes());
            }
            if need_comp {
                body.extend_from_slice(&entry.compressed_size.to_le_bytes());
            }
            if need_offset {
                body.extend_from_slice(&entry.local_header_offset.to_le_bytes());
            }
            extra.extend_from_slice(&ZIP64_EXTRA_ID.to_le_bytes());
            extra.extend_from_slice(&(body.len() as u16).to_le_bytes());
            extra.extend_from_slice(&body);
        }
        let name_bytes = entry.name.as_bytes();
        let version = if zip64 { 45u16 } else { 20u16 };
        out.extend_from_slice(&CENTRAL_HEADER_SIG.to_le_bytes());
        out.extend_from_slice(&version.to_le_bytes()); // version made by
        out.extend_from_slice(&version.to_le_bytes()); // version needed
        out.extend_from_slice(&entry.flags.to_le_bytes());
        out.extend_from_slice(&entry.method.to_le_bytes());
        out.extend_from_slice(&DOS_TIME.to_le_bytes());
        out.extend_from_slice(&DOS_DATE.to_le_bytes());
        out.extend_from_slice(&entry.crc32.to_le_bytes());
        out.extend_from_slice(
            &(if need_comp {
                u32::MAX
            } else {
                entry.compressed_size as u32
            })
            .to_le_bytes(),
        );
        out.extend_from_slice(
            &(if need_uncomp {
                u32::MAX
            } else {
                entry.uncompressed_size as u32
            })
            .to_le_bytes(),
        );
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&(extra.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // comment len
        out.extend_from_slice(&0u16.to_le_bytes()); // disk number start
        out.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        out.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        out.extend_from_slice(
            &(if need_offset {
                u32::MAX
            } else {
                entry.local_header_offset as u32
            })
            .to_le_bytes(),
        );
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(&extra);
    }
    let cd_size = out.len() as u64;
    let count = entries.len() as u64;
    let need_zip64_eocd =
        count >= u64::from(u16::MAX) || cd_size >= U32_MAX_U64 || cd_offset >= U32_MAX_U64;
    if need_zip64_eocd {
        let zip64_eocd_offset = cd_offset.saturating_add(cd_size);
        out.extend_from_slice(&ZIP64_EOCD_SIG.to_le_bytes());
        out.extend_from_slice(&44u64.to_le_bytes()); // size of remaining record
        out.extend_from_slice(&45u16.to_le_bytes()); // version made by
        out.extend_from_slice(&45u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u32.to_le_bytes()); // disk number
        out.extend_from_slice(&0u32.to_le_bytes()); // disk with start of CD
        out.extend_from_slice(&count.to_le_bytes()); // entries on disk
        out.extend_from_slice(&count.to_le_bytes()); // total entries
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        // Zip64 EOCD Locator
        out.extend_from_slice(&ZIP64_LOCATOR_SIG.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // disk with zip64 EOCD
        out.extend_from_slice(&zip64_eocd_offset.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes()); // total disks
    }
    // End of Central Directory Record
    out.extend_from_slice(&EOCD_SIG.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk number
    out.extend_from_slice(&0u16.to_le_bytes()); // disk with CD
    let count16 = if count >= u64::from(u16::MAX) {
        u16::MAX
    } else {
        count as u16
    };
    out.extend_from_slice(&count16.to_le_bytes());
    out.extend_from_slice(&count16.to_le_bytes());
    out.extend_from_slice(
        &(if cd_size >= U32_MAX_U64 {
            u32::MAX
        } else {
            cd_size as u32
        })
        .to_le_bytes(),
    );
    out.extend_from_slice(
        &(if cd_offset >= U32_MAX_U64 {
            u32::MAX
        } else {
            cd_offset as u32
        })
        .to_le_bytes(),
    );
    let comment_len = comment.len().min(u16::MAX as usize);
    out.extend_from_slice(&(comment_len as u16).to_le_bytes());
    out.extend_from_slice(&comment[..comment_len]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zip64_central_directory_emits_locator_and_extra_for_large_entry() {
        let entries = vec![DirectZipEntry {
            name: "xl/worksheets/sheet1.xml".to_owned(),
            method: METHOD_DEFLATED,
            flags: FLAG_DATA_DESCRIPTOR,
            crc32: 0x1234_5678,
            compressed_size: U32_MAX_U64 + 100,
            uncompressed_size: U32_MAX_U64 + 5000,
            local_header_offset: 0,
        }];
        let cd = encode_central_directory(&entries, U32_MAX_U64 + 200, &[]);
        // Must contain Zip64 EOCD signature, Zip64 locator signature, and EOCD signature
        assert!(cd.windows(4).any(|w| w == ZIP64_EOCD_SIG.to_le_bytes()));
        assert!(cd.windows(4).any(|w| w == ZIP64_LOCATOR_SIG.to_le_bytes()));
        assert!(cd.ends_with(&[0, 0])); // 0 comment length at end of EOCD
        let eocd_start = cd.len() - 22;
        assert_eq!(&cd[eocd_start..eocd_start + 4], &EOCD_SIG.to_le_bytes());
        assert_eq!(
            &cd[eocd_start + 16..eocd_start + 20],
            &u32::MAX.to_le_bytes()
        );
    }
}
