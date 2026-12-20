//! Companion created-sheet spools for an owned [`crabxl_core::Workbook`].
//!
//! Callers that hold a plain [`crabxl_core::Workbook`] (such as language
//! bindings) can keep a [`CreatedSpools`] alongside it to stream sequential row
//! appends into bounded compressed spools instead of materializing a full
//! `CellStore`. Before any model read or random-access edit on a spooled sheet,
//! call [`CreatedSpools::materialize`]; on save, pass the spools to
//! [`crate::WorkbookWriter::write_workbook_with_spools`] to copy untouched
//! spools straight into the output ZIP without decoding.

#[cfg(not(target_arch = "wasm32"))]
use crate::loaded::created_spool::{CreatedSheetSpool, CreatedSpoolArchive};
use crate::{
    RowCells,
    encode::{StyleContext, ValueEncoding},
};
use crabxl_core::{
    CellMetadataReadPolicy, CellValue, DateKind, EditLimits, Error, ErrorKind, ReadOptions,
    ResourceLimits, Result, RowIndex, SheetId, StyleId, TemporalStyleIds, Workbook, Worksheet,
};
use std::{collections::HashMap, path::PathBuf};

/// Bounded append-only compressed spools held alongside an owned [`Workbook`].
///
/// Each entry corresponds to one [`SheetId`] whose rows were appended in order
/// and have not yet been materialized into the companion [`Workbook`].
///
/// # Structural operations
///
/// - **Sheet removal**: call [`Self::remove`] when removing a sheet from the
///   companion [`Workbook`] so its spool is dropped and no longer counted in
///   [`Self::retained_bytes`].
/// - **Sheet rename and reorder**: safe while spooled because spools are keyed
///   by stable [`SheetId`] and do not store sheet names or display positions.
/// - **Other reads or edits**: call [`Self::materialize`] before inspecting or
///   mutating cells, dimensions, merges, hyperlinks, views, print settings, or
///   features on a spooled sheet.
pub struct CreatedSpools {
    #[cfg(not(target_arch = "wasm32"))]
    spools: HashMap<SheetId, CreatedSheetSpool>,
    temp_directory: Option<PathBuf>,
    limits: ResourceLimits,
    max_cells: usize,
    sheet_max_cells: usize,
}

impl Default for CreatedSpools {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for CreatedSpools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        #[cfg(not(target_arch = "wasm32"))]
        let spooled_sheets = self.spools.len();
        #[cfg(target_arch = "wasm32")]
        let spooled_sheets = 0usize;
        f.debug_struct("CreatedSpools")
            .field("spooled_sheets", &spooled_sheets)
            .field("temp_directory", &self.temp_directory)
            .finish()
    }
}

impl CreatedSpools {
    /// Create an empty spool set with default resource limits and the system
    /// temporary directory.
    pub fn new() -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            spools: HashMap::new(),
            temp_directory: None,
            limits: ResourceLimits::default(),
            max_cells: usize::MAX,
            sheet_max_cells: usize::MAX,
        }
    }

    /// Create an empty spool set with an explicit temporary directory and
    /// resource limits.
    pub fn with_options(temp_directory: Option<PathBuf>, limits: ResourceLimits) -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            spools: HashMap::new(),
            temp_directory,
            limits,
            max_cells: usize::MAX,
            sheet_max_cells: usize::MAX,
        }
    }

    /// Set a workbook-wide maximum cell count enforced across materialized and
    /// spooled sheets during appends.
    pub fn with_max_cells(mut self, max_cells: usize) -> Self {
        self.max_cells = max_cells;
        self
    }

    /// Set a per-sheet maximum cell count enforced during spool appends.
    pub fn with_sheet_max_cells(mut self, sheet_max_cells: usize) -> Self {
        self.sheet_max_cells = sheet_max_cells;
        self
    }

    /// Return `true` if `id` currently has an unmaterialized spool.
    pub fn is_spooled(&self, id: SheetId) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.spools.contains_key(&id)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = id;
            false
        }
    }

    /// Return `true` if no sheets are currently spooled.
    pub fn is_empty(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.spools.is_empty()
        }
        #[cfg(target_arch = "wasm32")]
        {
            true
        }
    }

    /// Return the number of spooled rows for `id`, or `None` if `id` is not
    /// spooled.
    pub fn row_count(&self, id: SheetId) -> Option<u32> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.spools.get(&id).map(CreatedSheetSpool::next_row)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = id;
            None
        }
    }

    /// Return the number of spooled non-empty cells for `id`, or `None` if `id`
    /// is not spooled.
    pub fn cell_count(&self, id: SheetId) -> Option<usize> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.spools.get(&id).map(CreatedSheetSpool::cell_count)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = id;
            None
        }
    }

    /// Approximate in-memory bytes retained by all active spools (excluding
    /// data spilled to temporary files on disk).
    pub fn retained_bytes(&self) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.spools
                .values()
                .map(CreatedSheetSpool::retained_bytes)
                .fold(0usize, usize::saturating_add)
        }
        #[cfg(target_arch = "wasm32")]
        {
            0
        }
    }

    /// Drop any spool held for a removed sheet.
    pub fn remove(&mut self, id: SheetId) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.spools.remove(&id);
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = id;
        }
    }

    /// Materialize the spool for `id` into `workbook`.
    ///
    /// If `id` is not spooled this is a no-op. On failure the spool is restored
    /// untouched so no data is lost.
    pub fn materialize(&mut self, workbook: &mut Workbook, id: SheetId) -> Result<()> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Some(mut spool) = self.spools.remove(&id) else {
                return Ok(());
            };
            let result = (|| -> Result<()> {
                let existing = workbook.sheet(id)?;
                let limits = EditLimits {
                    max_bytes: workbook
                        .remaining_bytes()
                        .min(self.limits.max_materialized_bytes),
                    max_cells: self
                        .sheet_max_cells
                        .min(self.max_cells.saturating_sub(workbook.cell_count())),
                };
                let mut incoming = Worksheet::new(existing.name(), limits)?;
                incoming.set_visibility(existing.visibility());
                copy_sheet_metadata(existing, &mut incoming)?;
                let read_options = ReadOptions {
                    rich_text: true,
                    inline_rich_text: Some(true),
                    cell_metadata_policy: CellMetadataReadPolicy::RetainAllReferences,
                    ..ReadOptions::default()
                };
                spool.materialize_into(
                    &mut incoming,
                    workbook.style_catalog(),
                    self.limits,
                    read_options,
                )?;
                workbook.replace_sheet(id, incoming)?;
                Ok(())
            })();
            if let Err(error) = result {
                self.spools.insert(id, spool);
                return Err(error);
            }
            Ok(())
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (workbook, id);
            Ok(())
        }
    }

    /// Materialize every currently spooled sheet into `workbook`.
    pub fn materialize_all(&mut self, workbook: &mut Workbook) -> Result<()> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let ids: Vec<SheetId> = self.spools.keys().copied().collect();
            for id in ids {
                self.materialize(workbook, id)?;
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = workbook;
        }
        Ok(())
    }

    /// Append one row of owned cell values to `id`, streaming into a spool when
    /// eligible and falling back to [`Workbook::sheet_mut`] otherwise.
    pub fn append_row(
        &mut self,
        workbook: &mut Workbook,
        id: SheetId,
        values: Vec<CellValue>,
    ) -> Result<RowIndex> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if values.iter().any(|value| {
                !matches!(
                    value,
                    CellValue::Empty
                        | CellValue::Integer(_)
                        | CellValue::Number(_)
                        | CellValue::Boolean(_)
                        | CellValue::Text(_)
                        | CellValue::DateTime(_)
                        | CellValue::Error(_)
                )
            }) {
                self.check_fallback_cell_limits(workbook, id, &values)?;
                self.materialize(workbook, id)?;
                return workbook.sheet_mut(id)?.append(values);
            }
            if self.prepare_for_append(workbook, id)? {
                let mut missing_kinds = [false; 4];
                let mut has_dates = false;
                for value in &values {
                    if let CellValue::DateTime(date) = value {
                        has_dates = true;
                        let kind = date.kind();
                        if self
                            .spools
                            .get(&id)
                            .is_some_and(|spool| spool.date_styles()[kind as usize].is_none())
                        {
                            missing_kinds[kind as usize] = true;
                        }
                    }
                }
                if has_dates && workbook.style_catalog().is_none() {
                    self.materialize(workbook, id)?;
                    return workbook.sheet_mut(id)?.append(values);
                }
                for (index, needed) in missing_kinds.into_iter().enumerate() {
                    if needed {
                        let kind = match index {
                            0 => DateKind::Date,
                            1 => DateKind::DateTime,
                            2 => DateKind::Time,
                            _ => DateKind::Duration,
                        };
                        let style = workbook.temporal_style(kind)?;
                        if let Some(spool) = self.spools.get_mut(&id) {
                            spool.set_date_style(kind, style);
                        }
                    }
                }
                let epoch = workbook.epoch();
                let sheet_max_cells = self.sheet_max_cells;
                let total_cells = self.total_cell_count(workbook);
                let max_model_bytes = self.max_model_bytes_for(workbook, id);
                let limits = self.limits;
                let max_cells = self.max_cells;
                let spool = self.spools.get_mut(&id).ok_or_else(|| {
                    Error::new(
                        ErrorKind::InvalidState,
                        "Created worksheet spool is unavailable",
                    )
                })?;
                let max_new_cells = sheet_max_cells
                    .saturating_sub(spool.cell_count())
                    .min(max_cells.saturating_sub(total_cells));
                let date_styles = *spool.date_styles();
                let encoding = encoding_for(epoch, &date_styles);
                let styles = StyleContext::Catalog(workbook.style_catalog());
                return spool.append_row_with(
                    styles,
                    encoding,
                    limits,
                    max_new_cells,
                    max_model_bytes,
                    |cells| {
                        for value in &values {
                            let style = match value {
                                CellValue::DateTime(date) => {
                                    date_styles[date.kind() as usize].unwrap_or(StyleId::new(0))
                                }
                                _ => StyleId::new(0),
                            };
                            cells.value(value, style)?;
                        }
                        Ok(())
                    },
                );
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.check_fallback_cell_limits(workbook, id, &values)?;
        workbook.sheet_mut(id)?.append(values)
    }

    /// Stream one unstyled row directly into `id`'s spool via `RowCells`.
    ///
    /// Returns `Ok(Some(row))` when the row was spooled directly, or `Ok(None)`
    /// when `id` is not eligible for spooling (for example, after materialization
    /// or after an earlier save finalized the spool). When `Ok(None)` is
    /// returned, any existing spool for `id` has already been materialized into
    /// `workbook`, so the caller can append directly to `workbook.sheet_mut(id)`.
    ///
    /// `f` may be called more than once if it reports a missing default date
    /// style through the `missing` out-parameter. Nothing from a failed attempt
    /// is committed.
    pub fn append_row_with<F>(
        &mut self,
        workbook: &mut Workbook,
        id: SheetId,
        mut f: F,
    ) -> Result<Option<RowIndex>>
    where
        F: FnMut(
            &mut RowCells<'_>,
            u32,
            &[Option<StyleId>; 4],
            &mut Option<DateKind>,
        ) -> Result<()>,
    {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if !self.prepare_for_append(workbook, id)? {
                return Ok(None);
            }
            for _ in 0..5 {
                let epoch = workbook.epoch();
                let sheet_max_cells = self.sheet_max_cells;
                let total_cells = self.total_cell_count(workbook);
                let max_model_bytes = self.max_model_bytes_for(workbook, id);
                let limits = self.limits;
                let max_cells = self.max_cells;
                let spool = self.spools.get_mut(&id).ok_or_else(|| {
                    Error::new(
                        ErrorKind::InvalidState,
                        "Created worksheet spool is unavailable",
                    )
                })?;
                let max_new_cells = sheet_max_cells
                    .saturating_sub(spool.cell_count())
                    .min(max_cells.saturating_sub(total_cells));
                let row_number = spool.next_row();
                let date_styles = *spool.date_styles();
                let encoding = encoding_for(epoch, &date_styles);
                let styles = StyleContext::Catalog(workbook.style_catalog());
                let mut missing = None;
                let result = spool.append_row_with(
                    styles,
                    encoding,
                    limits,
                    max_new_cells,
                    max_model_bytes,
                    |cells| f(cells, row_number, &date_styles, &mut missing),
                );
                match result {
                    Ok(row) => return Ok(Some(row)),
                    Err(error) => {
                        if let Some(kind) = missing {
                            if workbook.style_catalog().is_none() {
                                self.materialize(workbook, id)?;
                                return Ok(None);
                            }
                            let style = workbook.temporal_style(kind)?;
                            if let Some(spool) = self.spools.get_mut(&id) {
                                spool.set_date_style(kind, style);
                            }
                            continue;
                        }
                        return Err(error);
                    }
                }
            }
            Err(Error::new(
                ErrorKind::InvalidState,
                "Date style registration did not converge",
            ))
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (workbook, id, &mut f);
            Ok(None)
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn check_fallback_cell_limits(
        &self,
        workbook: &Workbook,
        id: SheetId,
        values: &[CellValue],
    ) -> Result<()> {
        let row_cells = values
            .iter()
            .filter(|value| !matches!(value, CellValue::Empty))
            .count();
        let sheet_cells = self.spools.get(&id).map_or_else(
            || workbook.sheet(id).map(Worksheet::len),
            |s| Ok(s.cell_count()),
        )?;
        let total_cells = self.total_cell_count(workbook);
        let max_new = self
            .sheet_max_cells
            .saturating_sub(sheet_cells)
            .min(self.max_cells.saturating_sub(total_cells));
        if row_cells > max_new {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "Worksheet cell limit exceeded",
            ));
        }
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn total_cell_count(&self, workbook: &Workbook) -> usize {
        self.spools
            .values()
            .map(CreatedSheetSpool::cell_count)
            .fold(workbook.cell_count(), usize::saturating_add)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn max_model_bytes_for(&self, workbook: &Workbook, id: SheetId) -> usize {
        let other_model_bytes = self
            .spools
            .iter()
            .filter(|(other_id, _)| **other_id != id)
            .map(|(_, spool)| spool.estimated_model_bytes())
            .fold(0usize, usize::saturating_add);
        workbook
            .remaining_bytes()
            .min(self.limits.max_materialized_bytes)
            .saturating_sub(other_model_bytes)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn prepare_for_append(&mut self, workbook: &mut Workbook, id: SheetId) -> Result<bool> {
        let sheet = workbook.sheet(id)?;
        let eligible = is_sheet_eligible(sheet);
        let epoch = workbook.epoch();
        if let Some(spool) = self.spools.get_mut(&id) {
            if !eligible || !spool.is_open() {
                self.materialize(workbook, id)?;
                return Ok(false);
            }
            if spool.epoch() != epoch {
                if spool.has_dates() {
                    self.materialize(workbook, id)?;
                    return Ok(false);
                }
                spool.set_epoch(epoch);
            }
            return Ok(true);
        }
        if !eligible {
            return Ok(false);
        }
        if self.limits.max_materialized_bytes < 4 * 1024 * 1024 {
            return Ok(false);
        }
        let spool = CreatedSheetSpool::start(self.temp_directory.as_deref(), epoch)?;
        self.spools.insert(id, spool);
        Ok(true)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn spool_mut(&mut self, id: SheetId) -> Option<&mut CreatedSheetSpool> {
        self.spools.get_mut(&id)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn is_sheet_save_eligible(
        spool: &CreatedSheetSpool,
        sheet: &Worksheet,
        epoch: crabxl_core::DateEpoch,
        target_level: u8,
        iso_dates: bool,
        max_sheet_bytes: u64,
    ) -> bool {
        spool.level() == target_level
            && (!spool.has_dates() || (spool.epoch() == epoch && !iso_dates))
            && is_sheet_eligible(sheet)
            && spool.uncompressed() <= max_sheet_bytes
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn finalized_archive(
        spool: &mut CreatedSheetSpool,
    ) -> Result<(CreatedSpoolArchive<'_>, u64)> {
        spool.finalize()?;
        spool.finalized_archive()
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn encoding_for(
    epoch: crabxl_core::DateEpoch,
    date_styles: &[Option<StyleId>; 4],
) -> ValueEncoding {
    ValueEncoding {
        epoch,
        iso_dates: false,
        non_finite: crate::NonFiniteWritePolicy::Reject,
        formula_attributes: crate::FormulaWritePolicy::default(),
        date_styles: TemporalStyleIds {
            date: date_styles[DateKind::Date as usize].unwrap_or(StyleId::new(0)),
            datetime: date_styles[DateKind::DateTime as usize].unwrap_or(StyleId::new(0)),
            time: date_styles[DateKind::Time as usize].unwrap_or(StyleId::new(0)),
            duration: date_styles[DateKind::Duration as usize].unwrap_or(StyleId::new(0)),
        },
        invalidate_caches: false,
        metadata_counts: None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn is_sheet_eligible(sheet: &Worksheet) -> bool {
    sheet.is_empty()
        && sheet.row_extent() == 0
        && sheet.hyperlinks().is_empty()
        && sheet.merged_ranges().ranges().is_empty()
        && sheet.dimensions().rows().is_empty()
        && sheet.dimensions().columns().is_empty()
        && sheet.sheet_views().is_none()
        && sheet.print_settings().is_none()
        && sheet.features().is_none()
}

#[cfg(not(target_arch = "wasm32"))]
fn copy_sheet_metadata(from: &Worksheet, to: &mut Worksheet) -> Result<()> {
    if !from.hyperlinks().is_empty() {
        to.set_hyperlinks(from.hyperlinks().clone())?;
    }
    if !from.merged_ranges().ranges().is_empty() {
        to.set_merged_ranges(from.merged_ranges().clone())?;
    }
    if !from.dimensions().rows().is_empty() || !from.dimensions().columns().is_empty() {
        to.set_dimensions(from.dimensions().clone())?;
    }
    if let Some(views) = from.sheet_views() {
        to.set_sheet_views(Some(views.clone()))?;
    }
    if let Some(print) = from.print_settings() {
        to.set_print_settings(Some(print.clone()))?;
    }
    if let Some(features) = from.features() {
        to.set_features(Some(features.clone()))?;
    }
    Ok(())
}
