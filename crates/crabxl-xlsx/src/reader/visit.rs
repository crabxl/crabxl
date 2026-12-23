//! Zero-copy cell visitor for plain worksheet rows.
//!
//! Scans complete `<row>...</row>` slices directly from the buffered XML input
//! and borrows inline/shared string slices without allocating `String`,
//! `Box<str>`, or `Arc<CellText>`. Complex rows fall back cleanly to the
//! standard event reader without emitting partial rows.

use super::values::date_value;
use super::*;
use std::borrow::Cow;

/// A borrowed cell value yielded by [`Rows::visit_cells`].
#[derive(Clone, Copy, Debug)]
pub enum BorrowedValue<'a> {
    /// An empty cell.
    Blank,
    /// `TRUE` or `FALSE`.
    Bool(bool),
    /// An IEEE-754 floating-point number.
    Number(f64),
    /// A borrowed UTF-8 text slice.
    Text(&'a str),
    /// A date, date and time, time of day, or duration.
    Temporal(crabxl_core::ExcelDateTime),
    /// A spreadsheet error code such as `#DIV/0!`.
    Error(&'a str),
}

enum DecodedCell {
    Blank,
    Bool(bool),
    Number(f64),
    Temporal(crabxl_core::ExcelDateTime),
    /// Direct UTF-8 slice `(start, end)` inside `row_body` with no XML escapes.
    InlineClean(usize, usize),
    /// Raw slice `(start, end)` inside `row_body` requiring entity/`_x` unescaping.
    InlineEscaped(usize, usize),
    /// In-memory plain shared-string ID guaranteed to resolve via `get_plain_str`.
    SharedPlain(u64),
}

impl<'a, R: Read + Seek> Rows<'a, R> {
    /// Visit every selected cell in order using borrowed slices on plain rows,
    /// avoiding per-cell `Arc<CellText>` and row-buffer allocations.
    pub fn visit_cells(
        &mut self,
        mut visit: impl FnMut(u32, u32, BorrowedValue<'_>) -> Result<()>,
    ) -> Result<()> {
        let mut scratch_row = Row::new(RowIndex::new(0)?);
        let mut scratch_text = String::new();
        let mut decoded: Vec<(u32, DecodedCell)> = Vec::new();
        loop {
            if self.exhausted {
                return Ok(());
            }
            if let Some(pending) = self.pending.take() {
                emit_owned_row(&pending, &mut visit)?;
                continue;
            }
            if self.options.stop_after_last_row
                && self
                    .options
                    .rows
                    .as_ref()
                    .is_some_and(|range| self.last_row.is_some_and(|last| last >= *range.end()))
            {
                self.exhausted = true;
                return Ok(());
            }
            // Fast path: validate entire plain `<row>...</row>` before emitting a single cell.
            // Skip when shared strings are spooled to disk so we do not double-scan rows.
            if self.parallel.is_none()
                && !self.capture_dimensions
                && !self
                    .shared_strings
                    .as_ref()
                    .is_some_and(|st| st.is_spooled())
                && let Some(consumed) =
                    self.try_visit_buffered_row(&mut scratch_text, &mut decoded, &mut visit)?
            {
                self.xml.consume_bytes(consumed);
                continue;
            }
            // Fallback: standard event reader for partial buffer boundaries or complex XML.
            if !self.read_row_into(&mut scratch_row)? {
                return Ok(());
            }
            emit_owned_row(&scratch_row, &mut visit)?;
        }
    }

    fn try_visit_buffered_row(
        &mut self,
        scratch_text: &mut String,
        decoded: &mut Vec<(u32, DecodedCell)>,
        visit: &mut impl FnMut(u32, u32, BorrowedValue<'_>) -> Result<()>,
    ) -> Result<Option<usize>> {
        let styles = self.styles;
        let epoch = self.epoch;
        let date_policy = self.options.date_policy;
        let temporal_kinds = self.options.temporal_kinds;
        let options = &self.options;
        let limits = &self.limits;
        let shared_strings = self.shared_strings.as_deref();

        let Some(buf) = self.xml.buffered_bytes(2, 6)? else {
            return Ok(None);
        };
        let total = buf.len();
        let mut rest = buf.trim_ascii_start();
        if rest.is_empty() {
            return Ok(None);
        }
        let Some(after_row) = rest.strip_prefix(b"<row") else {
            return Ok(None);
        };
        let Some(tag_end) = memchr::memchr(b'>', after_row) else {
            return Ok(None);
        };
        let attrs = &after_row[..tag_end];
        let (attrs, self_closing) = match attrs.strip_suffix(b"/") {
            Some(a) => (a, true),
            None => (attrs, false),
        };
        let Some(row_idx) = parse_row_index(attrs, self.next_row_index) else {
            return Ok(None);
        };
        if self.last_row.is_some_and(|last| row_idx <= last) {
            return Ok(None);
        }
        if options.stop_after_last_row
            && options
                .rows
                .as_ref()
                .is_some_and(|range| row_idx > *range.end())
        {
            self.exhausted = true;
            return Ok(Some(0));
        }
        rest = &after_row[tag_end + 1..];
        let include_row = options.includes_row(row_idx);

        if self_closing {
            self.next_row_index = row_idx.get() + 1;
            self.last_row = Some(row_idx);
            return Ok(Some(total - rest.len()));
        }

        let Some(close_pos) = memchr::memmem::find(rest, b"</row>") else {
            return Ok(None);
        };
        let row_body = &rest[..close_pos];
        let after_close = &rest[close_pos + b"</row>".len()..];
        let consumed = total - after_close.len();

        let mut row_digits_buf = itoa::Buffer::new();
        let row_digits = row_digits_buf.format(row_idx.get() + 1).as_bytes();
        let mut cursor = row_body;
        let mut next_col = 0u32;
        let body_ptr = row_body.as_ptr() as usize;
        let mut decoded_in_row = 0u64;

        // Pass 1: validate and decode every cell completely before emitting any cell.
        // If anything cannot take the fast path, return `Ok(None)` cleanly with zero emissions.
        decoded.clear();
        loop {
            cursor = cursor.trim_ascii_start();
            if cursor.is_empty() {
                break;
            }
            let Some(c_end) = memchr::memchr(b'>', cursor) else {
                return Ok(None);
            };
            let is_blank = (cursor.starts_with(b"<c ") || cursor.starts_with(b"<c/"))
                && c_end > 0
                && cursor[c_end - 1] == b'/';
            if is_blank {
                let header_bytes = &cursor[1..c_end - 1];
                let Some(header) =
                    CellHeader::buffered(header_bytes, row_idx, next_col, row_digits)
                else {
                    return Ok(None);
                };
                if header.address.row != row_idx || header.address.column.get() < next_col {
                    return Ok(None);
                }
                next_col = header.address.column.get() + 1;
                if include_row && options.includes(header.address) {
                    decoded.push((header.address.column.get(), DecodedCell::Blank));
                }
                cursor = &cursor[c_end + 1..];
                continue;
            }
            let Some(((header_bytes, raw_val, inline), cell_len)) = crate::xml::worker_cell_token(
                cursor,
                limits.max_xml_event_bytes,
                limits.max_cell_bytes,
                true,
            ) else {
                return Ok(None);
            };
            let Some(header) = CellHeader::buffered(header_bytes, row_idx, next_col, row_digits)
            else {
                return Ok(None);
            };
            if inline != matches!(header.kind, ScalarKind::InlineText)
                || header.address.row != row_idx
                || header.address.column.get() < next_col
            {
                return Ok(None);
            }
            next_col = header.address.column.get() + 1;
            if include_row && options.includes(header.address) {
                let raw = raw_val.as_bytes();
                let date_kind = match styles {
                    Some(styles) => match styles.kind(header.style) {
                        Ok(k) => k,
                        Err(_) => return Ok(None),
                    },
                    None if header.style.get() == 0 => None,
                    None => return Ok(None),
                };
                let cell_val = match header.kind {
                    ScalarKind::Numeric => {
                        let trimmed = raw.trim_ascii();
                        if trimmed.is_empty() {
                            DecodedCell::Blank
                        } else {
                            let Ok(num) = fast_float2::parse::<f64, _>(trimmed) else {
                                return Ok(None);
                            };
                            if let Some(dk) = date_kind {
                                let Ok(cv) = date_value(
                                    CellValue::Number(num),
                                    Some(dk),
                                    epoch,
                                    date_policy,
                                    temporal_kinds,
                                    |m| Error::new(ErrorKind::InvalidData, m),
                                ) else {
                                    return Ok(None);
                                };
                                match cv {
                                    CellValue::DateTime(dt) => DecodedCell::Temporal(*dt),
                                    CellValue::Number(n) => DecodedCell::Number(n),
                                    _ => DecodedCell::Blank,
                                }
                            } else {
                                DecodedCell::Number(num)
                            }
                        }
                    }
                    ScalarKind::Boolean => match raw.trim_ascii() {
                        b"1" | b"true" => DecodedCell::Bool(true),
                        b"0" | b"false" => DecodedCell::Bool(false),
                        _ => return Ok(None),
                    },
                    ScalarKind::InlineText => {
                        let Ok(s) = std::str::from_utf8(raw) else {
                            return Ok(None);
                        };
                        if crate::encode::validate_xml_text(s).is_err() {
                            return Ok(None);
                        }
                        let start = raw.as_ptr() as usize - body_ptr;
                        let end = start + raw.len();
                        if !raw.contains(&b'&') && !s.contains("_x") {
                            DecodedCell::InlineClean(start, end)
                        } else {
                            DecodedCell::InlineEscaped(start, end)
                        }
                    }
                    ScalarKind::SharedText => {
                        let Ok(id_str) = std::str::from_utf8(raw.trim_ascii()) else {
                            return Ok(None);
                        };
                        let Ok(id) = shared_string_id(id_str) else {
                            return Ok(None);
                        };
                        if shared_strings.and_then(|st| st.get_plain_str(id)).is_none() {
                            return Ok(None);
                        }
                        DecodedCell::SharedPlain(id)
                    }
                    _ => return Ok(None),
                };
                decoded_in_row += 1;
                decoded.push((header.address.column.get(), cell_val));
            }
            cursor = &cursor[cell_len..];
        }

        // Pass 2: row is 100% validated — emit every cell once with zero allocations.
        let r_idx = row_idx.get();
        for &(col, ref val) in decoded.iter() {
            match *val {
                DecodedCell::Blank => visit(r_idx, col, BorrowedValue::Blank)?,
                DecodedCell::Bool(b) => visit(r_idx, col, BorrowedValue::Bool(b))?,
                DecodedCell::Number(n) => visit(r_idx, col, BorrowedValue::Number(n))?,
                DecodedCell::Temporal(dt) => visit(r_idx, col, BorrowedValue::Temporal(dt))?,
                DecodedCell::InlineClean(start, end) => {
                    let s = std::str::from_utf8(&row_body[start..end]).unwrap_or("");
                    visit(r_idx, col, BorrowedValue::Text(s))?;
                }
                DecodedCell::InlineEscaped(start, end) => {
                    let raw = std::str::from_utf8(&row_body[start..end]).unwrap_or("");
                    let Some(unescaped) = crate::xml::unescape_predefined(raw) else {
                        return Err(Error::new(ErrorKind::Xml, "Invalid XML entity"));
                    };
                    let text: Cow<'_, str> = match crate::encode::decode_xstring(&unescaped) {
                        Some(d) => Cow::Owned(d),
                        None => unescaped,
                    };
                    scratch_text.clear();
                    scratch_text.push_str(&text);
                    visit(r_idx, col, BorrowedValue::Text(scratch_text.as_str()))?;
                }
                DecodedCell::SharedPlain(id) => {
                    let s = shared_strings
                        .and_then(|st| st.get_plain_str(id))
                        .unwrap_or("");
                    visit(r_idx, col, BorrowedValue::Text(s))?;
                }
            }
        }
        self.decoded_cells += decoded_in_row;
        self.next_row_index = row_idx.get() + 1;
        self.last_row = Some(row_idx);
        Ok(Some(consumed))
    }
}

fn parse_row_index(mut rest: &[u8], default_index: u32) -> Option<RowIndex> {
    let mut index = None;
    loop {
        let spaced = rest.first().is_some_and(u8::is_ascii_whitespace);
        rest = rest.trim_ascii_start();
        if rest.is_empty() {
            return RowIndex::new(index.unwrap_or(default_index)).ok();
        }
        let eq = rest.iter().position(|b| *b == b'=')?;
        let name = &rest[..eq];
        let [quote @ (b'"' | b'\''), tail @ ..] = &rest[eq + 1..] else {
            return None;
        };
        let end = tail.iter().position(|b| b == quote)?;
        let val = &tail[..end];
        if !spaced || name.starts_with(b"xmlns") || val.contains(&b'&') {
            return None;
        }
        if name == b"r" {
            let parsed = std::str::from_utf8(val)
                .ok()?
                .parse::<u32>()
                .ok()?
                .checked_sub(1)?;
            index = Some(parsed);
        }
        rest = &tail[end + 1..];
    }
}

fn emit_owned_row(
    row: &Row,
    visit: &mut impl FnMut(u32, u32, BorrowedValue<'_>) -> Result<()>,
) -> Result<()> {
    let r = row.index.get();
    for cell in &row.cells {
        emit_cell_value(r, cell.address.column.get(), &cell.value, visit)?;
    }
    Ok(())
}

fn emit_cell_value(
    row: u32,
    col: u32,
    value: &CellValue,
    visit: &mut impl FnMut(u32, u32, BorrowedValue<'_>) -> Result<()>,
) -> Result<()> {
    match value {
        CellValue::Empty => visit(row, col, BorrowedValue::Blank),
        CellValue::Boolean(b) => visit(row, col, BorrowedValue::Bool(*b)),
        CellValue::Integer(i) => visit(row, col, BorrowedValue::Number(*i as f64)),
        CellValue::Number(n) => visit(row, col, BorrowedValue::Number(*n)),
        CellValue::BigInteger(i) => visit(
            row,
            col,
            BorrowedValue::Number(i.as_str().parse::<f64>().unwrap_or(0.0)),
        ),
        CellValue::Decimal(d) => visit(row, col, BorrowedValue::Number(d.to_f64())),
        CellValue::Text(t) => visit(row, col, BorrowedValue::Text(t.as_str())),
        CellValue::DateTime(dt) => visit(row, col, BorrowedValue::Temporal(**dt)),
        CellValue::Error(e) => visit(row, col, BorrowedValue::Error(e.as_str())),
        CellValue::RichText(rt) => {
            let text = rt.plain_text()?;
            visit(row, col, BorrowedValue::Text(&text))
        }
        CellValue::Formula(f) => match f.cached() {
            Some(cached) => emit_cell_value(row, col, cached, visit),
            None => visit(row, col, BorrowedValue::Blank),
        },
        CellValue::Annotated(ann) => emit_cell_value(row, col, &ann.value, visit),
        _ => visit(row, col, BorrowedValue::Blank),
    }
}
