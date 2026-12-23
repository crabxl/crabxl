# Changelog

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
Before version 1.0, a minor version can change the public API.

The Python package has its own
[changelog](https://github.com/crabxl/crabxl-python/blob/main/CHANGELOG.md).

## [0.5.0]

### Added

- `read::Reader::visit_cells`, `crabxl_xlsx::Rows::visit_cells`, and
  `BorrowedValue` stream plain worksheet rows using borrowed slices with zero
  per-cell `Arc<CellText>` allocations, falling back cleanly for complex XML.
- `crabxl_xlsx::Rows::read_row_with` streams decoded cells directly to a caller
  sink without buffering an intermediate `crabxl_core::Row`.
- `crabxl_core::CellValue::text_inline` stores short strings inline without a
  temporary `String`/`Box<str>` allocation.
- `Number::as_integer` returns stored `i64` values.
- `CreatedSpools`, `write_workbook_with_spools`, `RowWriter` constructors, and
  `Worksheet::append_row_with`.

### Changed

- `read::Rows::read_into` writes cells directly into `Row` buffers instead of
  draining an intermediate `crabxl_core::Row`.
- Inline string decoding on the reader fast paths avoids redundant `String` and
  `Box<str>` allocations for short text.
- Improved reading and writing performance with compact shared strings,
  `PartStream` buffered DEFLATE reads, `DirectSheetStream` encoding, and
  single-pass `calc` dependency graph builds.

### Fixed

- Enforce cell limits and memory budgets accurately on fallback rows,
  `CreatedSheetSpool`, and `PartStream`.

## [0.4.3]

### Fixed

- Read workbooks whose content type is declared by extension in
  `[Content_Types].xml`, while honoring individual part overrides.

## [0.4.2]

### Added

- `crabxl_xlsx::drop_on_worker` frees a value on a CrabXL worker thread.

### Changed

- Reading large worksheets is faster: 22% to 50% in our benchmarks, and up
  to twice as fast on sheets with many shared strings.
  - Worker threads resolve shared strings also when rich text is kept, which
    the `crabxl` reader always does.
  - Workers parse inline strings, so files that CrabXL writes are read on
    several threads.
  - Workers free the values of earlier rows, and the reading thread takes
    whole rows from them.
  - `Reader::open` and `Workbook::open` read files in 256 KiB blocks.
- Writing is faster: 37% less time per appended row, and 64% less in
  `WorkbookWriter::write_row`. Numbers are formatted with zmij and itoa. The
  output is unchanged: a float is written with the same shortest digits as
  before, and an exact number keeps its text.

### Fixed

- `Writer` no longer creates a new style for every unstyled date or time
  cell. Such a cell could get the cached format of another style.

## [0.4.1]

### Added

- `Worksheet::row_hidden` and `column_hidden` read whether a row or column
  is hidden.

## [0.4.0]

### Added

- Charts: `features::Chart` and `Series` build column, bar, line, area, pie,
  doughnut and scatter charts. `Worksheet::add_chart`, `charts` and
  `remove_charts`.
- Printing: `Worksheet::page_setup` and `set_page_setup` with
  `features::PageSetup`: orientation, paper size, scale, fit to pages,
  margins, centering, grid lines, print area and print titles.
- `Worksheet::set_auto_filter`, `auto_filter` and `remove_auto_filter`. A
  worksheet filter and a table cannot overlap.
- `Worksheet::set_tab_color` and `tab_color`.
- `Worksheet::set_rows_outline_level` and `set_columns_outline_level` group
  rows and columns; `row_outline_level` and `column_outline_level` read them.
- `DataValidation::date` and `time`, written as `DATE(...)` and `TIME(...)`
  formulas so they work in both date systems.
- `Worksheet::images` lists pictures as `features::PlacedImage`, and
  `remove_images` removes them. `Image::data` gives the bytes.
- `Worksheet::remove_conditional_formats`.

- `Table::with_totals_row` adds a table whose last row is a totals row, and
  `Table::banded_rows` reads the banding back. The totals row cells hold text,
  a formula or nothing. A table without a style keeps
  its banding setting after a save.
- `DataValidation` reads back its kind, comparison, second formula, blank
  handling, prompt and error message: `kind`, `comparison`, `formula2`,
  `allows_blank`, `prompt` and `error`.
- `ConditionalFormat::with_range` applies a rule to another range, and
  `kind`, `comparison`, `style` and `stops_if_true` read a rule back.
- `PartialStyle::font`, `fill` and `border`.

## [0.3.0]

This release redesigns the public API. See the
[README](README.md) for the new entry points.

### Changed

- The `crabxl` crate has its own API: `Workbook` to create a workbook or
  open one and change it, `read::Reader` to stream rows and `write::Writer`
  to write rows with bounded memory. They share `Value`, `Formula`,
  `Number`, `Temporal`, `Style`, references (`CellRef`, `RangeRef`, `Span`)
  and the feature types in `features`. The crate root no longer re-exports
  engine types such as `LoadedWorkbook`, `WorkbookReader`, `WorkbookWriter`
  and `WorkbookEditor`; depend on `crabxl-xlsx` and `crabxl-core` for them.
- Inserting or deleting rows or columns updates every reference to the
  moved cells: formulas on all sheets, defined names, tables, filters, sort
  ranges, conditional formats, data validation, merges, row heights, column
  widths, chart series, drawing anchors and internal hyperlinks. References
  into deleted cells become `#REF!`. Content that cannot follow (pivot
  tables, scenarios, array formulas, 3-D references, a deleted table header)
  fails with `ErrorKind::Unsupported` before anything changes.
  `ReferenceUpdate::CellsOnly` keeps the old behavior.
- A save fails with `ErrorKind::Unsupported` instead of silently dropping
  content: unmodeled attributes or elements in rewritten features, views or
  print settings, linked pictures in rewritten drawings, unsupported
  `mc:AlternateContent` blocks, unknown sheet catalog entries, invalidated
  digital signatures and sheet copies that cannot carry their source.
  `DataLossPolicy::Allow` permits the removal.
- Policy variants named after a reference package now describe their
  behavior, and the defaults are lossless: `DateReadPolicy::RetainSerial`,
  `FormulaReadPolicy::Lenient`, `CellMetadataReadPolicy::ProjectValues`,
  `FormulaWritePolicy::OmitDefaults`, `StyleWritePolicy::OmitDefaults`,
  `NonFiniteWritePolicy::Reject` and `ThemeWritePolicy::Office`.
  `DocumentProperties::for_new_document` replaces `with_openpyxl_defaults`.
- Date formats read by the parts they show: date-only formats read as
  dates and time-only formats as times (`TemporalKindPolicy::FromFormat`).
  A serial with a part the format hides reads as a date and time.
  `TemporalKindPolicy::FromValue` keeps the old rule.
- `LoadedWorkbook::copy_sheet` copies views and the header/footer too.
  `CopySheetOptions` selects a narrower copy.

### Added

- `CellValue::Decimal` and `ExactDecimal` keep numbers with more precision
  than `f64`. `ReadOptions::exact_numbers` returns every non-integer as its
  exact text.
- `write_atomically`: path saves write a temporary file, flush it and rename
  it over the target. A failed save leaves the target unchanged; an existing
  target keeps its permissions.
- `ErrorKind::NotFound`, `ErrorKind::Conversion` and `Error::sheet`.
- Style builders: `Color::rgb`, `Color::hex`, `Color::theme` and `with_*`
  methods on `Font`, `Border`, `Alignment` and `CellStyle`.
- `LoadedWorkbook::register_style` and `cell_style`.

### Fixed

- Building a sheet with dates in a loaded workbook took quadratic time.
- Large created worksheets compress on several threads, as rewritten ones
  already did.

## [0.2.2]

### Fixed

- Text such as `_x0041_` was written as is, and Excel showed it as "A". The
  writer now escapes it as `_x005F_x0041_` in cell text, rich text runs and
  comments.
- Reading decodes every `_xHHHH_` escape in cell text, so a line break Excel
  stored as `_x000D_` reads as `\r`. Only `_x005F_` was decoded before.
- After inserting or deleting rows or columns, a hyperlink kept its old
  reference and Excel showed it on the wrong cell. A reference equal to the
  link's own cell now moves with it.
- The tokenizer accepts spill references such as `A1#` and `Sheet1!$B$2#`.

### Changed

- Reading plain inline text cells is about three times faster.
- Writing is faster: dates by about 40%, integers and mixed rows by about 20%.

## [0.2.1]

### Changed

- `ResourceLimits` now guards only against hostile files, and its defaults open
  every file Excel writes. The old defaults stopped real workbooks: more than
  16,384 archive entries or 1,024 sheets, 16 MiB of styles, names or other
  metadata, cells over 64 KiB (a 32,767-character text in Chinese or Japanese
  is about 96 KiB), more than 100,000 styles or shared formulas, XML nested
  deeper than 64, and loaded workbooks over 256 MiB. The documented fields
  are `max_expansion_ratio`, `max_total_uncompressed_bytes`, `max_part_bytes`,
  `max_archive_entries`, `max_xml_depth` and `max_xml_event_bytes`; the others
  are hidden tuning fields.
- Workbooks, sheets, styles, edits, shared strings and the writer no longer
  have size caps by default. The writer allows 64,000 styles, as Excel does,
  instead of 8,192. Memory is governed by `MemoryPolicy`.

### Added

- `max_expansion_ratio` stops ZIP bombs: an entry larger than 1 MiB may expand
  at most 100 times, as in Apache POI. Archives are checked from their
  declared sizes when they open, before anything is decompressed.
- `ResourceLimits::strict()` for uploads from strangers, with the old memory
  caps and tighter guards, and `ResourceLimits::unlimited()` for files you
  trust.
- Errors from the archive guards name the field, the value found and the
  limit.

## [0.2.0]

### Added

- Formula calculation with the [Formualizer](https://github.com/psu3d0/formualizer)
  engine, behind the `calc` feature of `crabxl-xlsx` and `crabxl`.
  `crabxl::calculate` calculates a `Workbook` model and
  `LoadedWorkbook::calculate` an opened file; each formula result is stored
  as the formula's cached value, so programs that do not calculate formulas
  see current results. Tables and defined names take part. Array and
  data-table formulas are not calculated, and they and formulas without a
  result that XLSX can store lose their old cached values. Excel still
  recalculates the workbook when it opens it.
- The `crabxl-calc` crate, which `calc` uses. Its `Calculation` takes cells,
  tables and names one by one, for workbooks that are not a `Workbook` model.
- `Formula::set_cached` replaces a formula's cached value.

## [0.1.3]

### Changed

- Large worksheets read on several threads. Worker threads parse blocks of
  plain rows, look up shared strings and convert dates while one thread
  decompresses the part. Rows with formulas, inline strings or other content
  are read as before, so values and errors do not change.
- Saving an edited large worksheet copies its unedited rows as they are.
  Worker threads check that those rows are plain; edited rows and other
  content are rewritten as before.
- All parallel work shares one pool of threads. It uses at most the CPUs the
  process may run on, including on Windows, and starts threads only while the
  work falls behind. Set `CRABXL_MAX_THREADS` or call `set_max_threads` to use
  fewer; 1 keeps all work on the calling thread.

### Security

- Update zip to 9. Earlier versions accept archives whose local file headers
  disagree with the central directory (GHSA-m665-v7pm-7grj), so CrabXL could
  read different part content than other programs.

## [0.1.2]

### Changed

- Reading is faster on large sheets. Plain cell tags are read directly instead
  of through the general XML attribute parser.

## [0.1.1]

### Changed

- Edits no longer fail on content CrabXL does not model. As in openpyxl, that
  content is dropped or kept as written:
  - A changed signed package is saved without its signature.
  - Replacing a shared formula master writes its other cells as ordinary
    formulas.
  - A sheet with unknown content is copied from its cells, styles and
    dimensions. A removed sheet that other parts still use stays in the
    package.
  - Unknown alternatives, sheet catalog content and style extensions are
    dropped when their part is rewritten.
  - External links are removed without checking formulas, and a calculation
    chain no longer blocks edits.
- Readers ignore unknown XML attributes and elements, and read dialog and macro
  sheets like worksheets.
- Invalid input returns `ErrorKind::InvalidData` or `ErrorKind::InvalidState`.

### Added

- Moving and removing sheets of a write-only workbook.
- Changing the date epoch and ISO date storage of a loaded workbook, and the
  date epoch of a streaming reader.

## [0.1.0]

First release.

### Added

- Streaming reads of XLSX, XLSM, XLTX and XLTM files: values, shared and rich
  strings, dates, formulas with cached results, styles and a limited row or
  column range.
- Sequential writes of one or more worksheets at the same time, with a
  constant amount of memory.
- Edits of existing files that keep unchanged package parts as they are.
  Appended rows of a sheet that is not loaded are written on save without
  loading the sheet.
- Loaded workbooks: create, copy, remove, rename and move sheets; append rows;
  insert and delete rows and columns; copy and move ranges. Normal formulas
  are translated.
- Cell appearance: number formats, fonts, fills, borders, alignment,
  protection, named styles, themes and row and column styles.
- Merged cells, row and column dimensions, outline groups, hyperlinks, rich
  text, sheet views, sheet properties and print settings.
- Worksheet features: tables, auto filters and sort state, conditional
  formatting, data validation, comments, sheet protection, headers and footers
  and scenarios.
- Workbook features: defined names, print areas and titles, workbook
  protection and document properties.
- Images, shapes, charts, chartsheets, pivot tables, external links and VBA
  projects.
- Memory allowances: explicit budgets, automatic budgets from available memory,
  and `LoadOptions::with_memory_limit` to set one limit in one call. Shared
  strings can move to disk when memory is low.
- ZIP compression levels 0–9 with zlib-rs or native zlib. Worksheets of 4 MiB
  or more are compressed on up to four threads.
- The `quickstart` example.

[0.5.0]: https://github.com/crabxl/crabxl/releases/tag/0.5.0
[0.4.3]: https://github.com/crabxl/crabxl/releases/tag/0.4.3
[0.4.2]: https://github.com/crabxl/crabxl/releases/tag/0.4.2
[0.4.1]: https://github.com/crabxl/crabxl/releases/tag/0.4.1
[0.4.0]: https://github.com/crabxl/crabxl/releases/tag/0.4.0
[0.2.2]: https://github.com/crabxl/crabxl/releases/tag/0.2.2
[0.2.1]: https://github.com/crabxl/crabxl/releases/tag/0.2.1
[0.2.0]: https://github.com/crabxl/crabxl/releases/tag/0.2.0
[0.1.3]: https://github.com/crabxl/crabxl/releases/tag/0.1.3
[0.1.2]: https://github.com/crabxl/crabxl/releases/tag/0.1.2
[0.1.1]: https://github.com/crabxl/crabxl/releases/tag/0.1.1
[0.1.0]: https://github.com/crabxl/crabxl/releases/tag/0.1.0
