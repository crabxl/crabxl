// SPDX-License-Identifier: MIT
// Sequential spooling, scalar XML layouts and packaging adapted from rust_xlsxwriter,
// Copyright 2022-2026 John McNamara. Source provenance: third_party/ports.json.

//! Rows operations for the single workbook writer owner.
use super::*;

impl WorkbookWriter {
    /// Write a row by streaming cells directly into the active row buffer in
    /// ascending column order without allocating intermediate cell vectors.
    ///
    /// Pending row dimensions before `index` are flushed first, and all cell,
    /// row, sheet, and temporary-byte limits behave identically to [`Self::write_row`].
    /// If `f` returns an error (or encoding fails), nothing of `index` is committed
    /// so the caller may retry or fall back.
    pub fn write_row_with(
        &mut self,
        index: RowIndex,
        f: impl FnOnce(&mut crate::RowCells<'_>) -> Result<()>,
    ) -> Result<()> {
        self.ensure_open()?;
        let active = self
            .active
            .as_ref()
            .ok_or_else(|| state("Start a worksheet before writing rows"))?;
        if active.last_row.is_some_and(|previous| index <= previous) {
            return Err(state("Sequential writer cannot revisit a flushed row"));
        }
        let dimension = if active.dimensions.rows().is_empty() {
            None
        } else {
            loop {
                let active = self
                    .active
                    .as_ref()
                    .ok_or_else(|| state("No active worksheet"))?;
                let dimensions = active.dimensions.rows();
                let next = active.last_row.map_or(0, |last| {
                    dimensions.partition_point(|dimension| dimension.index <= last)
                });
                let dimension = dimensions
                    .get(next)
                    .filter(|dimension| dimension.index < index)
                    .cloned();
                let Some(dimension) = dimension else {
                    break;
                };
                self.write_cells_with_dimension(
                    dimension.index,
                    std::iter::empty(),
                    Some(&dimension),
                )?;
            }
            self.active
                .as_ref()
                .and_then(|sheet| sheet.dimensions.row(index))
                .cloned()
        };
        let sheet_number = self.sheets.len() + 1;
        let part = move || format!("xl/worksheets/sheet{sheet_number}.xml");
        let style_allowance = if self.options.max_metadata_bytes == usize::MAX {
            usize::MAX
        } else {
            self.options
                .max_metadata_bytes
                .saturating_sub(self.catalog_bytes())
                .saturating_sub(self.pending_link_metadata_bytes)
        };
        let styles = self
            .styles
            .as_mut()
            .ok_or_else(|| state("Writer style catalog is released"))?;
        let context = if self.canonical_styles {
            StyleContext::Canonical(styles.catalog())
        } else {
            StyleContext::Registry {
                registry: styles,
                maximum: style_allowance,
            }
        };
        let encoding = ValueEncoding {
            metadata_counts: self.metadata_counts,
            epoch: if self.options.date_1904 {
                DateEpoch::Mac1904
            } else {
                DateEpoch::Windows1900
            },
            iso_dates: self.options.iso_dates,
            non_finite: self.options.non_finite,
            formula_attributes: self.options.formula_attributes,
            date_styles: self.date_styles,
            invalidate_caches: false,
        };
        #[cfg(not(target_arch = "wasm32"))]
        if dimension.is_none()
            && self.live_links.is_none()
            && self.options.max_sheet_bytes == u64::MAX
            && self.options.max_temp_bytes == u64::MAX
            && let Some(active) = self.active.as_mut()
            && active.columns_written
            && active.live_events.is_none()
            && let SheetOutput::Direct(stream) = &mut active.output
        {
            let in_buf = match stream.take_in_buf(4096) {
                Ok(buf) => buf,
                Err(error) => {
                    self.poisoned = true;
                    return Err(
                        io_error("Cannot flush direct worksheet stream", error).with_part(part())
                    );
                }
            };
            let start = in_buf.len();
            let mut direct_buf = RowBuffer {
                data: in_buf,
                maximum: start.saturating_add(self.options.max_row_bytes),
            };
            let result = (|| -> Result<(usize, (usize, usize))> {
                let mut cells = crate::RowCells::start_append(
                    &mut direct_buf,
                    index,
                    None,
                    self.options.max_cell_bytes,
                    self.options.max_row_cells,
                    context,
                    encoding,
                )?;
                f(&mut cells)?;
                cells.finish()
            })();
            match result {
                Ok((cell_count, annotation_maxima)) => {
                    let length = (direct_buf.data.len() - start) as u64;
                    stream.restore_in_buf(direct_buf.data);
                    if let Err(error) = stream.commit_in_buf_bytes(length) {
                        self.poisoned = true;
                        return Err(io_error("Cannot spool worksheet row", error).with_part(part()));
                    }
                    active.bytes += length;
                    active.last_row = Some(index);
                    self.temporary_bytes += length;
                    self.stats.peak_temp_bytes =
                        self.stats.peak_temp_bytes.max(self.temporary_bytes);
                    self.stats.rows += 1;
                    self.annotation_maxima.0 = self.annotation_maxima.0.max(annotation_maxima.0);
                    self.annotation_maxima.1 = self.annotation_maxima.1.max(annotation_maxima.1);
                    self.stats.cells += cell_count as u64;
                    return Ok(());
                }
                Err(error) => {
                    direct_buf.data.truncate(start);
                    stream.restore_in_buf(direct_buf.data);
                    return Err(error.with_part(part()));
                }
            }
        }
        let mut cells = crate::RowCells::start(
            &mut self.row_buffer,
            index,
            dimension.as_ref(),
            self.options.max_cell_bytes,
            self.options.max_row_cells,
            context,
            encoding,
        )
        .map_err(|error| error.with_part(part()))?;
        f(&mut cells).map_err(|error| error.with_part(part()))?;
        let (cell_count, annotation_maxima) =
            cells.finish().map_err(|error| error.with_part(part()))?;
        self.commit_encoded_row(index, cell_count, annotation_maxima, part)
    }
    /// Write a complete sparse row. Validate/encode before spooling so invalid
    /// rows and budget failures do not partly commit worksheet content.
    pub fn write_row(&mut self, row: &Row) -> Result<()> {
        let active = self
            .active
            .as_ref()
            .ok_or_else(|| state("No active worksheet"))?;
        if active.dimensions.rows().is_empty() {
            return self.write_cells_with_dimension(row.index, row.cells.iter(), None);
        }
        loop {
            let active = self
                .active
                .as_ref()
                .ok_or_else(|| state("No active worksheet"))?;
            let dimensions = active.dimensions.rows();
            let next = active.last_row.map_or(0, |last| {
                dimensions.partition_point(|dimension| dimension.index <= last)
            });
            let dimension = dimensions
                .get(next)
                .filter(|dimension| dimension.index < row.index)
                .cloned();
            let Some(dimension) = dimension else {
                break;
            };
            self.write_cells_with_dimension(dimension.index, std::iter::empty(), Some(&dimension))?;
        }
        let dimension = self
            .active
            .as_ref()
            .and_then(|sheet| sheet.dimensions.row(row.index))
            .cloned();
        self.write_cells_with_dimension(row.index, row.cells.iter(), dimension.as_ref())
    }
    /// Write an explicitly materialized sparse sheet without cloning cell payloads.
    /// Style IDs must refer to this writer's registered formats. This creates a
    /// new sheet; it does not preserve parts of a loaded source package.
    pub fn write_worksheet(&mut self, sheet: &crabxl_core::Worksheet) -> Result<()> {
        if let Some(features) = sheet
            .features()
            .filter(|features| features.chartsheet.is_some())
        {
            if sheet.cells().next().is_some() {
                return Err(state("Chartsheets cannot contain cells"));
            }
            self.write_chartsheet_with_features(sheet.name(), features)?;
            self.sheets
                .last_mut()
                .ok_or_else(|| state("Missing chartsheet"))?
                .visibility = sheet.visibility();
            return Ok(());
        }
        sheet.dimensions().validate()?;
        self.start_sheet_with_dimensions(
            sheet.name(),
            sheet.sheet_views(),
            sheet.print_settings(),
            sheet.dimensions().columns(),
            sheet.merged_ranges().ranges(),
            sheet.hyperlinks(),
            sheet.features(),
        )?;
        let id = self
            .active
            .as_ref()
            .ok_or_else(|| state("No active worksheet"))?
            .id;
        self.set_sheet_visibility(id, sheet.visibility())?;
        let mut last = None;
        if !sheet.merged_ranges().has_virtual_styles() {
            let mut cells = sheet.cells().peekable();
            let mut dimensions = sheet.dimensions().rows().iter().peekable();
            let mut row_cells: Vec<&crabxl_core::Cell> = Vec::new();
            while cells.peek().is_some() || dimensions.peek().is_some() {
                let cell_row = cells.peek().map(|cell| cell.address.row);
                let dim_row = dimensions.peek().map(|row| row.index);
                let index = match (cell_row, dim_row) {
                    (Some(a), Some(b)) => a.min(b),
                    (Some(a), None) => a,
                    (None, Some(b)) => b,
                    (None, None) => break,
                };
                row_cells.clear();
                while let Some(cell) = cells.next_if(|cell| cell.address.row == index) {
                    row_cells.push(cell);
                }
                let dimension = dimensions.next_if(|row| row.index == index);
                self.write_cells_with_dimension(index, row_cells.iter().copied(), dimension)?;
                last = Some(index.get());
            }
        } else {
            let mut cells = sheet.row_indices().peekable();
            let mut dimensions = sheet
                .dimensions()
                .rows()
                .iter()
                .map(|row| row.index)
                .peekable();
            let mut merged = next_merged_row(sheet, 0);
            while cells.peek().is_some() || dimensions.peek().is_some() || merged.is_some() {
                let Some(index) = cells
                    .peek()
                    .copied()
                    .into_iter()
                    .chain(dimensions.peek().copied())
                    .chain(merged)
                    .min()
                else {
                    break;
                };
                if cells.peek() == Some(&index) {
                    cells.next();
                }
                if dimensions.peek() == Some(&index) {
                    dimensions.next();
                }
                self.write_cell_views_with_dimension(
                    index,
                    MergedRowCells::new(sheet, index),
                    sheet.dimensions().row(index),
                )?;
                merged = next_merged_row(sheet, index.get() + 1);
                last = Some(index.get());
            }
        }
        if sheet.display_row_extent() > 0
            && last.is_none_or(|last| last + 1 < sheet.display_row_extent())
        {
            self.write_row(&Row::new(RowIndex::new(sheet.display_row_extent() - 1)?))?;
        }
        self.close_sheet()
    }
    /// Spool an owned workbook's borrowed sheets in display order, copying
    /// eligible [`crate::CreatedSpools`] directly into the output ZIP without
    /// decoding them.
    ///
    /// Any spooled sheet that cannot be copied raw (for example because the
    /// writer uses a different compression level, `iso_dates`, a mismatched
    /// epoch on a dated spool, or sheet metadata was added) is materialized
    /// into `workbook` before writing so no data is lost. Eligible spools are
    /// finalized in place and remain usable for repeated saves; subsequent
    /// appends materialize the finalized spool automatically.
    pub fn write_workbook_with_spools(
        &mut self,
        workbook: &mut crabxl_core::Workbook,
        spools: &mut crate::CreatedSpools,
    ) -> Result<()> {
        self.ensure_open()?;
        if !self.sheets.is_empty() || !self.paused.is_empty() || self.active.is_some() {
            return Err(state("Workbook model export requires a fresh writer"));
        }
        if let Some(catalog) = workbook.style_catalog()
            && self
                .styles
                .as_ref()
                .is_none_or(|styles| styles.catalog() != catalog)
        {
            return Err(state(
                "Borrowed styled export requires an identical writer catalog or from_workbook ownership transfer",
            ));
        }
        if workbook.is_empty() {
            return Err(Error::new(
                ErrorKind::NoVisibleSheet,
                "A workbook requires at least one worksheet",
            ));
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let target_level = self
                .options
                .compression_level
                .unwrap_or(DEFAULT_COMPRESSION_LEVEL);
            let epoch = workbook.epoch();
            let iso_dates = self.options.iso_dates;
            let max_sheet_bytes = self.options.max_sheet_bytes;
            let mut to_materialize = Vec::new();
            for (id, sheet) in workbook.sheets() {
                if let Some(spool) = spools.spool_mut(id)
                    && !crate::CreatedSpools::is_sheet_save_eligible(
                        spool,
                        sheet,
                        epoch,
                        target_level,
                        iso_dates,
                        max_sheet_bytes,
                    )
                {
                    to_materialize.push(id);
                }
            }
            for id in to_materialize {
                spools.materialize(workbook, id)?;
            }
        }
        if let Some(theme) = workbook.theme() {
            let bytes = theme
                .memory_bytes()
                .saturating_add(self.style_memory_bytes());
            if bytes > self.options.max_metadata_bytes {
                return Err(limit("Workbook theme exceeds writer metadata allowance"));
            }
            if matches!(self.options.theme, crate::ThemeWritePolicy::Validated(_)) {
                crate::theme::validate(
                    theme.bytes(),
                    "xl/theme/theme1.xml",
                    crabxl_core::ResourceLimits {
                        max_theme_bytes: self.options.max_metadata_bytes,
                        max_part_bytes: self.options.max_metadata_bytes as u64,
                        ..Default::default()
                    },
                )?;
            }
            self.options.theme =
                if matches!(self.options.theme, crate::ThemeWritePolicy::Validated(_)) {
                    crate::ThemeWritePolicy::Validated(theme.clone())
                } else {
                    crate::ThemeWritePolicy::Custom(theme.clone())
                };
        }
        self.options.date_1904 = workbook.epoch() == DateEpoch::Mac1904;
        self.options.active_sheet = workbook.active_index().unwrap_or(0);
        self.set_workbook_features(workbook.features().cloned());
        let original = self.canonical_styles;
        self.canonical_styles = workbook.style_catalog().is_some();
        let result = (|| {
            for (id, sheet) in workbook.sheets() {
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(spool) = spools.spool_mut(id) {
                    self.write_spooled_sheet(sheet, spool)?;
                    continue;
                }
                self.write_worksheet(sheet)?;
            }
            Ok(())
        })();
        self.canonical_styles = original;
        result
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn write_spooled_sheet(
        &mut self,
        sheet: &crabxl_core::Worksheet,
        spool: &mut crate::loaded::created_spool::CreatedSheetSpool,
    ) -> Result<()> {
        let name = sheet.name().to_owned();
        validate_sheet_name(&name)?;
        let folded = name.to_lowercase();
        if self
            .sheets
            .iter()
            .any(|existing| existing.name.to_lowercase() == folded)
        {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "Worksheet names must be unique ignoring case",
            ));
        }
        if self.sheets.len() >= self.options.max_sheets {
            return Err(limit("Workbook exceeds sheet limit"));
        }
        let meta_after = self
            .catalog_bytes()
            .saturating_add(name.len())
            .saturating_add(self.style_memory_bytes());
        if meta_after > self.options.max_metadata_bytes {
            return Err(limit("Worksheet metadata exceeds allowance"));
        }
        let (archive, uncompressed) = crate::CreatedSpools::finalized_archive(spool)?;
        if uncompressed > self.options.max_sheet_bytes {
            return Err(limit("Worksheet exceeds temporary byte limit"));
        }
        let next_temp = self.temporary_bytes.saturating_add(uncompressed);
        if next_temp > self.options.max_temp_bytes {
            return Err(limit("Workbook exceeds temporary byte limit"));
        }
        let (compressed_memory, reopened_spool) = match archive {
            crate::loaded::created_spool::CreatedSpoolArchive::Memory(bytes) => {
                (Some(bytes.to_vec()), None)
            }
            crate::loaded::created_spool::CreatedSpoolArchive::File(file) => {
                let reopened = file
                    .reopen()
                    .map_err(|error| io_error("Cannot reopen created worksheet spool", error))?;
                (None, Some(reopened))
            }
        };
        let sheet_id = self.next_sheet;
        self.next_sheet += 1;
        self.temporary_bytes = next_temp;
        self.stats.peak_temp_bytes = self.stats.peak_temp_bytes.max(self.temporary_bytes);
        self.stats.rows = self.stats.rows.saturating_add(u64::from(spool.next_row()));
        self.stats.cells = self.stats.cells.saturating_add(spool.cell_count() as u64);
        self.sheet_order.push(sheet_id);
        self.sheets.push(StoredSheet {
            kind: crate::SheetKind::Worksheet,
            id: sheet_id,
            name,
            file: None,
            direct_part: None,
            compressed_level: Some(spool.level()),
            compressed_memory,
            reopened_spool,
            visibility: sheet.visibility(),
            relationships: None,
            relationship_spool: None,
            live_events: None,
            live_insert: None,
            features: None,
        });
        Ok(())
    }
    /// Spool an owned workbook's borrowed sheets in display order. The writer
    /// must be fresh; caller-registered style IDs are shared with the models.
    /// An owned catalog must equal the writer's catalog before any output starts;
    /// matching catalogs support repeated borrowed saves without payload cloning.
    /// Model epoch and active sheet are applied before any worksheet starts.
    pub fn write_workbook(&mut self, workbook: &crabxl_core::Workbook) -> Result<()> {
        self.ensure_open()?;
        if !self.sheets.is_empty() || !self.paused.is_empty() || self.active.is_some() {
            return Err(state("Workbook model export requires a fresh writer"));
        }
        if let Some(catalog) = workbook.style_catalog()
            && self
                .styles
                .as_ref()
                .is_none_or(|styles| styles.catalog() != catalog)
        {
            return Err(state(
                "Borrowed styled export requires an identical writer catalog or from_workbook ownership transfer",
            ));
        }
        if workbook.is_empty() {
            return Err(Error::new(
                ErrorKind::NoVisibleSheet,
                "A workbook requires at least one worksheet",
            ));
        }
        if let Some(theme) = workbook.theme() {
            let bytes = theme
                .memory_bytes()
                .saturating_add(self.style_memory_bytes());
            if bytes > self.options.max_metadata_bytes {
                return Err(limit("Workbook theme exceeds writer metadata allowance"));
            }
            if matches!(self.options.theme, crate::ThemeWritePolicy::Validated(_)) {
                crate::theme::validate(
                    theme.bytes(),
                    "xl/theme/theme1.xml",
                    crabxl_core::ResourceLimits {
                        max_theme_bytes: self.options.max_metadata_bytes,
                        max_part_bytes: self.options.max_metadata_bytes as u64,
                        ..Default::default()
                    },
                )?;
            }
            self.options.theme =
                if matches!(self.options.theme, crate::ThemeWritePolicy::Validated(_)) {
                    crate::ThemeWritePolicy::Validated(theme.clone())
                } else {
                    crate::ThemeWritePolicy::Custom(theme.clone())
                };
        }
        self.options.date_1904 = workbook.epoch() == DateEpoch::Mac1904;
        self.options.active_sheet = workbook.active_index().unwrap_or(0);
        self.set_workbook_features(workbook.features().cloned());
        let original = self.canonical_styles;
        self.canonical_styles = workbook.style_catalog().is_some();
        let result = (|| {
            for (_, sheet) in workbook.sheets() {
                self.write_worksheet(sheet)?;
            }
            Ok(())
        })();
        self.canonical_styles = original;
        result
    }
    pub(super) fn write_cells_with_dimension<'a>(
        &mut self,
        index: RowIndex,
        cells: impl Iterator<Item = &'a crabxl_core::Cell> + Clone,
        dimension: Option<&crabxl_core::RowDimension>,
    ) -> Result<()> {
        self.write_cell_views_with_dimension(index, cells.map(CellView::from), dimension)
    }
    pub(super) fn write_cell_views_with_dimension<'a>(
        &mut self,
        index: RowIndex,
        cells: impl Iterator<Item = CellView<'a>> + Clone,
        dimension: Option<&crabxl_core::RowDimension>,
    ) -> Result<()> {
        self.ensure_open()?;
        let active = self
            .active
            .as_ref()
            .ok_or_else(|| state("Start a worksheet before writing rows"))?;
        if active.last_row.is_some_and(|previous| index <= previous) {
            return Err(state("Sequential writer cannot revisit a flushed row"));
        }
        // Named only on error: formatting it per row cost an allocation per row.
        let sheet_number = self.sheets.len() + 1;
        let part = move || format!("xl/worksheets/sheet{sheet_number}.xml");
        let style_allowance = if self.options.max_metadata_bytes == usize::MAX {
            usize::MAX
        } else {
            self.options
                .max_metadata_bytes
                .saturating_sub(self.catalog_bytes())
                .saturating_sub(self.pending_link_metadata_bytes)
        };
        let styles = self
            .styles
            .as_mut()
            .ok_or_else(|| state("Writer style catalog is released"))?;
        let context = if self.canonical_styles {
            StyleContext::Canonical(styles.catalog())
        } else {
            StyleContext::Registry {
                registry: styles,
                maximum: style_allowance,
            }
        };
        let cell_count = crate::encode::encode_cell_views_with_dimension(
            &mut self.row_buffer,
            (index, dimension),
            cells.clone(),
            self.options.max_cell_bytes,
            self.options.max_row_cells,
            context,
            ValueEncoding {
                metadata_counts: self.metadata_counts,
                epoch: if self.options.date_1904 {
                    DateEpoch::Mac1904
                } else {
                    DateEpoch::Windows1900
                },
                iso_dates: self.options.iso_dates,
                non_finite: self.options.non_finite,
                formula_attributes: self.options.formula_attributes,
                date_styles: self.date_styles,
                invalidate_caches: false,
            },
        )
        .map_err(|error| error.with_part(part()))?;
        let annotation_maxima = if self.metadata_counts.is_some() {
            let mut maxima = (0usize, 0usize);
            for cell in cells {
                if let Some(annotations) = cell.value.annotations() {
                    maxima.0 = maxima.0.max(
                        annotations
                            .cell_metadata
                            .as_deref()
                            .and_then(|value| value.parse().ok())
                            .unwrap_or(0),
                    );
                    maxima.1 = maxima.1.max(
                        annotations
                            .value_metadata
                            .as_deref()
                            .and_then(|value| value.parse().ok())
                            .unwrap_or(0),
                    );
                }
            }
            maxima
        } else {
            (0, 0)
        };
        self.commit_encoded_row(index, cell_count, annotation_maxima, part)
    }
    fn commit_encoded_row(
        &mut self,
        index: RowIndex,
        cell_count: usize,
        annotation_maxima: (usize, usize),
        part: impl Fn() -> String,
    ) -> Result<()> {
        if !self.active.as_ref().is_none_or(|s| s.columns_written) {
            self.flush_column_dimensions()?;
        }
        let length = self.row_buffer.data.len() as u64;
        if self.options.max_temp_bytes != u64::MAX {
            self.check_temp(
                length
                    + self.pending_link_bytes
                    + self
                        .active
                        .as_ref()
                        .and_then(|sheet| sheet.link_spool.as_ref())
                        .map_or(0, hyperlinks::LinkSpool::pending_bytes)
                    + self.paused_footers()
                    + self.active.as_ref().map_or(FOOTER.len(), |sheet| {
                        sheet.footer.as_ref().map_or(FOOTER.len(), Vec::len)
                    }) as u64,
            )
            .map_err(|error| error.with_part(part()))?;
        }
        let active = self
            .active
            .as_mut()
            .ok_or_else(|| state("No active worksheet"))?;
        if self.options.max_sheet_bytes != u64::MAX
            && active
                .bytes
                .saturating_add(length)
                .saturating_add(self.pending_link_sheet_bytes)
                .saturating_add(
                    active
                        .link_spool
                        .as_ref()
                        .map_or(0, hyperlinks::LinkSpool::pending_sheet_bytes),
                )
                .saturating_add(active.footer.as_ref().map_or(FOOTER.len(), Vec::len) as u64)
                > self.options.max_sheet_bytes
        {
            return Err(limit("Writer sheet byte limit exceeded").with_part(part()));
        }
        #[cfg(not(target_arch = "wasm32"))]
        if matches!(active.output, SheetOutput::Raw(_))
            && self.direct_zip.is_some()
            && active.live_events.is_none()
            && self.live_links.is_none()
            && self.options.max_metadata_bytes == usize::MAX
        {
            let level = self
                .options
                .compression_level
                .unwrap_or(DEFAULT_COMPRESSION_LEVEL);
            let direct_part = format!("xl/worksheets/sheet{}.xml", self.next_direct_sheet);
            self.next_direct_sheet += 1;
            if let Some(zip) = self.direct_zip.take()
                && let Err(error) = active.output.upgrade_to_direct(zip, direct_part, level)
            {
                self.poisoned = true;
                return Err(
                    io_error("Cannot start direct worksheet ZIP stream", error).with_part(part())
                );
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if matches!(active.output, SheetOutput::Raw(_))
            && active.bytes >= 256 * 1024
            && active.live_events.is_none()
            && self.live_links.is_none()
            && self.paused.is_empty()
            && self.options.max_metadata_bytes == usize::MAX
            && self.options.compression_level != Some(0)
            && crate::pool::workers() == 0
        {
            let level = self
                .options
                .compression_level
                .unwrap_or(DEFAULT_COMPRESSION_LEVEL);
            if let Err(error) = active.output.upgrade_to_deflate(
                level,
                self.options.buffer_bytes,
                self.options.max_temp_bytes,
            ) {
                self.poisoned = true;
                return Err(
                    io_error("Cannot start compressed worksheet spool", error).with_part(part())
                );
            }
        }
        if let Err(error) = active.output.write_all(&self.row_buffer.data) {
            self.poisoned = true;
            return Err(io_error("Cannot spool worksheet row", error).with_part(part()));
        }
        active.bytes += length;
        active.last_row = Some(index);
        self.temporary_bytes += length;
        self.stats.peak_temp_bytes = self.stats.peak_temp_bytes.max(self.temporary_bytes);
        self.stats.rows += 1;
        self.annotation_maxima.0 = self.annotation_maxima.0.max(annotation_maxima.0);
        self.annotation_maxima.1 = self.annotation_maxima.1.max(annotation_maxima.1);
        self.stats.cells += cell_count as u64;
        Ok(())
    }
    /// Finish the active sheet and flush its temporary XML; does not publish ZIP.
    /// Calling this without an active sheet is harmless.
    pub fn close_sheet(&mut self) -> Result<()> {
        self.ensure_open()?;
        if self.active.is_none() {
            return Ok(());
        }
        if let Some(sheet) = self
            .active
            .as_ref()
            .filter(|sheet| !sheet.comments.is_empty())
        {
            self.set_interleaved_features(sheet.id, Default::default())?;
        }
        self.flush_column_dimensions()?;
        loop {
            let active = self
                .active
                .as_ref()
                .ok_or_else(|| state("No active worksheet"))?;
            let rows = active.dimensions.rows();
            let next = active
                .last_row
                .map_or(0, |last| rows.partition_point(|row| row.index <= last));
            let dimension = rows.get(next).cloned();
            let Some(dimension) = dimension else {
                break;
            };
            self.write_cells_with_dimension(dimension.index, std::iter::empty(), Some(&dimension))?;
        }
        let live_insert = self
            .active
            .as_ref()
            .filter(|sheet| sheet.live_events.is_some())
            .map(|sheet| {
                let (at, envelope) =
                    hyperlinks::footer_split(sheet.footer.as_deref().unwrap_or(FOOTER))?;
                Ok::<_, Error>((sheet.bytes + at as u64, envelope))
            })
            .transpose()?;
        let (footer_written, relationship_spool) = self.finish_hyperlinks()?;
        if !footer_written {
            let footer = self.active.as_mut().and_then(|sheet| sheet.footer.take());
            self.write_active(footer.as_deref().unwrap_or(FOOTER))?;
        }
        let active = self
            .active
            .take()
            .ok_or_else(|| state("No active worksheet"))?;
        #[cfg(not(target_arch = "wasm32"))]
        let (file, direct_part, compressed_memory, compressed_level) =
            match active.output.finish().map_err(|error| {
                self.poisoned = true;
                io_error("Cannot flush worksheet temporary file", error)
            })? {
                FinishedSheetOutput::Spool {
                    file,
                    memory,
                    level,
                } => (Some(file), None, memory, level),
                FinishedSheetOutput::Direct {
                    zip,
                    part_name,
                    level,
                } => {
                    self.direct_zip = Some(zip);
                    (None, Some(part_name), None, Some(level))
                }
            };
        #[cfg(target_arch = "wasm32")]
        let file = Some(active.output.finish().map_err(|error| {
            self.poisoned = true;
            io_error("Cannot flush worksheet temporary file", error)
        })?);
        self.sheets.push(StoredSheet {
            kind: crate::SheetKind::Worksheet,
            id: active.id,
            name: active.name,
            file,
            #[cfg(not(target_arch = "wasm32"))]
            direct_part,
            #[cfg(not(target_arch = "wasm32"))]
            compressed_level,
            #[cfg(not(target_arch = "wasm32"))]
            compressed_memory,
            #[cfg(not(target_arch = "wasm32"))]
            reopened_spool: None,
            visibility: active.visibility,
            relationships: active.relationships,
            relationship_spool,
            live_events: active.live_events,
            live_insert,
            features: active.features,
        });
        Ok(())
    }
}
