//! Ordered sparse cells in bounded contiguous blocks, without per-cell tree nodes.
use crate::Cell;
use std::{
    collections::{BTreeMap, btree_map},
    ops::RangeInclusive,
    vec,
};

type Key = (u32, u32);
const BLOCK_CELLS: usize = 512;
const BLOCK_BYTES: usize = 512;

#[derive(Default)]
pub(crate) struct CellStore {
    blocks: BTreeMap<Key, Vec<Cell>>,
    len: usize,
    last: Option<Key>,
    slots: usize,
    tail_len: usize,
    tail_capacity: usize,
    tail_first: Option<Key>,
}
fn key(cell: &Cell) -> Key {
    (cell.address.row.get(), cell.address.column.get())
}
impl CellStore {
    pub(crate) fn new() -> Self {
        Self::default()
    }
    pub(crate) fn len(&self) -> usize {
        self.len
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub(crate) fn follows_tail(&self, target: Key) -> bool {
        self.last.is_none_or(|last| target > last)
    }
    pub(crate) fn tail_growth(&self) -> (usize, usize) {
        growth(self.tail_len, self.tail_capacity)
    }
    pub(crate) fn storage_bytes(&self) -> usize {
        self.slots
            .saturating_mul(size_of::<Cell>())
            .saturating_add(self.blocks.len().saturating_mul(BLOCK_BYTES))
    }
    #[inline(always)]
    pub(crate) fn insertion_growth(&self, target: Key) -> (usize, usize) {
        if self.follows_tail(target) {
            return self.tail_growth();
        }
        let Some((_, block)) = self.blocks.range(..=target).next_back() else {
            return self
                .blocks
                .first_key_value()
                .map_or(growth(0, 0), |(_, block)| {
                    growth(block.len(), block.capacity())
                });
        };
        match block.binary_search_by_key(&target, key) {
            Ok(_) => (0, 0),
            Err(index) if block.len() == BLOCK_CELLS => {
                if index == block.len() {
                    growth(0, 0)
                } else {
                    let capacity = if index < BLOCK_CELLS / 2 {
                        BLOCK_CELLS / 2
                    } else {
                        BLOCK_CELLS
                    };
                    let bytes = capacity * size_of::<Cell>();
                    (bytes + BLOCK_BYTES, bytes + BLOCK_BYTES)
                }
            }
            Err(_) => growth(block.len(), block.capacity()),
        }
    }
    #[inline]
    pub(crate) fn append_growth(&self, count: usize) -> (usize, usize) {
        if count == 0 {
            return (0, 0);
        }
        // Fast path: all incoming cells fit in the current tail block without reallocation.
        if self.tail_len > 0 && self.tail_len + count <= self.tail_capacity {
            return (0, 0);
        }
        let (mut len, mut capacity) = (self.tail_len, self.tail_capacity);
        let mut retained = 0usize;
        let mut peak = 0usize;
        for _ in 0..count {
            let (delta, work) = growth(len, capacity);
            peak = peak.max(retained.saturating_add(work));
            retained = retained.saturating_add(delta);
            if len == 0 || len == BLOCK_CELLS {
                len = 1;
                capacity = 1;
            } else {
                if len == capacity {
                    capacity = next_capacity(capacity);
                }
                len += 1;
            }
        }
        (retained, peak)
    }
    pub(crate) fn values(&self) -> impl DoubleEndedIterator<Item = &Cell> + Clone {
        self.blocks.values().flat_map(|block| block.iter())
    }
    pub(crate) fn range(
        &self,
        range: RangeInclusive<Key>,
    ) -> impl Iterator<Item = (Key, &Cell)> + Clone {
        let start = *range.start();
        let end = *range.end();
        let first = self
            .blocks
            .range(..=start)
            .next_back()
            .map_or(start, |(key, _)| *key);
        self.blocks
            .range(first..=end)
            .flat_map(move |(_, block)| {
                let from = block.partition_point(|cell| key(cell) < start);
                let to = block.partition_point(|cell| key(cell) <= end);
                // Reversed bounds yield an empty slice, as the prior filter did.
                block[from.min(to)..to].iter()
            })
            .map(|cell| (key(cell), cell))
    }
    pub(crate) fn get(&self, target: &Key) -> Option<&Cell> {
        if self.last.is_none_or(|last| *target > last) {
            return None;
        }
        let (_, block) = self.blocks.range(..=*target).next_back()?;
        block
            .binary_search_by_key(target, key)
            .ok()
            .map(|index| &block[index])
    }
    pub(crate) fn get_mut(&mut self, target: &Key) -> Option<&mut Cell> {
        if self.last.is_none_or(|last| *target > last) {
            return None;
        }
        let (_, block) = self.blocks.range_mut(..=*target).next_back()?;
        block
            .binary_search_by_key(target, key)
            .ok()
            .map(|index| &mut block[index])
    }
    pub(crate) fn append_sorted(&mut self, mut cells: impl ExactSizeIterator<Item = Cell>) {
        while cells.len() > 0 {
            let mut fresh = None;
            let block = match self.blocks.values_mut().next_back() {
                Some(block) if block.len() < BLOCK_CELLS => block,
                _ => fresh.insert(Vec::new()),
            };
            let before = block.len();
            let count = cells.len().min(BLOCK_CELLS - before);
            self.slots += grow_to(block, before + count);
            block.extend(cells.by_ref().take(count));
            debug_assert!(
                block[before..]
                    .iter()
                    .map(key)
                    .try_fold(self.last, |prev, target| prev
                        .is_none_or(|prev| target > prev)
                        .then_some(Some(target)))
                    .is_some()
            );
            self.len += block.len() - before;
            self.last = block.last().map(key);
            self.tail_len = block.len();
            self.tail_capacity = block.capacity();
            if let Some(block) = fresh
                && let Some(first) = block.first()
            {
                let first = key(first);
                self.tail_first = Some(first);
                self.blocks.insert(first, block);
            }
        }
    }
    pub(crate) fn insert(&mut self, target: Key, cell: Cell) -> Option<Cell> {
        if self.last.is_none_or(|last| target > last) {
            return self.insert_inner(target, cell);
        }
        let refresh_tail =
            self.blocks.len() == 1 || self.tail_first.is_none_or(|first| target >= first);
        let result = self.insert_inner(target, cell);
        if refresh_tail && let Some((first, block)) = self.blocks.last_key_value() {
            self.tail_first = Some(*first);
            self.tail_len = block.len();
            self.tail_capacity = block.capacity();
        }
        result
    }
    fn insert_inner(&mut self, target: Key, cell: Cell) -> Option<Cell> {
        debug_assert_eq!(target, key(&cell));
        if self.follows_tail(target) {
            self.insert_tail(target, cell);
            return None;
        }
        let Some(first) = self
            .blocks
            .range(..=target)
            .next_back()
            .map(|(first, _)| *first)
        else {
            if let Some(first) = self.blocks.first_entry()
                && first.get().len() < BLOCK_CELLS
            {
                let (_, mut block) = first.remove_entry();
                self.slots += reserve_growth(&mut block);
                block.insert(0, cell);
                self.blocks.insert(target, block);
            } else {
                self.blocks.insert(target, vec![cell]);
                self.slots += 1;
            }
            self.len += 1;
            return None;
        };
        let block = self.blocks.get_mut(&first)?;
        let index = match block.binary_search_by_key(&target, key) {
            Ok(index) => return Some(std::mem::replace(&mut block[index], cell)),
            Err(index) => index,
        };
        if block.len() == BLOCK_CELLS {
            if index == block.len() {
                // Monotonic loading fills each block; do not split a complete
                // block into half-empty blocks merely to append its successor.
                self.blocks.insert(target, vec![cell]);
                self.slots += 1;
            } else {
                let capacity = if index < BLOCK_CELLS / 2 {
                    BLOCK_CELLS / 2
                } else {
                    BLOCK_CELLS
                };
                let mut right = Vec::with_capacity(capacity);
                right.extend(block.drain(BLOCK_CELLS / 2..));
                if index < BLOCK_CELLS / 2 {
                    block.insert(index, cell);
                } else {
                    right.insert(index - BLOCK_CELLS / 2, cell);
                }
                let right_key = key(&right[0]);
                self.slots += right.capacity();
                self.blocks.insert(right_key, right);
            }
        } else {
            self.slots += reserve_growth(block);
            block.insert(index, cell);
        }
        self.len += 1;
        None
    }
    pub(crate) fn insert_tail(&mut self, target: Key, cell: Cell) {
        debug_assert!(self.follows_tail(target));
        if let Some(mut last) = self.blocks.last_entry()
            && last.get().len() < BLOCK_CELLS
        {
            let block = last.get_mut();
            self.slots += reserve_growth(block);
            block.push(cell);
            self.tail_len = block.len();
            self.tail_capacity = block.capacity();
        } else {
            self.blocks.insert(target, vec![cell]);
            self.slots += 1;
            self.tail_first = Some(target);
            self.tail_len = 1;
            self.tail_capacity = 1;
        }
        self.last = Some(target);
        self.len += 1;
    }
    pub(crate) fn remove(&mut self, target: &Key, work_available: usize) -> Option<Cell> {
        let first = self
            .blocks
            .range(..=*target)
            .next_back()
            .map(|(first, _)| *first)?;
        let block = self.blocks.get_mut(&first)?;
        let old_capacity = block.capacity();
        let index = block.binary_search_by_key(target, key).ok()?;
        let removed = block.remove(index);
        self.len -= 1;
        if block.is_empty() {
            self.blocks.remove(&first);
            self.slots -= old_capacity;
        } else {
            // Shrink only when the old/new buffer overlap fits the caller's
            // existing operation headroom; removal itself never needs to fail.
            if block.capacity() > block.len().saturating_mul(2)
                && block.len().saturating_mul(size_of::<Cell>()) <= work_available
            {
                block.shrink_to_fit();
                self.slots -= old_capacity - block.capacity();
            }
            if index == 0 {
                let new_first = key(&block[0]);
                if let Some(block) = self.blocks.remove(&first) {
                    self.blocks.insert(new_first, block);
                }
            }
        }
        if self.last == Some(*target) {
            self.last = self
                .blocks
                .last_key_value()
                .and_then(|(_, block)| block.last())
                .map(key);
        }
        if let Some((first, block)) = self.blocks.last_key_value() {
            self.tail_first = Some(*first);
            self.tail_len = block.len();
            self.tail_capacity = block.capacity();
        } else {
            self.tail_first = None;
            self.tail_len = 0;
            self.tail_capacity = 0;
        }
        Some(removed)
    }
    pub(crate) fn retain(&mut self, mut predicate: impl FnMut(&Key, &mut Cell) -> bool) {
        let mut retained = Self::new();
        for (_, mut cell) in std::mem::take(self) {
            let target = key(&cell);
            if predicate(&target, &mut cell) {
                retained.insert(target, cell);
            }
        }
        *self = retained;
    }
    /// Remove selected stationary cells only from the bounded key interval.
    /// Conservative block keys remain valid lower bounds. No scratch vector or
    /// replacement block allocation is required; retained capacities stay charged.
    pub(crate) fn remove_where(
        &mut self,
        range: RangeInclusive<Key>,
        mut predicate: impl FnMut(&Cell) -> bool,
        mut removed: impl FnMut(Cell),
    ) {
        let start = *range.start();
        let end = *range.end();
        let first = self
            .blocks
            .range(..=start)
            .next_back()
            .map_or(start, |(key, _)| *key);
        let mut count = 0usize;
        for (_, block) in self.blocks.range_mut(first..=end) {
            let from = block.partition_point(|cell| key(cell) < start);
            let to = block.partition_point(|cell| key(cell) <= end);
            for cell in block.extract_if(from.min(to)..to, |cell| predicate(cell)) {
                count += 1;
                removed(cell);
            }
        }
        self.len -= count;
        // Removing a sparse set of emptied blocks avoids revisiting unrelated cells.
        loop {
            let empty = self
                .blocks
                .range(first..=end)
                .find_map(|(key, block)| block.is_empty().then_some(*key));
            let Some(empty) = empty else { break };
            if let Some(block) = self.blocks.remove(&empty) {
                self.slots -= block.capacity();
            }
        }
        if let Some((first, block)) = self.blocks.last_key_value() {
            self.last = block.last().map(key);
            self.tail_first = Some(*first);
            self.tail_len = block.len();
            self.tail_capacity = block.capacity();
        } else {
            self.last = None;
            self.tail_first = None;
            self.tail_len = 0;
            self.tail_capacity = 0;
        }
    }
}
fn next_capacity(capacity: usize) -> usize {
    capacity.saturating_mul(2).clamp(4, BLOCK_CELLS)
}
fn growth(len: usize, capacity: usize) -> (usize, usize) {
    if len == 0 || len == BLOCK_CELLS {
        let bytes = size_of::<Cell>() + BLOCK_BYTES;
        (bytes, bytes)
    } else if len == capacity {
        let next = next_capacity(capacity);
        (
            (next - capacity) * size_of::<Cell>(),
            next * size_of::<Cell>(),
        )
    } else {
        (0, 0)
    }
}
/// Grow `block` to hold `target` cells with the same capacities that pushing
/// them one at a time gives, and return the added slots.
fn grow_to(block: &mut Vec<Cell>, target: usize) -> usize {
    let old = block.capacity();
    let mut capacity = old.max(1);
    while capacity < target {
        capacity = next_capacity(capacity);
    }
    if capacity > old {
        block.reserve_exact(capacity - block.len());
    }
    block.capacity() - old
}
fn reserve_growth(block: &mut Vec<Cell>) -> usize {
    let old = block.capacity();
    if block.len() == old {
        block.reserve_exact(next_capacity(old) - block.len());
    }
    block.capacity() - old
}
pub(crate) struct IntoCells {
    blocks: btree_map::IntoValues<Key, Vec<Cell>>,
    current: vec::IntoIter<Cell>,
}
impl Iterator for IntoCells {
    type Item = (Key, Cell);
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(cell) = self.current.next() {
                return Some((key(&cell), cell));
            }
            self.current = self.blocks.next()?.into_iter();
        }
    }
}
impl IntoIterator for CellStore {
    type Item = (Key, Cell);
    type IntoIter = IntoCells;
    fn into_iter(self) -> Self::IntoIter {
        IntoCells {
            blocks: self.blocks.into_values(),
            current: Vec::new().into_iter(),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::{CellAddress, CellValue, StyleId};

    fn cell(row: u32, column: u32) -> Cell {
        Cell {
            address: CellAddress::new(row, column).unwrap(),
            value: CellValue::Number(f64::from(row)),
            style: StyleId::new(0),
        }
    }

    #[test]
    fn appending_rows_grows_blocks_like_single_inserts() {
        for width in [1, 3, 10, 511, 512, 513, 1300] {
            let (mut rows, mut single) = (CellStore::default(), CellStore::default());
            for row in 0..7 {
                let before = rows.storage_bytes();
                let (growth, _) = rows.append_growth(width as usize);
                rows.append_sorted((0..width).map(|column| cell(row, column)));
                assert_eq!(rows.storage_bytes() - before, growth, "width {width}");
                for column in 0..width {
                    single.insert((row, column), cell(row, column));
                }
            }
            assert_eq!(rows.len, single.len);
            assert_eq!(rows.slots, single.slots);
            assert_eq!(rows.last, single.last);
            assert_eq!(
                (rows.tail_len, rows.tail_capacity),
                (single.tail_len, single.tail_capacity)
            );
            let capacities = |store: &CellStore| {
                store
                    .blocks
                    .iter()
                    .map(|(first, block)| (*first, block.len(), block.capacity()))
                    .collect::<Vec<_>>()
            };
            assert_eq!(capacities(&rows), capacities(&single), "width {width}");
        }
    }
}
