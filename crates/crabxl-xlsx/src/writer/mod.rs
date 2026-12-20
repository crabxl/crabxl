// SPDX-License-Identifier: MIT
// Sequential spooling, scalar XML layouts and packaging adapted from rust_xlsxwriter,
// Copyright 2022-2026 John McNamara. Source provenance: third_party/ports.json.

mod finish;
mod hyperlinks;
mod interleaved;
mod live_hyperlinks;
mod merged_rows;
mod rows;
mod sheet;
mod styles;
pub(crate) use merged_rows::{MergedRowCells, next_merged_row};

use crate::encode::{
    CellView, DateStyleIds, RowBuffer, StyleContext, ValueEncoding, validate_xml_text,
};
use crate::spool::{NamedSpool, NamedSpoolExt};
use crabxl_core::{
    CellStyle, DateEpoch, Error, ErrorKind, MAX_COLUMNS, Result, Row, RowIndex, StyleCatalog,
    StyleId, StyleLimits, StyleRegistry,
};
use std::{
    io::{self, BufReader, BufWriter, Seek, Write},
    path::PathBuf,
};
use zip::{ZipWriter, write::SimpleFileOptions};

use crate::xml::{MAIN_URI as MAIN, OFFICE_REL_URI as REL};
const HEADER: &[u8] = b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetFormatPr baseColWidth=\"8\" defaultRowHeight=\"15\"/><sheetData>";
const SHEET_FORMAT: &[u8] = b"<sheetFormatPr baseColWidth=\"8\" defaultRowHeight=\"15\"/>";
const FOOTER: &[u8] = b"</sheetData></worksheet>";

/// XLSX serialization of nonfinite numeric values and formula caches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NonFiniteWritePolicy {
    /// Reject the value before any XML is committed. XLSX cannot store NaN or
    /// infinity, so this is the lossless default.
    #[default]
    Reject,
    /// Write a present blank cell in place of the value.
    Blank,
}

/// Serialization of optional formula flags and empty data-table inputs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FormulaWritePolicy {
    /// Omit newly assigned false flags and empty table inputs, which are the
    /// schema defaults. Original source flag spellings are retained.
    #[default]
    OmitDefaults,
    /// Retain explicit optional false flags and empty table inputs.
    RetainExplicit,
}

/// Serialization of alignment attributes with zero/false values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StyleWritePolicy {
    /// Omit attributes equal to their schema defaults, such as zero rotations
    /// and false wrap flags.
    #[default]
    OmitDefaults,
    /// Write explicitly set optional alignment attributes.
    RetainExplicit,
}

/// Configurable resource limits for sequential worksheet spooling.
/// These bound managed buffers/metadata and temporary XML, not process RSS.
#[derive(Clone, Debug)]
pub struct WriteOptions {
    /// ZIP level 0..=9: 0 stores without compression; 1..=9 uses Deflate.
    /// None uses level 1 (fast Deflate). Worksheets of 4 MiB or more are
    /// compressed on up to 4 threads on native targets.
    pub compression_level: Option<u8>,
    /// Owned temporary files are created here; None uses the system directory.
    /// On wasm32, spools live in memory and this setting is ignored.
    pub temp_directory: Option<PathBuf>,
    /// Buffer for the one active worksheet's temporary file.
    pub buffer_bytes: usize,
    /// Maximum worksheet names and temporary files.
    pub max_sheets: usize,
    /// Managed sheet catalog/name allocation budget, excluding allocator overhead.
    pub max_metadata_bytes: usize,
    /// Maximum encoded bytes in one row buffer.
    pub max_row_bytes: usize,
    /// Maximum decoded UTF-8 bytes in one scalar payload.
    pub max_cell_bytes: usize,
    /// Maximum present cells in one sparse row.
    pub max_row_cells: usize,
    /// Maximum temporary XML bytes across all sheets, including buffered bytes.
    pub max_temp_bytes: u64,
    /// Maximum temporary XML bytes in one sheet.
    pub max_sheet_bytes: u64,
    /// Maximum shared basic cell formats, including five initial records.
    pub max_styles: usize,
    /// Select the workbook's 1904 date epoch.
    pub date_1904: bool,
    /// Encode calendar and clock values as ISO date cells; durations remain numeric.
    pub iso_dates: bool,
    /// NaN and infinity: rejected by default, or written as blank cells.
    pub non_finite: NonFiniteWritePolicy,
    /// Omission of default formula flags or explicit retention.
    pub formula_attributes: FormulaWritePolicy,
    /// Omission of default alignment attributes or explicit retention.
    pub style_attributes: StyleWritePolicy,
    /// The Office theme, opaque or validated custom bytes, or explicit omission.
    pub theme: crate::ThemeWritePolicy,
    /// Zero-based active display sheet, checked against the completed catalog.
    pub active_sheet: usize,
}
impl Default for WriteOptions {
    fn default() -> Self {
        Self {
            compression_level: None,
            temp_directory: None,
            buffer_bytes: 32768,
            max_sheets: usize::MAX,
            max_metadata_bytes: usize::MAX,
            max_row_bytes: isize::MAX as usize,
            max_cell_bytes: usize::MAX,
            max_row_cells: MAX_COLUMNS as usize,
            max_temp_bytes: u64::MAX,
            max_sheet_bytes: u64::MAX,
            date_1904: false,
            iso_dates: false,
            non_finite: NonFiniteWritePolicy::default(),
            formula_attributes: FormulaWritePolicy::default(),
            style_attributes: StyleWritePolicy::default(),
            theme: crate::ThemeWritePolicy::default(),
            active_sheet: 0,
            max_styles: 64_000,
        }
    }
}

/// Progress including logical temporary bytes, which also count unflushed XML.
#[derive(Clone, Copy, Debug, Default)]
pub struct WriteStats {
    /// Successfully spooled rows.
    pub rows: u64,
    /// Successfully spooled cells.
    pub cells: u64,
    /// Maximum temporary worksheet bytes retained during this writer's lifetime.
    pub peak_temp_bytes: u64,
}
struct StoredSheet {
    kind: crate::SheetKind,
    id: usize,
    name: String,
    file: Option<NamedSpool>,
    #[cfg(not(target_arch = "wasm32"))]
    direct_part: Option<String>,
    #[cfg(not(target_arch = "wasm32"))]
    compressed_level: Option<u8>,
    #[cfg(not(target_arch = "wasm32"))]
    compressed_memory: Option<Vec<u8>>,
    #[cfg(not(target_arch = "wasm32"))]
    reopened_spool: Option<std::fs::File>,
    visibility: crabxl_core::SheetVisibility,
    relationships: Option<Vec<u8>>,
    relationship_spool: Option<NamedSpool>,
    live_events: Option<live_hyperlinks::Events>,
    live_insert: Option<(u64, bool)>,
    features: Option<Box<crate::features::package::SheetOutput>>,
}
enum SheetOutput {
    Raw(BufWriter<NamedSpool>),
    #[cfg(not(target_arch = "wasm32"))]
    Deflate(Box<crate::parallel_deflate::DeflateSpool>),
    #[cfg(not(target_arch = "wasm32"))]
    Direct(Box<crate::direct_zip::DirectSheetStream>),
    #[cfg(not(target_arch = "wasm32"))]
    Transitioning,
}
impl SheetOutput {
    fn raw_mut(&mut self) -> io::Result<&mut BufWriter<NamedSpool>> {
        match self {
            Self::Raw(raw) => Ok(raw),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Deflate(_) | Self::Direct(_) | Self::Transitioning => Err(io::Error::other(
                "Cannot rewrite worksheet header after rows are compressed",
            )),
        }
    }
    fn path_bytes(&self) -> usize {
        match self {
            Self::Raw(raw) => raw.get_ref().path_bytes(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Deflate(spool) => spool.path_bytes(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Direct(stream) => stream.path_bytes(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Transitioning => 0,
        }
    }
    fn capacity(&self) -> usize {
        match self {
            Self::Raw(raw) => raw.capacity(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Deflate(spool) => spool.capacity(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Direct(stream) => stream.capacity(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Transitioning => 0,
        }
    }
    fn into_file(self) -> Option<NamedSpool> {
        match self {
            Self::Raw(raw) => Some(raw.into_parts().0),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Deflate(spool) => Some(spool.into_file()),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Direct(_) | Self::Transitioning => None,
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn finish(self) -> io::Result<FinishedSheetOutput> {
        match self {
            Self::Raw(raw) => raw
                .into_inner()
                .map(|file| FinishedSheetOutput::Spool {
                    file,
                    memory: None,
                    level: None,
                })
                .map_err(io::IntoInnerError::into_error),
            Self::Deflate(spool) => {
                spool
                    .finish()
                    .map(|(file, memory, level)| FinishedSheetOutput::Spool {
                        file,
                        memory,
                        level: Some(level),
                    })
            }
            Self::Direct(stream) => {
                let level = stream.level();
                stream
                    .finish()
                    .map(|(zip, part_name)| FinishedSheetOutput::Direct {
                        zip,
                        part_name,
                        level,
                    })
            }
            Self::Transitioning => Err(io::Error::other("Worksheet spool is unavailable")),
        }
    }
    #[cfg(target_arch = "wasm32")]
    fn finish(self) -> io::Result<NamedSpool> {
        match self {
            Self::Raw(raw) => raw.into_inner().map_err(io::IntoInnerError::into_error),
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn upgrade_to_direct(
        &mut self,
        zip: crate::direct_zip::DirectZip,
        part_name: String,
        level: u8,
    ) -> io::Result<()> {
        use std::io::Read;
        if !matches!(self, Self::Raw(_)) {
            return Ok(());
        }
        let Self::Raw(raw) = std::mem::replace(self, Self::Transitioning) else {
            unreachable!()
        };
        let mut file = raw.into_inner().map_err(io::IntoInnerError::into_error)?;
        file.rewind()?;
        let mut header = Vec::new();
        file.read_to_end(&mut header)?;
        drop(file);
        let mut stream = zip.start_stream(part_name, level)?;
        stream.write_all(&header)?;
        *self = Self::Direct(Box::new(stream));
        Ok(())
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn upgrade_to_deflate(
        &mut self,
        level: u8,
        buffer_bytes: usize,
        max_temp_bytes: u64,
    ) -> io::Result<()> {
        use std::io::Read;
        if !matches!(self, Self::Raw(_)) {
            return Ok(());
        }
        let Self::Raw(raw) = std::mem::replace(self, Self::Transitioning) else {
            unreachable!()
        };
        let mut file = raw.into_inner().map_err(io::IntoInnerError::into_error)?;
        file.rewind()?;
        let mut header = Vec::new();
        file.read_to_end(&mut header)?;
        file.rewind()?;
        file.set_spool_len(0)?;
        let mut spool =
            crate::parallel_deflate::DeflateSpool::new(file, level, buffer_bytes, max_temp_bytes)?;
        spool.write_all(&header)?;
        *self = Self::Deflate(Box::new(spool));
        Ok(())
    }
}
impl Write for SheetOutput {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Raw(raw) => raw.write(buf),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Deflate(spool) => spool.write(buf),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Direct(stream) => stream.write(buf),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Transitioning => Err(io::Error::other("Worksheet spool is unavailable")),
        }
    }
    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        match self {
            Self::Raw(raw) => raw.write_all(buf),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Deflate(spool) => spool.write_all(buf),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Direct(stream) => stream.write_all(buf),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Transitioning => Err(io::Error::other("Worksheet spool is unavailable")),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Raw(raw) => raw.flush(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Deflate(spool) => spool.flush(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Direct(stream) => stream.flush(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Transitioning => Ok(()),
        }
    }
}
#[cfg(not(target_arch = "wasm32"))]
enum FinishedSheetOutput {
    Spool {
        file: NamedSpool,
        memory: Option<Vec<u8>>,
        level: Option<u8>,
    },
    Direct {
        zip: crate::direct_zip::DirectZip,
        part_name: String,
        level: u8,
    },
}
struct ActiveSheet {
    id: usize,
    name: String,
    output: SheetOutput,
    bytes: u64,
    last_row: Option<RowIndex>,
    footer: Option<Vec<u8>>,
    visibility: crabxl_core::SheetVisibility,
    relationships: Option<Vec<u8>>,
    link_spool: Option<hyperlinks::LinkSpool>,
    live_events: Option<live_hyperlinks::Events>,
    dimensions: crabxl_core::SheetDimensions,
    header_prefix_bytes: u64,
    columns_written: bool,
    comments: Vec<crabxl_core::features::Comment>,
    comment_heap: usize,
    features: Option<Box<crate::features::package::SheetOutput>>,
}
impl ActiveSheet {
    fn comment_bytes(&self) -> usize {
        self.comments.capacity() * size_of::<crabxl_core::features::Comment>() + self.comment_heap
    }
}

/// One-shot XLSX writer using bounded rows and owned temporary worksheets.
///
/// Start sheets sequentially and write increasing row indices. Earlier sheets
/// and rows cannot be edited. Finish explicitly packages files into a seekable
/// output. Abort and Drop remove owned temporary files without publishing a
/// workbook. Caller-owned sinks can be passed to finish as &mut W.
pub struct WorkbookWriter {
    options: WriteOptions,
    view_index: Option<i64>,
    sheets: Vec<StoredSheet>,
    styles: Option<StyleRegistry>,
    canonical_styles: bool,
    date_styles: DateStyleIds,
    active: Option<ActiveSheet>,
    paused: Vec<ActiveSheet>,
    next_sheet: usize,
    /// Sheet IDs in tab order. Removed sheets are not listed.
    sheet_order: Vec<usize>,
    row_buffer: RowBuffer,
    temporary_bytes: u64,
    live_links: Option<live_hyperlinks::Store>,
    pending_link_bytes: u64,
    pending_link_sheet_bytes: u64,
    pending_link_metadata_bytes: usize,
    stats: WriteStats,
    aborted: bool,
    poisoned: bool,
    cleanup_paths: Vec<PathBuf>,
    feature_numbers: crate::features::package::PartNumbers,
    workbook_features: Option<Box<crabxl_core::WorkbookFeatures>>,
    metadata_counts: Option<(usize, usize)>,
    annotation_maxima: (usize, usize),
    #[cfg(not(target_arch = "wasm32"))]
    direct_zip: Option<crate::direct_zip::DirectZip>,
    #[cfg(not(target_arch = "wasm32"))]
    next_direct_sheet: usize,
}
// Constructor-only ownership transfer: keep this bounded stack value unboxed
// rather than adding a heap allocation that is immediately moved into the writer.
#[allow(clippy::large_enum_variant)]
enum StyleSource {
    Default,
    Catalog(StyleCatalog),
    CanonicalCatalog(StyleCatalog),
    Registry(StyleRegistry),
}
impl WorkbookWriter {
    /// Create a writer with explicit resource and temporary-directory options.
    pub fn new(options: WriteOptions) -> Result<Self> {
        Self::new_with_styles(options, StyleSource::Default)
    }
    /// Create a writer targeting `path` that streams sequential worksheets directly
    /// into an atomic staging ZIP using data descriptors, avoiding worksheet spool copies.
    /// Finish with [`WorkbookWriter::finish_file`].
    #[cfg(not(target_arch = "wasm32"))]
    pub fn create_file(path: impl AsRef<std::path::Path>, options: WriteOptions) -> Result<Self> {
        let mut writer = Self::new_with_styles(options, StyleSource::Default)?;
        let direct = crate::direct_zip::DirectZip::create(path, writer.options.buffer_bytes)
            .map_err(|error| io_error("Cannot create direct XLSX staging file", error))?;
        writer.direct_zip = Some(direct);
        Ok(writer)
    }
    /// Adopt source tables and preserve their component/format IDs in a new package.
    /// Automatic date formats register after existing records rather than using fixed IDs.
    /// Unmodeled extensions require original-package preservation and are rejected here.
    pub fn from_style_catalog(options: WriteOptions, catalog: StyleCatalog) -> Result<Self> {
        Self::new_with_styles(options, StyleSource::Catalog(catalog))
    }
    /// Adopt an owned-model catalog whose temporal IDs are already resolved.
    /// No automatic presets are appended, preserving exact borrowed-bank identity.
    pub fn from_canonical_style_catalog(
        options: WriteOptions,
        catalog: StyleCatalog,
    ) -> Result<Self> {
        Self::new_with_styles(options, StyleSource::CanonicalCatalog(catalog))
    }
    /// Consume an owned workbook into sequential output without cloning its styles
    /// or cells. Original-package preservation remains a separate editor operation.
    pub fn from_workbook(
        mut options: WriteOptions,
        workbook: crabxl_core::Workbook,
    ) -> Result<Self> {
        let parts = workbook.into_parts();
        options.active_sheet = parts
            .active_sheet
            .ok_or_else(|| state("A workbook requires at least one worksheet"))?;
        options.date_1904 = parts.epoch == DateEpoch::Mac1904;
        if let Some(theme) = parts.theme {
            options.theme = if matches!(options.theme, crate::ThemeWritePolicy::Validated(_)) {
                crate::ThemeWritePolicy::Validated(theme)
            } else {
                crate::ThemeWritePolicy::Custom(theme)
            };
        }
        let canonical_styles = parts.styles.is_some();
        let source = parts
            .styles
            .map_or(StyleSource::Default, StyleSource::Registry);
        let mut writer = Self::new_with_styles(options, source)?;
        writer.canonical_styles = canonical_styles;
        for sheet in parts.sheets {
            writer.write_worksheet(&sheet)?;
        }
        writer.canonical_styles = false;
        Ok(writer)
    }
    fn new_with_styles(options: WriteOptions, source: StyleSource) -> Result<Self> {
        validate_compression_level(options.compression_level)?;
        if options.max_styles < 5
            || options.max_styles > u32::MAX as usize
            || options.buffer_bytes == 0
            || options.max_sheets == 0
            || options.max_metadata_bytes == 0
            || options.max_row_bytes == 0
            || options.max_cell_bytes == 0
            || options.max_row_cells == 0
            || options.max_temp_bytes == 0
            || options.max_sheet_bytes == 0
            || options.buffer_bytes > options.max_metadata_bytes
            || options.buffer_bytes > isize::MAX as usize
            || options.max_row_bytes > isize::MAX as usize
        {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "Writer resource limits are invalid",
            ));
        }
        if options.theme.memory_bytes() > options.max_metadata_bytes {
            return Err(limit("Writer theme metadata budget exceeded"));
        }
        if let crate::ThemeWritePolicy::Validated(theme) = &options.theme {
            crate::theme::validate(
                theme.bytes(),
                "xl/theme/theme1.xml",
                crabxl_core::ResourceLimits {
                    max_theme_bytes: options.max_metadata_bytes,
                    max_part_bytes: options.max_metadata_bytes as u64,
                    ..Default::default()
                },
            )?;
        }
        let row_buffer = RowBuffer {
            data: Vec::new(),
            maximum: options.max_row_bytes,
        };
        let style_limits = StyleLimits {
            max_bytes: options
                .max_metadata_bytes
                .saturating_sub(options.theme.memory_bytes()),
            max_records: options.max_styles,
        };
        let canonical_styles = matches!(
            &source,
            StyleSource::CanonicalCatalog(_) | StyleSource::Registry(_)
        );
        let mut styles = match source {
            StyleSource::Default => StyleRegistry::new(style_limits).map_err(writer_style_error)?,
            StyleSource::Catalog(catalog) | StyleSource::CanonicalCatalog(catalog) => {
                crate::styles::validate_catalog(&catalog)?;
                StyleRegistry::from_catalog(catalog, style_limits).map_err(writer_style_error)?
            }
            StyleSource::Registry(mut registry) => {
                crate::styles::validate_catalog(registry.catalog())?;
                registry
                    .set_limits(style_limits)
                    .map_err(writer_style_error)?;
                registry
            }
        };
        if styles.catalog().cell_formats.is_empty() {
            styles
                .register(CellStyle::default())
                .map_err(writer_style_error)?;
        }
        let date_styles = if canonical_styles {
            DateStyleIds {
                datetime: StyleId::new(0),
                time: StyleId::new(0),
                duration: StyleId::new(0),
                date: StyleId::new(0),
            }
        } else {
            register_date_styles(&mut styles)?
        };
        let writer = Self {
            options,
            sheets: Vec::new(),
            styles: Some(styles),
            canonical_styles,
            date_styles,
            active: None,
            paused: Vec::new(),
            next_sheet: 0,
            sheet_order: Vec::new(),
            row_buffer,
            temporary_bytes: 0,
            live_links: None,
            pending_link_bytes: 0,
            pending_link_sheet_bytes: 0,
            pending_link_metadata_bytes: 0,
            stats: WriteStats::default(),
            aborted: false,
            poisoned: false,
            cleanup_paths: Vec::new(),
            feature_numbers: Default::default(),
            workbook_features: None,
            metadata_counts: None,
            annotation_maxima: (0, 0),
            view_index: None,
            #[cfg(not(target_arch = "wasm32"))]
            direct_zip: None,
            #[cfg(not(target_arch = "wasm32"))]
            next_direct_sheet: 1,
        };
        if writer.style_bytes() > writer.options.max_metadata_bytes {
            return Err(limit("Writer metadata budget exceeded"));
        }
        Ok(writer)
    }
    fn ensure_open(&self) -> Result<()> {
        if self.aborted || self.poisoned {
            Err(state("Writer is aborted or failed"))
        } else {
            Ok(())
        }
    }
    fn check_temp(&self, additional: u64) -> Result<()> {
        if additional
            > self
                .options
                .max_temp_bytes
                .saturating_sub(self.temporary_bytes)
        {
            Err(limit("Writer temporary-storage limit exceeded"))
        } else {
            Ok(())
        }
    }
    fn write_active(&mut self, bytes: &[u8]) -> Result<()> {
        self.check_temp(bytes.len() as u64)?;
        let active = self
            .active
            .as_mut()
            .ok_or_else(|| state("No active worksheet"))?;
        if bytes.len() as u64 > self.options.max_sheet_bytes.saturating_sub(active.bytes) {
            return Err(limit("Writer sheet byte limit exceeded"));
        }
        if let Err(error) = active.output.write_all(bytes) {
            self.poisoned = true;
            return Err(io_error("Cannot write worksheet temporary file", error));
        }
        active.bytes += bytes.len() as u64;
        self.temporary_bytes += bytes.len() as u64;
        self.stats.peak_temp_bytes = self.stats.peak_temp_bytes.max(self.temporary_bytes);
        Ok(())
    }
}
fn register_date_styles(styles: &mut StyleRegistry) -> Result<DateStyleIds> {
    styles
        .register_temporal_presets_with_limit(usize::MAX)
        .map_err(writer_style_error)
}

impl Drop for WorkbookWriter {
    fn drop(&mut self) {
        let _ = self.abort();
    }
}

fn validate_sheet_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.starts_with('\'')
        || name.ends_with('\'')
        || name.chars().any(|ch| ch < ' ' || ":\\/?*[]".contains(ch))
    {
        return Err(Error::new(ErrorKind::InvalidData, "Invalid worksheet name"));
    }
    validate_xml_text(name)
}
pub(crate) fn validate_compression_level(level: Option<u8>) -> Result<()> {
    if level.is_some_and(|level| level > 9) {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "ZIP compression level must be between 0 and 9",
        ));
    }
    Ok(())
}
pub(crate) const DEFAULT_COMPRESSION_LEVEL: u8 = 1;

pub(crate) fn compression_options(level: Option<u8>) -> SimpleFileOptions {
    let resolved = level.unwrap_or(DEFAULT_COMPRESSION_LEVEL);
    SimpleFileOptions::default()
        .compression_method(if resolved == 0 {
            zip::CompressionMethod::Stored
        } else {
            zip::CompressionMethod::Deflated
        })
        .compression_level((resolved != 0).then_some(i64::from(resolved)))
}
fn state(message: &str) -> Error {
    Error::new(ErrorKind::InvalidState, message)
}
fn limit(message: &str) -> Error {
    Error::new(ErrorKind::LimitExceeded, message)
}
pub(crate) fn io_error(message: &str, error: io::Error) -> Error {
    Error::caused_by(ErrorKind::Io, message, error)
}
fn start_part<W: Write + Seek>(
    zip: &mut ZipWriter<W>,
    part: &str,
    options: SimpleFileOptions,
) -> Result<()> {
    zip.start_file(part, options)
        .map_err(|error| zip_error("Cannot start XLSX part", error).with_part(part))
}

trait PackageSink {
    type PartWriter: Write;
    fn write_part(
        &mut self,
        name: &str,
        options: SimpleFileOptions,
        write: impl FnOnce(&mut Self::PartWriter) -> io::Result<()>,
    ) -> Result<()>;
}
impl<W: Write + Seek> PackageSink for ZipWriter<W> {
    type PartWriter = Self;
    fn write_part(
        &mut self,
        name: &str,
        options: SimpleFileOptions,
        write: impl FnOnce(&mut Self::PartWriter) -> io::Result<()>,
    ) -> Result<()> {
        start_part(self, name, options)?;
        write(self)
            .map_err(|error| io_error("Cannot write XLSX metadata part", error).with_part(name))
    }
}
#[cfg(not(target_arch = "wasm32"))]
struct DirectPackageSink {
    zip: Option<crate::direct_zip::DirectZip>,
    level: u8,
}
#[cfg(not(target_arch = "wasm32"))]
impl PackageSink for DirectPackageSink {
    type PartWriter = crate::direct_zip::DirectSheetStream;
    fn write_part(
        &mut self,
        name: &str,
        _options: SimpleFileOptions,
        write: impl FnOnce(&mut Self::PartWriter) -> io::Result<()>,
    ) -> Result<()> {
        let zip = self
            .zip
            .take()
            .ok_or_else(|| state("Direct ZIP archive is unavailable"))?;
        let mut stream = zip
            .start_stream(name.to_owned(), self.level)
            .map_err(|error| io_error("Cannot start XLSX metadata part", error).with_part(name))?;
        write(&mut stream)
            .map_err(|error| io_error("Cannot write XLSX metadata part", error).with_part(name))?;
        let (zip, _) = stream
            .finish()
            .map_err(|error| io_error("Cannot finish XLSX metadata part", error).with_part(name))?;
        self.zip = Some(zip);
        Ok(())
    }
}
fn write_part<S: PackageSink>(
    zip: &mut S,
    name: &str,
    options: SimpleFileOptions,
    write: impl FnOnce(&mut S::PartWriter) -> io::Result<()>,
) -> Result<()> {
    zip.write_part(name, options, write)
}
fn writer_style_error(error: Error) -> Error {
    if error.kind() == ErrorKind::MemoryBudgetExceeded {
        Error::caused_by(
            ErrorKind::LimitExceeded,
            "Writer style catalog allowance exceeded",
            error,
        )
    } else {
        error
    }
}

fn assign_sheet_parts(sheets: &[StoredSheet]) -> Vec<String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut used: Vec<&str> = sheets
            .iter()
            .filter_map(|s| s.direct_part.as_deref())
            .collect();
        let mut next_ws = 1usize;
        let mut next_cs = 1usize;
        let mut out = Vec::with_capacity(sheets.len());
        for sheet in sheets {
            if let Some(part) = &sheet.direct_part {
                out.push(part.clone());
            } else if sheet.kind == crate::SheetKind::ChartSheet {
                let candidate = format!("xl/chartsheets/sheet{next_cs}.xml");
                next_cs += 1;
                out.push(candidate);
            } else {
                loop {
                    let candidate = format!("xl/worksheets/sheet{next_ws}.xml");
                    next_ws += 1;
                    if !used.iter().any(|u| *u == candidate) {
                        out.push(candidate);
                        break;
                    }
                }
            }
        }
        let _ = &mut used;
        out
    }
    #[cfg(target_arch = "wasm32")]
    {
        sheets
            .iter()
            .enumerate()
            .map(|(index, sheet)| {
                let folder = if sheet.kind == crate::SheetKind::ChartSheet {
                    "chartsheets"
                } else {
                    "worksheets"
                };
                format!("xl/{folder}/sheet{}.xml", index + 1)
            })
            .collect()
    }
}

#[allow(clippy::too_many_arguments)]
fn package_metadata<S: PackageSink>(
    zip: &mut S,
    sheets: &[StoredSheet],
    sheet_parts: &[String],
    styles: &StyleCatalog,
    configuration: &WriteOptions,
    options: SimpleFileOptions,
    active_view: Option<crabxl_core::ActiveViewSelection>,
    features: Option<&crabxl_core::WorkbookFeatures>,
) -> Result<()> {
    use crate::features::package as fp;
    let properties = features
        .map(|features| &features.properties)
        .filter(|properties| **properties != crabxl_core::features::DocumentProperties::default());
    let custom = properties.is_some_and(crate::features::properties::has_custom);
    use crabxl_core::features::{MacroPolicy, WorkbookFormat};
    let default_features = crabxl_core::WorkbookFeatures::default();
    let workbook_features = features.unwrap_or(&default_features);
    let has_macros = matches!(workbook_features.macros, MacroPolicy::Replace(_));
    let format = workbook_features.format.unwrap_or(if has_macros {
        WorkbookFormat::Xlsm
    } else {
        WorkbookFormat::Xlsx
    });
    if has_macros && !format.allows_macros() {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "Workbook kind does not permit a VBA project",
        ));
    }
    let mut numbers = fp::PartNumbers::avoiding(
        sheets
            .iter()
            .filter_map(|sheet| sheet.features.as_deref())
            .flat_map(|output| output.parts.iter().map(|part| part.name.as_str())),
    );
    let mut next = 0usize;
    let workbook_output =
        crate::complex::build_output(workbook_features, "xl/workbook.xml", &mut numbers, |_| {
            next += 1;
            format!("rIdComplex{next}")
        })
        .map_err(|error| io_error("Cannot encode workbook feature graphs", error))?;
    if workbook_output
        .parts
        .iter()
        .map(|part| part.bytes.memory_bytes() + part.name.len())
        .sum::<usize>()
        > configuration.max_metadata_bytes
    {
        return Err(limit("Workbook feature graphs exceed metadata allowance"));
    }
    let date_1904 = configuration.date_1904;
    let active_sheet = configuration.active_sheet;
    let style_attributes = configuration.style_attributes;
    let theme = configuration.theme.bytes();
    write_part(zip, "[Content_Types].xml", options, |zip| {
        zip.write_all(b"<?xml version=\"1.0\" encoding=\"UTF-8\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/>")?;
        write!(
            zip,
            "<Override PartName=\"/xl/workbook.xml\" ContentType=\"{}\"/>",
            format.content_type()
        )?;
        for part in &workbook_output.parts {
            write!(
                zip,
                "<Override PartName=\"/{}\" ContentType=\"{}\"/>",
                quick_xml::escape::escape(&part.name),
                quick_xml::escape::escape(part.content_type.as_ref())
            )?;
        }
        if theme.is_some() {
            zip.write_all(b"<Override PartName=\"/xl/theme/theme1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.theme+xml\"/>")?;
        }
        for (sheet, part) in sheets.iter().zip(sheet_parts.iter()) {
            let kind = if sheet.kind == crate::SheetKind::ChartSheet {
                "chartsheet"
            } else {
                "worksheet"
            };
            write!(
                zip,
                "<Override PartName=\"/{part}\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.{kind}+xml\"/>"
            )?;
        }
        let mut vml = false;
        for part in sheets
            .iter()
            .filter_map(|sheet| sheet.features.as_deref())
            .flat_map(|output| output.parts.iter())
        {
            if part.content_type.as_ref() == crate::features::CT_VML {
                vml = true;
                continue;
            }
            write!(
                zip,
                "<Override PartName=\"/{}\" ContentType=\"{}\"/>",
                quick_xml::escape::escape(&part.name),
                quick_xml::escape::escape(part.content_type.as_ref())
            )?;
        }
        if vml {
            write!(
                zip,
                "<Default Extension=\"vml\" ContentType=\"{}\"/>",
                crate::features::CT_VML
            )?;
        }
        if properties.is_some() {
            write!(
                zip,
                "<Override PartName=\"/docProps/core.xml\" ContentType=\"{}\"/><Override PartName=\"/docProps/app.xml\" ContentType=\"{}\"/>",
                fp::CT_CORE,
                fp::CT_APP
            )?;
        }
        if custom {
            write!(
                zip,
                "<Override PartName=\"/docProps/custom.xml\" ContentType=\"{}\"/>",
                fp::CT_CUSTOM
            )?;
        }
        zip.write_all(b"</Types>")
    })?;
    write_part(zip, "_rels/.rels", options, |zip| {
        write!(
            zip,
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"{REL}/officeDocument\" Target=\"xl/workbook.xml\"/>"
        )?;
        if properties.is_some() {
            write!(
                zip,
                "<Relationship Id=\"rId2\" Type=\"{}\" Target=\"docProps/core.xml\"/><Relationship Id=\"rId3\" Type=\"{}\" Target=\"docProps/app.xml\"/>",
                fp::REL_CORE,
                fp::REL_APP
            )?;
        }
        if custom {
            write!(
                zip,
                "<Relationship Id=\"rId4\" Type=\"{}\" Target=\"docProps/custom.xml\"/>",
                fp::REL_CUSTOM
            )?;
        }
        zip.write_all(b"</Relationships>")
    })?;
    if let Some(properties) = properties {
        write_part(zip, "docProps/core.xml", options, |zip| {
            crate::features::properties::write_core(zip, properties)
        })?;
        let names: Vec<&str> = sheets.iter().map(|sheet| sheet.name.as_str()).collect();
        write_part(zip, "docProps/app.xml", options, |zip| {
            crate::features::properties::write_app(zip, properties, &names)
        })?;
        if custom {
            write_part(zip, "docProps/custom.xml", options, |zip| {
                crate::features::properties::write_custom(zip, properties)
            })?;
        }
    }
    write_part(zip, "xl/_rels/workbook.xml.rels", options, |zip| {
        zip.write_all(b"<?xml version=\"1.0\" encoding=\"UTF-8\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">")?;
        for (index, (sheet, part)) in sheets.iter().zip(sheet_parts.iter()).enumerate() {
            let index = index + 1;
            let kind = if sheet.kind == crate::SheetKind::ChartSheet {
                "chartsheet"
            } else {
                "worksheet"
            };
            let target = part.strip_prefix("xl/").unwrap_or(part);
            write!(
                zip,
                "<Relationship Id=\"rId{index}\" Type=\"{REL}/{kind}\" Target=\"{target}\"/>"
            )?;
        }
        for rel in &workbook_output.relationships {
            rel.write(zip)?;
        }
        for cache in sheets
            .iter()
            .filter_map(|sheet| sheet.features.as_deref())
            .flat_map(|output| &output.pivot_caches)
        {
            crate::features::package::OutputRelationship {
                id: cache.relationship.clone(),
                kind: crate::pivot::REL_CACHE.into(),
                target: crate::features::package::relative_target("xl/workbook.xml", &cache.part),
            }
            .write(zip)?;
        }
        write!(
            zip,
            "<Relationship Id=\"rId{}\" Type=\"{REL}/styles\" Target=\"styles.xml\"/>",
            sheets.len() + 1
        )?;
        if theme.is_some() {
            write!(
                zip,
                "<Relationship Id=\"rId{}\" Type=\"{REL}/theme\" Target=\"theme/theme1.xml\"/>",
                sheets.len() + 2
            )?;
        }
        zip.write_all(b"</Relationships>")
    })?;
    write_part(zip, "xl/workbook.xml", options, |zip| {
        write!(
            zip,
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><workbook xmlns=\"{MAIN}\" xmlns:r=\"{REL}\">"
        )?;
        if let Some(properties) =
            features.and_then(|features| features.workbook_properties.as_ref())
        {
            crate::features::workbook_properties::write(zip, properties, None, Some(date_1904))?;
        } else {
            write!(zip, "<workbookPr date1904=\"{}\"/>", u8::from(date_1904))?;
        }
        if let Some(protection) = features.and_then(|features| features.protection.as_ref()) {
            crate::features::protection::write_workbook(zip, protection, None)?;
        }
        if let Some(views) = features.and_then(|features| features.views.as_ref()) {
            crate::features::book_views::write(zip, views, None, active_view)?;
        } else if let Some(view) = active_view {
            zip.write_all(b"<bookViews><workbookView")?;
            if let Some(index) = view.serialized_index {
                write!(zip, " activeTab=\"{index}\"")?;
            }
            zip.write_all(b"/></bookViews>")?;
        } else if active_sheet != 0 {
            write!(
                zip,
                "<bookViews><workbookView activeTab=\"{active_sheet}\"/></bookViews>"
            )?;
        }
        zip.write_all(b"<sheets>")?;
        for (index, sheet) in sheets.iter().enumerate() {
            let name = quick_xml::escape::escape(&sheet.name);
            write!(
                zip,
                "<sheet name=\"{name}\" sheetId=\"{}\" r:id=\"rId{}\"",
                index + 1,
                index + 1
            )?;
            if sheet.visibility != crabxl_core::SheetVisibility::Visible {
                write!(zip, " state=\"{}\"", sheet.visibility.as_str())?;
            }
            zip.write_all(b"/>")?;
        }
        zip.write_all(b"</sheets>")?;
        crate::complex::write_external_refs(zip, &workbook_output.external_refs, None)?;
        if let Some(features) = features {
            crate::features::defined_name::write(zip, &features.defined_names, None)?;
        }
        if let Some(calculation) = features.and_then(|features| features.calculation.as_ref()) {
            crate::features::calculation::write(zip, calculation, None, false)?;
        }
        let caches: Vec<_> = sheets
            .iter()
            .filter_map(|sheet| sheet.features.as_deref())
            .flat_map(|output| &output.pivot_caches)
            .collect();
        if !caches.is_empty() {
            zip.write_all(b"<pivotCaches>")?;
            for cache in caches {
                write!(
                    zip,
                    "<pivotCache cacheId=\"{}\" r:id=\"{}\"/>",
                    cache.id, cache.relationship
                )?;
            }
            zip.write_all(b"</pivotCaches>")?;
        }
        zip.write_all(b"</workbook>")
    })?;
    if let Some(bytes) = theme {
        write_part(zip, "xl/theme/theme1.xml", options, |zip| {
            zip.write_all(bytes)
        })?;
    }
    write_part(zip, "xl/styles.xml", options, |zip| {
        crate::styles::write_styles(zip, styles, style_attributes)
    })?;
    for part in &workbook_output.parts {
        write_part(
            zip,
            &part.name,
            options.large_file(part.bytes.len() >= u64::from(u32::MAX)),
            |out| part.bytes.write_to(out).map(|_| ()),
        )?;
    }
    Ok(())
}

pub(crate) fn zip_error(message: &str, error: zip::result::ZipError) -> Error {
    let kind = if matches!(error, zip::result::ZipError::Io(_)) {
        ErrorKind::Io
    } else {
        ErrorKind::Archive
    };
    Error::caused_by(kind, message, error)
}
