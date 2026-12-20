//! Values operations for the canonical LoadedWorkbook owner.
use super::*;

impl<R: Read + Seek> LoadedWorkbook<R> {
    /// Append a complete scalar/formula row after actual source/pending extent.
    /// The selected sheet materializes once; advertised dimensions do not choose
    /// the append position. Validate all values and joint model/overlay/scratch
    /// allowances before committing either representation. Temporal rows use
    /// the canonical model and register their workbook-local number formats.
    pub fn append(&mut self, id: SheetId, values: Vec<CellValue>) -> Result<RowIndex> {
        let values = match self.append_streamed(id, values)? {
            Ok(row) => return Ok(row),
            Err(values) => values,
        };
        #[cfg(not(target_arch = "wasm32"))]
        self.materialize_created_spool_by_id(id)?;
        if values.iter().any(|value| value.temporal_value().is_some()) {
            let created_ready = self.editor.styles_are_dirty()
                && self.bank.style_catalog().is_some()
                && !self.editor.book.has_shared_strings()
                && self
                    .sheets
                    .iter()
                    .find(|source| source.id == id)
                    .is_some_and(|source| {
                        source.kind == crate::SheetKind::Worksheet && source.original.is_none() && {
                            #[cfg(not(target_arch = "wasm32"))]
                            {
                                source.created_spool.is_none()
                            }
                            #[cfg(target_arch = "wasm32")]
                            {
                                true
                            }
                        }
                    });
            if created_ready {
                let row = self.bank.sheet_mut(id)?.append(values)?;
                self.editor.created_values_dirty(id);
                self.editor.styles_changed();
                return Ok(row);
            }
            self.prepare_style_edit()?;
            self.sheet(id)?;
            let row = self.edit_structure_when(id, |sheet| sheet.append(values), |_| true)?;
            self.editor.styles_changed();
            return Ok(row);
        }
        self.editor.model_font_count = self.bank.style_catalog().map(|catalog| catalog.fonts.len());
        self.sheet(id)?;
        let source = self
            .sheets
            .iter()
            .find(|source| source.id == id)
            .ok_or_else(|| Error::new(ErrorKind::SheetNotFound, "Unknown loaded sheet identity"))?;
        if source.original.is_none() || self.editor.model_is_dirty(&source.name) {
            let created = source.original.is_none();
            let row = RowIndex::new(self.bank.sheet(id)?.row_extent())?;
            for (column, value) in values.iter().enumerate() {
                let address = CellAddress::new(row.get(), column as u32)?;
                if created {
                    self.editor.validate_created_value(address, value)?;
                } else {
                    self.editor.prepare_value(&source.name, address, value)?;
                }
            }
            let result = self.bank.sheet_mut(id)?.append(values);
            if created && result.is_ok() {
                self.editor.created_values_dirty(id);
            }
            if !created || self.editor.book.has_shared_strings() {
                self.rebalance()?;
            }
            return result;
        }
        let sheet = self.bank.sheet(id)?;
        let row = RowIndex::new(sheet.row_extent())?;
        let increase = sheet
            .preflight_append(&values)?
            .saturating_sub(sheet.charged_bytes());
        let source = self
            .sheets
            .iter()
            .find(|sheet| sheet.id == id)
            .ok_or_else(|| Error::new(ErrorKind::SheetNotFound, "Unknown loaded sheet identity"))?;
        let maximum = self
            .allowance
            .retained_data_bytes
            .min(self.options.workbook.max_bytes);
        let planning_bytes = values
            .len()
            .saturating_mul(std::mem::size_of::<crate::editor::PatchPlan>());
        let planning_retained = self
            .mapping_bytes()
            .saturating_add(self.package_extra_bytes())
            .saturating_add(self.bank.charged_bytes())
            .saturating_add(planning_bytes);
        self.editor
            .book
            .rebalance_strings_for_retained(planning_retained, maximum)?;
        let scratch_allowance = maximum.saturating_sub(self.managed_retained_bytes());
        let plan = self
            .editor
            .prepare_row(&source.name, row, &values, scratch_allowance, false)?;
        let package = self
            .package_extra_bytes()
            .saturating_sub(self.editor.patch_bytes())
            .saturating_add(plan.bytes);
        let scratch = plan.scratch_bytes.saturating_add(
            values
                .len()
                .saturating_mul(std::mem::size_of::<CellValue>()),
        );
        let retained = self
            .mapping_bytes()
            .saturating_add(package)
            .saturating_add(self.bank.charged_bytes())
            .saturating_add(increase)
            .saturating_add(scratch);
        self.editor
            .book
            .rebalance_strings_for_retained(retained, maximum)?;
        let available = maximum
            .checked_sub(
                self.mapping_bytes()
                    .saturating_add(package)
                    .saturating_add(self.editor.book.retained_source_bytes())
                    .saturating_add(scratch),
            )
            .ok_or_else(budget)?;
        self.bank.set_memory_allowance(available)?;
        if self.bank.remaining_bytes() < increase {
            self.rebalance()?;
            return Err(budget());
        }
        let result = self.bank.sheet_mut(id)?.append(values.clone());
        if let Err(error) = result {
            self.rebalance()?;
            return Err(error);
        }
        self.editor
            .commit_row(plan, values, |_| crabxl_core::StyleId::new(0));
        self.rebalance()?;
        Ok(row)
    }
    /// Queue a row as inserted cells that save writes after the source rows,
    /// without loading the sheet model. Gives the values back when the sheet
    /// is loaded, has a committed model or has merged cells.
    fn append_streamed(
        &mut self,
        id: SheetId,
        values: Vec<CellValue>,
    ) -> Result<std::result::Result<RowIndex, Vec<CellValue>>> {
        let Some(index) = self.sheets.iter().position(|sheet| sheet.id == id) else {
            return Ok(Err(values));
        };
        let source = &self.sheets[index];
        // An empty row only moves the model's append position, so it needs the model.
        if values.is_empty()
            || source.loaded
            || source.original.is_none()
            || source.kind != crate::SheetKind::Worksheet
            || self.editor.model_is_dirty(&source.name)
        {
            return Ok(Err(values));
        }
        let dates = values.iter().any(|value| value.temporal_value().is_some());
        if dates {
            self.prepare_style_edit()?;
        }
        let scan = match self.sheets[index].append_scan {
            Some(scan) => scan,
            None => {
                let scan = self.scan_append_row(index)?;
                self.sheets[index].append_scan = Some(scan);
                scan
            }
        };
        let Some(extent) = scan else {
            return Ok(Err(values));
        };
        let name = self.sheets[index].name.clone();
        let row = RowIndex::new(extent.max(self.editor.pending_row_extent(&name)))?;
        let mut styles: Vec<(crabxl_core::DateKind, crabxl_core::StyleId)> = Vec::new();
        for value in &values {
            if let Some(date) = value.temporal_value()
                && !styles.iter().any(|(kind, _)| *kind == date.kind())
            {
                let style = self.bank.temporal_style(date.kind());
                if style.is_ok() {
                    self.editor.styles_changed();
                }
                styles.push((date.kind(), style?));
            }
        }
        self.editor.model_font_count = self.bank.style_catalog().map(|catalog| catalog.fonts.len());
        let maximum = self
            .allowance
            .retained_data_bytes
            .min(self.options.workbook.max_bytes);
        let scratch_allowance = maximum.saturating_sub(self.managed_retained_bytes());
        let plan = self
            .editor
            .prepare_row(&name, row, &values, scratch_allowance, true)?;
        let package = self
            .package_extra_bytes()
            .saturating_sub(self.editor.patch_bytes())
            .saturating_add(plan.bytes);
        let retained = self
            .mapping_bytes()
            .saturating_add(package)
            .saturating_add(self.bank.charged_bytes())
            .saturating_add(plan.scratch_bytes);
        self.editor
            .book
            .rebalance_strings_for_retained(retained, maximum)?;
        let available = maximum
            .checked_sub(
                self.mapping_bytes()
                    .saturating_add(package)
                    .saturating_add(self.editor.book.retained_source_bytes())
                    .saturating_add(plan.scratch_bytes),
            )
            .ok_or_else(budget)?;
        self.bank.set_memory_allowance(available)?;
        self.editor.commit_row(plan, values, |value| {
            value
                .temporal_value()
                .and_then(|date| styles.iter().find(|(kind, _)| *kind == date.kind()))
                .map_or(crabxl_core::StyleId::new(0), |(_, style)| *style)
        });
        self.sheets[index].append_scan = Some(Some(row.get() + 1));
        self.rebalance()?;
        Ok(Ok(row))
    }
    /// Read the source rows once to find the append row without keeping cells.
    /// Returns None for sheets with merged cells, whose appends need the model.
    fn scan_append_row(&mut self, index: usize) -> Result<Option<u32>> {
        self.rebalance()?;
        let maximum = self
            .allowance
            .retained_data_bytes
            .min(self.options.workbook.max_bytes);
        let retained = self
            .bank
            .charged_bytes()
            .saturating_add(self.mapping_bytes())
            .saturating_add(self.package_extra_bytes());
        let name = self.sheets[index].name.clone();
        let (extent, merged, checked) = {
            let mut rows = self.editor.book.rows_with_catalog_allowance(
                &name,
                self.options.read.clone(),
                Some(maximum),
                self.bank.style_catalog(),
                retained,
                true,
            )?;
            rows.capture_merges();
            rows.rows_only();
            rows.set_aggregate_retained(retained)?;
            let mut row = Row::new(RowIndex::new(0)?);
            let mut extent = 0;
            while rows.read_row_into(&mut row)? {
                extent = extent.max(row.index.get() + 1);
                row.cells.clear();
            }
            let checked = rows
                .rows_checked()
                .map(|(part, limits)| (part.to_owned(), limits));
            (extent, !rows.take_merge_ranges().is_empty(), checked)
        };
        if let Some((part, limits)) = checked {
            self.editor.rows_checked(part, limits);
        }
        self.rebalance()?;
        Ok((!merged).then_some(extent))
    }
    pub(super) fn edit_value(
        &mut self,
        id: SheetId,
        address: CellAddress,
        value: CellValue,
        insert_missing: bool,
    ) -> Result<()> {
        if value.temporal_value().is_some() {
            self.prepare_style_edit()?;
            self.sheet(id)?;
            if !insert_missing && self.bank.sheet(id)?.get(address).is_none() {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    "Replacement targets a missing model cell",
                )
                .with_cell(address));
            }
            self.edit_structure_when(
                id,
                |sheet| {
                    let style = sheet
                        .get(address)
                        .map_or(crabxl_core::StyleId::new(0), |cell| cell.style);
                    sheet.set(Cell {
                        address,
                        value,
                        style,
                    })
                },
                |_| true,
            )?;
            self.editor.styles_changed();
            return self.rebalance();
        }
        self.editor.model_font_count = self.bank.style_catalog().map(|catalog| catalog.fonts.len());
        let source = self
            .sheets
            .iter()
            .find(|sheet| sheet.id == id)
            .ok_or_else(|| Error::new(ErrorKind::SheetNotFound, "Unknown loaded sheet identity"))?;
        if source.original.is_none() {
            #[cfg(not(target_arch = "wasm32"))]
            if source.created_spool.is_some() {
                self.materialize_created_spool_by_id(id)?;
            }
            self.editor.validate_created_value(address, &value)?;
            if !insert_missing && self.bank.sheet(id)?.get(address).is_none() {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    "Replacement targets a missing model cell",
                )
                .with_cell(address));
            }
            let maximum = self
                .allowance
                .retained_data_bytes
                .min(self.options.workbook.max_bytes);
            let retained = self
                .mapping_bytes()
                .saturating_add(self.package_extra_bytes())
                .saturating_add(self.bank.charged_bytes())
                .saturating_add(value.heap_bytes());
            self.editor
                .book
                .rebalance_strings_for_retained(retained, maximum)?;
            self.rebalance()?;
            let style = self
                .bank
                .sheet(id)?
                .get(address)
                .map_or(crabxl_core::StyleId::new(0), |cell| cell.style);
            let result = self.bank.sheet_mut(id)?.set(Cell {
                address,
                value,
                style,
            });
            if result.is_ok() {
                self.editor.created_values_dirty(id);
            }
            self.rebalance()?;
            return result;
        }
        let plan = self.editor.prepare_value(&source.name, address, &value)?;
        let loaded = source.loaded;
        let model_dirty = self.editor.model_is_dirty(&source.name);
        if model_dirty && !insert_missing && self.bank.sheet(id)?.get(address).is_none() {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "Replacement targets a missing model cell",
            )
            .with_cell(address));
        }
        let maximum = self
            .allowance
            .retained_data_bytes
            .min(self.options.workbook.max_bytes);
        let package = self
            .package_extra_bytes()
            .saturating_sub(self.editor.patch_bytes())
            .saturating_add(plan.bytes);
        let retained = self
            .mapping_bytes()
            .saturating_add(package)
            .saturating_add(self.bank.charged_bytes())
            .saturating_add(if loaded { value.heap_bytes() } else { 0 });
        self.editor
            .book
            .rebalance_strings_for_retained(retained, maximum)?;
        let available = maximum
            .checked_sub(
                self.mapping_bytes()
                    .saturating_add(package)
                    .saturating_add(self.editor.book.retained_source_bytes()),
            )
            .ok_or_else(budget)?;
        self.bank.set_memory_allowance(available)?;
        if loaded {
            if self.bank.remaining_bytes() < value.heap_bytes() {
                self.rebalance()?;
                return Err(budget());
            }
            let style = self
                .bank
                .sheet(id)?
                .get(address)
                .map_or(crabxl_core::StyleId::new(0), |cell| cell.style);
            let result = self.bank.sheet_mut(id)?.set(Cell {
                address,
                value: value.clone(),
                style,
            });
            if let Err(error) = result {
                self.rebalance()?;
                return Err(error);
            }
        }
        if !model_dirty {
            self.editor.commit_value(plan, value, insert_missing);
        }
        self.rebalance()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn ensure_created_spool(&mut self, id: SheetId) -> Result<Option<usize>> {
        let min_budget = self
            .allowance
            .retained_data_bytes
            .min(self.options.workbook.max_bytes)
            .min(self.options.workbook.sheet.max_bytes);
        // Tight memory budgets must stay on CellStore so byte limits reject deterministically.
        if min_budget < 4 * 1024 * 1024
            || self.editor.book.has_shared_strings()
            || self.editor.iso_dates()
        {
            return Ok(None);
        }
        let Some(index) = self.sheets.iter().position(|sheet| sheet.id == id) else {
            return Err(Error::new(
                ErrorKind::SheetNotFound,
                "Unknown loaded sheet identity",
            ));
        };
        let source = &self.sheets[index];
        if source.original.is_some()
            || source.kind != crate::SheetKind::Worksheet
            || source
                .features
                .as_ref()
                .is_some_and(|state| state.current != state.source)
            || self.editor.has_created_feature_patch(id)
        {
            return Ok(None);
        }
        if let Some(spool) = source.created_spool.as_ref() {
            if spool.is_open() {
                return Ok(Some(index));
            }
            self.materialize_created_spool(index)?;
            return Ok(None);
        }
        if !source.loaded {
            return Ok(None);
        }
        let sheet = self.bank.sheet(id)?;
        if !sheet.is_empty()
            || sheet.row_extent() != 0
            || !sheet.merged_ranges().ranges().is_empty()
            || !sheet.dimensions().rows().is_empty()
            || !sheet.dimensions().columns().is_empty()
            || sheet.sheet_views().is_some()
            || sheet.print_settings().is_some()
            || !sheet.hyperlinks().is_empty()
        {
            return Ok(None);
        }
        let spool = created_spool::CreatedSheetSpool::start(None, self.bank.epoch())?;
        self.sheets[index].created_spool = Some(spool);
        self.sheets[index].loaded = false;
        if self.rebalance().is_err() {
            self.sheets[index].created_spool = None;
            self.sheets[index].loaded = true;
            return Ok(None);
        }
        Ok(Some(index))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn register_created_spool_temporal_style(
        &mut self,
        index: usize,
        kind: crabxl_core::DateKind,
    ) -> Result<crabxl_core::StyleId> {
        if let Some(id) = self.sheets[index]
            .created_spool
            .as_ref()
            .and_then(|spool| spool.date_styles()[kind as usize])
        {
            return Ok(id);
        }
        if !self.editor.styles_are_dirty() || self.bank.style_catalog().is_none() {
            self.prepare_style_edit()?;
        }
        let style_id = self.bank.register_style(crabxl_core::CellStyle {
            number_format: kind.default_number_format().into(),
            ..Default::default()
        })?;
        self.editor.styles_changed();
        if let Some(spool) = self.sheets[index].created_spool.as_mut() {
            spool.set_date_style(kind, style_id);
        }
        Ok(style_id)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn append_created_spooled(
        &mut self,
        id: SheetId,
        values: &[CellValue],
    ) -> Result<Option<RowIndex>> {
        if values.is_empty()
            || values.iter().any(|value| {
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
            })
        {
            self.materialize_created_spool_by_id(id)?;
            return Ok(None);
        }
        let Some(index) = self.ensure_created_spool(id)? else {
            return Ok(None);
        };
        for value in values {
            if let CellValue::DateTime(dt) = value {
                let kind = dt.kind();
                let missing = self.sheets[index]
                    .created_spool
                    .as_ref()
                    .is_none_or(|spool| spool.date_styles()[kind as usize].is_none());
                if missing {
                    self.register_created_spool_temporal_style(index, kind)?;
                }
            }
        }
        let epoch = self.bank.epoch();
        let limits = self.options.resources;
        let single_sheet = self.sheets.len() == 1;
        let total_cells = if single_sheet {
            0
        } else {
            self.total_cell_count()
        };
        let sheet_max_cells = self.options.workbook.sheet.max_cells;
        let workbook_max_cells = self.options.workbook.max_cells;
        let styles = crate::encode::StyleContext::Catalog(self.bank.style_catalog());
        let Some(spool) = self.sheets[index].created_spool.as_mut() else {
            return Err(Error::new(
                ErrorKind::InvalidState,
                "Created worksheet spool is unavailable",
            ));
        };
        let total_cells = if single_sheet {
            spool.cell_count()
        } else {
            total_cells
        };
        let max_new_cells = sheet_max_cells
            .saturating_sub(spool.cell_count())
            .min(workbook_max_cells.saturating_sub(total_cells));
        let date_styles = *spool.date_styles();
        let encoding = crate::encode::ValueEncoding {
            epoch,
            iso_dates: false,
            non_finite: crate::NonFiniteWritePolicy::Reject,
            formula_attributes: crate::FormulaWritePolicy::default(),
            date_styles: crabxl_core::TemporalStyleIds {
                date: date_styles[crabxl_core::DateKind::Date as usize]
                    .unwrap_or_else(|| crabxl_core::StyleId::new(0)),
                datetime: date_styles[crabxl_core::DateKind::DateTime as usize]
                    .unwrap_or_else(|| crabxl_core::StyleId::new(0)),
                time: date_styles[crabxl_core::DateKind::Time as usize]
                    .unwrap_or_else(|| crabxl_core::StyleId::new(0)),
                duration: date_styles[crabxl_core::DateKind::Duration as usize]
                    .unwrap_or_else(|| crabxl_core::StyleId::new(0)),
            },
            invalidate_caches: false,
            metadata_counts: None,
        };
        let row = spool.append_row_with(
            styles,
            encoding,
            limits,
            max_new_cells,
            usize::MAX,
            |cells| {
                for value in values {
                    match value {
                        CellValue::Empty => cells.value(value, crabxl_core::StyleId::new(0))?,
                        CellValue::Integer(v) => cells.integer(*v)?,
                        CellValue::Number(v) => cells.number(*v)?,
                        CellValue::Boolean(v) => cells.boolean(*v)?,
                        CellValue::Text(v) => cells.text(v.as_str())?,
                        CellValue::DateTime(dt) => {
                            let style_id = date_styles[dt.kind() as usize]
                                .unwrap_or_else(|| crabxl_core::StyleId::new(0));
                            cells.date(dt, style_id)?;
                        }
                        CellValue::Error(_) => cells.value(value, crabxl_core::StyleId::new(0))?,
                        _ => unreachable!(),
                    }
                }
                Ok(())
            },
        )?;
        if row.get() == 0 {
            self.editor.created_values_dirty(id);
        }
        Ok(Some(row))
    }

    /// Append a row, streaming created row-order sheets into a bounded
    /// compressed spool when eligible and falling back to [`Self::append`].
    ///
    /// Callers using this method must read cells through [`Self::sheet`] (not
    /// `self.model().sheet(id)` directly) so any active spool is materialized
    /// on first read.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn append_spooled(&mut self, id: SheetId, values: Vec<CellValue>) -> Result<RowIndex> {
        if let Some(row) = self.append_created_spooled(id, &values)? {
            return Ok(row);
        }
        self.append(id, values)
    }

    /// Stream one row directly into a created sheet's append-only compressed spool.
    /// Returns `Ok(None)` when the sheet is not eligible for spooling (source-backed,
    /// already materialized with cells/features, tight memory budget, or `wasm32`),
    /// so the caller can fall back to `append`.
    ///
    /// Callers using this method must read cells through [`Self::sheet`] (not
    /// `self.model().sheet(id)` directly) so any active spool is materialized
    /// on first read.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn append_row_with(
        &mut self,
        id: SheetId,
        mut f: impl FnMut(
            &mut crate::RowCells<'_>,
            u32,
            &[Option<crabxl_core::StyleId>; 4],
            &mut Option<crabxl_core::DateKind>,
        ) -> Result<()>,
    ) -> Result<Option<RowIndex>> {
        let Some(index) = self.ensure_created_spool(id)? else {
            return Ok(None);
        };
        loop {
            let epoch = self.bank.epoch();
            let limits = self.options.resources;
            let single_sheet = self.sheets.len() == 1;
            let total_cells = if single_sheet {
                0
            } else {
                self.total_cell_count()
            };
            let sheet_max_cells = self.options.workbook.sheet.max_cells;
            let workbook_max_cells = self.options.workbook.max_cells;
            let styles = crate::encode::StyleContext::Catalog(self.bank.style_catalog());
            let Some(spool) = self.sheets[index].created_spool.as_mut() else {
                return Err(Error::new(
                    ErrorKind::InvalidState,
                    "Created worksheet spool is unavailable",
                ));
            };
            let total_cells = if single_sheet {
                spool.cell_count()
            } else {
                total_cells
            };
            let max_new_cells = sheet_max_cells
                .saturating_sub(spool.cell_count())
                .min(workbook_max_cells.saturating_sub(total_cells));
            let date_styles = *spool.date_styles();
            let encoding = crate::encode::ValueEncoding {
                epoch,
                iso_dates: false,
                non_finite: crate::NonFiniteWritePolicy::Reject,
                formula_attributes: crate::FormulaWritePolicy::default(),
                date_styles: crabxl_core::TemporalStyleIds {
                    date: date_styles[crabxl_core::DateKind::Date as usize]
                        .unwrap_or_else(|| crabxl_core::StyleId::new(0)),
                    datetime: date_styles[crabxl_core::DateKind::DateTime as usize]
                        .unwrap_or_else(|| crabxl_core::StyleId::new(0)),
                    time: date_styles[crabxl_core::DateKind::Time as usize]
                        .unwrap_or_else(|| crabxl_core::StyleId::new(0)),
                    duration: date_styles[crabxl_core::DateKind::Duration as usize]
                        .unwrap_or_else(|| crabxl_core::StyleId::new(0)),
                },
                invalidate_caches: false,
                metadata_counts: None,
            };
            let row_number = spool.next_row();
            let mut missing = None;
            let result = spool.append_row_with(
                styles,
                encoding,
                limits,
                max_new_cells,
                usize::MAX,
                |cells| f(cells, row_number, &date_styles, &mut missing),
            );
            match result {
                Ok(row) => {
                    if row_number == 0 {
                        self.editor.created_values_dirty(id);
                    }
                    return Ok(Some(row));
                }
                Err(_) if let Some(kind) = missing => {
                    self.register_created_spool_temporal_style(index, kind)?;
                }
                Err(error) => return Err(error),
            }
        }
    }
}
