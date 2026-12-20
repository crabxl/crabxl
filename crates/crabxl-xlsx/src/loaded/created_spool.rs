//! Append-only compressed worksheet spool for created sheets written in row order.
//!
//! Created sheets that only receive sequential row appends encode rows straight
//! into a bounded `DeflateSpool` (1 MiB RAM cap, spilling to disk if larger),
//! avoiding `CellStore` materialization unless random access, edits, or
//! non-matching save options require the in-memory model.
#![cfg(not(target_arch = "wasm32"))]

use crate::{
    RowCells,
    encode::{RowBuffer, StyleContext, ValueEncoding},
    parallel_deflate::DeflateSpool,
    reader::Rows,
    spool::NamedSpool,
    style_reader::{ImportedStyles, StyleRead},
    writer::DEFAULT_COMPRESSION_LEVEL,
};
use crabxl_core::{
    DateEpoch, DateKind, Error, ErrorKind, ReadOptions, ResourceLimits, Result, RowIndex,
    StyleCatalog, StyleId, Worksheet,
};
use std::{
    io::{BufReader, Cursor, Write},
    path::Path,
};
use zip::ZipArchive;

const SHEET_HEADER: &[u8] = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>"#;
const SHEET_FOOTER: &[u8] = b"</sheetData></worksheet>";

enum CreatedSpoolState {
    Open(Box<DeflateSpool>),
    Finalized {
        file: NamedSpool,
        memory: Option<Vec<u8>>,
        level: u8,
        uncompressed: u64,
    },
    Transitioning,
}

pub(crate) enum CreatedSpoolArchive<'a> {
    Memory(&'a [u8]),
    File(&'a NamedSpool),
}

pub(crate) struct CreatedSheetSpool {
    state: CreatedSpoolState,
    next_row: u32,
    cell_count: usize,
    estimated_text_bytes: usize,
    epoch: DateEpoch,
    has_dates: bool,
    date_styles: [Option<StyleId>; 4],
}

impl CreatedSheetSpool {
    pub(crate) fn start(temp_dir: Option<&Path>, epoch: DateEpoch) -> Result<Self> {
        let file = crate::spool::named(temp_dir, Some(".crabxl-created-")).map_err(|error| {
            Error::caused_by(ErrorKind::Io, "Cannot create worksheet spool", error)
        })?;
        let mut spool = DeflateSpool::new(file, DEFAULT_COMPRESSION_LEVEL, 256 * 1024, u64::MAX)
            .map_err(|error| {
                Error::caused_by(ErrorKind::Io, "Cannot start worksheet spool", error)
            })?;
        spool.write_all(SHEET_HEADER).map_err(|error| {
            Error::caused_by(ErrorKind::Io, "Cannot write worksheet spool header", error)
        })?;
        Ok(Self {
            state: CreatedSpoolState::Open(Box::new(spool)),
            next_row: 0,
            cell_count: 0,
            estimated_text_bytes: 0,
            epoch,
            has_dates: false,
            date_styles: [None; 4],
        })
    }

    pub(crate) fn cell_count(&self) -> usize {
        self.cell_count
    }

    pub(crate) fn estimated_model_bytes(&self) -> usize {
        estimated_model_bytes_for(self.cell_count, self.estimated_text_bytes)
    }

    pub(crate) fn epoch(&self) -> DateEpoch {
        self.epoch
    }

    pub(crate) fn set_epoch(&mut self, epoch: DateEpoch) {
        self.epoch = epoch;
    }

    pub(crate) fn has_dates(&self) -> bool {
        self.has_dates
    }

    pub(crate) fn is_open(&self) -> bool {
        matches!(self.state, CreatedSpoolState::Open(_))
    }

    pub(crate) fn level(&self) -> u8 {
        match &self.state {
            CreatedSpoolState::Open(spool) => spool.level(),
            CreatedSpoolState::Finalized { level, .. } => *level,
            CreatedSpoolState::Transitioning => DEFAULT_COMPRESSION_LEVEL,
        }
    }

    pub(crate) fn uncompressed(&self) -> u64 {
        match &self.state {
            CreatedSpoolState::Open(spool) => spool.size(),
            CreatedSpoolState::Finalized { uncompressed, .. } => *uncompressed,
            CreatedSpoolState::Transitioning => 0,
        }
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        match &self.state {
            CreatedSpoolState::Open(spool) => {
                size_of::<DeflateSpool>().saturating_add(spool.retained_bytes())
            }
            CreatedSpoolState::Finalized { memory, .. } => memory.as_ref().map_or(0, Vec::capacity),
            CreatedSpoolState::Transitioning => 0,
        }
    }

    pub(crate) fn next_row(&self) -> u32 {
        self.next_row
    }

    pub(crate) fn date_styles(&self) -> &[Option<StyleId>; 4] {
        &self.date_styles
    }

    pub(crate) fn set_date_style(&mut self, kind: DateKind, id: StyleId) {
        self.date_styles[kind as usize] = Some(id);
    }

    pub(crate) fn append_row_with(
        &mut self,
        styles: StyleContext<'_>,
        encoding: ValueEncoding,
        limits: ResourceLimits,
        max_new_cells: usize,
        max_model_bytes: usize,
        f: impl FnOnce(&mut RowCells<'_>) -> Result<()>,
    ) -> Result<RowIndex> {
        let index = RowIndex::new(self.next_row)?;
        let CreatedSpoolState::Open(spool) = &mut self.state else {
            return Err(Error::new(
                ErrorKind::InvalidState,
                "Created worksheet spool is already finalized",
            ));
        };
        let in_buf = spool.take_in_buf(4096).map_err(|error| {
            Error::caused_by(ErrorKind::Io, "Cannot flush worksheet spool buffer", error)
        })?;
        let start = in_buf.len();
        let mut buffer = RowBuffer {
            data: in_buf,
            maximum: start.saturating_add(limits.max_row_bytes),
        };
        let result = (|| -> Result<(usize, bool)> {
            let mut cells = RowCells::start_append(
                &mut buffer,
                index,
                None,
                limits.max_cell_bytes,
                limits.max_row_cells,
                styles,
                encoding,
            )?;
            f(&mut cells)?;
            let row_has_dates = cells.has_dates();
            let (row_cells, _) = cells.finish()?;
            if row_cells > max_new_cells {
                return Err(Error::new(
                    ErrorKind::LimitExceeded,
                    "Worksheet cell limit exceeded",
                ));
            }
            Ok((row_cells, row_has_dates))
        })();
        match result {
            Ok((row_cells, row_has_dates)) => {
                let added = (buffer.data.len() - start) as u64;
                let next_cells = self.cell_count.saturating_add(row_cells);
                let row_text_bytes = if row_cells == 0 {
                    0
                } else {
                    usize::try_from(added).unwrap_or(usize::MAX)
                };
                let next_text_bytes = self.estimated_text_bytes.saturating_add(row_text_bytes);
                if max_model_bytes != usize::MAX
                    && estimated_model_bytes_for(next_cells, next_text_bytes) > max_model_bytes
                {
                    buffer.data.truncate(start);
                    spool.restore_in_buf(buffer.data);
                    return Err(Error::new(
                        ErrorKind::MemoryBudgetExceeded,
                        "Editable worksheet data or work allowance exceeded",
                    ));
                }
                spool.restore_in_buf(buffer.data);
                spool.commit_in_buf_bytes(added).map_err(|error| {
                    Error::caused_by(ErrorKind::Io, "Cannot commit worksheet spool row", error)
                })?;
                self.next_row += 1;
                self.cell_count = next_cells;
                self.estimated_text_bytes = next_text_bytes;
                self.has_dates |= row_has_dates;
                Ok(index)
            }
            Err(error) => {
                buffer.data.truncate(start);
                spool.restore_in_buf(buffer.data);
                Err(error)
            }
        }
    }

    pub(crate) fn finalize(&mut self) -> Result<()> {
        if matches!(self.state, CreatedSpoolState::Finalized { .. }) {
            return Ok(());
        }
        let CreatedSpoolState::Open(mut spool) =
            std::mem::replace(&mut self.state, CreatedSpoolState::Transitioning)
        else {
            return Err(Error::new(
                ErrorKind::InvalidState,
                "Created worksheet spool is unavailable",
            ));
        };
        spool.write_all(SHEET_FOOTER).map_err(|error| {
            Error::caused_by(ErrorKind::Io, "Cannot write worksheet spool footer", error)
        })?;
        let (file, memory, level, uncompressed) = spool.finish_with_size().map_err(|error| {
            Error::caused_by(ErrorKind::Io, "Cannot finish worksheet spool", error)
        })?;
        self.state = CreatedSpoolState::Finalized {
            file,
            memory,
            level,
            uncompressed,
        };
        Ok(())
    }

    pub(crate) fn finalized_archive(&self) -> Result<(CreatedSpoolArchive<'_>, u64)> {
        match &self.state {
            CreatedSpoolState::Finalized {
                file,
                memory,
                uncompressed,
                ..
            } => {
                let archive = match memory.as_deref() {
                    Some(bytes) => CreatedSpoolArchive::Memory(bytes),
                    None => CreatedSpoolArchive::File(file),
                };
                Ok((archive, *uncompressed))
            }
            _ => Err(Error::new(
                ErrorKind::InvalidState,
                "Created worksheet spool is not finalized",
            )),
        }
    }

    pub(crate) fn materialize_into(
        &mut self,
        sheet: &mut Worksheet,
        catalog: Option<&StyleCatalog>,
        limits: ResourceLimits,
        read_options: ReadOptions,
    ) -> Result<()> {
        self.finalize()?;
        let epoch = self.epoch;
        let imported = match catalog {
            Some(catalog) => Some(ImportedStyles::new(catalog.clone(), usize::MAX)?),
            None => None,
        };
        let style_read = imported.as_ref().map(|imported| StyleRead {
            catalog: &imported.catalog,
            imported,
        });
        let CreatedSpoolState::Finalized { file, memory, .. } = &self.state else {
            return Err(Error::new(
                ErrorKind::InvalidState,
                "Created worksheet spool is not finalized",
            ));
        };
        if let Some(bytes) = memory.as_deref() {
            let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(|error| {
                Error::caused_by(ErrorKind::Archive, "Cannot open worksheet spool", error)
            })?;
            let entry = archive.by_index(0).map_err(|error| {
                Error::caused_by(ErrorKind::Archive, "Cannot read worksheet spool", error)
            })?;
            let mut rows = Rows::new(
                BufReader::with_capacity(
                    limits.input_buffer_bytes,
                    crate::package::part_stream::PartStream::from_zip(entry),
                ),
                "xl/worksheets/spool.xml".to_owned(),
                limits,
                read_options,
                None,
                style_read,
                epoch,
            )?;
            rows.read_into_worksheet(sheet, 0)?;
        } else {
            let reopened = file.reopen().map_err(|error| {
                Error::caused_by(ErrorKind::Io, "Cannot reopen worksheet spool", error)
            })?;
            let mut archive = ZipArchive::new(reopened).map_err(|error| {
                Error::caused_by(ErrorKind::Archive, "Cannot open worksheet spool", error)
            })?;
            let entry = archive.by_index(0).map_err(|error| {
                Error::caused_by(ErrorKind::Archive, "Cannot read worksheet spool", error)
            })?;
            let mut rows = Rows::new(
                BufReader::with_capacity(
                    limits.input_buffer_bytes,
                    crate::package::part_stream::PartStream::from_zip(entry),
                ),
                "xl/worksheets/spool.xml".to_owned(),
                limits,
                read_options,
                None,
                style_read,
                epoch,
            )?;
            rows.read_into_worksheet(sheet, 0)?;
        }
        Ok(())
    }
}

const CELL_STORE_BLOCK_CELLS: usize = 512;
const CELL_STORE_BLOCK_BYTES: usize = 512;

fn estimated_model_bytes_for(cell_count: usize, text_bytes: usize) -> usize {
    if cell_count == 0 {
        return text_bytes;
    }
    let full_blocks = cell_count / CELL_STORE_BLOCK_CELLS;
    let tail = cell_count % CELL_STORE_BLOCK_CELLS;
    let tail_capacity = if tail == 0 {
        0
    } else {
        tail.next_power_of_two().min(CELL_STORE_BLOCK_CELLS)
    };
    let slots = full_blocks
        .saturating_mul(CELL_STORE_BLOCK_CELLS)
        .saturating_add(tail_capacity);
    let blocks = full_blocks.saturating_add(usize::from(tail > 0));
    let storage = slots
        .saturating_mul(size_of::<crabxl_core::Cell>())
        .saturating_add(blocks.saturating_mul(CELL_STORE_BLOCK_BYTES));
    let peak_headroom = CELL_STORE_BLOCK_CELLS.saturating_mul(size_of::<crabxl_core::Cell>());
    storage
        .saturating_add(text_bytes)
        .saturating_add(peak_headroom)
}
