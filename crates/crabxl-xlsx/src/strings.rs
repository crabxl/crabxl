// SPDX-License-Identifier: MIT
// SST event flow adapted from calamine, Copyright 2016-2026 Johann Tuffe.
// Storage, budgeting and relationship integration are CrabXL implementations.
// Source provenance: third_party/ports.json.

mod compact;
use crate::{
    memory_allowance,
    spool::{self, AnonymousSpool},
    xml::{Scope, XmlStream},
};
pub(crate) use compact::CompactMode;
use compact::{CompactStrings, StreamCache};
use crabxl_core::{CellText, CellValue, Error, ErrorKind, MemoryPolicy, ResourceLimits, Result};
use quick_xml::events::Event;
use std::{
    io::{BufRead, BufWriter, Read, Seek, SeekFrom, Write},
    path::PathBuf,
    sync::Arc,
};

/// Placement of decoded shared strings and their index.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SharedStringStorage {
    /// Start in memory and spill the data and index when actual usage exceeds budget.
    #[default]
    Auto,
    /// Require the complete table to fit the managed memory allowance.
    Memory,
    /// Spool payloads and index to disk, or to memory on wasm32.
    Disk,
}

/// Shared-string component limits. Returned rows, archive metadata and dependencies
/// are additional. These settings do not impose a hard process RSS limit.
#[derive(Clone, Debug)]
pub struct SharedStringOptions {
    /// Select adaptive, forced memory or forced disk storage.
    pub storage: SharedStringStorage,
    /// Availability-based or explicit allowance including parser working reserve.
    pub memory_policy: MemoryPolicy,
    /// Maximum retained decoded cache bytes, including slots and payloads.
    pub cache_bytes: usize,
    /// Combined data/index temporary storage ceiling.
    pub max_temp_bytes: u64,
    /// Maximum actual entries; declared uniqueCount is never an allocation request.
    pub max_entries: u64,
    /// Directory for owned temporary files; None uses the system temporary directory.
    /// Ignored on wasm32.
    pub temp_directory: Option<PathBuf>,
}
impl Default for SharedStringOptions {
    fn default() -> Self {
        Self {
            storage: SharedStringStorage::Auto,
            memory_policy: MemoryPolicy::default(),
            cache_bytes: 8 * 1024 * 1024,
            max_temp_bytes: u64::MAX,
            max_entries: u64::MAX,
            temp_directory: None,
        }
    }
}

/// Current shared-string component diagnostics, excluding returned owned values.
#[derive(Clone, Copy, Debug, Default)]
pub struct SharedStringStats {
    /// Selected policy budget including parser working reserve.
    pub budget_bytes: usize,
    /// Bytes available for retained table/cache after parser reserve.
    pub retained_allowance_bytes: usize,
    /// Whether the prepared table retains rich metadata.
    pub rich_text_preserved: bool,
    /// Number of actual parsed entries, including unsupported extension entries.
    pub entries: u64,
    /// Whether payloads and index were spilled to owned files.
    pub disk_backed: bool,
    /// Retained table/cache allocation estimate, including allocated slots and RAM spools.
    pub managed_bytes: usize,
    /// Combined data and fixed-width index size; OS page cache is additional.
    pub temp_bytes: u64,
    /// Decoded disk-cache hits.
    pub cache_hits: u64,
    /// Decoded disk lookups not satisfied by the cache.
    pub disk_reads: u64,
}

#[derive(Clone)]
pub(crate) enum Entry {
    Text(Box<str>),
    SharedText(Arc<CellText>),
    Rich(Box<crabxl_core::RichText>),
    Unsupported,
}
impl Entry {
    fn payload_bytes(&self) -> usize {
        match self {
            Self::Text(s) => s.len(),
            Self::SharedText(s) => s.memory_bytes().saturating_add(2 * size_of::<usize>()),
            Self::Rich(v) => v.memory_bytes(),
            Self::Unsupported => 0,
        }
    }
    fn view(&self) -> EntryView<'_> {
        match self {
            Self::Text(v) => EntryView::Text(v),
            Self::SharedText(v) => EntryView::Text(v.as_str()),
            Self::Rich(v) => EntryView::Rich(v),
            Self::Unsupported => EntryView::Unsupported,
        }
    }
    fn value(&self, preserve: bool) -> Result<CellValue> {
        match self {
            Self::Text(s) => Ok(CellValue::text(s.as_ref())),
            Self::SharedText(s) => Ok(CellValue::Text(Arc::clone(s))),
            // Runs were decoded when the entry was parsed.
            Self::Rich(v) if preserve => Ok(CellValue::RichText(v.clone())),
            Self::Rich(v) => Ok(CellValue::text(v.plain_text()?)),
            Self::Unsupported => Err(unsupported()),
        }
    }
    fn plain(value: Box<str>, shared: bool) -> Self {
        if shared {
            Self::SharedText(Arc::new(CellText::from_shared(Arc::from(value))))
        } else {
            Self::Text(value)
        }
    }
    fn set_index(&mut self, id: u64) {
        if let Self::SharedText(value) = self {
            Arc::make_mut(value).set_shared_string_index(id);
        }
    }
}
enum EntryView<'a> {
    Text(&'a str),
    Rich(&'a crabxl_core::RichText),
    Unsupported,
}
impl EntryView<'_> {
    fn payload_bytes(&self) -> usize {
        match self {
            Self::Text(v) => v.len(),
            Self::Rich(v) => v.memory_bytes(),
            Self::Unsupported => 0,
        }
    }
}
struct Disk {
    data: BufWriter<AnonymousSpool>,
    index: BufWriter<AnonymousSpool>,
    bytes: u64,
    payload_bytes: u64,
    #[cfg(target_arch = "wasm32")]
    allowance: usize,
}
impl Disk {
    fn new(options: &SharedStringOptions, allowance: usize) -> Result<Self> {
        #[cfg(not(target_arch = "wasm32"))]
        let _ = allowance;
        let file = || {
            spool::anonymous(options.temp_directory.as_deref())
                .map_err(|e| io_error("Cannot create shared-string temporary file", e))
        };
        Ok(Self {
            data: BufWriter::new(file()?),
            index: BufWriter::new(file()?),
            bytes: 0,
            payload_bytes: 0,
            #[cfg(target_arch = "wasm32")]
            allowance,
        })
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn retained_bytes(&self) -> usize {
        0
    }
    #[cfg(target_arch = "wasm32")]
    fn retained_bytes(&self) -> usize {
        self.data.get_ref().get_ref().capacity() + self.index.get_ref().get_ref().capacity()
    }
    #[cfg(target_arch = "wasm32")]
    fn check_allowance(&self, bytes: u64) -> Result<()> {
        if bytes > self.allowance as u64 {
            return Err(Error::new(
                ErrorKind::MemoryBudgetExceeded,
                "Shared-string spool exceeds memory allowance",
            ));
        }
        Ok(())
    }
    fn push(&mut self, entry: EntryView<'_>, maximum: u64) -> Result<()> {
        let length = if let EntryView::Rich(value) = entry {
            let mut count = CountBytes(0);
            crate::rich_text::write_stored(&mut count, value)
                .map_err(|e| io_error("Cannot measure stored rich text", e))?;
            if count.0 >= RICH_FLAG {
                return Err(limit("Stored rich text is too large"));
            }
            count.0
        } else {
            entry.payload_bytes() as u64
        };
        let next = self
            .bytes
            .checked_add(16)
            .and_then(|n| n.checked_add(length))
            .filter(|n| *n <= maximum)
            .ok_or_else(|| limit("Shared-string temporary byte limit exceeded"))?;
        #[cfg(target_arch = "wasm32")]
        self.check_allowance(next)?;
        self.index
            .write_all(&self.payload_bytes.to_le_bytes())
            .map_err(|e| io_error("Cannot write shared-string index", e))?;
        let encoded_length = if matches!(entry, EntryView::Unsupported) {
            u64::MAX
        } else if matches!(entry, EntryView::Rich(_)) {
            length | RICH_FLAG
        } else {
            length
        };
        self.index
            .write_all(&encoded_length.to_le_bytes())
            .map_err(|e| io_error("Cannot write shared-string index", e))?;
        if let EntryView::Text(text) = entry {
            self.data
                .write_all(text.as_bytes())
                .map_err(|e| io_error("Cannot write shared-string payload", e))?;
        }
        if let EntryView::Rich(value) = entry {
            crate::rich_text::write_stored(&mut self.data, value)
                .map_err(|e| io_error("Cannot write rich shared-string payload", e))?;
        }
        #[cfg(target_arch = "wasm32")]
        self.check_allowance(self.retained_bytes() as u64)?;
        self.payload_bytes += length;
        self.bytes = next;
        Ok(())
    }
    fn finish(&mut self) -> Result<()> {
        self.data
            .flush()
            .map_err(|e| io_error("Cannot flush shared-string payload", e))?;
        self.index
            .flush()
            .map_err(|e| io_error("Cannot flush shared-string index", e))?;
        #[cfg(target_arch = "wasm32")]
        self.check_allowance(self.retained_bytes() as u64)?;
        Ok(())
    }
}
struct CacheEntry {
    id: u64,
    value: Entry,
}
pub(crate) struct SharedStrings {
    // Arc, as the plain tables below, so workers can read rich-text tables too.
    memory: Arc<Vec<Entry>>,
    // Arc so that parallel row readers can share the finished table.
    plain_memory: Arc<Vec<Option<Box<str>>>>,
    shared_memory: Arc<Vec<Option<Arc<CellText>>>>,
    compact: Option<Arc<CompactStrings>>,
    stream_cache: StreamCache,
    share_values: bool,
    disk: Option<Disk>,
    cache: Vec<Option<CacheEntry>>,
    cache_payload: usize,
    cache_maximum: usize,
    cache_policy_maximum: usize,
    stats: SharedStringStats,
    limits: ResourceLimits,
}
impl SharedStrings {
    pub(crate) fn parse<B: BufRead>(
        input: B,
        part: String,
        limits: ResourceLimits,
        options: &SharedStringOptions,
        preserve_rich: bool,
        share_values: bool,
        compact: Option<CompactMode>,
    ) -> Result<Self> {
        let result = Self::parse_impl(
            input,
            part.clone(),
            limits,
            options,
            preserve_rich,
            share_values,
            compact,
        );
        result.map_err(|e| e.with_part(part))
    }
    fn parse_impl<B: BufRead>(
        input: B,
        part: String,
        limits: ResourceLimits,
        options: &SharedStringOptions,
        preserve_rich: bool,
        share_values: bool,
        compact: Option<CompactMode>,
    ) -> Result<Self> {
        let allowance_details = memory_allowance(options.memory_policy, limits)?;
        let allowance = allowance_details.retained_data_bytes;
        let mut table = Self {
            limits,
            memory: Arc::default(),
            plain_memory: Arc::default(),
            shared_memory: Arc::default(),
            compact: compact.map(|mode| Arc::new(CompactStrings::new(mode))),
            stream_cache: StreamCache::default(),
            share_values,
            disk: None,
            cache: Vec::new(),
            cache_payload: 0,
            cache_maximum: options.cache_bytes.min(allowance),
            cache_policy_maximum: options.cache_bytes.min(allowance),
            stats: SharedStringStats {
                rich_text_preserved: preserve_rich,
                budget_bytes: allowance_details.budget_bytes,
                retained_allowance_bytes: allowance,
                ..SharedStringStats::default()
            },
        };
        if options.storage == SharedStringStorage::Disk {
            table.disk = Some(Disk::new(options, allowance)?);
        }
        let mut xml = XmlStream::new(input, part, limits.max_part_bytes, limits);
        let mut root = false;
        loop {
            if let Some(entry) = xml.buffered_plain_shared_text(|text| {
                if memchr::memchr(b'&', text.as_bytes()).is_some() {
                    if text.contains("_x")
                        || text.contains("]]>")
                        || crate::encode::validate_xml_text(text).is_err()
                    {
                        return Ok(None);
                    }
                    let Some(std::borrow::Cow::Owned(decoded)) =
                        crate::xml::unescape_predefined(text)
                    else {
                        return Ok(None);
                    };
                    if table.stats.entries >= options.max_entries {
                        return Err(limit("Shared-string entry limit exceeded"));
                    }
                    if table.compact.is_some() {
                        table.push_compact_text(&decoded, allowance)?;
                        return Ok(Some(None));
                    }
                    return Ok(Some(Some(Entry::plain(
                        decoded.into_boxed_str(),
                        share_values,
                    ))));
                }
                if table.stats.entries >= options.max_entries {
                    return Err(limit("Shared-string entry limit exceeded"));
                }
                crate::encode::validate_xml_text(text)?;
                let decoded = crate::encode::decode_xstring(text);
                if table.compact.is_some() {
                    table.push_compact_text(decoded.as_deref().unwrap_or(text), allowance)?;
                    return Ok(Some(None));
                }
                let entry = if let Some(decoded) = decoded {
                    Entry::plain(decoded.into_boxed_str(), share_values)
                } else if share_values {
                    // Build canonical shared ownership once, without an
                    // intermediate owned text allocation and second copy.
                    Entry::SharedText(Arc::new(CellText::from_shared(Arc::from(text))))
                } else {
                    let mut owned = String::new();
                    owned.try_reserve_exact(text.len()).map_err(|cause| {
                        Error::caused_by(
                            ErrorKind::LimitExceeded,
                            "Cannot allocate cell value buffer",
                            cause,
                        )
                    })?;
                    owned.push_str(text);
                    Entry::Text(owned.into_boxed_str())
                };
                Ok(Some(Some(entry)))
            })? {
                if let Some(entry) = entry {
                    table.push(entry, options, allowance)?;
                }
                continue;
            }
            let frame = xml.next()?;
            match frame.event {
                Event::Start(e) if frame.depth == 1 => {
                    if frame.scope != Scope::Spreadsheet
                        || e.local_name().as_ref().as_bytes() != b"sst"
                    {
                        return Err(invalid("Invalid shared-string root"));
                    }
                    root = true;
                }
                Event::Start(e)
                    if frame.depth == 2
                        && frame.scope == Scope::Spreadsheet
                        && e.local_name().as_ref().as_bytes() == b"si" =>
                {
                    if table.stats.entries >= options.max_entries {
                        return Err(limit("Shared-string entry limit exceeded"));
                    }
                    let entry = parse_entry(
                        &mut xml,
                        limits.max_cell_bytes,
                        preserve_rich,
                        share_values && table.compact.is_none(),
                    )?;
                    table.push(entry, options, allowance)?;
                }
                Event::Start(_) => return Err(invalid("Unexpected shared-string table element")),
                Event::Text(t) if !t.as_ref().as_bytes().iter().all(u8::is_ascii_whitespace) => {
                    return Err(invalid("Unexpected text in shared-string table"));
                }
                Event::CData(_) | Event::GeneralRef(_) => {
                    return Err(invalid("Unexpected content in shared-string table"));
                }
                Event::Eof => break,
                _ => {}
            }
        }
        if !root {
            return Err(invalid("Missing shared-string root"));
        }
        if let Some(disk) = &mut table.disk {
            disk.finish()?;
            table.stats.disk_backed = !cfg!(target_arch = "wasm32");
            table.stats.temp_bytes = disk.bytes;
            table.cache_maximum = table
                .cache_maximum
                .min(allowance.saturating_sub(disk.retained_bytes()));
            table.initialize_cache()?;
        } else if let Some(compact) = &mut table.compact {
            let compact = Arc::get_mut(compact)
                .ok_or_else(|| invalid("Cannot finalize a shared compact string table"))?;
            if compact.mode == CompactMode::Loaded {
                compact.prepare_loaded(allowance)?;
                table.stats.managed_bytes = compact.retained_bytes();
            } else {
                table.stream_cache = StreamCache::new(
                    options
                        .cache_bytes
                        .min(allowance.saturating_sub(compact.retained_bytes())),
                )?;
            }
        }
        Ok(table)
    }

    fn push_compact_text(&mut self, text: &str, allowance: usize) -> Result<()> {
        let compact = self
            .compact
            .as_mut()
            .and_then(Arc::get_mut)
            .ok_or_else(|| invalid("Cannot append to the compact string table"))?;
        compact.push_text(text, allowance)?;
        self.stats.managed_bytes = compact.retained_bytes();
        self.stats.entries += 1;
        Ok(())
    }

    fn push(
        &mut self,
        mut entry: Entry,
        options: &SharedStringOptions,
        allowance: usize,
    ) -> Result<()> {
        if let Some(compact) = &mut self.compact {
            let compact = Arc::get_mut(compact)
                .ok_or_else(|| invalid("Cannot append to a shared compact string table"))?;
            compact.push_entry(entry, allowance)?;
            self.stats.managed_bytes = compact.retained_bytes();
            self.stats.entries += 1;
            return Ok(());
        }
        entry.set_index(self.stats.entries);
        if self.disk.is_none() {
            let rich = self.stats.rich_text_preserved;
            let (len, capacity, slot) = if rich {
                (
                    self.memory.len(),
                    self.memory.capacity(),
                    size_of::<Entry>(),
                )
            } else if self.share_values {
                (
                    self.shared_memory.len(),
                    self.shared_memory.capacity(),
                    size_of::<Option<Arc<CellText>>>(),
                )
            } else {
                (
                    self.plain_memory.len(),
                    self.plain_memory.capacity(),
                    size_of::<Option<Box<str>>>(),
                )
            };
            let payload = self.stats.managed_bytes.saturating_sub(capacity * slot);
            let wanted = if len == capacity {
                capacity.saturating_mul(2).max(16)
            } else {
                capacity
            };
            let required = wanted
                .saturating_mul(slot)
                .saturating_add(payload)
                .saturating_add(entry.payload_bytes());
            if required > allowance {
                if options.storage == SharedStringStorage::Memory {
                    return Err(Error::new(
                        ErrorKind::MemoryBudgetExceeded,
                        "Shared-string table exceeds memory allowance",
                    ));
                }
                let mut disk = Disk::new(options, allowance)?;
                if rich {
                    for old in self.memory.iter() {
                        disk.push(old.view(), options.max_temp_bytes)?;
                    }
                } else if self.share_values {
                    for old in self.shared_memory.iter() {
                        disk.push(
                            old.as_deref()
                                .map(CellText::as_str)
                                .map_or(EntryView::Unsupported, EntryView::Text),
                            options.max_temp_bytes,
                        )?;
                    }
                } else {
                    for old in self.plain_memory.iter() {
                        disk.push(
                            old.as_deref()
                                .map_or(EntryView::Unsupported, EntryView::Text),
                            options.max_temp_bytes,
                        )?;
                    }
                }
                self.memory = Arc::default();
                self.plain_memory = Arc::default();
                self.shared_memory = Arc::default();
                self.disk = Some(disk);
                self.stats.managed_bytes = 0;
            } else {
                let result = if rich {
                    Arc::make_mut(&mut self.memory).try_reserve_exact(wanted - len)
                } else if self.share_values {
                    Arc::make_mut(&mut self.shared_memory).try_reserve_exact(wanted - len)
                } else {
                    Arc::make_mut(&mut self.plain_memory).try_reserve_exact(wanted - len)
                };
                result.map_err(|e| {
                    Error::caused_by(
                        ErrorKind::MemoryBudgetExceeded,
                        "Cannot allocate shared-string table",
                        e,
                    )
                })?;
                let actual_capacity = if rich {
                    self.memory.capacity()
                } else if self.share_values {
                    self.shared_memory.capacity()
                } else {
                    self.plain_memory.capacity()
                };
                let actual = actual_capacity
                    .saturating_mul(slot)
                    .saturating_add(payload)
                    .saturating_add(entry.payload_bytes());
                if actual > allowance {
                    return Err(Error::new(
                        ErrorKind::MemoryBudgetExceeded,
                        "Shared-string allocation exceeds allowance",
                    ));
                }
                self.stats.managed_bytes = actual;
            }
        }
        if let Some(disk) = &mut self.disk {
            disk.push(entry.view(), options.max_temp_bytes)?;
        } else if self.stats.rich_text_preserved {
            Arc::make_mut(&mut self.memory).push(entry);
        } else if self.share_values {
            Arc::make_mut(&mut self.shared_memory).push(match entry {
                Entry::SharedText(value) => Some(value),
                Entry::Unsupported => None,
                _ => return Err(invalid("Shared plain table received incompatible data")),
            });
        } else {
            Arc::make_mut(&mut self.plain_memory).push(match entry {
                Entry::Text(v) => Some(v),
                Entry::Unsupported => None,
                Entry::Rich(_) | Entry::SharedText(_) => {
                    return Err(invalid("Plain table received unprojected rich data"));
                }
            });
        }
        self.stats.entries += 1;
        Ok(())
    }
    /// Borrow an in-memory plain shared string without cloning an `Arc` or
    /// allocating. Returns `None` when the entry is spooled to disk or rich text.
    #[inline]
    pub(crate) fn get_plain_str(&self, id: u64) -> Option<&str> {
        if id >= self.stats.entries || self.disk.is_some() {
            return None;
        }
        if let Some(compact) = &self.compact {
            return compact.plain_str(id as usize);
        }
        if self.stats.rich_text_preserved {
            match self.memory.get(id as usize)? {
                Entry::SharedText(payload) => Some(payload.as_str()),
                _ => None,
            }
        } else if self.share_values {
            self.shared_memory
                .get(id as usize)?
                .as_deref()
                .map(CellText::as_str)
        } else {
            self.plain_memory.get(id as usize)?.as_deref()
        }
    }

    pub(crate) fn get(
        &mut self,
        id: u64,
        preserve: bool,
        reusable_text: Option<&mut Vec<Arc<CellText>>>,
    ) -> Result<CellValue> {
        self.get_value(id, preserve, reusable_text)
            .map(|value| with_index(value, id))
    }

    fn get_value(
        &mut self,
        id: u64,
        preserve: bool,
        reusable_text: Option<&mut Vec<Arc<CellText>>>,
    ) -> Result<CellValue> {
        if id >= self.stats.entries {
            return Err(invalid("Shared-string ID is outside the actual table"));
        }
        if let Some(compact) = &self.compact {
            return match compact.mode {
                CompactMode::Loaded => compact.loaded_value(id as usize, preserve),
                CompactMode::Streaming => compact.stream_value(
                    id as usize,
                    preserve,
                    &mut self.stream_cache,
                    reusable_text,
                ),
            };
        }
        if self.disk.is_none() {
            let shared = |payload: &Arc<CellText>| {
                if let Some(boxes) = reusable_text {
                    if let Some(mut text) = boxes.pop() {
                        *Arc::make_mut(&mut text) = payload.as_ref().clone();
                        CellValue::Text(text)
                    } else {
                        CellValue::Text(Arc::new(payload.as_ref().clone()))
                    }
                } else {
                    CellValue::Text(Arc::clone(payload))
                }
            };
            return if self.stats.rich_text_preserved {
                match &self.memory[id as usize] {
                    Entry::SharedText(payload) => Ok(shared(payload)),
                    entry => entry.value(preserve),
                }
            } else if self.share_values {
                self.shared_memory[id as usize]
                    .as_ref()
                    .map_or_else(|| Err(unsupported()), |v| Ok(shared(v)))
            } else {
                self.plain_memory[id as usize]
                    .as_ref()
                    .map_or_else(|| Err(unsupported()), |v| Ok(CellValue::text(v.as_ref())))
            };
        }
        let slot = if self.cache.is_empty() {
            None
        } else {
            Some((id % self.cache.len() as u64) as usize)
        };
        if let Some(cached) = slot
            .and_then(|i| self.cache[i].as_ref())
            .filter(|e| e.id == id)
        {
            self.stats.cache_hits += 1;
            return cached.value.value(preserve);
        }
        self.stats.disk_reads += 1;
        let disk = self
            .disk
            .as_mut()
            .ok_or_else(|| invalid("Shared-string disk store is missing"))?;
        disk.index
            .get_mut()
            .seek(SeekFrom::Start(id * 16))
            .map_err(|e| io_error("Cannot seek shared-string index", e))?;
        let mut record = [0u8; 16];
        disk.index
            .get_mut()
            .read_exact(&mut record)
            .map_err(|e| io_error("Cannot read shared-string index", e))?;
        let mut first = [0u8; 8];
        first.copy_from_slice(&record[..8]);
        let mut last = [0u8; 8];
        last.copy_from_slice(&record[8..]);
        let offset = u64::from_le_bytes(first);
        let length = u64::from_le_bytes(last);
        if length == u64::MAX {
            return Err(unsupported());
        }
        let rich = length & RICH_FLAG != 0;
        let length = length & !RICH_FLAG;
        disk.data
            .get_mut()
            .seek(SeekFrom::Start(offset))
            .map_err(|e| io_error("Cannot seek shared-string payload", e))?;
        let mut entry = if rich {
            let input = std::io::BufReader::with_capacity(
                self.limits.input_buffer_bytes,
                disk.data.get_mut().take(length),
            );
            let mut xml =
                XmlStream::new(input, "<shared-string-store>".into(), length, self.limits);
            xml.next()?;
            xml.next()?;
            // The store writes runs with Excel escaping, so decode them again.
            let mut value = crate::rich_text::read_container(
                &mut xml,
                2,
                b"is",
                self.limits.max_cell_bytes,
                true,
            )?;
            value.unprotect();
            while !matches!(xml.next()?.event, Event::Eof) {}
            match value {
                crate::rich_text::ParsedText::Rich(v) => Entry::Rich(v),
                crate::rich_text::ParsedText::Plain(v) => Entry::plain(v, self.share_values),
            }
        } else {
            let length = usize::try_from(length)
                .map_err(|_| limit("Shared-string length exceeds platform bounds"))?;
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(length).map_err(|e| {
                Error::caused_by(
                    ErrorKind::MemoryBudgetExceeded,
                    "Cannot allocate shared-string value",
                    e,
                )
            })?;
            bytes.resize(length, 0);
            disk.data
                .get_mut()
                .read_exact(&mut bytes)
                .map_err(|e| io_error("Cannot read shared-string payload", e))?;
            let text = String::from_utf8(bytes).map_err(|e| {
                Error::caused_by(
                    ErrorKind::InvalidData,
                    "Shared-string store contains invalid UTF-8",
                    e,
                )
            })?;
            Entry::plain(text.into_boxed_str(), self.share_values)
        };
        entry.set_index(id);
        let value = entry.value(preserve)?;
        let payload_bytes = entry.payload_bytes();
        if let Some(i) = slot {
            let slots_bytes = self.cache.capacity() * size_of::<Option<CacheEntry>>();
            if payload_bytes <= self.cache_maximum.saturating_sub(slots_bytes) {
                if let Some(old) = self.cache[i].take() {
                    self.cache_payload -= old.value.payload_bytes();
                }
                let mut candidate = (i + 1) % self.cache.len();
                while self.cache_payload + payload_bytes > self.cache_maximum - slots_bytes {
                    if let Some(old) = self.cache[candidate].take() {
                        self.cache_payload -= old.value.payload_bytes();
                    }
                    candidate = (candidate + 1) % self.cache.len();
                }
                self.cache_payload += payload_bytes;
                self.cache[i] = Some(CacheEntry { id, value: entry });
                self.stats.managed_bytes = slots_bytes + self.cache_payload;
            }
        }
        Ok(value)
    }
    fn initialize_cache(&mut self) -> Result<()> {
        let slots = (self.cache_maximum / (size_of::<Option<CacheEntry>>() + 128)).min(4096);
        self.cache.try_reserve_exact(slots).map_err(|error| {
            Error::caused_by(
                ErrorKind::MemoryBudgetExceeded,
                "Cannot allocate shared-string cache",
                error,
            )
        })?;
        if self
            .cache
            .capacity()
            .saturating_mul(size_of::<Option<CacheEntry>>())
            > self.cache_maximum
        {
            return Err(limit("Shared-string cache allocation exceeds budget"));
        }
        self.cache.resize_with(slots, || None);
        self.stats.managed_bytes = self
            .cache
            .capacity()
            .saturating_mul(size_of::<Option<CacheEntry>>());
        Ok(())
    }
    /// Spill a previously prepared Auto table when another managed component needs space.
    /// The existing table remains usable if temporary output fails.
    pub(crate) fn limit_or_spill(
        &mut self,
        options: &SharedStringOptions,
        maximum: usize,
    ) -> Result<()> {
        if self.disk.is_some()
            || self.stats.managed_bytes <= maximum
            || options.storage == SharedStringStorage::Memory
        {
            return self.limit_managed_bytes(maximum);
        }
        let mut disk = Disk::new(options, maximum)?;
        if let Some(compact) = &self.compact {
            for entry in compact.entries() {
                disk.push(entry?, options.max_temp_bytes)?;
            }
        } else if self.stats.rich_text_preserved {
            for entry in self.memory.iter() {
                disk.push(entry.view(), options.max_temp_bytes)?;
            }
        } else if self.share_values {
            for entry in self.shared_memory.iter() {
                disk.push(
                    entry
                        .as_deref()
                        .map(CellText::as_str)
                        .map_or(EntryView::Unsupported, EntryView::Text),
                    options.max_temp_bytes,
                )?;
            }
        } else {
            for entry in self.plain_memory.iter() {
                disk.push(
                    entry
                        .as_deref()
                        .map_or(EntryView::Unsupported, EntryView::Text),
                    options.max_temp_bytes,
                )?;
            }
        }
        disk.finish()?;
        self.stats.disk_backed = !cfg!(target_arch = "wasm32");
        self.stats.temp_bytes = disk.bytes;
        self.cache_policy_maximum = options.cache_bytes.min(maximum);
        self.cache_maximum = self
            .cache_policy_maximum
            .min(maximum.saturating_sub(disk.retained_bytes()));
        self.disk = Some(disk);
        self.memory = Arc::default();
        self.plain_memory = Arc::default();
        self.shared_memory = Arc::default();
        self.compact = None;
        self.stream_cache = StreamCache::default();
        self.cache = Vec::new();
        self.cache_payload = 0;
        self.stats.managed_bytes = 0;
        self.initialize_cache()
    }
    pub(crate) fn minimum_managed_bytes(&self) -> usize {
        self.disk
            .as_ref()
            .map_or(self.stats.managed_bytes, Disk::retained_bytes)
    }
    /// Shrink optional decoded cache before another jointly managed component grows.
    pub(crate) fn limit_managed_bytes(&mut self, maximum: usize) -> Result<()> {
        if self.disk.is_none() {
            if self.stats.managed_bytes > maximum {
                return Err(Error::new(
                    ErrorKind::MemoryBudgetExceeded,
                    "Shared-string table exceeds aggregate allowance",
                ));
            }
            if self.stats().managed_bytes > maximum {
                self.stream_cache = StreamCache::default();
            }
            return Ok(());
        }
        let cache_allowance = maximum
            .checked_sub(self.minimum_managed_bytes())
            .ok_or_else(|| {
                Error::new(
                    ErrorKind::MemoryBudgetExceeded,
                    "Shared-string spool exceeds aggregate allowance",
                )
            })?;
        self.cache_maximum = cache_allowance.min(self.cache_policy_maximum);
        let slots = self
            .cache
            .capacity()
            .saturating_mul(size_of::<Option<CacheEntry>>());
        if slots > self.cache_maximum {
            self.cache = Vec::new();
            self.cache_payload = 0;
        } else if slots.saturating_add(self.cache_payload) > self.cache_maximum {
            for entry in &mut self.cache {
                if slots.saturating_add(self.cache_payload) <= self.cache_maximum {
                    break;
                }
                if let Some(old) = entry.take() {
                    self.cache_payload -= old.value.payload_bytes();
                }
            }
        }
        self.stats.managed_bytes = self
            .cache
            .capacity()
            .saturating_mul(size_of::<Option<CacheEntry>>())
            .saturating_add(self.cache_payload);
        if self.cache.is_empty() && self.cache_maximum >= size_of::<Option<CacheEntry>>() + 128 {
            self.initialize_cache()?;
        }
        Ok(())
    }
    pub(crate) fn stats(&self) -> SharedStringStats {
        SharedStringStats {
            managed_bytes: self
                .stats
                .managed_bytes
                .saturating_add(self.stream_cache.retained_bytes())
                .saturating_add(self.disk.as_ref().map_or(0, Disk::retained_bytes)),
            ..self.stats
        }
    }
    pub(crate) fn shares_values(&self) -> bool {
        self.share_values
    }
    pub(crate) fn compact_mode(&self) -> Option<CompactMode> {
        self.compact.as_ref().map(|compact| compact.mode)
    }
    pub(crate) fn is_spooled(&self) -> bool {
        self.disk.is_some()
    }
    /// The in-memory table, for reading on other threads. None when it is on disk.
    pub(crate) fn table(&self) -> Option<StringTable> {
        if self.disk.is_some() {
            None
        } else if let Some(compact) = &self.compact {
            (compact.mode == CompactMode::Loaded).then(|| StringTable::Compact(Arc::clone(compact)))
        } else if self.stats.rich_text_preserved {
            Some(StringTable::Entries(Arc::clone(&self.memory)))
        } else if self.share_values {
            Some(StringTable::Shared(Arc::clone(&self.shared_memory)))
        } else {
            Some(StringTable::Plain(Arc::clone(&self.plain_memory)))
        }
    }
}

/// A shared view of an in-memory table of plain text.
#[derive(Clone)]
pub(crate) enum StringTable {
    Plain(Arc<Vec<Option<Box<str>>>>),
    Shared(Arc<Vec<Option<Arc<CellText>>>>),
    Entries(Arc<Vec<Entry>>),
    Compact(Arc<CompactStrings>),
}
impl StringTable {
    /// The value of entry `id`, as `SharedStrings::get` returns it, or None
    /// when that would be an error.
    pub(crate) fn get(&self, id: u64, preserve: bool) -> Option<CellValue> {
        let position = usize::try_from(id).ok()?;
        let value = match self {
            Self::Entries(table) => table.get(position)?.value(preserve).ok(),
            Self::Plain(table) => table.get(position)?.as_deref().map(CellValue::text),
            Self::Shared(table) => table.get(position)?.clone().map(CellValue::Text),
            Self::Compact(table) => table.loaded_value(position, preserve).ok(),
        }?;
        Some(with_index(value, id))
    }
}

fn with_index(mut value: CellValue, id: u64) -> CellValue {
    if let CellValue::Text(text) = &mut value
        && text.shared_string_index() != Some(id)
    {
        Arc::make_mut(text).set_shared_string_index(id);
    }
    value
}

fn parse_entry<B: BufRead>(
    xml: &mut XmlStream<B>,
    maximum: usize,
    preserve_rich: bool,
    share_values: bool,
) -> Result<Entry> {
    let parsed = crate::rich_text::read_container(xml, 2, b"si", maximum, preserve_rich);
    // The plain path decodes escapes itself; typed runs are decoded here.
    match parsed.map(|mut parsed| {
        if preserve_rich {
            parsed.unprotect();
        }
        parsed
    }) {
        Ok(crate::rich_text::ParsedText::Plain(text)) => Ok(Entry::plain(text, share_values)),
        Ok(crate::rich_text::ParsedText::Rich(v)) => Ok(Entry::Rich(v)),
        Err(error) if error.kind() == ErrorKind::Unsupported => {
            // Retain the ID of unsupported extension entries while validating XML.
            loop {
                let f = xml.next()?;
                match f.event {
                    Event::End(e)
                        if f.scope == Scope::Spreadsheet
                            && f.depth == 1
                            && e.local_name().as_ref().as_bytes() == b"si" =>
                    {
                        break;
                    }
                    Event::Eof => {
                        return Err(invalid("Incomplete unsupported shared-string entry"));
                    }
                    _ => {}
                }
            }
            Ok(Entry::Unsupported)
        }
        Err(error) => Err(error),
    }
}
const RICH_FLAG: u64 = 1 << 63;
struct CountBytes(u64);
impl Write for CountBytes {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self
            .0
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| std::io::Error::other("Rich-text byte count overflow"))?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn invalid(message: &str) -> Error {
    Error::new(ErrorKind::InvalidData, message)
}
fn limit(message: &str) -> Error {
    Error::new(ErrorKind::LimitExceeded, message)
}
fn unsupported() -> Error {
    Error::new(
        ErrorKind::Unsupported,
        "Selected shared-string extension is not supported yet",
    )
}
fn io_error(message: &str, cause: std::io::Error) -> Error {
    Error::caused_by(ErrorKind::Io, message, cause)
}
