// SPDX-License-Identifier: MIT
// Cell XML layouts adapted from rust_xlsxwriter, Copyright 2022-2026 John McNamara.
// Source provenance and changes: third_party/ports.json.

use crabxl_core::{CellValue, Error, ErrorKind, Result};
use std::io::{self, Write};

/// XLSX title syntax shared by preserving catalog mutations.
/// Long names retain the loaded/Python reference policy rather than truncation.
pub(crate) fn validate_catalog_name(name: &str) -> Result<()> {
    validate_xml_text(name)?;
    if name.is_empty() || name.chars().any(|ch| ":\\/?*[]".contains(ch)) {
        return Err(Error::new(ErrorKind::InvalidData, "Invalid worksheet name"));
    }
    Ok(())
}

pub(crate) enum StyleContext<'a> {
    Registry {
        registry: &'a mut crabxl_core::StyleRegistry,
        maximum: usize,
    },
    Appearance(&'a [crabxl_core::CellStyle]),
    Catalog(Option<&'a crabxl_core::StyleCatalog>),
    // Owned-bank mutations have already resolved automatic temporal styles.
    // Explicit later assignments, including General, must remain authoritative.
    Canonical(&'a crabxl_core::StyleCatalog),
}
impl StyleContext<'_> {
    fn len(&self) -> usize {
        match self {
            Self::Registry { registry, .. } => registry.catalog().cell_formats.len(),
            Self::Appearance(styles) => styles.len(),
            Self::Catalog(catalog) => catalog.map_or(1, |catalog| catalog.cell_formats.len()),
            Self::Canonical(catalog) => catalog.cell_formats.len(),
        }
    }
    fn fonts(&self) -> usize {
        match self {
            Self::Registry { registry, .. } => registry.catalog().fonts.len(),
            Self::Appearance(styles) => styles.len(),
            Self::Catalog(catalog) => catalog.map_or(0, |catalog| catalog.fonts.len()),
            Self::Canonical(catalog) => catalog.fonts.len(),
        }
    }
    fn number_format(&self, id: u32) -> Option<&str> {
        match self {
            Self::Registry { registry, .. } => registry
                .catalog()
                .cell_format(crabxl_core::StyleId::new(id))
                .and_then(|format| registry.catalog().number_format(format.number_format_id)),
            Self::Catalog(catalog) => catalog.and_then(|catalog| {
                catalog
                    .cell_format(crabxl_core::StyleId::new(id))
                    .and_then(|format| catalog.number_format(format.number_format_id))
            }),
            Self::Canonical(catalog) => catalog
                .cell_format(crabxl_core::StyleId::new(id))
                .and_then(|format| catalog.number_format(format.number_format_id)),
            Self::Appearance(styles) => styles
                .get(id as usize)
                .map(|style| style.number_format.as_ref()),
        }
    }
    #[inline]
    fn is_registry_default_plain(&self) -> bool {
        let catalog = match self {
            Self::Registry { registry, .. } => registry.catalog(),
            Self::Canonical(catalog) => catalog,
            Self::Catalog(Some(catalog)) => catalog,
            Self::Catalog(None) => return true,
            Self::Appearance(_) => return false,
        };
        match catalog.cell_format(crabxl_core::StyleId::new(0)) {
            None => true,
            Some(format) if format.number_format_id == 0 => true,
            Some(format) => match catalog.number_format(format.number_format_id) {
                None | Some("General" | "") => true,
                Some(fmt) => crabxl_core::classify_number_format(fmt).is_none(),
            },
        }
    }
    fn iso_dates_for(&self, cell: CellView<'_>, requested: bool) -> bool {
        requested
            || matches!(self, Self::Catalog(_))
                && date_value(cell.value).is_some_and(|date| {
                    date.kind() != crabxl_core::DateKind::Duration
                        && !date.requires_serial_encoding()
                })
                && self
                    .number_format(cell.style.get())
                    .and_then(crabxl_core::classify_number_format)
                    .is_none()
    }
    pub(crate) fn prepare_date_format(
        &mut self,
        id: u32,
        date: &crabxl_core::ExcelDateTime,
    ) -> Result<()> {
        if matches!(self, Self::Canonical(_)) || date.requires_serial_encoding() {
            return Ok(());
        }
        if matches!(self, Self::Catalog(_))
            && date.kind() == crabxl_core::DateKind::Duration
            && self
                .number_format(id)
                .and_then(crabxl_core::classify_number_format)
                != Some(crabxl_core::DateKind::Duration)
        {
            // The duration is written as its serial number in the cell's own style.
            return Ok(());
        }
        if id == 0
            || self
                .number_format(id)
                .and_then(crabxl_core::classify_number_format)
                .is_some()
        {
            return Ok(());
        }
        match self {
            Self::Registry { registry, maximum } => {
                registry.register_temporal_format_with_limit(
                    crabxl_core::StyleId::new(id),
                    date.kind(),
                    *maximum,
                )?;
                Ok(())
            }
            Self::Catalog(_) => Ok(()),
            Self::Canonical(_) => Ok(()),
            Self::Appearance(_) => Err(Error::new(
                ErrorKind::InvalidData,
                "Date requires an explicit date/time number format",
            )),
        }
    }
    fn resolved_style(&self, cell: CellView<'_>, dates: DateStyleIds) -> Result<u32> {
        let id = cell.style.get();
        if matches!(self, Self::Catalog(_) | Self::Canonical(_)) {
            return Ok(id);
        }
        let Some(date) = date_value(cell.value) else {
            return Ok(id);
        };
        if date.requires_serial_encoding() {
            return Ok(id);
        }
        if self
            .number_format(id)
            .and_then(crabxl_core::classify_number_format)
            .is_some()
        {
            return Ok(id);
        }
        if id == 0 {
            return Ok(dates.for_kind(date.kind()).get());
        }
        match self {
            Self::Registry { registry, .. } => {
                let number = registry
                    .catalog()
                    .cell_format(dates.for_kind(date.kind()))
                    .ok_or_else(|| {
                        Error::new(ErrorKind::InvalidState, "Date preset is unavailable")
                    })?
                    .number_format_id;
                registry
                    .find_format_with_number_format(cell.style, number)?
                    .map(|style| style.get())
                    .ok_or_else(|| {
                        Error::new(ErrorKind::InvalidState, "Date format was not prepared")
                    })
            }
            Self::Appearance(_) | Self::Catalog(_) | Self::Canonical(_) => Ok(id),
        }
    }
}

pub(crate) use crabxl_core::TemporalStyleIds as DateStyleIds;
#[derive(Clone, Copy)]
pub(crate) struct ValueEncoding {
    pub(crate) epoch: crabxl_core::DateEpoch,
    pub(crate) iso_dates: bool,
    pub(crate) non_finite: crate::NonFiniteWritePolicy,
    pub(crate) formula_attributes: crate::FormulaWritePolicy,
    pub(crate) date_styles: DateStyleIds,
    pub(crate) invalidate_caches: bool,
    pub(crate) metadata_counts: Option<(usize, usize)>,
}

pub(crate) struct RowBuffer {
    pub data: Vec<u8>,
    pub maximum: usize,
}
impl Write for RowBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.maximum.saturating_sub(self.data.len()) {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "Encoded row byte limit exceeded",
            ));
        }
        if self.data.len() + bytes.len() > self.data.capacity() {
            let wanted = (self.data.capacity().saturating_mul(2))
                .max(256)
                .max(self.data.len() + bytes.len())
                .min(self.maximum);
            self.data
                .try_reserve_exact(wanted - self.data.len())
                .map_err(io::Error::other)?;
        }
        self.data.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) fn validate_text(value: &str, maximum: usize) -> Result<()> {
    // A string of at most 32767 bytes cannot hold more characters; skip the count.
    if value.len() > maximum || value.len() > 32767 && value.chars().count() > 32767 {
        return Err(Error::new(
            ErrorKind::LimitExceeded,
            "Text exceeds the configured or worksheet character limit",
        ));
    }
    validate_xml_text(value)?;
    // Preserve inline literal spelling, matching the pinned public reference.
    // Shared-string protection is handled by its separate format codec.
    Ok(())
}

pub(crate) fn validate_xml_text(value: &str) -> Result<()> {
    // Fast path: printable ASCII and valid non-EF UTF-8 cannot contain controls or U+FFFE/U+FFFF.
    let bytes = value.as_bytes();
    let mut needs_check = false;
    for &byte in bytes {
        if byte < b' ' || byte == 0xEF {
            needs_check = true;
            break;
        }
    }
    if !needs_check {
        return Ok(());
    }
    if bytes.iter().enumerate().any(|(offset, &byte)| {
        (byte < b' ' && !matches!(byte, b'\t' | b'\n' | b'\r'))
            || byte == 0xEF
                && bytes.get(offset + 1) == Some(&0xBF)
                && matches!(bytes.get(offset + 2), Some(0xBE | 0xBF))
    }) {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "Text contains a character forbidden by XML 1.0",
        ));
    }
    Ok(())
}

#[inline]
fn needs_xml_space_preserve(text: &str) -> bool {
    let bytes = text.as_bytes();
    let Some((&first, &last)) = bytes.first().zip(bytes.last()) else {
        return false;
    };
    if matches!(first, b' ' | b'\t' | b'\n' | b'\r') || matches!(last, b' ' | b'\t' | b'\n' | b'\r')
    {
        return true;
    }
    bytes.iter().any(|&b| matches!(b, b'\t' | b'\n' | b'\r'))
}

pub(crate) fn validate_annotations(
    value: &CellValue,
    counts: Option<(usize, usize)>,
) -> Result<()> {
    let Some(annotations) = value.annotations() else {
        return Ok(());
    };
    validate_annotation_indices(
        annotations.cell_metadata.as_deref(),
        annotations.value_metadata.as_deref(),
        counts,
    )
}

pub(crate) fn validate_annotation_indices(
    cell: Option<&str>,
    value: Option<&str>,
    counts: Option<(usize, usize)>,
) -> Result<()> {
    for (value, count) in [
        (cell, counts.map(|counts| counts.0)),
        (value, counts.map(|counts| counts.1)),
    ] {
        if let Some(value) = value {
            let index: usize = value
                .parse()
                .map_err(|_| Error::new(ErrorKind::InvalidData, "Invalid cell metadata index"))?;
            if index == 0 {
                continue;
            }
            let count = count.ok_or_else(|| {
                Error::new(
                    ErrorKind::InvalidData,
                    "Cell metadata index has no workbook metadata table",
                )
            })?;
            if index > count {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    "Cell metadata index is outside its workbook table",
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn encode_cells<'a>(
    buffer: &mut RowBuffer,
    index: crabxl_core::RowIndex,
    cells: impl Iterator<Item = &'a crabxl_core::Cell> + Clone,
    maximum_cell: usize,
    maximum_cells: usize,
    styles: StyleContext<'_>,
    date_encoding: ValueEncoding,
) -> Result<()> {
    encode_cells_with_dimension(
        buffer,
        (index, None),
        cells,
        maximum_cell,
        maximum_cells,
        styles,
        date_encoding,
    )
}

#[derive(Clone, Copy)]
pub(crate) struct CellView<'a> {
    pub(crate) address: crabxl_core::CellAddress,
    pub(crate) value: &'a CellValue,
    pub(crate) style: crabxl_core::StyleId,
}
impl<'a> From<&'a crabxl_core::Cell> for CellView<'a> {
    fn from(cell: &'a crabxl_core::Cell) -> Self {
        Self {
            address: cell.address,
            value: &cell.value,
            style: cell.style,
        }
    }
}
fn encode_io_error(error: io::Error) -> Error {
    Error::caused_by(
        ErrorKind::LimitExceeded,
        "Cannot encode worksheet row",
        error,
    )
}
/// A value with no metadata, storage type, formula or styled/ISO date: the
/// general path's checks reduce to `validate` and its bytes to `write`.
#[derive(Clone, Copy)]
enum Plain<'a> {
    Empty,
    Number(f64),
    Integer(i64),
    Boolean(bool),
    Text(&'a str),
    Date(&'a crabxl_core::ExcelDateTime),
    StyledDate(&'a crabxl_core::ExcelDateTime),
}
const TEXT_NEED_ESCAPE: u8 = 1 << 0;
const TEXT_PRESERVE: u8 = 1 << 1;
const TEXT_HAS_EF: u8 = 1 << 2;
const TEXT_FORBIDDEN: u8 = 1 << 3;

pub(crate) const TEXT_CLASS: [u8; 256] = {
    let mut table = [0u8; 256];
    let mut i = 0usize;
    while i < 0x20 {
        table[i] = match i as u8 {
            b'\t' | b'\n' => TEXT_PRESERVE,
            b'\r' => TEXT_PRESERVE | TEXT_NEED_ESCAPE,
            _ => TEXT_FORBIDDEN,
        };
        i += 1;
    }
    table[b'&' as usize] = TEXT_NEED_ESCAPE;
    table[b'<' as usize] = TEXT_NEED_ESCAPE;
    table[b'>' as usize] = TEXT_NEED_ESCAPE;
    table[b'_' as usize] = TEXT_NEED_ESCAPE;
    table[0xEF] = TEXT_HAS_EF;
    table
};

impl<'a> Plain<'a> {
    #[inline]
    fn of(
        value: &'a CellValue,
        style: u32,
        iso_dates: bool,
        registry_styles: bool,
        styles: &StyleContext<'_>,
    ) -> Option<Self> {
        Some(match value {
            CellValue::Empty => Self::Empty,
            CellValue::Number(value) => Self::Number(*value),
            CellValue::Integer(value) => Self::Integer(*value),
            CellValue::Boolean(value) => Self::Boolean(*value),
            CellValue::Text(value) => Self::Text(value.as_str()),
            CellValue::DateTime(date) if !iso_dates && !date.requires_serial_encoding() => {
                if registry_styles && style == 0 {
                    Self::Date(date)
                } else if matches!(styles, StyleContext::Catalog(_))
                    && style != 0
                    && (date.kind() == crabxl_core::DateKind::Duration
                        || styles
                            .number_format(style)
                            .and_then(crabxl_core::classify_number_format)
                            .is_some())
                {
                    Self::StyledDate(date)
                } else {
                    return None;
                }
            }
            _ => return None,
        })
    }
    /// Validate and encode this plain cell in a single pass.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn validate_and_write(
        self,
        buffer: &mut RowBuffer,
        address: crabxl_core::CellAddress,
        row: &[u8],
        omit_ref: bool,
        style: u32,
        policy: crate::NonFiniteWritePolicy,
        maximum_cell: usize,
        epoch: crabxl_core::DateEpoch,
        date_styles: DateStyleIds,
    ) -> Result<()> {
        let mut date_serial = 0.0f64;
        let mut text_flags = (false, false);
        match self {
            Self::Number(number)
                if !number.is_finite() && policy == crate::NonFiniteWritePolicy::Reject =>
            {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    "Cannot write a non-finite number under Reject policy",
                )
                .with_cell(address));
            }
            Self::Text(text) => {
                if text.len() > maximum_cell || text.len() > 32767 && text.chars().count() > 32767 {
                    return Err(Error::new(
                        ErrorKind::LimitExceeded,
                        "Text exceeds the configured or worksheet character limit",
                    )
                    .with_cell(address));
                }
                let bytes = text.as_bytes();
                let mut mask = 0u8;
                for &byte in bytes {
                    mask |= TEXT_CLASS[byte as usize];
                }
                if mask & TEXT_FORBIDDEN != 0 {
                    return Err(Error::new(
                        ErrorKind::InvalidData,
                        "Text contains a character forbidden by XML 1.0",
                    )
                    .with_cell(address));
                }
                if mask & TEXT_HAS_EF != 0 {
                    validate_xml_text(text).map_err(|error| error.with_cell(address))?;
                }
                let preserve = (mask & TEXT_PRESERVE != 0)
                    || bytes
                        .first()
                        .is_some_and(|&b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
                    || bytes
                        .last()
                        .is_some_and(|&b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'));
                text_flags = (preserve, mask & TEXT_NEED_ESCAPE != 0);
            }
            Self::Date(date) | Self::StyledDate(date) => {
                date_serial = date
                    .serial_in(epoch)
                    .map_err(|error| error.with_cell(address))?;
            }
            _ => {}
        }
        let room = match self {
            Self::Text(text) => text.len().saturating_mul(7),
            _ => 32,
        }
        .saturating_add(96);
        let data = &mut buffer.data;
        if room > buffer.maximum.saturating_sub(data.len()) {
            let mut exact = RowBuffer {
                data: std::mem::take(data),
                maximum: buffer.maximum,
            };
            let result = self.write_unbounded(
                &mut exact,
                address,
                row,
                omit_ref,
                style,
                epoch,
                date_styles,
            );
            buffer.data = exact.data;
            return result.map_err(encode_io_error);
        }
        if data.capacity() - data.len() < room {
            let wanted = (data.capacity().saturating_mul(2))
                .max(256)
                .max(data.len() + room)
                .min(buffer.maximum);
            data.try_reserve_exact(wanted - data.len())
                .map_err(|error| encode_io_error(io::Error::other(error)))?;
        }
        let effective_style = match self {
            Self::Date(date) => date_styles.for_kind(date.kind()).get(),
            _ => style,
        };
        if omit_ref && effective_style == 0 {
            match self {
                Self::Empty => data.extend_from_slice(b"<c></c>"),
                Self::Text(text) => {
                    let (preserve, needs_escape) = text_flags;
                    data.extend_from_slice(if preserve {
                        b"<c t=\"inlineStr\"><is><t xml:space=\"preserve\">"
                    } else {
                        b"<c t=\"inlineStr\"><is><t>"
                    });
                    if !needs_escape {
                        data.extend_from_slice(text.as_bytes());
                    } else {
                        write_xstring_vec_escaped(data, text.as_bytes());
                    }
                    data.extend_from_slice(b"</t></is></c>");
                }
                Self::Boolean(value) => data.extend_from_slice(if value {
                    b"<c t=\"b\"><v>1</v></c>"
                } else {
                    b"<c t=\"b\"><v>0</v></c>"
                }),
                Self::Integer(value) => {
                    data.extend_from_slice(b"<c><v>");
                    let mut buf = itoa::Buffer::new();
                    data.extend_from_slice(buf.format(value).as_bytes());
                    data.extend_from_slice(b"</v></c>");
                }
                Self::Number(value) => {
                    data.extend_from_slice(b"<c><v>");
                    if value.is_finite() {
                        write_float_vec(data, value);
                    }
                    data.extend_from_slice(b"</v></c>");
                }
                Self::Date(_) | Self::StyledDate(_) => {
                    data.extend_from_slice(b"<c><v>");
                    write_date_serial_vec(data, date_serial)?;
                    data.extend_from_slice(b"</v></c>");
                }
            }
            return Ok(());
        }
        if omit_ref {
            data.extend_from_slice(b"<c");
        } else {
            let (letters, start) = column_letters(address.column.get());
            data.extend_from_slice(b"<c r=\"");
            data.extend_from_slice(&letters[start..]);
            data.extend_from_slice(row);
            data.push(b'"');
        }
        if effective_style != 0 {
            data.extend_from_slice(b" s=\"");
            let mut buf = itoa::Buffer::new();
            data.extend_from_slice(buf.format(effective_style).as_bytes());
            data.push(b'"');
        }
        match self {
            Self::Empty => data.extend_from_slice(b"></c>"),
            Self::Text(text) => {
                let (preserve, needs_escape) = text_flags;
                if preserve {
                    data.extend_from_slice(b" t=\"inlineStr\"><is><t xml:space=\"preserve\">");
                } else {
                    data.extend_from_slice(b" t=\"inlineStr\"><is><t>");
                }
                if !needs_escape {
                    data.extend_from_slice(text.as_bytes());
                } else {
                    write_xstring_vec_escaped(data, text.as_bytes());
                }
                data.extend_from_slice(b"</t></is></c>");
            }
            Self::Boolean(value) => data.extend_from_slice(if value {
                b" t=\"b\"><v>1</v></c>"
            } else {
                b" t=\"b\"><v>0</v></c>"
            }),
            Self::Integer(value) => {
                data.extend_from_slice(b"><v>");
                let mut buf = itoa::Buffer::new();
                data.extend_from_slice(buf.format(value).as_bytes());
                data.extend_from_slice(b"</v></c>");
            }
            Self::Number(value) => {
                data.extend_from_slice(b"><v>");
                if value.is_finite() {
                    write_float_vec(data, value);
                }
                data.extend_from_slice(b"</v></c>");
            }
            Self::Date(_) | Self::StyledDate(_) => {
                data.extend_from_slice(b"><v>");
                write_date_serial_vec(data, date_serial)?;
                data.extend_from_slice(b"</v></c>");
            }
        }
        Ok(())
    }
    /// The checks `validate_non_finite` and `validate_value` make for this value.
    #[inline]
    fn validate(
        self,
        policy: crate::NonFiniteWritePolicy,
        maximum: usize,
        epoch: crabxl_core::DateEpoch,
    ) -> Result<()> {
        match self {
            Self::Number(number)
                if !number.is_finite() && policy == crate::NonFiniteWritePolicy::Reject =>
            {
                Err(Error::new(
                    ErrorKind::InvalidData,
                    "Cannot write a non-finite number under Reject policy",
                ))
            }
            Self::Text(text) => validate_text(text, maximum),
            Self::Date(date) | Self::StyledDate(date) => {
                date.serial_in(epoch)?;
                Ok(())
            }
            _ => Ok(()),
        }
    }
    /// The general path's bytes for this cell, appended without per-write limit
    /// checks; the row limit is checked once the cell is complete.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn write(
        self,
        buffer: &mut RowBuffer,
        address: crabxl_core::CellAddress,
        row: &[u8],
        omit_ref: bool,
        style: u32,
        epoch: crabxl_core::DateEpoch,
        date_styles: DateStyleIds,
    ) -> io::Result<()> {
        let room = match self {
            // Escaping grows a byte to at most 7 (`_` becomes `_x005F_`).
            Self::Text(text) => text.len().saturating_mul(7),
            _ => 32,
        }
        .saturating_add(96);
        let data = &mut buffer.data;
        if room > buffer.maximum.saturating_sub(data.len()) {
            // Fall back to the bounded writer so the limit fails exactly as before.
            let mut exact = RowBuffer {
                data: std::mem::take(data),
                maximum: buffer.maximum,
            };
            let result = self.write_unbounded(
                &mut exact,
                address,
                row,
                omit_ref,
                style,
                epoch,
                date_styles,
            );
            buffer.data = exact.data;
            return result;
        }
        if data.capacity() - data.len() < room {
            // RowBuffer's growth policy: capacity never exceeds the row maximum.
            let wanted = (data.capacity().saturating_mul(2))
                .max(256)
                .max(data.len() + room)
                .min(buffer.maximum);
            data.try_reserve_exact(wanted - data.len())
                .map_err(io::Error::other)?;
        }
        self.write_vec(data, address, row, omit_ref, style, epoch, date_styles)
    }
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn write_vec(
        self,
        data: &mut Vec<u8>,
        address: crabxl_core::CellAddress,
        row: &[u8],
        omit_ref: bool,
        style: u32,
        epoch: crabxl_core::DateEpoch,
        date_styles: DateStyleIds,
    ) -> io::Result<()> {
        if omit_ref {
            data.extend_from_slice(b"<c");
        } else {
            let (letters, start) = column_letters(address.column.get());
            data.extend_from_slice(b"<c r=\"");
            data.extend_from_slice(&letters[start..]);
            data.extend_from_slice(row);
            data.push(b'"');
        }
        let effective_style = match self {
            Self::Date(date) => date_styles.for_kind(date.kind()).get(),
            _ => style,
        };
        if effective_style != 0 {
            data.extend_from_slice(b" s=\"");
            let mut buf = itoa::Buffer::new();
            data.extend_from_slice(buf.format(effective_style).as_bytes());
            data.push(b'"');
        }
        match self {
            Self::Empty => data.extend_from_slice(b"></c>"),
            Self::Text(text) => {
                let bytes = text.as_bytes();
                let mut preserve = bytes
                    .first()
                    .is_some_and(|&b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
                    || bytes
                        .last()
                        .is_some_and(|&b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'));
                let mut needs_escape = false;
                for &byte in bytes {
                    if matches!(byte, b'&' | b'<' | b'>' | b'\r' | b'_') {
                        needs_escape = true;
                        if byte == b'\r' {
                            preserve = true;
                        }
                    } else if matches!(byte, b'\t' | b'\n') {
                        preserve = true;
                    }
                }
                if preserve {
                    data.extend_from_slice(b" t=\"inlineStr\"><is><t xml:space=\"preserve\">");
                } else {
                    data.extend_from_slice(b" t=\"inlineStr\"><is><t>");
                }
                if !needs_escape {
                    data.extend_from_slice(bytes);
                } else {
                    write_xstring_vec_escaped(data, bytes);
                }
                data.extend_from_slice(b"</t></is></c>");
            }
            Self::Boolean(value) => data.extend_from_slice(if value {
                b" t=\"b\"><v>1</v></c>"
            } else {
                b" t=\"b\"><v>0</v></c>"
            }),
            Self::Integer(value) => {
                data.extend_from_slice(b"><v>");
                let mut buf = itoa::Buffer::new();
                data.extend_from_slice(buf.format(value).as_bytes());
                data.extend_from_slice(b"</v></c>");
            }
            Self::Number(value) => {
                data.extend_from_slice(b"><v>");
                if value.is_finite() {
                    write_float(data, value)?;
                }
                data.extend_from_slice(b"</v></c>");
            }
            Self::Date(date) | Self::StyledDate(date) => {
                let serial = date.serial_in(epoch).map_err(io::Error::other)?;
                data.extend_from_slice(b"><v>");
                if serial.fract() == 0.0 && serial.abs() < 9_007_199_254_740_992.0 {
                    let mut buf = itoa::Buffer::new();
                    data.extend_from_slice(buf.format(serial as i64).as_bytes());
                } else if serial.fract() == 0.0 {
                    write!(data, "{serial:.0}")?;
                } else {
                    write_float(data, serial)?;
                }
                data.extend_from_slice(b"</v></c>");
            }
        }
        Ok(())
    }
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn write_unbounded(
        self,
        output: &mut impl Write,
        address: crabxl_core::CellAddress,
        row: &[u8],
        omit_ref: bool,
        style: u32,
        epoch: crabxl_core::DateEpoch,
        date_styles: DateStyleIds,
    ) -> io::Result<()> {
        if omit_ref {
            output.write_all(b"<c")?;
        } else {
            // `row` is this row's number, formatted once per row by the caller.
            let (letters, start) = column_letters(address.column.get());
            output.write_all(b"<c r=\"")?;
            output.write_all(&letters[start..])?;
            output.write_all(row)?;
            output.write_all(b"\"")?;
        }
        let effective_style = match self {
            Self::Date(date) => date_styles.for_kind(date.kind()).get(),
            _ => style,
        };
        if effective_style != 0 {
            output.write_all(b" s=\"")?;
            write_integer(output, i64::from(effective_style))?;
            output.write_all(b"\"")?;
        }
        match self {
            Self::Empty => output.write_all(b"></c>"),
            Self::Text(text) => {
                if needs_xml_space_preserve(text) {
                    output.write_all(b" t=\"inlineStr\"><is><t xml:space=\"preserve\">")?;
                } else {
                    output.write_all(b" t=\"inlineStr\"><is><t>")?;
                }
                write_xstring(output, text)?;
                output.write_all(b"</t></is></c>")
            }
            Self::Boolean(value) => output.write_all(if value {
                b" t=\"b\"><v>1</v></c>"
            } else {
                b" t=\"b\"><v>0</v></c>"
            }),
            Self::Integer(value) => {
                output.write_all(b"><v>")?;
                write_integer(output, value)?;
                output.write_all(b"</v></c>")
            }
            Self::Number(value) => {
                output.write_all(b"><v>")?;
                if value.is_finite() {
                    write_float(output, value)?;
                }
                output.write_all(b"</v></c>")
            }
            Self::Date(date) | Self::StyledDate(date) => {
                let serial = date.serial_in(epoch).map_err(io::Error::other)?;
                output.write_all(b"><v>")?;
                if serial.fract() == 0.0 && serial.abs() < 9_007_199_254_740_992.0 {
                    write_integer(output, serial as i64)?;
                } else if serial.fract() == 0.0 {
                    write!(output, "{serial:.0}")?;
                } else {
                    write_float(output, serial)?;
                }
                output.write_all(b"</v></c>")
            }
        }
    }
}

pub(crate) fn encode_cells_with_dimension<'a>(
    buffer: &mut RowBuffer,
    row: (crabxl_core::RowIndex, Option<&crabxl_core::RowDimension>),
    cells: impl Iterator<Item = &'a crabxl_core::Cell> + Clone,
    maximum_cell: usize,
    maximum_cells: usize,
    styles: StyleContext<'_>,
    date_encoding: ValueEncoding,
) -> Result<()> {
    encode_cell_views_with_dimension(
        buffer,
        row,
        cells.map(CellView::from),
        maximum_cell,
        maximum_cells,
        styles,
        date_encoding,
    )?;
    Ok(())
}
pub(crate) fn encode_cell_views_with_dimension<'a>(
    buffer: &mut RowBuffer,
    row: (crabxl_core::RowIndex, Option<&crabxl_core::RowDimension>),
    cells: impl Iterator<Item = CellView<'a>> + Clone,
    maximum_cell: usize,
    maximum_cells: usize,
    mut styles: StyleContext<'_>,
    date_encoding: ValueEncoding,
) -> Result<usize> {
    let (index, dimension) = row;
    if let Some(dimension) = dimension {
        dimension.validate()?;
        if dimension.index != index
            || dimension
                .style
                .is_some_and(|id| id.get() as usize >= styles.len())
        {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "Invalid row dimension style or identity",
            ));
        }
    }
    let ValueEncoding {
        epoch,
        iso_dates,
        non_finite,
        formula_attributes,
        date_styles,
        invalidate_caches,
        metadata_counts,
    } = date_encoding;
    let registry_styles = matches!(styles, StyleContext::Registry { .. })
        && match styles.number_format(0) {
            None | Some("General" | "") => true,
            Some(fmt) => crabxl_core::classify_number_format(fmt).is_none(),
        };
    let style_count = styles.len();
    buffer.data.clear();
    // Single-pass fast path for rows made entirely of Plain cells: validates and
    // encodes in one pass without interning any derived styles. Falls back to
    // the two-pass path immediately if any cell is non-plain.
    {
        let mut row_number = itoa::Buffer::new();
        let row_digits = row_number.format(index.get() + 1).as_bytes();
        if dimension.is_none() && buffer.maximum >= 32 {
            let data = &mut buffer.data;
            if data.capacity() < 32 {
                data.try_reserve(32)
                    .map_err(|error| encode_io_error(io::Error::other(error)))?;
            }
            data.extend_from_slice(b"<row r=\"");
            data.extend_from_slice(row_digits);
            data.extend_from_slice(b"\">");
        } else {
            let header_result = (|| -> io::Result<()> {
                buffer.write_all(b"<row r=\"")?;
                buffer.write_all(row_digits)?;
                buffer.write_all(b"\"")?;
                if let Some(dimension) = dimension {
                    crate::dimension_codec::write_row_attributes(buffer, dimension)?;
                }
                buffer.write_all(b">")
            })();
            if let Err(error) = header_result {
                return Err(encode_io_error(error));
            }
        }
        let mut expected_column = 0u32;
        let mut count = 0usize;
        let mut all_plain = true;
        for cell in cells.clone() {
            count += 1;
            if count > maximum_cells {
                return Err(Error::new(
                    ErrorKind::LimitExceeded,
                    "Writer row cell count limit exceeded",
                ));
            }
            let column = cell.address.column.get();
            if cell.address.row != index || column < expected_column {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    "Writer cell coordinates must be ordered within their row",
                )
                .with_cell(cell.address));
            }
            let omit_ref = column == expected_column;
            expected_column = column + 1;
            let style_id = cell.style.get();
            if style_id as usize >= style_count {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    "Cell references an unregistered style",
                )
                .with_cell(cell.address));
            }
            if let Some(plain) =
                Plain::of(cell.value, style_id, iso_dates, registry_styles, &styles)
            {
                plain.validate_and_write(
                    buffer,
                    cell.address,
                    row_digits,
                    omit_ref,
                    style_id,
                    non_finite,
                    maximum_cell,
                    epoch,
                    date_styles,
                )?;
            } else {
                all_plain = false;
                break;
            }
        }
        if all_plain {
            if buffer.data.len() + 6 <= buffer.maximum
                && buffer.data.capacity() - buffer.data.len() >= 6
            {
                buffer.data.extend_from_slice(b"</row>");
            } else {
                buffer.write_all(b"</row>").map_err(encode_io_error)?;
            }
            return Ok(count);
        }
        buffer.data.clear();
    }
    let mut next_column = 0;
    let mut count = 0;
    let mut has_styled_dates = false;
    for cell in cells.clone() {
        count += 1;
        if count > maximum_cells {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "Writer row cell count limit exceeded",
            ));
        }
        if cell.address.row != index || cell.address.column.get() < next_column {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "Writer cell coordinates must be ordered within their row",
            )
            .with_cell(cell.address));
        }
        next_column = cell.address.column.get() + 1;
        let style_id = cell.style.get();
        if style_id as usize >= style_count {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "Cell references an unregistered style",
            )
            .with_cell(cell.address));
        }
        if let Some(plain) = Plain::of(cell.value, style_id, iso_dates, registry_styles, &styles) {
            plain
                .validate(non_finite, maximum_cell, epoch)
                .map_err(|error| error.with_cell(cell.address))?;
            continue;
        }
        if date_value(cell.value).is_some() {
            has_styled_dates = true;
        }
        let iso_date = styles.iso_dates_for(cell, iso_dates)
            && date_value(cell.value)
                .is_some_and(|date| date.kind() != crabxl_core::DateKind::Duration);
        let validation_epoch = if iso_date {
            date_value(cell.value).map_or(epoch, |date| date.epoch())
        } else {
            epoch
        };
        validate_non_finite(cell.value, non_finite)
            .map_err(|error| error.with_cell(cell.address))?;
        validate_annotations(cell.value, metadata_counts)
            .map_err(|error| error.with_cell(cell.address))?;
        validate_value(cell.value, maximum_cell, validation_epoch)
            .map_err(|error| error.with_cell(cell.address))?;
        let stored = cell
            .value
            .storage_value()
            .map_err(|error| error.with_cell(cell.address))?;
        if cell.value.storage_type().is_some() {
            validate_value(&stored, maximum_cell, validation_epoch)
                .map_err(|error| error.with_cell(cell.address))?;
        }
        if iso_date
            && let Some(date) = date_value(cell.value)
            && date.kind() != crabxl_core::DateKind::Duration
        {
            validate_text(&date.to_iso8601()?, maximum_cell)
                .map_err(|error| error.with_cell(cell.address))?;
        }
        if let CellValue::RichText(value) = stored.as_ref()
            && value
                .phonetic_properties
                .as_ref()
                .is_some_and(|p| p.font_id as usize >= styles.fonts())
        {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "Phonetic font is not registered in the writer catalog",
            )
            .with_cell(cell.address));
        }
    }
    // Validate every input before interning any derived style. A later encoded
    // byte-limit failure may retain a reusable variant, but commits no row bytes.
    if has_styled_dates {
        for cell in cells.clone() {
            if let Some(date) = date_value(cell.value) {
                styles
                    .prepare_date_format(cell.style.get(), date)
                    .map_err(|error| error.with_cell(cell.address))?;
            }
        }
    }
    let result = (|| -> io::Result<()> {
        let mut row_number = itoa::Buffer::new();
        let row_digits = row_number.format(index.get() + 1).as_bytes();
        buffer.write_all(b"<row r=\"")?;
        buffer.write_all(row_digits)?;
        buffer.write_all(b"\"")?;
        if let Some(dimension) = dimension {
            crate::dimension_codec::write_row_attributes(buffer, dimension)?;
        }
        buffer.write_all(b">")?;
        let mut expected_column = 0u32;
        for cell in cells {
            let column = cell.address.column.get();
            let omit_ref = column == expected_column;
            expected_column = column + 1;
            let style_id = cell.style.get();
            if let Some(plain) =
                Plain::of(cell.value, style_id, iso_dates, registry_styles, &styles)
            {
                plain.write(
                    buffer,
                    cell.address,
                    row_digits,
                    omit_ref,
                    style_id,
                    epoch,
                    date_styles,
                )?;
                continue;
            }
            write_complex_cell(
                buffer,
                cell,
                omit_ref,
                &styles,
                ValueEncoding {
                    metadata_counts,
                    epoch,
                    iso_dates,
                    non_finite,
                    formula_attributes,
                    date_styles,
                    invalidate_caches,
                },
            )?;
        }
        buffer.write_all(b"</row>")
    })();
    result.map(|()| count).map_err(|error| {
        Error::caused_by(
            ErrorKind::LimitExceeded,
            "Cannot encode worksheet row",
            error,
        )
    })
}

fn write_complex_cell(
    buffer: &mut RowBuffer,
    cell: CellView<'_>,
    omit_ref: bool,
    styles: &StyleContext<'_>,
    encoding: ValueEncoding,
) -> io::Result<()> {
    let ValueEncoding {
        epoch,
        iso_dates,
        formula_attributes,
        date_styles,
        invalidate_caches,
        ..
    } = encoding;
    let iso_dates = styles.iso_dates_for(cell, iso_dates);
    let style = styles
        .resolved_style(cell, date_styles)
        .map_err(io::Error::other)?;
    if omit_ref {
        buffer.write_all(b"<c")?;
    } else {
        buffer.write_all(b"<c r=\"")?;
        write_address(buffer, cell.address)?;
        buffer.write_all(b"\"")?;
    }
    if style != 0 {
        buffer.write_all(b" s=\"")?;
        write_integer(buffer, i64::from(style))?;
        buffer.write_all(b"\"")?;
    }
    if let Some(annotations) = cell.value.annotations() {
        for (name, value) in [
            ("cm", &annotations.cell_metadata),
            ("vm", &annotations.value_metadata),
        ] {
            if let Some(value) = value {
                write_attribute(buffer, name, value)?;
            }
        }
    }
    let stored = cell.value.storage_value().map_err(io::Error::other)?;
    let formula_string =
        cell.value.storage_type() == Some(crabxl_core::CellStorageType::FormulaString);
    let (literal, formula) = match stored.as_ref() {
        CellValue::Formula(formula) => (
            formula.cached().filter(|_| !invalidate_caches),
            Some(formula),
        ),
        value => (Some(value), None),
    };
    match literal {
        Some(CellValue::Text(_) | CellValue::RichText(_)) => {
            buffer.write_all(if formula.is_some() || formula_string {
                b" t=\"str\""
            } else {
                b" t=\"inlineStr\""
            })?
        }
        Some(CellValue::Boolean(_)) => buffer.write_all(b" t=\"b\"")?,
        Some(CellValue::Error(_)) => buffer.write_all(b" t=\"e\"")?,
        Some(CellValue::DateTime(value))
            if iso_dates && value.kind() != crabxl_core::DateKind::Duration =>
        {
            buffer.write_all(b" t=\"d\"")?
        }
        _ => {}
    }
    buffer.write_all(b">")?;
    if let Some(formula) = formula {
        crate::formula_codec::write(buffer, formula, formula_attributes)?;
    }
    match literal {
        None | Some(CellValue::Empty) => {}
        Some(CellValue::Text(value)) if formula.is_none() && !formula_string => {
            if needs_xml_space_preserve(value.as_str()) {
                buffer.write_all(b"<is><t xml:space=\"preserve\">")?;
            } else {
                buffer.write_all(b"<is><t>")?;
            }
            crate::encode::write_xstring(buffer, value.as_str())?;
            buffer.write_all(b"</t></is>")?;
        }
        Some(CellValue::RichText(value)) if formula.is_none() => {
            crate::rich_text::write_container(buffer, value)?
        }
        Some(value) => {
            buffer.write_all(b"<v>")?;
            match value {
                CellValue::Integer(value) => write_integer(buffer, *value)?,
                CellValue::BigInteger(value) => buffer.write_all(value.as_str().as_bytes())?,
                CellValue::Decimal(value) => buffer.write_all(value.as_str().as_bytes())?,
                CellValue::Number(value) if value.is_finite() => write_float(buffer, *value)?,
                CellValue::Number(_) => {}
                CellValue::Boolean(value) => write!(buffer, "{}", u8::from(*value))?,
                CellValue::Text(value) => write_xstring(buffer, value.as_str())?,
                CellValue::Error(value) => write_text(buffer, value.as_str())?,
                CellValue::DateTime(value) => {
                    if iso_dates && value.kind() != crabxl_core::DateKind::Duration {
                        buffer
                            .write_all(value.to_iso8601().map_err(io::Error::other)?.as_bytes())?;
                    } else {
                        let serial = value.serial_in(epoch).map_err(io::Error::other)?;
                        // Exact-mode float formatting is slow; whole serials print as integers.
                        if serial.fract() == 0.0 && serial.abs() < 9_007_199_254_740_992.0 {
                            write_integer(buffer, serial as i64)?;
                        } else if serial.fract() == 0.0 {
                            write!(buffer, "{serial:.0}")?;
                        } else {
                            write_float(buffer, serial)?;
                        }
                    }
                }
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Unknown cell value",
                    ));
                }
            }
            buffer.write_all(b"</v>")?;
        }
    }
    buffer.write_all(b"</c>")
}

/// Streaming cell emitter for [`crate::WorkbookWriter::write_row_with`].
///
/// Encodes cells directly into the active row's XML buffer in ascending column
/// order without allocating intermediate [`Cell`](crabxl_core::Cell) or
/// [`CellValue`](crabxl_core::CellValue) collections.
pub struct RowCells<'a> {
    buffer: &'a mut RowBuffer,
    row_index: crabxl_core::RowIndex,
    row_digits: [u8; 10],
    row_digits_len: usize,
    next_column: u32,
    expected_column: u32,
    count: usize,
    maximum_cell: usize,
    maximum_cells: usize,
    styles: StyleContext<'a>,
    style_count: usize,
    registry_styles: bool,
    encoding: ValueEncoding,
    annotation_maxima: (usize, usize),
    cached_date_style: Option<(u32, bool)>,
    has_dates: bool,
}

impl<'a> RowCells<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start(
        buffer: &'a mut RowBuffer,
        row_index: crabxl_core::RowIndex,
        dimension: Option<&crabxl_core::RowDimension>,
        maximum_cell: usize,
        maximum_cells: usize,
        styles: StyleContext<'a>,
        encoding: ValueEncoding,
    ) -> Result<Self> {
        buffer.data.clear();
        Self::start_append(
            buffer,
            row_index,
            dimension,
            maximum_cell,
            maximum_cells,
            styles,
            encoding,
        )
    }

    pub(crate) fn start_append(
        buffer: &'a mut RowBuffer,
        row_index: crabxl_core::RowIndex,
        dimension: Option<&crabxl_core::RowDimension>,
        maximum_cell: usize,
        maximum_cells: usize,
        styles: StyleContext<'a>,
        encoding: ValueEncoding,
    ) -> Result<Self> {
        let mut row_buf = itoa::Buffer::new();
        let formatted = row_buf.format(row_index.get() + 1).as_bytes();
        let mut row_digits = [0u8; 10];
        let row_digits_len = formatted.len();
        row_digits[..row_digits_len].copy_from_slice(formatted);
        if dimension.is_none()
            && buffer.data.len() + 10 + row_digits_len <= buffer.maximum
            && buffer.data.capacity() - buffer.data.len() >= 10 + row_digits_len
        {
            buffer.data.extend_from_slice(b"<row r=\"");
            buffer.data.extend_from_slice(&row_digits[..row_digits_len]);
            buffer.data.extend_from_slice(b"\">");
        } else {
            (|| -> io::Result<()> {
                buffer.write_all(b"<row r=\"")?;
                buffer.write_all(&row_digits[..row_digits_len])?;
                buffer.write_all(b"\"")?;
                if let Some(dim) = dimension {
                    crate::dimension_codec::write_row_attributes(buffer, dim)?;
                }
                buffer.write_all(b">")
            })()
            .map_err(encode_io_error)?;
        }
        let style_count = styles.len();
        let registry_styles = styles.is_registry_default_plain();
        Ok(Self {
            buffer,
            row_index,
            row_digits,
            row_digits_len,
            next_column: 0,
            expected_column: 0,
            count: 0,
            maximum_cell,
            maximum_cells,
            styles,
            style_count,
            registry_styles,
            encoding,
            annotation_maxima: (0, 0),
            cached_date_style: None,
            has_dates: false,
        })
    }

    #[inline]
    fn take_slot(&mut self) -> Result<(crabxl_core::CellAddress, bool)> {
        self.count += 1;
        if self.count > self.maximum_cells {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "Writer row cell count limit exceeded",
            ));
        }
        let column = self.next_column;
        let col_index = crabxl_core::ColumnIndex::new(column)?;
        self.next_column = column + 1;
        let omit_ref = column == self.expected_column;
        self.expected_column = column + 1;
        Ok((
            crabxl_core::CellAddress {
                row: self.row_index,
                column: col_index,
            },
            omit_ref,
        ))
    }

    #[inline]
    fn write_plain(&mut self, plain: Plain<'_>, style_id: u32) -> Result<()> {
        let (address, omit_ref) = self.take_slot()?;
        let row_digits = &self.row_digits[..self.row_digits_len];
        plain.validate_and_write(
            self.buffer,
            address,
            row_digits,
            omit_ref,
            style_id,
            self.encoding.non_finite,
            self.maximum_cell,
            self.encoding.epoch,
            self.encoding.date_styles,
        )
    }

    /// Skip the current column without writing a cell element.
    #[inline]
    pub fn blank(&mut self) -> Result<()> {
        let _ = crabxl_core::ColumnIndex::new(self.next_column)?;
        self.next_column += 1;
        Ok(())
    }

    #[inline(always)]
    fn can_fast_write(&self, room: usize) -> bool {
        self.next_column == self.expected_column
            && self.next_column < crabxl_core::MAX_COLUMNS
            && self.count < self.maximum_cells
            && self.buffer.data.capacity() - self.buffer.data.len() >= room
            && room <= self.buffer.maximum - self.buffer.data.len()
    }

    #[inline(always)]
    fn advance_fast(&mut self) {
        self.count += 1;
        self.next_column += 1;
        self.expected_column = self.next_column;
    }

    /// Write an unstyled integer cell at the current column.
    #[inline]
    pub fn integer(&mut self, value: i64) -> Result<()> {
        if self.can_fast_write(40) {
            self.advance_fast();
            let data = &mut self.buffer.data;
            data.extend_from_slice(b"<c><v>");
            let mut buf = itoa::Buffer::new();
            data.extend_from_slice(buf.format(value).as_bytes());
            data.extend_from_slice(b"</v></c>");
            return Ok(());
        }
        self.write_plain(Plain::Integer(value), 0)
    }

    /// Write an unstyled floating-point cell at the current column.
    #[inline]
    pub fn number(&mut self, value: f64) -> Result<()> {
        if value.is_finite() && self.can_fast_write(48) {
            self.advance_fast();
            let data = &mut self.buffer.data;
            data.extend_from_slice(b"<c><v>");
            write_float_vec(data, value);
            data.extend_from_slice(b"</v></c>");
            return Ok(());
        }
        self.write_plain(Plain::Number(value), 0)
    }

    /// Write an unstyled boolean cell at the current column.
    #[inline]
    pub fn boolean(&mut self, value: bool) -> Result<()> {
        if self.can_fast_write(24) {
            self.advance_fast();
            self.buffer.data.extend_from_slice(if value {
                b"<c t=\"b\"><v>1</v></c>"
            } else {
                b"<c t=\"b\"><v>0</v></c>"
            });
            return Ok(());
        }
        self.write_plain(Plain::Boolean(value), 0)
    }

    /// Write an unstyled inline-string cell at the current column.
    #[inline]
    pub fn text(&mut self, value: &str) -> Result<()> {
        let len = value.len();
        let room = len.saturating_add(64);
        if len <= self.maximum_cell && len <= 32_767 && self.can_fast_write(room) {
            let bytes = value.as_bytes();
            let mut mask = 0u8;
            for &byte in bytes {
                mask |= TEXT_CLASS[byte as usize];
            }
            if mask == 0 {
                let preserve = bytes
                    .first()
                    .is_some_and(|&b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
                    || bytes
                        .last()
                        .is_some_and(|&b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'));
                self.advance_fast();
                let data = &mut self.buffer.data;
                data.extend_from_slice(if preserve {
                    b"<c t=\"inlineStr\"><is><t xml:space=\"preserve\">"
                } else {
                    b"<c t=\"inlineStr\"><is><t>"
                });
                data.extend_from_slice(bytes);
                data.extend_from_slice(b"</t></is></c>");
                return Ok(());
            }
        }
        self.write_plain(Plain::Text(value), 0)
    }

    /// Write a date/time cell with the given registered style ID at the current column.
    #[inline]
    pub fn date(
        &mut self,
        date: &crabxl_core::ExcelDateTime,
        style: crabxl_core::StyleId,
    ) -> Result<()> {
        self.has_dates = true;
        let style_id = style.get();
        if style_id as usize >= self.style_count {
            let col = crabxl_core::ColumnIndex::new(self.next_column)?;
            return Err(Error::new(
                ErrorKind::InvalidData,
                "Cell references an unregistered style",
            )
            .with_cell(crabxl_core::CellAddress {
                row: self.row_index,
                column: col,
            }));
        }
        if !self.encoding.iso_dates && !date.requires_serial_encoding() {
            if style_id == 0 && self.registry_styles {
                return self.write_plain(Plain::Date(date), 0);
            }
            if style_id != 0 {
                let known_style = match date.kind() {
                    crabxl_core::DateKind::Date => self.encoding.date_styles.date.get(),
                    crabxl_core::DateKind::DateTime => self.encoding.date_styles.datetime.get(),
                    crabxl_core::DateKind::Time => self.encoding.date_styles.time.get(),
                    crabxl_core::DateKind::Duration => self.encoding.date_styles.duration.get(),
                };
                let date_formatted =
                    if date.kind() == crabxl_core::DateKind::Duration || style_id == known_style {
                        true
                    } else if let Some((id, ok)) = self.cached_date_style
                        && id == style_id
                    {
                        ok
                    } else {
                        let ok = self
                            .styles
                            .number_format(style_id)
                            .and_then(crabxl_core::classify_number_format)
                            .is_some();
                        self.cached_date_style = Some((style_id, ok));
                        ok
                    };
                if date_formatted {
                    if self.can_fast_write(64)
                        && let Ok(serial) = date.serial_in(self.encoding.epoch)
                        && serial.is_finite()
                    {
                        self.advance_fast();
                        let data = &mut self.buffer.data;
                        data.extend_from_slice(b"<c s=\"");
                        let mut sbuf = itoa::Buffer::new();
                        data.extend_from_slice(sbuf.format(style_id).as_bytes());
                        data.extend_from_slice(b"\"><v>");
                        if serial.fract() == 0.0 && serial.abs() < 9_007_199_254_740_992.0 {
                            let mut vbuf = itoa::Buffer::new();
                            data.extend_from_slice(vbuf.format(serial as i64).as_bytes());
                        } else {
                            write_float_vec(data, serial);
                        }
                        data.extend_from_slice(b"</v></c>");
                        return Ok(());
                    }
                    return self.write_plain(Plain::StyledDate(date), style_id);
                }
            }
        }
        self.value(&CellValue::DateTime(Box::new(*date)), style)
    }

    /// Write any [`CellValue`] with the given registered style ID at the current column.
    pub fn value(&mut self, value: &CellValue, style: crabxl_core::StyleId) -> Result<()> {
        if matches!(value, CellValue::DateTime(_)) {
            self.has_dates = true;
        }
        let style_id = style.get();
        if style_id as usize >= self.style_count {
            let col = crabxl_core::ColumnIndex::new(self.next_column)?;
            return Err(Error::new(
                ErrorKind::InvalidData,
                "Cell references an unregistered style",
            )
            .with_cell(crabxl_core::CellAddress {
                row: self.row_index,
                column: col,
            }));
        }
        if let Some(plain) = Plain::of(
            value,
            style_id,
            self.encoding.iso_dates,
            self.registry_styles,
            &self.styles,
        ) {
            return self.write_plain(plain, style_id);
        }
        let (address, omit_ref) = self.take_slot()?;
        let cell = CellView {
            address,
            value,
            style,
        };
        let iso_date = self.styles.iso_dates_for(cell, self.encoding.iso_dates)
            && date_value(value).is_some_and(|date| date.kind() != crabxl_core::DateKind::Duration);
        let validation_epoch = if iso_date {
            date_value(value).map_or(self.encoding.epoch, |date| date.epoch())
        } else {
            self.encoding.epoch
        };
        validate_non_finite(value, self.encoding.non_finite)
            .map_err(|error| error.with_cell(address))?;
        validate_annotations(value, self.encoding.metadata_counts)
            .map_err(|error| error.with_cell(address))?;
        validate_value(value, self.maximum_cell, validation_epoch)
            .map_err(|error| error.with_cell(address))?;
        let stored = value
            .storage_value()
            .map_err(|error| error.with_cell(address))?;
        if value.storage_type().is_some() {
            validate_value(&stored, self.maximum_cell, validation_epoch)
                .map_err(|error| error.with_cell(address))?;
        }
        if iso_date
            && let Some(date) = date_value(value)
            && date.kind() != crabxl_core::DateKind::Duration
        {
            validate_text(&date.to_iso8601()?, self.maximum_cell)
                .map_err(|error| error.with_cell(address))?;
        }
        if let CellValue::RichText(rich) = stored.as_ref()
            && rich
                .phonetic_properties
                .as_ref()
                .is_some_and(|p| p.font_id as usize >= self.styles.fonts())
        {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "Phonetic font is not registered in the writer catalog",
            )
            .with_cell(address));
        }
        if let Some(date) = date_value(value) {
            self.styles
                .prepare_date_format(style_id, date)
                .map_err(|error| error.with_cell(address))?;
        }
        write_complex_cell(self.buffer, cell, omit_ref, &self.styles, self.encoding)
            .map_err(encode_io_error)?;
        if self.encoding.metadata_counts.is_some()
            && let Some(annotations) = value.annotations()
        {
            self.annotation_maxima.0 = self.annotation_maxima.0.max(
                annotations
                    .cell_metadata
                    .as_deref()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0),
            );
            self.annotation_maxima.1 = self.annotation_maxima.1.max(
                annotations
                    .value_metadata
                    .as_deref()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0),
            );
        }
        Ok(())
    }

    #[inline]
    pub(crate) fn has_dates(&self) -> bool {
        self.has_dates
    }

    pub(crate) fn finish(self) -> Result<(usize, (usize, usize))> {
        if self.buffer.data.len() + 6 <= self.buffer.maximum
            && self.buffer.data.capacity() - self.buffer.data.len() >= 6
        {
            self.buffer.data.extend_from_slice(b"</row>");
        } else {
            self.buffer.write_all(b"</row>").map_err(encode_io_error)?;
        }
        Ok((self.count, self.annotation_maxima))
    }
}
fn date_value(value: &CellValue) -> Option<&crabxl_core::ExcelDateTime> {
    value.temporal_value()
}
pub(crate) fn validate_non_finite(
    value: &CellValue,
    policy: crate::NonFiniteWritePolicy,
) -> Result<()> {
    if policy == crate::NonFiniteWritePolicy::Reject {
        let literal = match value.unannotated() {
            CellValue::Formula(formula) => formula.cached(),
            other => Some(other),
        };
        if matches!(literal, Some(CellValue::Number(number)) if !number.is_finite()) {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "Cannot write a non-finite number under Reject policy",
            ));
        }
    }
    Ok(())
}
pub(crate) fn validate_value(
    value: &CellValue,
    maximum: usize,
    epoch: crabxl_core::DateEpoch,
) -> Result<()> {
    match value {
        CellValue::Annotated(value) => validate_value(&value.value, maximum, epoch),
        CellValue::Text(value) => validate_text(value.as_str(), maximum),
        CellValue::RichText(value) => crate::rich_text::validate(value, maximum),
        CellValue::Error(value) => {
            if value.as_str().is_empty() {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    "Cannot write an empty error token",
                ));
            }
            validate_text(value.as_str(), maximum)
        }
        CellValue::BigInteger(value) if value.as_str().len() > maximum => Err(Error::new(
            ErrorKind::LimitExceeded,
            "Exact integer exceeds writer cell limit",
        )),
        CellValue::Decimal(value) if value.as_str().len() > maximum => Err(Error::new(
            ErrorKind::LimitExceeded,
            "Exact decimal exceeds writer cell limit",
        )),
        CellValue::DateTime(value) => value.serial_in(epoch).map(|_| ()),
        CellValue::Formula(value) => {
            if let Some(metadata) = value.metadata() {
                metadata.validate()?;
                if let Some(annotations) = &metadata.annotations {
                    for value in [&annotations.cell_metadata, &annotations.value_metadata]
                        .into_iter()
                        .flatten()
                    {
                        validate_xml_text(value)?;
                    }
                }
                if let crabxl_core::FormulaType::Shared { index, .. } = &metadata.kind
                    && let Some(literal) = index.literal()
                {
                    validate_xml_text(literal)?;
                }
                if let Some(reference) = &metadata.reference {
                    validate_xml_text(&reference.spelling())?;
                }
                for flag in [
                    &metadata.flags.always_calculate,
                    &metadata.flags.calculate_cell,
                    &metadata.flags.data_box,
                ]
                .into_iter()
                .flatten()
                {
                    validate_xml_text(flag.spelling())?;
                }
                if let Some(table) = &metadata.data_table {
                    for flag in [
                        &table.two_dimensions,
                        &table.row_table,
                        &table.deleted1,
                        &table.deleted2,
                    ]
                    .into_iter()
                    .flatten()
                    {
                        validate_xml_text(flag.spelling())?;
                    }
                    for input in [&table.input1, &table.input2].into_iter().flatten() {
                        validate_xml_text(input)?;
                    }
                }
                if metadata.payload_bytes() > maximum {
                    return Err(Error::new(
                        ErrorKind::LimitExceeded,
                        "Formula metadata exceeds writer cell limit",
                    ));
                }
            }
            if value.expression().len() > maximum || value.expression().chars().count() > 8192 {
                return Err(Error::new(
                    ErrorKind::LimitExceeded,
                    "Formula exceeds writer cell limit",
                ));
            }
            validate_xml_text(value.expression())?;
            if let Some(cache) = value.cached() {
                validate_value(cache, maximum, epoch)?;
            }
            Ok(())
        }
        CellValue::Empty
        | CellValue::Number(_)
        | CellValue::Integer(_)
        | CellValue::BigInteger(_)
        | CellValue::Decimal(_)
        | CellValue::Boolean(_) => Ok(()),
        _ => Err(Error::new(ErrorKind::InvalidData, "Unknown cell value")),
    }
}

pub(crate) fn write_attribute(output: &mut impl Write, name: &str, value: &str) -> io::Result<()> {
    write!(output, " {name}=\"")?;
    write_xml(output, value, true)?;
    output.write_all(b"\"")
}
// The cell loop's hot writes: fmt machinery costs more than the digits.
fn write_integer(output: &mut impl Write, value: i64) -> io::Result<()> {
    output.write_all(itoa::Buffer::new().format(value).as_bytes())
}
/// The letters of a zero-based column, right-aligned: `&letters[start..]`.
#[inline]
fn column_letters(column: u32) -> ([u8; 3], usize) {
    let mut letters = [0u8; 3];
    let mut start = 3;
    let mut column = column + 1;
    while column > 0 {
        start -= 1;
        letters[start] = b'A' + ((column - 1) % 26) as u8;
        column = (column - 1) / 26;
    }
    (letters, start)
}
fn write_address(output: &mut impl Write, address: crabxl_core::CellAddress) -> io::Result<()> {
    let (letters, start) = column_letters(address.column.get());
    output.write_all(&letters[start..])?;
    write_integer(output, i64::from(address.row.get()) + 1)
}
pub(crate) fn write_text(output: &mut impl Write, text: &str) -> io::Result<()> {
    write_xml(output, text, false)
}

/// The UTF-16 unit of an `_xHHHH_` escape at the start of `bytes`.
fn xstring_unit(bytes: &[u8]) -> Option<u16> {
    let escape = bytes.get(..7)?;
    if escape[0] != b'_' || escape[1] != b'x' || escape[6] != b'_' {
        return None;
    }
    u16::from_str_radix(std::str::from_utf8(&escape[2..6]).ok()?, 16).ok()
}

#[inline]
fn write_xstring_vec_escaped(output: &mut Vec<u8>, bytes: &[u8]) {
    let mut start = 0;
    for (offset, &byte) in bytes.iter().enumerate() {
        let replacement = match byte {
            b'&' => b"&amp;".as_slice(),
            b'<' => b"&lt;".as_slice(),
            b'>' => b"&gt;".as_slice(),
            b'\r' => b"&#13;".as_slice(),
            b'_' if xstring_unit(&bytes[offset..]).is_some() => b"_x005F_".as_slice(),
            _ => continue,
        };
        output.extend_from_slice(&bytes[start..offset]);
        output.extend_from_slice(replacement);
        start = offset + 1;
    }
    output.extend_from_slice(&bytes[start..]);
}

/// Write cell text (ST_Xstring). Excel decodes `_xHHHH_`, so a literal one is
/// written with its underscore escaped as `_x005F_`.
pub(crate) fn write_xstring(output: &mut impl Write, text: &str) -> io::Result<()> {
    // One pass for XML escaping and the `_xHHHH_` guard (same output as write_text per segment).
    let bytes = text.as_bytes();
    let mut start = 0;
    for (offset, &byte) in bytes.iter().enumerate() {
        let replacement = match byte {
            b'&' => b"&amp;".as_slice(),
            b'<' => b"&lt;".as_slice(),
            b'>' => b"&gt;".as_slice(),
            b'\r' => b"&#13;".as_slice(),
            b'_' if xstring_unit(&bytes[offset..]).is_some() => b"_x005F_".as_slice(),
            _ => continue,
        };
        output.write_all(&bytes[start..offset])?;
        output.write_all(replacement)?;
        start = offset + 1;
    }
    output.write_all(&bytes[start..])
}

/// Fast-path finite float append directly to a `Vec<u8>`.
#[inline]
pub(crate) fn write_float_vec(output: &mut Vec<u8>, value: f64) {
    let abs = value.abs();
    // Integral floats in the exact integer range (-2^53..2^53, excluding -0.0) format as
    // `<digits>.0` via itoa, skipping zmij while keeping CellValue::Number round-tripping.
    if value.fract() == 0.0
        && abs < 9_007_199_254_740_992.0
        && (value != 0.0 || value.is_sign_positive())
    {
        let mut buf = itoa::Buffer::new();
        output.extend_from_slice(buf.format(value as i64).as_bytes());
        output.extend_from_slice(b".0");
        return;
    }
    let mut formatter = zmij::Buffer::new();
    let text = formatter.format_finite(value).as_bytes();
    if (abs == 0.0 || (1e-4..1e16).contains(&abs)) && (text.len() <= 16 || !could_tie(value)) {
        output.extend_from_slice(text);
        return;
    }
    let _ = write_float(output, value);
}

#[inline]
fn write_date_serial_vec(output: &mut Vec<u8>, date_serial: f64) -> Result<()> {
    if date_serial.fract() == 0.0 && date_serial.abs() < 9_007_199_254_740_992.0 {
        let mut buf = itoa::Buffer::new();
        output.extend_from_slice(buf.format(date_serial as i64).as_bytes());
    } else if date_serial.fract() == 0.0 {
        write!(output, "{date_serial:.0}").map_err(encode_io_error)?;
    } else {
        write_float_vec(output, date_serial);
    }
    Ok(())
}

/// Write a finite float with the exact `{:?}` spelling: zmij's shortest digits,
/// laid out as `{:?}` does (fixed from 1e-4 to below 1e16, else `d.ddde-N`).
pub(crate) fn write_float(output: &mut impl Write, value: f64) -> io::Result<()> {
    let mut formatter = zmij::Buffer::new();
    let text = formatter.format_finite(value).as_bytes();
    // Fast path: zmij's fixed notation is already `{:?}`'s spelling, unless
    // the value is in the 1e-5 band (fixed for zmij only) or an exact tie.
    let unsigned = text.strip_prefix(b"-").unwrap_or(text);
    if !text.contains(&b'e')
        && !unsigned.starts_with(b"0.0000")
        && (text.len() <= 16 || !could_tie(value))
    {
        return output.write_all(text);
    }
    let (negative, text) = match text.strip_prefix(b"-") {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    // Significant digits, and the decimal exponent of the first one.
    let mut digits = [0u8; 24];
    let (mut count, mut before_point, mut point, mut exponent) = (0usize, 0i32, false, 0i32);
    let mut leading = 0i32;
    for (index, &byte) in text.iter().enumerate() {
        match byte {
            b'0'..=b'9' => {
                if count == 0 && byte == b'0' {
                    leading += 1;
                } else if count < digits.len() {
                    digits[count] = byte;
                    count += 1;
                }
                before_point += i32::from(!point);
            }
            b'.' => point = true,
            b'e' | b'E' => {
                exponent = std::str::from_utf8(&text[index + 1..])
                    .ok()
                    .and_then(|exponent| exponent.trim_start_matches('+').parse().ok())
                    .unwrap_or(0);
                break;
            }
            _ => {}
        }
    }
    while count > 0 && digits[count - 1] == b'0' {
        count -= 1;
    }
    let mut spelled = [0u8; 40];
    let mut at = 0;
    let mut push = |bytes: &[u8]| {
        spelled[at..at + bytes.len()].copy_from_slice(bytes);
        at += bytes.len();
    };
    if negative {
        push(b"-");
    }
    if count == 0 {
        push(b"0.0");
        return output.write_all(&spelled[..at]);
    }
    let first = exponent + before_point - 1 - leading;
    round_tie_up(&mut digits[..count], first, value);
    let digits = &digits[..count];
    if (-4..16).contains(&first) {
        if first >= 0 {
            let whole = first as usize + 1;
            if count <= whole {
                push(digits);
                for _ in count..whole {
                    push(b"0");
                }
                push(b".0");
            } else {
                push(&digits[..whole]);
                push(b".");
                push(&digits[whole..]);
            }
        } else {
            push(b"0.");
            for _ in 0..(-first - 1) {
                push(b"0");
            }
            push(digits);
        }
    } else {
        push(&digits[..1]);
        if count > 1 {
            push(b".");
            push(&digits[1..]);
        }
        push(if first < 0 { b"e-" } else { b"e" });
        // |first| <= 324: at most three digits.
        let magnitude = first.unsigned_abs();
        if magnitude >= 100 {
            push(&[b'0' + (magnitude / 100) as u8]);
        }
        if magnitude >= 10 {
            push(&[b'0' + (magnitude / 10 % 10) as u8]);
        }
        push(&[b'0' + (magnitude % 10) as u8]);
    }
    output.write_all(&spelled[..at])
}

/// zmij breaks an exact tie between two shortest spellings to the even digit;
/// `{:?}` rounds it up. Bump the last digit when `value` lies exactly halfway.
/// Ties need at least 16 significant digits: with fewer, two candidates one
/// unit apart cannot both fall inside one f64 rounding interval.
fn round_tie_up(digits: &mut [u8], first: i32, value: f64) {
    let count = digits.len();
    if count < 16 || digits[count - 1] % 2 == 1 {
        return;
    }
    let significand = digits
        .iter()
        .fold(0u64, |total, digit| total * 10 + u64::from(digit - b'0'));
    // The halfway point: one more digit, 5, below the last one.
    let power = first - count as i32;
    if exactly(value, significand * 10 + 5, power) {
        digits[count - 1] += 1;
    }
}

/// A tie is `odd * 10^power` exactly, with `5^-power` fitting u64 when the
/// power is negative: at most 27 fractional binary digits.
fn could_tie(value: f64) -> bool {
    let bits = value.to_bits() & !(1 << 63);
    let biased = (bits >> 52) as i32;
    if biased == 0 {
        return false;
    }
    let mantissa = (bits & ((1 << 52) - 1)) | 1 << 52;
    let fractional = 1075 - biased - mantissa.trailing_zeros() as i32;
    fractional <= 27
}

/// Whether `|value| == odd * 10^power` exactly, for an odd `odd`.
fn exactly(value: f64, odd: u64, power: i32) -> bool {
    let bits = value.abs().to_bits();
    let biased = (bits >> 52) as i32;
    let fraction = bits & ((1 << 52) - 1);
    let (mantissa, binary) = if biased == 0 {
        (fraction, -1074)
    } else {
        (fraction | 1 << 52, biased - 1075)
    };
    // mantissa * 2^binary == target * 2^power, with target = odd * 5^power odd.
    let target = if power >= 0 {
        match 5u64
            .checked_pow(power as u32)
            .and_then(|five| odd.checked_mul(five))
        {
            Some(target) => target,
            None => return false,
        }
    } else {
        match 5u64.checked_pow(power.unsigned_abs()) {
            Some(five) if odd.is_multiple_of(five) => odd / five,
            _ => return false,
        }
    };
    // An odd target equals mantissa * 2^shift only when shift <= 0.
    let shift = binary - power;
    if shift > 0 {
        return false;
    }
    let shift = shift.unsigned_abs();
    shift < 64 && mantissa.trailing_zeros() >= shift && mantissa >> shift == target
}

/// Decode the `_xHHHH_` escapes of cell text (ST_Xstring), as Excel does.
/// Returns `None` when the text has none. A lone surrogate stays literal.
pub(crate) fn decode_xstring(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    if !text.contains("_x") {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    let mut start = 0;
    let mut offset = 0;
    let mut changed = false;
    while offset < bytes.len() {
        let Some(unit) = xstring_unit(&bytes[offset..]) else {
            offset += 1;
            continue;
        };
        let (decoded, used) = if (0xD800..0xDC00).contains(&unit) {
            match xstring_unit(bytes.get(offset + 7..).unwrap_or_default()) {
                Some(low) if (0xDC00..0xE000).contains(&low) => (
                    char::decode_utf16([unit, low])
                        .next()
                        .and_then(|decoded| decoded.ok()),
                    14,
                ),
                _ => (None, 7),
            }
        } else {
            (char::from_u32(u32::from(unit)), 7)
        };
        match decoded {
            Some(character) => {
                out.push_str(&text[start..offset]);
                out.push(character);
                offset += used;
                start = offset;
                changed = true;
            }
            None => offset += used,
        }
    }
    changed.then(|| {
        out.push_str(&text[start..]);
        out
    })
}
fn write_xml(output: &mut impl Write, text: &str, attribute: bool) -> io::Result<()> {
    let mut start = 0;
    // XML replacements are ASCII, which cannot occur inside a UTF-8 sequence.
    // Borrow unchanged byte runs without decoding every Unicode character.
    for (offset, byte) in text.bytes().enumerate() {
        let replacement = match byte {
            b'&' => b"&amp;".as_slice(),
            b'<' => b"&lt;".as_slice(),
            b'>' => b"&gt;".as_slice(),
            b'\r' => b"&#13;".as_slice(),
            b'\n' if attribute => b"&#10;".as_slice(),
            b'\t' if attribute => b"&#9;".as_slice(),
            b'\"' if attribute => b"&quot;".as_slice(),
            b'\'' if attribute => b"&apos;".as_slice(),
            _ => continue,
        };
        output.write_all(&text.as_bytes()[start..offset])?;
        output.write_all(replacement)?;
        start = offset + 1;
    }
    output.write_all(&text.as_bytes()[start..])
}

#[cfg(test)]
mod fast_digit_tests {
    #[test]
    fn integers_and_addresses_match_display() -> Result<(), Box<dyn std::error::Error>> {
        for value in [0, 7, -7, 10, 1_048_576, i64::MAX, i64::MIN] {
            let mut output = Vec::new();
            super::write_integer(&mut output, value)?;
            assert_eq!(output, value.to_string().into_bytes());
        }
        for (row, column) in [
            (0, 0),
            (9, 25),
            (99, 26),
            (1_048_575, 16_383),
            (0, 701),
            (0, 702),
        ] {
            let address = crabxl_core::CellAddress::new(row, column)?;
            let mut output = Vec::new();
            super::write_address(&mut output, address)?;
            assert_eq!(output, address.to_string().into_bytes());
        }
        Ok(())
    }

    #[test]
    fn floats_match_debug_spelling() -> Result<(), Box<dyn std::error::Error>> {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut values = vec![
            0.0,
            -0.0,
            1.0,
            0.1,
            1e-4,
            1e-5,
            1.5e-5,
            -2.5e-5,
            9.99e-5,
            1e-7,
            1e15,
            1e16,
            1.5e16,
            -1e300,
            5e-324,
            f64::MAX,
            f64::MIN_POSITIVE,
            123456.789,
            1e21,
            1e100,
        ];
        for _ in 0..1_000_000 {
            // xorshift over raw bit patterns covers every exponent; integers cover the common case.
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            values.push(f64::from_bits(state));
            values.push((state % 2_000_000) as f64 / 64.0);
        }
        let mut ties = 0;
        for value in values.into_iter().filter(|value| value.is_finite()) {
            let mut output = Vec::new();
            super::write_float(&mut output, value)?;
            let output = String::from_utf8(output)?;
            let debug = format!("{value:?}");
            assert_eq!(output.parse::<f64>()?.to_bits(), value.to_bits(), "{debug}");
            assert_eq!(output, debug);
            // Count the halfway cases, where zmij alone would spell the even digit.
            ties += usize::from(
                zmij::Buffer::new().format_finite(value).len() == debug.len()
                    && !zmij::Buffer::new()
                        .format_finite(value)
                        .ends_with(&debug[debug.len() - 1..])
                    && !debug.contains('e'),
            );
        }
        assert!(ties > 0, "the samples must include exact ties");
        Ok(())
    }

    #[test]
    fn xstring_escapes_markup_and_literal_escapes() -> Result<(), Box<dyn std::error::Error>> {
        for (input, expected) in [
            ("plain", "plain"),
            ("a&b<c>d\re", "a&amp;b&lt;c&gt;d&#13;e"),
            ("_x0041_", "_x005F_x0041_"),
            ("x_x00zz_ _x004", "x_x00zz_ _x004"),
            ("é_x00E9_&", "é_x005F_x00E9_&amp;"),
            ("tab\tnl\n\"'", "tab\tnl\n\"'"),
        ] {
            let mut output = Vec::new();
            super::write_xstring(&mut output, input)?;
            assert_eq!(String::from_utf8(output)?, expected);
        }
        Ok(())
    }
}
