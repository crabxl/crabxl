//! Parse blocks of plain rows on worker threads.
//!
//! The reading thread inflates the worksheet and cuts it into blocks that end
//! at `</row>`. Workers parse the blocks; results return in order. A worker
//! accepts only rows of plain cells, the same shapes as the buffered cell path.
//! Anything else gives back the block and all later input to the event reader,
//! so results and errors stay those of sequential reading.

use super::{
    BufferedValue, CellHeader, ScalarKind, boolean_value, numeric_value, shared_string_id,
    values::date_value,
};
use crate::strings::StringTable;
use crabxl_core::{CellAddress, DateEpoch, DateKind, ReadOptions, RowIndex, StyleId};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        Arc, Mutex,
        mpsc::{Receiver, Sender, channel},
    },
};

/// Target block size. Blocks end at the last `</row>` after this many bytes.
const BLOCK: usize = 512 << 10;
/// A block without `</row>` after this many bytes goes to the event reader.
const MAX_BLOCK: usize = 64 << 20;
/// Smaller parts are read on one thread.
pub(crate) const MIN_PART_BYTES: u64 = 4 << 20;

pub(crate) struct ParsedRow {
    pub(crate) index: RowIndex,
    /// Final cells, built on the worker so the reading thread can take the
    /// whole vector instead of moving cell by cell.
    pub(super) cells: Vec<crabxl_core::Cell>,
    /// Positions in `cells` holding a shared-string ID that the reading
    /// thread resolves (the workers had no string table); the cell holds Empty.
    pub(super) unresolved: Vec<(usize, u64)>,
    /// Heap bytes of the values in `cells`, as the reading thread charges them.
    pub(super) payload: usize,
    /// The row tag without brackets, kept when the reader captures row
    /// formatting and the row has formatting attributes.
    pub(super) tag: Option<Box<str>>,
    /// The first cell whose shared string a worker resolved.
    pub(super) first_text: Option<CellAddress>,
    /// Input bytes of the row, including whitespace before it.
    pub(crate) bytes: usize,
}

struct Context {
    options: ReadOptions,
    capture_dimensions: bool,
    max_event_bytes: usize,
    max_cell_bytes: usize,
    /// The date kind of each cell format, or None without a style catalog.
    date_kinds: Option<Vec<Option<DateKind>>>,
    epoch: DateEpoch,
    /// Taken away when the table moves to disk during the read.
    strings: Mutex<Option<StringTable>>,
    /// Check that rows are plain without decoding their cells.
    validate_only: bool,
    /// The rows passed that check before, so only find where each ends.
    checked: bool,
}
impl Context {
    /// The date kind of a style, as `StyleRead::kind` gives it, or None when
    /// that would be an error.
    fn date_kind(&self, style: StyleId) -> Option<Option<DateKind>> {
        match &self.date_kinds {
            Some(kinds) if kinds.is_empty() && style.get() == 0 => Some(None),
            Some(kinds) => kinds.get(style.get() as usize).copied(),
            None => (style.get() == 0).then_some(None),
        }
    }
}

/// Worker threads CrabXL may use, or None for none.
fn worker_count() -> Option<usize> {
    let workers = crate::pool::workers();
    (workers > 0).then_some(workers)
}

/// Parse a block of whole rows. None means the block needs the event reader.
fn parse_block(mut bytes: &[u8], context: &Context) -> Option<Vec<ParsedRow>> {
    let strings = if context.validate_only {
        None
    } else {
        context.strings.lock().ok()?.clone()
    };
    let mut rows = Vec::new();
    loop {
        let start = bytes.len();
        bytes = bytes.trim_ascii_start();
        if bytes.is_empty() {
            return Some(rows);
        }
        let after = bytes.strip_prefix(b"<row")?;
        let end = memchr::memchr(b'>', after)?;
        let (attributes, empty) = match after[..end].strip_suffix(b"/") {
            Some(attributes) => (attributes, true),
            None => (&after[..end], false),
        };
        let (index, formatted) = row_index(attributes)?;
        // "row" and its attributes, as the dimension reader expects.
        let tag = if context.capture_dimensions && formatted {
            Some(
                std::str::from_utf8(&bytes[1..4 + attributes.len()])
                    .ok()?
                    .into(),
            )
        } else {
            None
        };
        bytes = &after[end + 1..];
        let mut cells = Vec::new();
        let mut unresolved = Vec::new();
        let mut payload = 0usize;
        let mut first_text = None;
        if !empty && context.checked {
            // Checked rows hold only cells, whose text cannot contain `<`.
            let end = memchr::memmem::find(bytes, b"</row>")?;
            bytes = &bytes[end + b"</row>".len()..];
        } else if !empty {
            let mut buffer = itoa::Buffer::new();
            let row_digits = buffer.format(index.get() + 1).as_bytes();
            let mut next_column = 0;
            loop {
                bytes = bytes.trim_ascii_start();
                if let Some(rest) = bytes.strip_prefix(b"</row>") {
                    bytes = rest;
                    break;
                }
                // A cell without a value, as `<c r="C42" s="0"/>`, is blank.
                let tag_end = memchr::memchr(b'>', bytes)?;
                let blank = (bytes.starts_with(b"<c ") || bytes.starts_with(b"<c/"))
                    && bytes[tag_end - 1] == b'/';
                let (header, raw) = if blank {
                    if tag_end + 1 > context.max_event_bytes {
                        return None;
                    }
                    let header = &bytes[1..tag_end - 1];
                    bytes = &bytes[tag_end + 1..];
                    (
                        CellHeader::buffered(header, index, next_column, row_digits)?,
                        None,
                    )
                } else {
                    let ((header, raw, inline), consumed) = crate::xml::worker_cell_token(
                        bytes,
                        context.max_event_bytes,
                        context.max_cell_bytes,
                        true,
                    )?;
                    bytes = &bytes[consumed..];
                    let header = CellHeader::buffered(header, index, next_column, row_digits)?;
                    if inline != matches!(header.kind, ScalarKind::InlineText) {
                        return None;
                    }
                    (header, Some(raw))
                };
                let address = header.address;
                if address.row != index || address.column.get() < next_column {
                    return None;
                }
                next_column = address.column.get() + 1;
                if context.validate_only || !context.options.includes(address) {
                    continue;
                }
                let kind = context.date_kind(header.style)?;
                let Some(raw) = raw else {
                    cells.push(crabxl_core::Cell {
                        address,
                        style: header.style,
                        value: crabxl_core::CellValue::Empty,
                    });
                    continue;
                };
                let value = raw.trim_ascii();
                let date = |value| {
                    date_value(
                        value,
                        kind,
                        context.epoch,
                        context.options.date_policy,
                        context.options.temporal_kinds,
                        |_| crabxl_core::Error::new(crabxl_core::ErrorKind::InvalidData, ""),
                    )
                    .ok()
                };
                let value = match header.kind {
                    ScalarKind::Numeric => BufferedValue::Direct(date(
                        numeric_value(value, context.options.exact_numbers).ok()?,
                    )?),
                    ScalarKind::Boolean => BufferedValue::Direct(date(boolean_value(value).ok()?)?),
                    ScalarKind::SharedText => {
                        let id = shared_string_id(value).ok()?;
                        match &strings {
                            Some(table) => {
                                first_text.get_or_insert(address);
                                BufferedValue::Direct(date(
                                    table.get(id, context.options.rich_text)?,
                                )?)
                            }
                            None => BufferedValue::SharedText(id),
                        }
                    }
                    // As the reading thread's buffered path; text XML forbids
                    // keeps the event path and its error.
                    ScalarKind::InlineText => {
                        crate::encode::validate_xml_text(raw).ok()?;
                        let text = crate::xml::unescape_predefined(raw)?;
                        let cell_value = match crate::encode::decode_xstring(&text) {
                            Some(decoded) => crabxl_core::CellValue::text(decoded),
                            None => crabxl_core::CellValue::text_inline(&text),
                        };
                        BufferedValue::Direct(date(cell_value)?)
                    }
                    _ => return None,
                };
                let value = match value {
                    BufferedValue::Direct(value) => value,
                    BufferedValue::SharedText(id) => {
                        unresolved.push((cells.len(), id));
                        crabxl_core::CellValue::Empty
                    }
                };
                payload = payload.saturating_add(value.heap_bytes());
                cells.push(crabxl_core::Cell {
                    address,
                    style: header.style,
                    value,
                });
            }
        }
        rows.push(ParsedRow {
            index,
            cells,
            unresolved,
            payload,
            tag,
            first_text,
            bytes: start - bytes.len(),
        });
    }
}

/// The index of a row tag and whether it has attributes besides `r` and
/// `spans`. Rows without `r`, duplicate or malformed attributes, namespace
/// declarations and values that XML would expand or normalize return None.
fn row_index(mut rest: &[u8]) -> Option<(RowIndex, bool)> {
    let mut index = None;
    let mut extra = false;
    let mut names: Vec<&[u8]> = Vec::new();
    loop {
        let spaced = rest.first().is_some_and(u8::is_ascii_whitespace);
        rest = rest.trim_ascii_start();
        if rest.is_empty() {
            return Some((RowIndex::new(index?).ok()?, extra));
        }
        let equals = rest.iter().position(|byte| *byte == b'=')?;
        let name = &rest[..equals];
        let [quote @ (b'"' | b'\''), tail @ ..] = &rest[equals + 1..] else {
            return None;
        };
        let length = tail.iter().position(|byte| byte == quote)?;
        let value = &tail[..length];
        if !spaced
            || name.is_empty()
            || !name.iter().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'_' | b'-' | b'.')
            })
            || name.starts_with(b"xmlns")
            || names.contains(&name)
            || value
                .iter()
                .any(|byte| matches!(byte, b'&' | b'<' | b'\t' | b'\n' | b'\r'))
        {
            return None;
        }
        names.push(name);
        match name {
            b"r" => {
                index = Some(
                    std::str::from_utf8(value)
                        .ok()?
                        .parse::<u32>()
                        .ok()?
                        .checked_sub(1)?,
                );
            }
            b"spans" => {}
            _ => extra = true,
        }
        rest = &tail[length + 1..];
    }
}

/// The next block in document order.
pub(crate) enum Block {
    /// The block's bytes and its plain rows.
    Parsed(Arc<Vec<u8>>, Vec<ParsedRow>),
    /// A block the workers did not accept.
    Rejected(Arc<Vec<u8>>),
    /// All blocks were returned. These bytes follow the last one.
    End(Vec<u8>),
}

/// What the reading thread gets next from the pipeline.
pub(super) enum Next {
    Row(ParsedRow),
    /// All rows were read. These bytes follow the last row.
    End(Vec<u8>),
    /// A block needs the event reader. These bytes start at that block.
    Fallback(Vec<u8>),
}

type Done = (u64, Option<Vec<ParsedRow>>);

/// Sends a block's result once; a task that panics sends a rejection.
struct Reply {
    index: u64,
    done: Sender<Done>,
    rows: Option<Vec<ParsedRow>>,
}
impl Reply {
    fn send(mut self, rows: Option<Vec<ParsedRow>>) {
        self.rows = rows;
    }
}
impl Drop for Reply {
    fn drop(&mut self) {
        let _ = self.done.send((self.index, self.rows.take()));
    }
}

pub(crate) struct Pipeline {
    context: Arc<Context>,
    done: Sender<Done>,
    results: Receiver<Done>,
    /// Blocks in flight at most; grows while the reading thread waits.
    max_in_flight: u64,
    /// Blocks sent and not yet consumed, by sequence number.
    blocks: BTreeMap<u64, Arc<Vec<u8>>>,
    finished: BTreeMap<u64, Option<Vec<ParsedRow>>>,
    ready: VecDeque<ParsedRow>,
    /// Input read but not yet sent: the start of an unfinished block.
    carry: Vec<u8>,
    sent: u64,
    consumed: u64,
    input_done: bool,
    in_flight: u64,
    inline: bool,
}

impl Pipeline {
    /// Start, or None when CrabXL may use only one thread.
    pub(super) fn start(
        options: &ReadOptions,
        capture_dimensions: bool,
        limits: &crabxl_core::ResourceLimits,
        date_kinds: Option<Vec<Option<DateKind>>>,
        epoch: DateEpoch,
        strings: Option<StringTable>,
    ) -> Option<Self> {
        Some(Self::spawn(
            worker_count()?,
            Context {
                options: options.clone(),
                capture_dimensions,
                max_event_bytes: limits.max_xml_event_bytes,
                max_cell_bytes: limits.max_cell_bytes,
                date_kinds,
                epoch,
                strings: Mutex::new(strings),
                validate_only: false,
                checked: false,
            },
        ))
    }

    /// Start a pipeline that checks that rows are plain. Uses worker threads
    /// when `parallel` is true and workers are available; otherwise validates
    /// blocks inline on the calling thread. `checked` trusts that the same
    /// bytes passed this check under the same limits.
    pub(crate) fn validator(
        limits: &crabxl_core::ResourceLimits,
        parallel: bool,
        checked: bool,
    ) -> Self {
        let workers = if parallel {
            worker_count().unwrap_or(0)
        } else {
            0
        };
        Self::spawn(
            workers,
            Context {
                options: ReadOptions::default(),
                capture_dimensions: false,
                max_event_bytes: limits.max_xml_event_bytes,
                max_cell_bytes: limits.max_cell_bytes,
                date_kinds: None,
                epoch: DateEpoch::Windows1900,
                strings: Mutex::new(None),
                validate_only: true,
                checked,
            },
        )
    }

    fn spawn(workers: usize, context: Context) -> Self {
        let (done, results) = channel::<Done>();
        Self {
            context: Arc::new(context),
            done,
            results,
            max_in_flight: workers as u64 + 1,
            blocks: BTreeMap::new(),
            finished: BTreeMap::new(),
            ready: VecDeque::new(),
            carry: Vec::new(),
            sent: 0,
            consumed: 0,
            input_done: false,
            // One block at first; more only while parsing falls behind.
            in_flight: 1,
            inline: workers == 0,
        }
    }

    /// The next row in document order. `read` appends raw input and returns
    /// false at its end.
    pub(super) fn next(
        &mut self,
        mut read: impl FnMut(&mut Vec<u8>) -> crabxl_core::Result<bool>,
    ) -> crabxl_core::Result<Next> {
        loop {
            if let Some(row) = self.ready.pop_front() {
                return Ok(Next::Row(row));
            }
            match self.next_block(&mut read)? {
                Block::Parsed(_, rows) => self.ready.extend(rows),
                Block::Rejected(block) => {
                    let mut bytes = block.to_vec();
                    bytes.extend(self.take_rest());
                    return Ok(Next::Fallback(bytes));
                }
                Block::End(rest) => return Ok(Next::End(rest)),
            }
        }
    }

    /// The next block in document order. `read` appends raw input and
    /// returns false at its end.
    pub(crate) fn next_block(
        &mut self,
        mut read: impl FnMut(&mut Vec<u8>) -> crabxl_core::Result<bool>,
    ) -> crabxl_core::Result<Block> {
        while !self.input_done && self.sent - self.consumed < self.in_flight {
            self.fill(&mut read)?;
        }
        if self.consumed == self.sent {
            return Ok(Block::End(std::mem::take(&mut self.carry)));
        }
        let rows = loop {
            if let Some(rows) = self.finished.remove(&self.consumed) {
                break rows;
            }
            // Waiting means the workers are behind: allow one more block.
            self.in_flight = (self.in_flight + 1).min(self.max_in_flight);
            let Ok((index, rows)) = self.results.recv() else {
                break None;
            };
            self.finished.insert(index, rows);
        };
        let block = self.blocks.remove(&self.consumed).unwrap_or_default();
        self.consumed += 1;
        Ok(match rows {
            Some(rows) => Block::Parsed(block, rows),
            None => Block::Rejected(block),
        })
    }

    /// Read input until one more block is sent or the input ends.
    fn fill(
        &mut self,
        read: &mut impl FnMut(&mut Vec<u8>) -> crabxl_core::Result<bool>,
    ) -> crabxl_core::Result<()> {
        loop {
            let searched = self.carry.len().saturating_sub(b"</sheetData".len());
            let more = read(&mut self.carry)?;
            // Rows end at the end of sheetData; the rest goes to the event reader.
            if let Some(found) = memchr::memmem::find(&self.carry[searched..], b"</sheetData") {
                let tail = self.carry.split_off(searched + found);
                self.send_rows();
                self.input_done = true;
                self.carry.extend(tail);
                return Ok(());
            }
            if !more {
                self.input_done = true;
                return Ok(());
            }
            if self.carry.len() >= BLOCK && self.send_rows() {
                return Ok(());
            }
            if self.carry.len() >= MAX_BLOCK {
                // A huge row: the event reader handles it and everything after.
                self.input_done = true;
                return Ok(());
            }
        }
    }

    /// Send the carried input up to its last `</row>`. False if it has none.
    fn send_rows(&mut self) -> bool {
        let Some(end) = memchr::memmem::rfind(&self.carry, b"</row>") else {
            return false;
        };
        let rest = self.carry.split_off(end + b"</row>".len());
        let block = Arc::new(std::mem::replace(&mut self.carry, rest));
        self.blocks.insert(self.sent, Arc::clone(&block));
        if self.inline {
            let rows = parse_block(&block, &self.context);
            self.finished.insert(self.sent, rows);
        } else {
            let context = Arc::clone(&self.context);
            let reply = Reply {
                index: self.sent,
                done: self.done.clone(),
                rows: None,
            };
            crate::pool::spawn(move || reply.send(parse_block(&block, &context)));
        }
        self.sent += 1;
        true
    }

    /// Stop resolving shared strings on the workers. Later blocks return IDs.
    pub(super) fn withdraw_strings(&self) {
        if let Ok(mut strings) = self.context.strings.lock() {
            *strings = None;
        }
    }

    /// Input read ahead whose rows were not returned yet.
    pub(super) fn unread_bytes(&self) -> u64 {
        let blocks: usize = self.blocks.values().map(|block| block.len()).sum();
        let rows: usize = self.ready.iter().map(|row| row.bytes).sum();
        (blocks + rows + self.carry.len()) as u64
    }

    /// All input after the blocks returned so far, in order. The pipeline
    /// returns no more blocks.
    pub(crate) fn take_rest(&mut self) -> Vec<u8> {
        let mut bytes = Vec::new();
        for block in self.blocks.values() {
            bytes.extend_from_slice(block);
        }
        bytes.extend_from_slice(&self.carry);
        self.blocks.clear();
        self.carry.clear();
        bytes
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crabxl_core::CellValue;

    fn context(capture_dimensions: bool) -> Context {
        Context {
            options: ReadOptions::default(),
            capture_dimensions,
            max_event_bytes: 1 << 16,
            max_cell_bytes: 1 << 16,
            date_kinds: Some(vec![None, None]),
            epoch: DateEpoch::Windows1900,
            strings: Mutex::new(None),
            validate_only: false,
            checked: false,
        }
    }
    fn rows(xml: &str, capture: bool) -> Option<Vec<(u32, usize)>> {
        Some(
            parse_block(xml.as_bytes(), &context(capture))?
                .into_iter()
                .map(|row| (row.index.get(), row.cells.len()))
                .collect(),
        )
    }

    #[test]
    fn in_memory_worker_values_keep_shared_string_indices() {
        let mut shared = crabxl_core::CellText::from_shared(Arc::from("same"));
        shared.set_shared_string_index(1);
        for table in [
            StringTable::Plain(Arc::new(vec![None, Some("same".into())])),
            StringTable::Shared(Arc::new(vec![None, Some(Arc::new(shared))])),
            StringTable::Entries(Arc::new(vec![
                crate::strings::Entry::Unsupported,
                crate::strings::Entry::Text("same".into()),
            ])),
        ] {
            let mut context = context(false);
            *context.strings.get_mut().unwrap() = Some(table);
            let rows = parse_block(br#"<row r="1"><c t="s"><v>1</v></c></row>"#, &context).unwrap();
            assert!(rows[0].unresolved.is_empty());
            let CellValue::Text(text) = &rows[0].cells[0].value else {
                panic!("expected plain shared text");
            };
            assert_eq!(text.shared_string_index(), Some(1));
        }
    }

    #[test]
    fn non_ascii_cell_headers_leave_the_block_to_the_event_reader() {
        for tag in [
            b"c r=\"A\xff1\"".as_slice(),
            b"c s=\"\xff\"".as_slice(),
            b"c t=\"\xff\"".as_slice(),
            "c r=\"Ａ1\"".as_bytes(),
        ] {
            let mut xml = br#"<row r="1"><"#.to_vec();
            xml.extend_from_slice(tag);
            xml.extend_from_slice(b"><v>1</v></c></row>");
            assert!(parse_block(&xml, &context(false)).is_none());
        }
    }

    #[test]
    fn self_closing_cells_are_blank_cells() {
        let xml = r#"<row r="42"><c r="A42" s="1"><v>1</v></c><c r="C42" s="1"/><c/><c r="E42" t="s" /></row>"#;
        let block = parse_block(xml.as_bytes(), &context(false)).unwrap();
        let cells: Vec<_> = block[0]
            .cells
            .iter()
            .map(|cell| {
                (
                    cell.address.to_string(),
                    cell.style.get(),
                    cell.value.clone(),
                )
            })
            .collect();
        assert_eq!(
            cells,
            [
                ("A42".into(), 1, CellValue::Integer(1)),
                ("C42".into(), 1, CellValue::Empty),
                ("D42".into(), 0, CellValue::Empty),
                ("E42".into(), 0, CellValue::Empty),
            ]
        );
        let mut validator = context(false);
        validator.validate_only = true;
        assert_eq!(
            parse_block(xml.as_bytes(), &validator).unwrap()[0].bytes,
            xml.len()
        );
        for xml in [
            r#"<row r="1"><c r="B1"/><c r="A1"/></row>"#,
            r#"<row r="1"><c r="A1" cm="1"/></row>"#,
            r#"<row r="1"><cx r="A1"/></row>"#,
        ] {
            assert_eq!(rows(xml, false), None, "{xml}");
        }
    }

    #[test]
    fn plain_rows_parse_and_anything_else_falls_back() {
        let plain = r#"<row r="1" spans="1:2" x14ac:dyDescent="0.3"><c r="A1" t="s"><v>0</v></c><c r="B1"><v>1.5</v></c></row>
            <row r="3"/><row r='4'><c r="C4" s="1"><v>2</v></c></row>"#;
        assert_eq!(rows(plain, false), Some(vec![(0, 2), (2, 0), (3, 1)]));
        let mixed = r#"<row r="1"><c><v>1</v></c><c t="inlineStr"><is><t xml:space="preserve"> x </t></is></c><c><v>2</v></c></row>"#;
        let mixed = parse_block(mixed.as_bytes(), &context(false)).unwrap();
        assert_eq!(mixed[0].cells.len(), 3);
        assert_eq!(mixed[0].cells[0].value, CellValue::Integer(1));
        assert_eq!(mixed[0].cells[1].value, CellValue::text(" x "));
        assert_eq!(mixed[0].cells[2].value, CellValue::Integer(2));
        assert_eq!(rows("", false), Some(vec![]));
        // Captured row formatting keeps the row tag for the reading thread.
        let block = parse_block(plain.as_bytes(), &context(true)).unwrap();
        assert_eq!(
            block[0].tag.as_deref(),
            Some(r#"row r="1" spans="1:2" x14ac:dyDescent="0.3""#)
        );
        assert!(block[1].tag.is_none() && block[2].tag.is_none());
        for xml in [
            r#"<row><c r="A1"><v>1</v></c></row>"#,
            r#"<row r="1"><c r="A1"><f>1+1</f><v>2</v></c></row>"#,
            r#"<row r="1"><c r="A1" t="inlineStr"><is><r><t>x</t></r></is></c></row>"#,
            r#"<row r="1"><c r="A1" t="inlineStr"><is><t>&#65;</t></is></c></row>"#,
            r#"<row r="1"><c r="A1" t="inlineStr"><is><t>a&#13;</t></is></c></row>"#,
            r#"<row r="1"><c r="A1" t="inlineStr"><v>1</v></c></row>"#,
            r#"<row r="1"><c z=' t="inlineStr"' t="s"><is><t>1</t></is></c></row>"#,
            r#"<row r="1"><c r="A1" s="2"/></row>"#,
            r#"<row r="1"><!-- note --></row>"#,
            r#"<row r="1" xmlns="urn:other"></row>"#,
            r#"<row r="0"></row>"#,
            r#"<row r="2"><c r="A1"><v>1</v></c></row>"#,
            r#"<row r="1"><c r="B1"><v>1</v></c><c r="A1"><v>1</v></c></row>"#,
            r#"<row r="1"><c r="A1"><v>1</v></c>"#,
            r#"<x:row r="1"></x:row>"#,
            r#"<row r="1" r="2"></row>"#,
            r#"<row r="1" ht="2" ht="3"></row>"#,
        ] {
            assert_eq!(rows(xml, false), None, "{xml}");
        }
    }
}
