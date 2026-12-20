//! Formula calculation before saving.
use super::LoadedWorkbook;
use crabxl_calc::{CalcOptions, CalcStats, Calculation, Iteration};
use crabxl_core::{Cell, CellAddress, CellValue, Result};
use std::{
    collections::HashMap,
    io::{Read, Seek},
};

impl<R: Read + Seek> LoadedWorkbook<R> {
    /// Calculate every formula and store each result as its cached value, so
    /// readers that do not calculate see current results. A formula without
    /// a result, such as a dynamic array formula, loses its old cached value.
    /// A legacy array formula also stores its results in the other cells of
    /// its range.
    ///
    /// Call this right before saving: the next save keeps the new cached
    /// values, and edits made in between leave them out of date.
    /// Excel still recalculates the workbook when it opens it.
    ///
    /// Circular references are calculated iteratively when the workbook's
    /// calculation properties turn iteration on.
    pub fn calculate(&mut self) -> Result<CalcStats> {
        let iteration = self
            .workbook_features()?
            .calculation
            .as_ref()
            .and_then(Iteration::from_calc_properties);
        self.calculate_with(&CalcOptions::new(crate::max_threads()).with_iteration(iteration))
    }

    /// Calculate as [`calculate`](Self::calculate) does, with these options
    /// instead of the workbook's calculation properties.
    pub fn calculate_with(&mut self, options: &CalcOptions) -> Result<CalcStats> {
        let mut stats = CalcStats::default();
        if self.options.read.data_only {
            return Ok(stats);
        }
        let mut calculation = Calculation::with_options(self.bank.epoch(), options);
        let mut formulas: HashMap<(usize, CellAddress), CellValue> = HashMap::new();
        let mut add = |calculation: &mut Calculation, position: usize, cell: &Cell| {
            if matches!(cell.value.unannotated(), CellValue::Formula(_)) {
                formulas.insert((position, cell.address), cell.value.clone());
            }
            calculation.add_cell(position, cell)
        };
        for index in 0..self.sheets.len() {
            #[cfg(not(target_arch = "wasm32"))]
            if self.sheets[index].created_spool.is_some() {
                self.materialize_created_spool(index)?;
            }
            let sheet = &self.sheets[index];
            // The source name finds the sheet's stored cells; formulas use the
            // current name, which differs for added and renamed sheets.
            let (id, source) = (sheet.id, sheet.name.clone());
            let position = calculation.add_sheet(self.bank.sheet(id)?.name())?;
            if sheet.kind != crate::SheetKind::Worksheet {
                continue;
            }
            if sheet.loaded || sheet.original.is_none() {
                for cell in self.bank.sheet(id)?.cells() {
                    add(&mut calculation, position, cell)?;
                }
            } else {
                // Pending edits replace the source cells at their addresses.
                let pending: HashMap<CellAddress, Cell> = self
                    .editor
                    .pending_cells(&source)
                    .map(|cell| (cell.address, cell.clone()))
                    .collect();
                let maximum = self
                    .allowance
                    .retained_data_bytes
                    .min(self.options.workbook.max_bytes);
                let retained = self
                    .bank
                    .charged_bytes()
                    .saturating_add(self.mapping_bytes())
                    .saturating_add(self.package_extra_bytes());
                let mut read = self.options.read.clone();
                // Cell metadata tells dynamic array formulas from legacy ones.
                read.cell_metadata_policy =
                    crabxl_core::CellMetadataReadPolicy::RetainAllReferences;
                let mut rows = self.editor.book.rows_with_catalog_allowance(
                    &source,
                    read,
                    Some(maximum),
                    self.bank.style_catalog(),
                    retained,
                    false,
                )?;
                while let Some(row) = rows.next_row()? {
                    for cell in &row.cells {
                        if !pending.contains_key(&cell.address) {
                            add(&mut calculation, position, cell)?;
                        }
                    }
                }
                drop(rows);
                for cell in pending.values() {
                    add(&mut calculation, position, cell)?;
                }
            }
            for table in &self.sheet_features(id)?.tables {
                calculation.add_table(position, table)?;
            }
        }
        for name in &self.workbook_features()?.defined_names {
            calculation.add_name(name);
        }
        let mut results = Vec::with_capacity(formulas.len());
        calculation.run(|position, address, value| {
            results.push((position, address, value));
            Ok(())
        })?;
        let ids: Vec<_> = self.sheets.iter().map(|sheet| sheet.id).collect();
        for (position, address, cached) in results {
            let Some(mut value) = formulas.remove(&(position, address)) else {
                // A cell an array formula fills.
                let value = cached.unwrap_or(CellValue::Empty);
                self.edit_value(ids[position], address, value, true)?;
                continue;
            };
            let CellValue::Formula(formula) = value.unannotated_mut() else {
                continue;
            };
            if cached.is_some() {
                stats.calculated += 1;
            } else {
                stats.skipped += 1;
            }
            formula.set_cached(cached)?;
            self.edit_value(ids[position], address, value, false)?;
        }
        self.editor.keep_model_caches = true;
        Ok(stats)
    }
}
