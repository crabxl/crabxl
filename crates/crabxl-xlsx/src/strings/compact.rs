// SPDX-License-Identifier: MIT

use super::{CellText, CellValue, Entry, EntryView, Error, ErrorKind, Result, unsupported};
use std::sync::{Arc, OnceLock};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompactMode {
    Loaded,
    Streaming,
}

pub(crate) struct CompactStrings {
    pub(super) mode: CompactMode,
    text: String,
    ends: Vec<u32>,
    special: Vec<(usize, Entry)>,
    special_bytes: usize,
    loaded: Vec<OnceLock<Arc<CellText>>>,
    loaded_charge: usize,
}

enum Item<'a> {
    Text(&'a str),
    Special(&'a Entry),
}

fn table_limit() -> Error {
    Error::new(
        ErrorKind::MemoryBudgetExceeded,
        "Compact shared-string table exceeds its allowance",
    )
}

fn allocation_error(error: std::collections::TryReserveError) -> Error {
    Error::caused_by(
        ErrorKind::MemoryBudgetExceeded,
        "Cannot allocate compact shared-string data",
        error,
    )
}

fn capacity(len: usize, current: usize, additional: usize, minimum: usize) -> usize {
    let required = len.saturating_add(additional);
    if required <= current {
        current
    } else {
        required.max(current.saturating_mul(2)).max(minimum)
    }
}

impl CompactStrings {
    pub(super) fn new(mode: CompactMode) -> Self {
        Self {
            mode,
            text: String::new(),
            ends: Vec::new(),
            special: Vec::new(),
            special_bytes: 0,
            loaded: Vec::new(),
            loaded_charge: 0,
        }
    }

    pub(super) fn retained_bytes(&self) -> usize {
        self.text
            .capacity()
            .saturating_add(self.ends.capacity().saturating_mul(size_of::<u32>()))
            .saturating_add(
                self.special
                    .capacity()
                    .saturating_mul(size_of::<(usize, Entry)>()),
            )
            .saturating_add(self.special_bytes)
            .saturating_add(self.loaded_charge)
    }

    pub(super) fn push_text(&mut self, text: &str, allowance: usize) -> Result<()> {
        self.push(text, None, allowance)
    }

    pub(super) fn push_entry(&mut self, entry: Entry, allowance: usize) -> Result<()> {
        match entry {
            Entry::Text(text) => self.push_text(&text, allowance),
            Entry::SharedText(text) => self.push_text(text.as_str(), allowance),
            entry => self.push("", Some(entry), allowance),
        }
    }

    fn push(&mut self, text: &str, special: Option<Entry>, allowance: usize) -> Result<()> {
        if self.ends.len() >= u32::MAX as usize {
            return Err(table_limit());
        }
        let end =
            u32::try_from(self.text.len().saturating_add(text.len())).map_err(|_| table_limit())?;
        let text_capacity = capacity(self.text.len(), self.text.capacity(), text.len(), 64);
        let end_capacity = capacity(self.ends.len(), self.ends.capacity(), 1, 16);
        let special_capacity = capacity(
            self.special.len(),
            self.special.capacity(),
            usize::from(special.is_some()),
            4,
        );
        let special_bytes = self
            .special_bytes
            .saturating_add(special.as_ref().map_or(0, Entry::payload_bytes));
        if text_capacity
            .saturating_add(end_capacity.saturating_mul(size_of::<u32>()))
            .saturating_add(special_capacity.saturating_mul(size_of::<(usize, Entry)>()))
            .saturating_add(special_bytes)
            > allowance
        {
            return Err(table_limit());
        }
        self.text
            .try_reserve_exact(text_capacity - self.text.len())
            .map_err(allocation_error)?;
        self.ends
            .try_reserve_exact(end_capacity - self.ends.len())
            .map_err(allocation_error)?;
        self.special
            .try_reserve_exact(special_capacity - self.special.len())
            .map_err(allocation_error)?;
        self.special_bytes = special_bytes;
        if self.retained_bytes() > allowance {
            return Err(table_limit());
        }
        if let Some(special) = special {
            self.special.push((self.ends.len(), special));
        }
        self.text.push_str(text);
        self.ends.push(end);
        Ok(())
    }

    pub(super) fn prepare_loaded(&mut self, allowance: usize) -> Result<()> {
        let count = self.ends.len();
        // Reserve the charge up-front so worker lookups cannot silently grow the
        // shared component past an aggregate allowance.
        let slots = size_of::<OnceLock<Arc<CellText>>>();
        let payload = self.text.len().saturating_add(
            (count - self.special.len())
                .saturating_mul(size_of::<CellText>() + 4 * size_of::<usize>()),
        );
        let available = allowance.saturating_sub(self.retained_bytes());
        if payload.saturating_add(count.saturating_mul(slots)) > available {
            return Err(table_limit());
        }
        self.loaded
            .try_reserve_exact(count)
            .map_err(allocation_error)?;
        self.loaded_charge = payload.saturating_add(self.loaded.capacity().saturating_mul(slots));
        if self.loaded_charge > available {
            return Err(table_limit());
        }
        self.loaded.resize_with(count, OnceLock::new);
        Ok(())
    }

    fn item(&self, id: usize) -> Option<Item<'_>> {
        let end = *self.ends.get(id)?;
        let start = if id == 0 { 0 } else { self.ends[id - 1] };
        if start == end
            && !self.special.is_empty()
            && let Ok(index) = self.special.binary_search_by_key(&id, |&(key, _)| key)
        {
            return Some(Item::Special(&self.special[index].1));
        }
        self.text.get(start as usize..end as usize).map(Item::Text)
    }

    #[inline]
    pub(super) fn plain_str(&self, id: usize) -> Option<&str> {
        match self.item(id)? {
            Item::Text(text) => Some(text),
            Item::Special(_) => None,
        }
    }

    pub(super) fn entries(&self) -> impl Iterator<Item = Result<EntryView<'_>>> {
        (0..self.ends.len()).map(|id| match self.item(id).ok_or_else(unsupported)? {
            Item::Text(text) => Ok(EntryView::Text(text)),
            Item::Special(entry) => Ok(entry.view()),
        })
    }

    pub(super) fn loaded_value(&self, id: usize, preserve: bool) -> Result<CellValue> {
        match self.item(id).ok_or_else(unsupported)? {
            Item::Text(text) => Ok(CellValue::Text(Arc::clone(
                self.loaded[id].get_or_init(|| Arc::new(indexed_text(Arc::from(text), id))),
            ))),
            Item::Special(entry) => entry.value(preserve),
        }
    }

    pub(super) fn stream_value(
        &self,
        id: usize,
        preserve: bool,
        cache: &mut StreamCache,
        recycled: Option<&mut Vec<Arc<CellText>>>,
    ) -> Result<CellValue> {
        if let Some(value) = cache.get(id) {
            return Ok(CellValue::Text(value));
        }
        let text = match self.item(id).ok_or_else(unsupported)? {
            Item::Text(text) => text,
            Item::Special(entry) => return entry.value(preserve),
        };
        let value = indexed_text(Arc::from(text), id);
        let value = if let Some(mut text) = recycled.and_then(Vec::pop) {
            *Arc::make_mut(&mut text) = value;
            text
        } else {
            Arc::new(value)
        };
        cache.insert(id, &value, text.len());
        Ok(CellValue::Text(value))
    }
}

fn indexed_text(payload: Arc<str>, id: usize) -> CellText {
    let mut value = CellText::from_shared(payload);
    value.set_shared_string_index(id as u64);
    value
}

#[derive(Default)]
pub(super) struct StreamCache {
    slots: Vec<Option<(usize, Arc<CellText>)>>,
    payload: usize,
}

impl StreamCache {
    const MAX_TEXT: usize = 1024;
    const OVERHEAD: usize = 2 * size_of::<usize>();

    pub(super) fn new(allowance: usize) -> Result<Self> {
        let slot_charge = size_of::<Option<(usize, Arc<CellText>)>>()
            + size_of::<CellText>()
            + Self::MAX_TEXT
            + 2 * Self::OVERHEAD;
        let count = (allowance / slot_charge).min(4096);
        let count = count.checked_ilog2().map_or(0, |log| 1 << log);
        let mut cache = Self::default();
        cache
            .slots
            .try_reserve_exact(count)
            .map_err(allocation_error)?;
        if cache.slots.capacity().saturating_mul(slot_charge) > allowance {
            return Err(table_limit());
        }
        cache.slots.resize_with(count, || None);
        Ok(cache)
    }

    pub(super) fn retained_bytes(&self) -> usize {
        self.slots.capacity() * size_of::<Option<(usize, Arc<CellText>)>>() + self.payload
    }

    fn get(&self, id: usize) -> Option<Arc<CellText>> {
        let index = id & self.slots.len().checked_sub(1)?;
        let (key, value) = self.slots[index].as_ref()?;
        (*key == id).then(|| Arc::clone(value))
    }

    fn insert(&mut self, id: usize, text: &Arc<CellText>, len: usize) {
        if len <= Self::MAX_TEXT
            && let Some(mask) = self.slots.len().checked_sub(1)
        {
            let index = id & mask;
            if let Some((_, old)) = self.slots[index].replace((id, Arc::clone(text))) {
                self.payload -= old.memory_bytes() + Self::OVERHEAD;
            }
            self.payload += text.memory_bytes() + Self::OVERHEAD;
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn compact_offsets_preserve_empty_and_unsupported_ids() {
        let mut table = CompactStrings::new(CompactMode::Loaded);
        assert_eq!(
            table.push_text("outside", 1).unwrap_err().kind(),
            ErrorKind::MemoryBudgetExceeded
        );
        table.push_text("é", 4096).unwrap();
        table.push_entry(Entry::Unsupported, 4096).unwrap();
        table.push_text("", 4096).unwrap();
        table.push_text("漢", 4096).unwrap();
        table.prepare_loaded(4096).unwrap();
        assert_eq!(table.ends, [2, 2, 2, 5]);
        assert!(table.loaded.iter().all(|slot| slot.get().is_none()));
        assert!(table.loaded_value(1, true).is_err());
        assert!(table.loaded_value(4, true).is_err());
        for (id, expected) in [(0, "é"), (2, ""), (3, "漢")] {
            let CellValue::Text(first) = table.loaded_value(id, true).unwrap() else {
                panic!("expected text");
            };
            let CellValue::Text(second) = table.loaded_value(id, true).unwrap() else {
                panic!("expected text");
            };
            assert!(Arc::ptr_eq(&first, &second));
            assert_eq!(first.shared_string_index(), Some(id as u64));
            assert_eq!(first.as_str(), expected);
        }
    }
}
