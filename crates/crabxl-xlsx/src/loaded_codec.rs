//! Checked source guards and borrowed row serialization for canonical model edits.
//! This coordinator is original CrabXL code, not an imported workbook engine.
use crate::encode::{
    CellView, RowBuffer, StyleContext, ValueEncoding, encode_cell_views_with_dimension,
};
use crate::xml::{Scope, XmlStream};
use crabxl_core::{
    DateEpoch, Error, ErrorKind, ResourceLimits, Result, StyleCatalog, StyleId, TemporalStyleIds,
    Worksheet,
};
use quick_xml::events::Event;
use std::io::{BufRead, Write};

const UNGUARDED: &str = "Worksheet content outside the structural model";
fn unsupported() -> Error {
    Error::new(ErrorKind::Unsupported, UNGUARDED)
}
/// Content the structural model does not cover. As in openpyxl, the edit goes
/// ahead: such content is kept untranslated or, inside rewritten rows, dropped.
pub(crate) fn is_unguarded(error: &Error) -> bool {
    error.kind() == ErrorKind::Unsupported && error.message() == UNGUARDED
}
/// Validate the entire original worksheet before mutating its canonical cells.
/// Unaffected package parts remain on the source; affected unmodeled graphs must
/// not be silently erased when sheetData is serialized from the canonical bank.
pub(crate) fn guard<B: BufRead>(
    xml: &mut XmlStream<B>,
    rich_text: bool,
    maximum: usize,
) -> Result<bool> {
    let mut shared_strings = false;
    let mut data = false;
    let mut seen_data = false;
    let mut columns = false;
    let mut merges = false;
    loop {
        let frame = xml.next()?;
        match &frame.event {
            Event::Start(e) => {
                let name = e.local_name();
                let name = name.as_ref().as_bytes();
                if name == b"AlternateContent" {
                    return Err(unsupported());
                }
                if frame.depth == 1 {
                    if frame.scope != Scope::Spreadsheet || name != b"worksheet" {
                        return Err(Error::new(
                            ErrorKind::InvalidData,
                            "Invalid structural source root",
                        ));
                    }
                } else if frame.depth == 2 {
                    if frame.scope != Scope::Spreadsheet
                        || !matches!(
                            name,
                            b"sheetPr"
                                | b"dimension"
                                | b"sheetViews"
                                | b"sheetFormatPr"
                                | b"cols"
                                | b"sheetData"
                                | b"mergeCells"
                                | b"hyperlinks"
                                | b"printOptions"
                                | b"pageMargins"
                                | b"pageSetup"
                                | b"headerFooter"
                                | b"sheetProtection"
                                | b"scenarios"
                                | b"autoFilter"
                                | b"sortState"
                                | b"conditionalFormatting"
                                | b"dataValidations"
                                | b"legacyDrawing"
                                | b"tableParts"
                                | b"drawing"
                                | b"pivotTableParts"
                                | b"phoneticPr"
                        )
                    {
                        return Err(unsupported());
                    }
                    if name == b"sheetData" {
                        if seen_data {
                            return Err(Error::new(
                                ErrorKind::InvalidData,
                                "Duplicate structural sheetData",
                            ));
                        }
                        seen_data = true;
                        data = true;
                    }
                }
                if frame.depth == 2 && name == b"hyperlinks" {
                    // The loaded coordinator validates and adopts point declarations
                    // before committing structural/copy edits. This pass retains no
                    // second collection; source IDs resolve through that shared owner.
                    let depth = frame.depth;
                    crate::style_codec::skip(xml, depth)?;
                    continue;
                }
                if columns
                    && !(frame.depth == 3 && frame.scope == Scope::Spreadsheet && name == b"col")
                {
                    return Err(unsupported());
                }
                if frame.depth == 2 && name == b"cols" {
                    for attr in e.attributes() {
                        let attr = attr.map_err(|_| unsupported())?;
                        let key = attr.key.as_ref().as_bytes();
                        if key != b"xmlns" && !key.starts_with(b"xmlns:") {
                            return Err(unsupported());
                        }
                    }
                    columns = true;
                }
                if frame.depth == 3 && name == b"col" {
                    if frame.scope != Scope::Spreadsheet {
                        return Err(unsupported());
                    }
                    for attr in e.attributes() {
                        let attr = attr.map_err(|_| unsupported())?;
                        let key = attr.key.as_ref().as_bytes();
                        if !matches!(
                            key,
                            b"min"
                                | b"max"
                                | b"width"
                                | b"style"
                                | b"hidden"
                                | b"bestFit"
                                | b"outlineLevel"
                                | b"collapsed"
                                | b"customWidth"
                                | b"phonetic"
                                | b"xmlns"
                        ) && !key.starts_with(b"xmlns:")
                        {
                            return Err(unsupported());
                        }
                    }
                }
                if frame.depth == 2 && name == b"mergeCells" {
                    merges = true;
                }
                if merges {
                    if frame.scope != Scope::Spreadsheet {
                        return Err(unsupported());
                    }
                    let allowed: &[&[u8]] = match (frame.depth, name) {
                        (2, b"mergeCells") => &[b"count"],
                        (3, b"mergeCell") => &[b"ref"],
                        _ => return Err(unsupported()),
                    };
                    for attr in e.attributes() {
                        let attr = attr.map_err(|_| unsupported())?;
                        let key = attr.key.as_ref().as_bytes();
                        if key != b"xmlns" && !key.starts_with(b"xmlns:") && !allowed.contains(&key)
                        {
                            return Err(unsupported());
                        }
                    }
                    if name == b"mergeCell" {
                        crate::xml::attribute(e, b"ref")?
                            .ok_or_else(|| {
                                Error::new(ErrorKind::InvalidData, "Merged range has no reference")
                            })?
                            .parse::<crabxl_core::CellRange>()?;
                    }
                }
                if data {
                    if name == b"c" && crate::xml::attribute(e, b"t")?.as_deref() == Some("s") {
                        shared_strings = true;
                    }
                    if frame.scope != Scope::Spreadsheet {
                        return Err(unsupported());
                    }
                    let allowed: &[&[u8]] = match (frame.depth, name) {
                        (2, b"sheetData") => &[],
                        (3, b"row") => &[
                            b"r",
                            b"spans",
                            b"ht",
                            b"s",
                            b"hidden",
                            b"outlineLevel",
                            b"collapsed",
                            b"customHeight",
                            b"customFormat",
                            b"thickTop",
                            b"thickBot",
                        ],
                        (4, b"c") => &[b"r", b"s", b"t", b"cm", b"vm"],
                        (5, b"f") => &[
                            b"t", b"ref", b"si", b"aca", b"ca", b"bx", b"r1", b"r2", b"dt2D",
                            b"dtr", b"del1", b"del2",
                        ],
                        (5, b"v" | b"is") | (6, b"t") => &[],
                        _ => return Err(unsupported()),
                    };
                    for attr in e.attributes() {
                        let attr = attr.map_err(|cause| {
                            Error::caused_by(
                                ErrorKind::Xml,
                                "Invalid structural source attribute",
                                cause,
                            )
                        })?;
                        let key = attr.key.as_ref().as_bytes();
                        if key != b"xmlns"
                            && !key.starts_with(b"xmlns:")
                            && !(name == b"t" && key == b"xml:space")
                            && !allowed.contains(&key)
                            && !(name == b"row"
                                && crate::xml::namespaced_attribute(
                                    frame.namespaces,
                                    attr.key,
                                    crate::xml::EXCEL_ROW_EXT,
                                    b"dyDescent",
                                ))
                        {
                            return Err(unsupported());
                        }
                    }
                    if rich_text && frame.depth == 5 && name == b"is" {
                        crate::rich_text::read_container(xml, 5, b"is", maximum, true)?;
                    }
                }
            }
            Event::End(e) if frame.depth == 1 && e.local_name().as_ref().as_bytes() == b"cols" => {
                columns = false;
            }
            Event::End(e)
                if frame.depth == 1 && e.local_name().as_ref().as_bytes() == b"mergeCells" =>
            {
                merges = false;
            }
            Event::Text(text)
                if merges && !text.as_ref().as_bytes().iter().all(u8::is_ascii_whitespace) =>
            {
                return Err(unsupported());
            }
            Event::CData(_) | Event::GeneralRef(_) | Event::Comment(_) | Event::PI(_) if merges => {
                return Err(unsupported());
            }
            Event::Text(text)
                if columns && !text.as_ref().as_bytes().iter().all(u8::is_ascii_whitespace) =>
            {
                return Err(unsupported());
            }
            Event::CData(_) | Event::GeneralRef(_) | Event::Comment(_) | Event::PI(_)
                if columns =>
            {
                return Err(unsupported());
            }
            Event::End(e)
                if frame.depth == 1 && e.local_name().as_ref().as_bytes() == b"sheetData" =>
            {
                data = false;
            }
            Event::Text(text)
                if data
                    && frame.depth <= 3
                    && !text.as_ref().as_bytes().iter().all(u8::is_ascii_whitespace) =>
            {
                return Err(unsupported());
            }
            Event::CData(_) | Event::GeneralRef(_) if data && frame.depth <= 3 => {
                return Err(unsupported());
            }
            Event::Comment(_) | Event::PI(_) if data => return Err(unsupported()),
            Event::DocType(_) => return Err(unsupported()),
            Event::Eof => break,
            _ => {}
        }
    }
    if !seen_data {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "Structural source has no sheetData",
        ));
    }
    Ok(shared_strings)
}
/// Plain shared strings can be re-encoded inline; rich/phonetic payloads must
/// not be flattened by a model loaded with the caller's plain-text projection.
pub(crate) fn guard_strings<B: BufRead>(
    xml: &mut XmlStream<B>,
    rich_text: bool,
    maximum: usize,
) -> Result<()> {
    loop {
        let frame = xml.next()?;
        match &frame.event {
            Event::Start(e) if frame.scope == Scope::Spreadsheet => {
                let name = e.local_name();
                if !matches!(
                    (frame.depth, name.as_ref().as_bytes()),
                    (1, b"sst") | (2, b"si") | (3, b"t")
                ) {
                    return Err(unsupported());
                }
                if frame.depth > 1 {
                    for attr in e.attributes() {
                        let attr = attr.map_err(|cause| {
                            Error::caused_by(
                                ErrorKind::Xml,
                                "Invalid structural SST attribute",
                                cause,
                            )
                        })?;
                        let key = attr.key.as_ref().as_bytes();
                        if key != b"xmlns"
                            && !key.starts_with(b"xmlns:")
                            && !(frame.depth == 3 && key == b"xml:space")
                        {
                            return Err(unsupported());
                        }
                    }
                }
                if rich_text && frame.depth == 2 && name.as_ref().as_bytes() == b"si" {
                    crate::rich_text::read_container(xml, 2, b"si", maximum, true)?;
                }
            }
            Event::Comment(_) | Event::PI(_) if frame.depth >= 2 => return Err(unsupported()),
            Event::Text(text)
                if frame.depth < 3
                    && !text.as_ref().as_bytes().iter().all(u8::is_ascii_whitespace) =>
            {
                return Err(unsupported());
            }
            Event::CData(_) | Event::GeneralRef(_) if frame.depth < 3 => return Err(unsupported()),
            Event::Start(_) | Event::DocType(_) => return Err(unsupported()),
            Event::Eof => return Ok(()),
            _ => {}
        }
    }
}
pub(crate) fn validate_model(sheet: &Worksheet, catalog: Option<&StyleCatalog>) -> Result<()> {
    crate::hyperlinks::validate(sheet.hyperlinks())?;
    sheet.validate_style_links(catalog)?;
    sheet.dimensions().validate()?;
    for style in sheet
        .dimensions()
        .rows()
        .iter()
        .filter_map(|row| row.style)
        .chain(
            sheet
                .dimensions()
                .columns()
                .iter()
                .filter_map(|column| column.style),
        )
    {
        if catalog.map_or(style.get() != 0, |catalog| {
            catalog.cell_format(style).is_none()
        }) {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "Unknown dimension style identity",
            ));
        }
    }
    let mut styles = StyleContext::Catalog(catalog);
    for cell in sheet.cells() {
        if matches!(cell.value.unannotated(), crabxl_core::CellValue::Formula(formula)
            if matches!(formula.formula_type(), crabxl_core::FormulaType::Shared { .. })
                && formula.expression().is_empty())
        {
            return Err(
                Error::new(ErrorKind::InvalidData, "Shared formula has no template")
                    .with_cell(cell.address),
            );
        }
        if let Some(date) = cell.value.temporal_value() {
            styles
                .prepare_date_format(cell.style.get(), date)
                .map_err(|error| error.with_cell(cell.address))?;
        }
    }
    Ok(())
}
pub(crate) fn dimension(sheet: &Worksheet) -> String {
    let mut min_row = u32::MAX;
    let mut min_col = u32::MAX;
    let mut max_row = 0u32;
    let mut max_col = 0u32;
    let mut any = false;
    for cell in sheet.cells() {
        any = true;
        let r = cell.address.row.get();
        let c = cell.address.column.get();
        if r < min_row {
            min_row = r;
        }
        if r > max_row {
            max_row = r;
        }
        if c < min_col {
            min_col = c;
        }
        if c > max_col {
            max_col = c;
        }
    }
    for range in sheet.merged_ranges().virtual_ranges() {
        any = true;
        let start = range.range().start;
        let end = range.range().end;
        min_row = min_row.min(start.row.get());
        min_col = min_col.min(start.column.get());
        max_row = max_row.max(end.row.get());
        max_col = max_col.max(end.column.get());
    }
    if any
        && let (Ok(r0), Ok(c0), Ok(r1), Ok(c1)) = (
            crabxl_core::RowIndex::new(min_row),
            crabxl_core::ColumnIndex::new(min_col),
            crabxl_core::RowIndex::new(max_row),
            crabxl_core::ColumnIndex::new(max_col),
        )
    {
        let first = crabxl_core::CellAddress {
            row: r0,
            column: c0,
        };
        let last = crabxl_core::CellAddress {
            row: r1,
            column: c1,
        };
        format!("{first}:{last}")
    } else {
        "A1:A1".into()
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Encoding {
    pub(crate) epoch: DateEpoch,
    pub(crate) iso_dates: bool,
    pub(crate) non_finite: crate::NonFiniteWritePolicy,
    pub(crate) formula_attributes: crate::FormulaWritePolicy,
    pub(crate) metadata_counts: Option<(usize, usize)>,
    pub(crate) keep_caches: bool,
}
/// Reuse the same checked encoder as sequential and owned-model writers. Only
/// one byte-bounded row buffer is resident; cell/style payloads stay borrowed.
pub(crate) fn write_data<W: Write>(
    output: &mut W,
    sheet: &Worksheet,
    catalog: Option<&StyleCatalog>,
    limits: ResourceLimits,
    encoding: Encoding,
    uri: &str,
) -> Result<()> {
    let mut buffer = RowBuffer {
        data: Vec::new(),
        maximum: limits.max_row_bytes,
    };
    let mut last = None;
    write!(output, "<sheetData xmlns=\"{uri}\">")
        .map_err(|cause| crate::writer::io_error("Cannot start model sheetData", cause))?;
    if !sheet.merged_ranges().has_virtual_styles()
        && sheet.dimensions().rows().is_empty()
        && !encoding.iso_dates
    {
        const FLUSH_THRESHOLD: usize = 64 * 1024;
        let mut chunk = Vec::with_capacity(FLUSH_THRESHOLD + 4096);
        let style_count = catalog.map_or(1, |c| c.cell_formats.len());
        let mut cached_date_style: Option<(u32, bool)> = None;
        let max_row_bytes = limits.max_row_bytes;
        let max_cell_bytes = limits.max_cell_bytes;
        let max_row_cells = limits.max_row_cells;
        let mut ibuf = itoa::Buffer::new();
        let mut current_row: Option<crabxl_core::RowIndex> = None;
        let mut row_start = 0usize;
        let mut expected_col = 0u32;
        let mut row_cell_count = 0usize;
        let mut row_failed = false;
        let mut fallback_cells: Vec<&crabxl_core::Cell> = Vec::new();
        for cell in sheet.cells() {
            let row = cell.address.row;
            if current_row != Some(row) {
                if let Some(prev_row) = current_row {
                    if row_failed {
                        if !chunk.is_empty() {
                            output.write_all(&chunk).map_err(|cause| {
                                crate::writer::io_error("Cannot write model row", cause)
                            })?;
                            chunk.clear();
                        }
                        encode_model_row_with_dimension(
                            &mut buffer,
                            prev_row,
                            None,
                            fallback_cells.iter().copied().map(CellView::from),
                            catalog,
                            limits,
                            encoding,
                        )?;
                        output.write_all(&buffer.data).map_err(|cause| {
                            crate::writer::io_error("Cannot write model row", cause)
                        })?;
                        fallback_cells.clear();
                    } else {
                        chunk.extend_from_slice(b"</row>");
                        if chunk.len() - row_start > max_row_bytes {
                            chunk.truncate(row_start);
                            if !chunk.is_empty() {
                                output.write_all(&chunk).map_err(|cause| {
                                    crate::writer::io_error("Cannot write model row", cause)
                                })?;
                                chunk.clear();
                            }
                            encode_model_row_with_dimension(
                                &mut buffer,
                                prev_row,
                                None,
                                sheet.row_cells(prev_row).map(CellView::from),
                                catalog,
                                limits,
                                encoding,
                            )?;
                            output.write_all(&buffer.data).map_err(|cause| {
                                crate::writer::io_error("Cannot write model row", cause)
                            })?;
                        } else if chunk.len() >= FLUSH_THRESHOLD {
                            output.write_all(&chunk).map_err(|cause| {
                                crate::writer::io_error("Cannot write model row", cause)
                            })?;
                            chunk.clear();
                        }
                    }
                    last = Some(prev_row.get());
                }
                current_row = Some(row);
                row_start = chunk.len();
                expected_col = 0;
                row_cell_count = 0;
                row_failed = false;
                chunk.extend_from_slice(b"<row r=\"");
                chunk.extend_from_slice(ibuf.format(row.get() + 1).as_bytes());
                chunk.extend_from_slice(b"\">");
            }
            if row_failed {
                fallback_cells.push(cell);
                continue;
            }
            row_cell_count += 1;
            if row_cell_count > max_row_cells
                || cell.address.column.get() != expected_col
                || !try_encode_plain_cell(
                    &mut chunk,
                    cell,
                    catalog,
                    style_count,
                    &mut cached_date_style,
                    encoding.epoch,
                    max_cell_bytes,
                    &mut ibuf,
                )
                || chunk.len() - row_start > max_row_bytes
            {
                chunk.truncate(row_start);
                row_failed = true;
                fallback_cells.clear();
                fallback_cells.extend(sheet.row_cells(row).take(row_cell_count));
            } else {
                expected_col += 1;
            }
        }
        if let Some(prev_row) = current_row {
            if row_failed {
                if !chunk.is_empty() {
                    output.write_all(&chunk).map_err(|cause| {
                        crate::writer::io_error("Cannot write model row", cause)
                    })?;
                    chunk.clear();
                }
                encode_model_row_with_dimension(
                    &mut buffer,
                    prev_row,
                    None,
                    fallback_cells.iter().copied().map(CellView::from),
                    catalog,
                    limits,
                    encoding,
                )?;
                output
                    .write_all(&buffer.data)
                    .map_err(|cause| crate::writer::io_error("Cannot write model row", cause))?;
            } else {
                chunk.extend_from_slice(b"</row>");
                if chunk.len() - row_start > max_row_bytes {
                    chunk.truncate(row_start);
                    if !chunk.is_empty() {
                        output.write_all(&chunk).map_err(|cause| {
                            crate::writer::io_error("Cannot write model row", cause)
                        })?;
                        chunk.clear();
                    }
                    encode_model_row_with_dimension(
                        &mut buffer,
                        prev_row,
                        None,
                        sheet.row_cells(prev_row).map(CellView::from),
                        catalog,
                        limits,
                        encoding,
                    )?;
                    output.write_all(&buffer.data).map_err(|cause| {
                        crate::writer::io_error("Cannot write model row", cause)
                    })?;
                }
            }
            last = Some(prev_row.get());
        }
        if !chunk.is_empty() {
            output
                .write_all(&chunk)
                .map_err(|cause| crate::writer::io_error("Cannot write model row", cause))?;
        }
    } else if !sheet.merged_ranges().has_virtual_styles() {
        const FLUSH_THRESHOLD: usize = 64 * 1024;
        let mut chunk = Vec::with_capacity(FLUSH_THRESHOLD + 4096);
        let style_count = catalog.map_or(1, |c| c.cell_formats.len());
        let mut cached_date_style: Option<(u32, bool)> = None;
        let mut cells = sheet.cells().peekable();
        let mut dimensions = sheet.dimensions().rows().iter().peekable();
        let mut row_cells: Vec<&crabxl_core::Cell> = Vec::new();
        let max_row_bytes = limits.max_row_bytes;
        let max_cell_bytes = limits.max_cell_bytes;
        let max_row_cells = limits.max_row_cells;
        while cells.peek().is_some() || dimensions.peek().is_some() {
            let cell_row = cells.peek().map(|cell| cell.address.row);
            let dim_row = dimensions.peek().map(|row| row.index);
            let row = match (cell_row, dim_row) {
                (Some(a), Some(b)) => a.min(b),
                (Some(a), None) => a,
                (None, Some(b)) => b,
                (None, None) => break,
            };
            row_cells.clear();
            while let Some(cell) = cells.next_if(|cell| cell.address.row == row) {
                row_cells.push(cell);
            }
            let dimension = dimensions.next_if(|d| d.index == row);
            if dimension.is_none()
                && !encoding.iso_dates
                && !row_cells.is_empty()
                && row_cells.len() <= max_row_cells
                && try_encode_plain_row(
                    &mut chunk,
                    row,
                    &row_cells,
                    catalog,
                    style_count,
                    &mut cached_date_style,
                    encoding.epoch,
                    max_row_bytes,
                    max_cell_bytes,
                )
            {
                if chunk.len() >= FLUSH_THRESHOLD {
                    output.write_all(&chunk).map_err(|cause| {
                        crate::writer::io_error("Cannot write model row", cause)
                    })?;
                    chunk.clear();
                }
                last = Some(row.get());
                continue;
            }
            if !chunk.is_empty() {
                output
                    .write_all(&chunk)
                    .map_err(|cause| crate::writer::io_error("Cannot write model row", cause))?;
                chunk.clear();
            }
            encode_model_row_with_dimension(
                &mut buffer,
                row,
                dimension,
                row_cells.iter().copied().map(CellView::from),
                catalog,
                limits,
                encoding,
            )?;
            output
                .write_all(&buffer.data)
                .map_err(|cause| crate::writer::io_error("Cannot write model row", cause))?;
            last = Some(row.get());
        }
        if !chunk.is_empty() {
            output
                .write_all(&chunk)
                .map_err(|cause| crate::writer::io_error("Cannot write model row", cause))?;
        }
    } else {
        let mut cells = sheet.row_indices().peekable();
        let mut dimensions = sheet
            .dimensions()
            .rows()
            .iter()
            .map(|row| row.index)
            .peekable();
        let mut merged = crate::writer::next_merged_row(sheet, 0);
        while cells.peek().is_some() || dimensions.peek().is_some() || merged.is_some() {
            let Some(row) = cells
                .peek()
                .copied()
                .into_iter()
                .chain(dimensions.peek().copied())
                .chain(merged)
                .min()
            else {
                break;
            };
            if cells.peek() == Some(&row) {
                cells.next();
            }
            if dimensions.peek() == Some(&row) {
                dimensions.next();
            }
            encode_model_row_with_dimension(
                &mut buffer,
                row,
                sheet.dimensions().row(row),
                crate::writer::MergedRowCells::new(sheet, row),
                catalog,
                limits,
                encoding,
            )?;
            output
                .write_all(&buffer.data)
                .map_err(|cause| crate::writer::io_error("Cannot write model row", cause))?;
            last = Some(row.get());
            merged = crate::writer::next_merged_row(sheet, row.get() + 1);
        }
    }
    if sheet.row_extent() > 0 && last.is_none_or(|row| row + 1 < sheet.row_extent()) {
        write!(output, "<row r=\"{}\"/>", sheet.row_extent())
            .map_err(|cause| crate::writer::io_error("Cannot preserve model row extent", cause))?;
    }
    output
        .write_all(b"</sheetData>")
        .map_err(|cause| crate::writer::io_error("Cannot finish model sheetData", cause))
}

/// Minimal new worksheet envelope around the canonical shared row serializer.
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_new<W: Write>(
    output: &mut W,
    sheet: &Worksheet,
    catalog: Option<&StyleCatalog>,
    limits: ResourceLimits,
    encoding: Encoding,
    uri: &str,
    hyperlinks: Option<&crate::hyperlinks::source::Plan>,
    features: Option<(
        &crabxl_core::SheetFeatures,
        &crate::features::sheet::PartRefs,
    )>,
) -> Result<()> {
    use crate::features::sheet::{rank, write_ranks};
    let io = |cause| crate::writer::io_error("Cannot write new-sheet features", cause);
    let printing = sheet.print_settings();
    let start = |output: &mut W| -> std::io::Result<()> {
        write!(
            output,
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><worksheet xmlns=\"{uri}\">"
        )?;
        if let Some(printing) = printing {
            crate::printing::write_properties(output, printing, None)?;
        }
        write!(output, "<dimension ref=\"{}\"/>", dimension(sheet))?;
        if let Some(views) = sheet.sheet_views() {
            crate::worksheet_view::write_views(output, views, None)?;
        }
        crate::printing::write_format(output, printing, None)
    };
    start(output)
        .map_err(|cause| crate::writer::io_error("Cannot start new model worksheet", cause))?;
    crate::dimension_codec::write_columns(output, sheet.dimensions().columns(), None)
        .map_err(|cause| crate::writer::io_error("Cannot write model columns", cause))?;
    write_data(output, sheet, catalog, limits, encoding, uri)?;
    if let Some((features, refs)) = features {
        write_ranks(output, features, refs, 0, rank(b"mergeCells"), None).map_err(io)?;
    }
    write_merges(output, sheet, Some(uri))?;
    if let Some((features, refs)) = features {
        write_ranks(
            output,
            features,
            refs,
            rank(b"mergeCells") + 1,
            rank(b"hyperlinks"),
            None,
        )
        .map_err(io)?;
    }
    if let Some(plan) = hyperlinks {
        plan.write_links(output, sheet.hyperlinks(), Some(uri))
            .map_err(|cause| crate::writer::io_error("Cannot write new-sheet hyperlinks", cause))?;
    }
    // Schema tail order: printing, headerFooter, page breaks, then drawings and tables.
    if let Some(printing) = printing {
        crate::printing::write_page(output, printing, Some(uri)).map_err(io)?;
    }
    if let Some((features, refs)) = features {
        let header_footer = rank(b"headerFooter");
        write_ranks(
            output,
            features,
            refs,
            header_footer,
            header_footer + 1,
            None,
        )
        .map_err(io)?;
    }
    if let Some(printing) = printing {
        crate::printing::write_breaks(output, "rowBreaks", &printing.row_breaks, None)
            .map_err(io)?;
        crate::printing::write_breaks(output, "colBreaks", &printing.column_breaks, None)
            .map_err(io)?;
    }
    if let Some((features, refs)) = features {
        write_ranks(
            output,
            features,
            refs,
            crate::features::sheet::after_printing_rank(),
            usize::MAX,
            None,
        )
        .map_err(io)?;
    }
    output
        .write_all(b"</worksheet>")
        .map_err(|cause| crate::writer::io_error("Cannot finish new model worksheet", cause))
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn try_encode_plain_cell(
    out: &mut Vec<u8>,
    cell: &crabxl_core::Cell,
    catalog: Option<&StyleCatalog>,
    style_count: usize,
    cached_date_style: &mut Option<(u32, bool)>,
    epoch: DateEpoch,
    max_cell_bytes: usize,
    ibuf: &mut itoa::Buffer,
) -> bool {
    let style = cell.style.get();
    if style as usize >= style_count {
        return false;
    }
    match &cell.value {
        crabxl_core::CellValue::Integer(v) if style == 0 => {
            out.extend_from_slice(b"<c><v>");
            out.extend_from_slice(ibuf.format(*v).as_bytes());
            out.extend_from_slice(b"</v></c>");
            true
        }
        crabxl_core::CellValue::Number(v) if style == 0 && v.is_finite() => {
            out.extend_from_slice(b"<c><v>");
            crate::encode::write_float_vec(out, *v);
            out.extend_from_slice(b"</v></c>");
            true
        }
        crabxl_core::CellValue::Boolean(v) if style == 0 => {
            out.extend_from_slice(if *v {
                b"<c t=\"b\"><v>1</v></c>"
            } else {
                b"<c t=\"b\"><v>0</v></c>"
            });
            true
        }
        crabxl_core::CellValue::Text(v) if style == 0 => {
            let s = v.as_str();
            let len = s.len();
            if len > max_cell_bytes || len > 32_767 {
                return false;
            }
            let bytes = s.as_bytes();
            let mut mask = 0u8;
            for &b in bytes {
                mask |= crate::encode::TEXT_CLASS[b as usize];
            }
            if mask != 0 {
                return false;
            }
            let preserve = bytes
                .first()
                .is_some_and(|&b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
                || bytes
                    .last()
                    .is_some_and(|&b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'));
            out.extend_from_slice(if preserve {
                b"<c t=\"inlineStr\"><is><t xml:space=\"preserve\">"
            } else {
                b"<c t=\"inlineStr\"><is><t>"
            });
            out.extend_from_slice(bytes);
            out.extend_from_slice(b"</t></is></c>");
            true
        }
        crabxl_core::CellValue::DateTime(dt) if style != 0 && !dt.requires_serial_encoding() => {
            let date_formatted = if dt.kind() == crabxl_core::DateKind::Duration {
                true
            } else if let Some((id, ok)) = *cached_date_style
                && id == style
            {
                ok
            } else {
                let ok = catalog
                    .and_then(|cat| {
                        cat.cell_format(crabxl_core::StyleId::new(style))
                            .and_then(|format| cat.number_format(format.number_format_id))
                    })
                    .and_then(crabxl_core::classify_number_format)
                    .is_some();
                *cached_date_style = Some((style, ok));
                ok
            };
            if !date_formatted {
                return false;
            }
            let Ok(serial) = dt.serial_in(epoch) else {
                return false;
            };
            out.extend_from_slice(b"<c s=\"");
            out.extend_from_slice(ibuf.format(style).as_bytes());
            out.extend_from_slice(b"\"><v>");
            crate::encode::write_float_vec(out, serial);
            out.extend_from_slice(b"</v></c>");
            true
        }
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn try_encode_plain_row(
    out: &mut Vec<u8>,
    row: crabxl_core::RowIndex,
    cells: &[&crabxl_core::Cell],
    catalog: Option<&StyleCatalog>,
    style_count: usize,
    cached_date_style: &mut Option<(u32, bool)>,
    epoch: DateEpoch,
    max_row_bytes: usize,
    max_cell_bytes: usize,
) -> bool {
    let start = out.len();
    let mut ibuf = itoa::Buffer::new();
    out.extend_from_slice(b"<row r=\"");
    out.extend_from_slice(ibuf.format(row.get() + 1).as_bytes());
    out.extend_from_slice(b"\">");
    for (expected_col, cell) in cells.iter().enumerate() {
        if cell.address.column.get() as usize != expected_col
            || !try_encode_plain_cell(
                out,
                cell,
                catalog,
                style_count,
                cached_date_style,
                epoch,
                max_cell_bytes,
                &mut ibuf,
            )
            || out.len() - start > max_row_bytes
        {
            out.truncate(start);
            return false;
        }
    }
    out.extend_from_slice(b"</row>");
    if out.len() - start > max_row_bytes {
        out.truncate(start);
        return false;
    }
    true
}

fn encode_model_row_with_dimension<'a>(
    buffer: &mut RowBuffer,
    row: crabxl_core::RowIndex,
    dimension: Option<&crabxl_core::RowDimension>,
    cells: impl Iterator<Item = CellView<'a>> + Clone,
    catalog: Option<&StyleCatalog>,
    limits: ResourceLimits,
    encoding: Encoding,
) -> Result<()> {
    encode_cell_views_with_dimension(
        buffer,
        (row, dimension),
        cells,
        limits.max_cell_bytes,
        limits.max_row_cells,
        StyleContext::Catalog(catalog),
        ValueEncoding {
            metadata_counts: encoding.metadata_counts,
            epoch: encoding.epoch,
            iso_dates: encoding.iso_dates,
            non_finite: encoding.non_finite,
            formula_attributes: encoding.formula_attributes,
            date_styles: TemporalStyleIds {
                datetime: StyleId::new(0),
                time: StyleId::new(0),
                duration: StyleId::new(0),
                date: StyleId::new(0),
            },
            invalidate_caches: !encoding.keep_caches,
        },
    )?;
    Ok(())
}

pub(crate) fn write_merges<W: Write>(
    output: &mut W,
    sheet: &Worksheet,
    uri: Option<&str>,
) -> Result<()> {
    let ranges = sheet.merged_ranges().ranges();
    if ranges.is_empty() {
        return Ok(());
    }
    (|| -> std::io::Result<()> {
        write!(output, "<mergeCells count=\"{}\"", ranges.len())?;
        if let Some(uri) = uri {
            write!(output, " xmlns=\"{uri}\"")?;
        }
        output.write_all(b">")?;
        for range in ranges {
            write!(output, "<mergeCell ref=\"{}\"/>", range.range())?;
        }
        output.write_all(b"</mergeCells>")
    })()
    .map_err(|cause| crate::writer::io_error("Cannot write merged geometry", cause))
}
