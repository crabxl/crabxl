// SPDX-License-Identifier: MIT
// Cell stream/value decoding adapted from calamine, Copyright 2016-2026 Johann Tuffe.
// Source provenance and changes: third_party/ports.json.

//! Rows operations.
use super::*;

pub(super) trait RowSink {
    fn begin(&mut self, index: RowIndex);
    fn clear(&mut self);
    fn len(&self) -> usize;
    fn buffer_capacity(&self) -> Option<usize>;
    fn reserve(&mut self, capacity: usize) -> Result<usize>;
    fn push<R: Read + Seek>(&mut self, rows: &mut Rows<'_, R>, cell: Cell) -> Result<()>;
    fn take_cells<R: Read + Seek>(
        &mut self,
        rows: &mut Rows<'_, R>,
        cells: Vec<Cell>,
    ) -> Result<()>;
}

impl RowSink for Row {
    fn begin(&mut self, index: RowIndex) {
        self.index = index;
    }
    fn clear(&mut self) {
        self.cells.clear();
    }
    fn len(&self) -> usize {
        self.cells.len()
    }
    fn buffer_capacity(&self) -> Option<usize> {
        Some(self.cells.capacity())
    }
    fn reserve(&mut self, capacity: usize) -> Result<usize> {
        self.cells
            .try_reserve_exact(capacity - self.cells.len())
            .map_err(|e| {
                Error::caused_by(ErrorKind::LimitExceeded, "Cannot allocate row buffer", e)
            })?;
        Ok(self.cells.capacity())
    }
    fn push<R: Read + Seek>(&mut self, _: &mut Rows<'_, R>, cell: Cell) -> Result<()> {
        self.cells.push(cell);
        Ok(())
    }
    fn take_cells<R: Read + Seek>(&mut self, _: &mut Rows<'_, R>, cells: Vec<Cell>) -> Result<()> {
        self.cells = cells;
        Ok(())
    }
}

struct CallbackRow<'a, F> {
    index: RowIndex,
    len: usize,
    on_cell: &'a mut F,
}

impl<F: FnMut(Cell)> RowSink for CallbackRow<'_, F> {
    fn begin(&mut self, index: RowIndex) {
        self.index = index;
    }
    fn clear(&mut self) {
        self.len = 0;
    }
    fn len(&self) -> usize {
        self.len
    }
    fn buffer_capacity(&self) -> Option<usize> {
        None
    }
    fn reserve(&mut self, _: usize) -> Result<usize> {
        Ok(self.len + 1)
    }
    fn push<R: Read + Seek>(&mut self, _: &mut Rows<'_, R>, cell: Cell) -> Result<()> {
        (self.on_cell)(cell);
        self.len += 1;
        Ok(())
    }
    fn take_cells<R: Read + Seek>(&mut self, _: &mut Rows<'_, R>, cells: Vec<Cell>) -> Result<()> {
        for cell in cells {
            (self.on_cell)(cell);
            self.len += 1;
        }
        Ok(())
    }
}

struct WorksheetRow<'a> {
    sheet: &'a mut crabxl_core::Worksheet,
    len: usize,
    retained: usize,
}

impl RowSink for WorksheetRow<'_> {
    fn begin(&mut self, _: RowIndex) {}
    fn clear(&mut self) {
        self.len = 0;
    }
    fn len(&self) -> usize {
        self.len
    }
    fn buffer_capacity(&self) -> Option<usize> {
        None
    }
    fn reserve(&mut self, _: usize) -> Result<usize> {
        Ok(self.len + 1)
    }
    fn push<R: Read + Seek>(&mut self, rows: &mut Rows<'_, R>, cell: Cell) -> Result<()> {
        let retained = self.retained;
        self.sheet.set_with_charge_check(cell, |peak| {
            rows.check_worksheet_peak(retained.saturating_add(peak))
        })?;
        if let Some(pool) = &mut rows.aggregate {
            pool.retained_bytes = retained.saturating_add(self.sheet.charged_bytes());
        }
        self.len += 1;
        Ok(())
    }
    fn take_cells<R: Read + Seek>(
        &mut self,
        rows: &mut Rows<'_, R>,
        cells: Vec<Cell>,
    ) -> Result<()> {
        for cell in cells {
            self.push(rows, cell)?;
        }
        Ok(())
    }
}

impl<'a, R: Read + Seek> Rows<'a, R> {
    pub(crate) fn read_into_worksheet(
        &mut self,
        sheet: &mut crabxl_core::Worksheet,
        retained: usize,
    ) -> Result<()> {
        debug_assert!(self.options.rows.is_none() && self.options.columns.is_none());
        let mut row = WorksheetRow {
            sheet,
            len: 0,
            retained,
        };
        self.set_aggregate_retained(retained.saturating_add(row.sheet.charged_bytes()))?;
        self.refresh_worksheet_ceiling();
        while self
            .read_row_impl(&mut row)
            .map_err(|error| error.with_part(self.xml.part()))?
        {
            if let Some(dimension) = self.row_dimension().cloned() {
                self.refresh_worksheet_ceiling();
                let allowance = self.worksheet_ceiling.saturating_sub(retained);
                if let Err(error) = row
                    .sheet
                    .set_row_dimension_with_allowance(dimension.clone(), allowance)
                {
                    let next_slot = row
                        .sheet
                        .charged_bytes()
                        .saturating_add(size_of::<crabxl_core::RowDimension>());
                    if error.kind() != ErrorKind::MemoryBudgetExceeded || next_slot <= allowance {
                        return Err(error);
                    }
                    self.check_worksheet_peak(retained.saturating_add(next_slot))?;
                    row.sheet.set_row_dimension_with_allowance(
                        dimension,
                        self.worksheet_ceiling.saturating_sub(retained),
                    )?;
                }
                self.set_aggregate_retained(retained.saturating_add(row.sheet.charged_bytes()))?;
                self.refresh_worksheet_ceiling();
            }
            if let Some(index) = self.last_row {
                row.sheet.extend_row_extent(index.get() + 1)?;
            }
            row.clear();
            self.row_payload_bytes = 0;
        }
        Ok(())
    }

    /// Stream cells of the next row directly to `on_cell` without buffering
    /// them in an intermediate `Row` vector.
    ///
    /// Returns `Ok(Some(row_index))` for a decoded row, or `Ok(None)` at EOF.
    pub fn read_row_with(&mut self, mut on_cell: impl FnMut(Cell)) -> Result<Option<RowIndex>> {
        if let Some(pending) = self.pending.take() {
            let index = pending.index;
            for cell in pending.cells {
                on_cell(cell);
            }
            return Ok(Some(index));
        }
        if self.exhausted {
            return Ok(None);
        }
        if self.options.stop_after_last_row
            && self
                .options
                .rows
                .as_ref()
                .is_some_and(|range| self.last_row.is_some_and(|last| last >= *range.end()))
        {
            self.exhausted = true;
            return Ok(None);
        }
        let mut sink = CallbackRow {
            index: RowIndex::new(0)?,
            len: 0,
            on_cell: &mut on_cell,
        };
        let result = self
            .read_row_impl(&mut sink)
            .map_err(|error| error.with_part(self.xml.part()));
        match result {
            Ok(true) => Ok(Some(sink.index)),
            Ok(false) => Ok(None),
            Err(error) => {
                self.exhausted = true;
                Err(error)
            }
        }
    }

    /// Fill a caller-owned sparse row buffer, retaining its allocation for reuse.
    ///
    /// Returns false at EOF. On error, clears partial cells and terminates the
    /// stream; a caller may start another reader from the workbook afterwards.
    pub fn read_row_into(&mut self, row: &mut Row) -> Result<bool> {
        if self.parallel.is_some() && !row.cells.is_empty() {
            self.discard.push(std::mem::take(&mut row.cells));
            if self.discard.len() >= 64 {
                crate::pool::drop_on_worker(std::mem::take(&mut self.discard));
            }
        }
        row.cells.clear();
        self.row_payload_bytes = 0;
        if let Some(pending) = self.pending.take() {
            *row = pending;
            return Ok(true);
        }
        if self.exhausted {
            return Ok(false);
        }
        if self.options.stop_after_last_row
            && self
                .options
                .rows
                .as_ref()
                .is_some_and(|range| self.last_row.is_some_and(|last| last >= *range.end()))
        {
            self.exhausted = true;
            return Ok(false);
        }
        let result = self
            .read_row_impl(row)
            .map_err(|error| error.with_part(self.xml.part()));
        if result.is_err() {
            self.exhausted = true;
            row.cells.clear();
        }
        result
    }

    /// Read the next owned row, or None after the stream is exhausted.
    pub fn next_row(&mut self) -> Result<Option<Row>> {
        let mut row = Row::new(RowIndex::new(0)?);
        self.read_row_into(&mut row)
            .map(|present| present.then_some(row))
    }

    /// Read an owned batch bounded by row count and estimated allocation bytes.
    ///
    /// At most one additional bounded row is retained as lookahead if it does
    /// not fit this batch. A single row larger than the batch budget is an error.
    pub fn read_batch(&mut self) -> Result<Option<RowBatch>> {
        let previous = self
            .aggregate
            .as_ref()
            .map_or(0, |pool| pool.retained_bytes);
        let result = self.read_batch_impl();
        if let Some(pool) = &mut self.aggregate {
            pool.retained_bytes = previous;
        }
        result
    }
    pub(super) fn read_batch_impl(&mut self) -> Result<Option<RowBatch>> {
        let maximum = self
            .limits
            .max_batch_bytes
            .min(self.available_retained_bytes()?);
        let outer = maximum
            .checked_sub(size_of::<RowBatch>())
            .ok_or_else(|| self.limit("Batch byte limit is too small"))?;
        let row_slots = if self.aggregate.is_some() {
            size_of::<Row>().saturating_add(16 * size_of::<Cell>())
        } else {
            size_of::<Row>()
        };
        let capacity = self.limits.max_batch_rows.min(outer / row_slots);
        if capacity == 0 {
            return Err(self.limit("Batch byte limit is too small"));
        }
        self.set_aggregate_retained(
            size_of::<RowBatch>().saturating_add(capacity.saturating_mul(size_of::<Row>())),
        )?;
        let mut batch = RowBatch { rows: Vec::new() };
        batch.rows.try_reserve_exact(capacity).map_err(|e| {
            Error::caused_by(ErrorKind::LimitExceeded, "Cannot allocate batch", e)
                .with_part(self.xml.part())
        })?;
        let mut bytes = batch.memory_bytes();
        self.set_aggregate_retained(bytes)?;
        while batch.rows.len() < capacity {
            let Some(mut row) = self.next_row()? else {
                break;
            };
            let limit = maximum.min(self.available_retained_bytes()?);
            let mut cell_bytes = row.memory_bytes() - size_of::<Row>();
            let capacity = row.cells.capacity();
            if bytes.saturating_add(cell_bytes) > limit
                && capacity > row.cells.len()
                && bytes
                    .saturating_add(cell_bytes - (capacity - row.cells.len()) * size_of::<Cell>())
                    <= limit
            {
                row.cells.shrink_to_fit();
                cell_bytes -= (capacity - row.cells.capacity()) * size_of::<Cell>();
            }
            if bytes.saturating_add(cell_bytes) > limit {
                if batch.rows.is_empty() {
                    self.exhausted = true;
                    return Err(self.limit("A row exceeds the batch byte limit"));
                }
                self.pending = Some(row);
                break;
            }
            bytes += cell_bytes;
            self.set_aggregate_retained(bytes)?;
            batch.rows.push(row);
        }
        Ok((!batch.rows.is_empty()).then_some(batch))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crabxl_core::{DateEpoch, EditLimits, Worksheet};
    use std::io::{Cursor, Write};

    #[test]
    fn direct_row_checks_a_formula_against_earlier_cell_storage()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("sheet.xml", zip::write::SimpleFileOptions::default())?;
        zip.write_all(br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>1</v></c><c r="B1"><f t="shared" si="0" ref="B1:B2">A1+1</f><v>2</v></c></row></sheetData></worksheet>"#)?;
        let mut archive = zip::ZipArchive::new(zip.finish()?)?;
        let input = archive.by_name("sheet.xml")?;
        let mut rows = Rows::new(
            BufReader::new(crate::package::part_stream::PartStream::from_zip(input)),
            "sheet.xml".into(),
            ResourceLimits::default(),
            ReadOptions::default(),
            None,
            None,
            DateEpoch::Windows1900,
        )?;
        let mut sheet = Worksheet::new("Sheet", EditLimits::default())?;
        let have = sheet.charged_bytes();
        let mut probe = Worksheet::new("Sheet", EditLimits::default())?;
        probe.set(Cell {
            address: CellAddress::new(0, 0)?,
            value: CellValue::Integer(1),
            style: crabxl_core::StyleId::new(0),
        })?;
        let index = crabxl_core::SharedFormulaIndex::from(0);
        let formula = rows.shared_formulas.required_bytes(&index, "A1+1".len());
        let pool_bytes = probe.charged_bytes() + formula - 1;
        assert!(pool_bytes - have >= formula);
        rows.aggregate = Some(crate::aggregate::ReadPool {
            fixed_bytes: 0,
            pool_bytes,
            retained_bytes: 0,
        });
        let error = rows
            .read_into_worksheet(&mut sheet, 0)
            .err()
            .ok_or("joint cap")?;
        assert_eq!(error.kind(), ErrorKind::MemoryBudgetExceeded);
        assert_eq!(sheet.len(), 1);
        assert_eq!(rows.shared_formula_stats().accounted_bytes, 0);
        Ok(())
    }
}
