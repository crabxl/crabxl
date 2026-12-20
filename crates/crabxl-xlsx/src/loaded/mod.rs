//! Lazy materialization into the canonical owned bank, with joint source accounting.
#[cfg(feature = "calc")]
mod calc;
mod catalog;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod created_spool;
mod dimensions;
mod features;
mod hyperlink_values;
mod hyperlinks;
mod merges;
mod structure;
pub use structure::ReferenceUpdate;
mod styles;
mod values;

use crate::{EditorOptions, SaveOptions, SaveStats, SharedStringOptions, WorkbookEditor};
use crabxl_core::{
    Cell, CellAddress, CellRange, CellValue, ColumnIndex, DateEpoch, EditLimits, Error, ErrorKind,
    MemoryAllowance, MemoryPolicy, ReadOptions, ResourceLimits, Result, Row, RowIndex, SheetId,
    StyleLimits, Workbook, WorkbookLimits, Worksheet, WorksheetEditor,
};
use std::{
    fs::File,
    io::{Read, Seek, Write},
    path::Path,
};

/// Managed policy for a source-backed canonical workbook bank.
#[derive(Clone, Debug, Default)]
pub struct LoadOptions {
    /// Archive, XML, value, metadata and materialized-model limits.
    pub resources: ResourceLimits,
    /// Joint managed source/model allowance, excluding the I/O working reserve.
    pub memory_policy: MemoryPolicy,
    /// RAM/disk/cache/temp settings for the source shared-string table.
    pub shared_strings: SharedStringOptions,
    /// Limits across all registered sheet models.
    pub workbook: WorkbookLimits,
    /// Full-sheet value semantics. Coordinate projections are rejected.
    pub read: ReadOptions,
    /// Overlay and output policies; resources/memory policy use the enclosing settings.
    pub editor: EditorOptions,
    /// Initialize empty hyperlink cells in an explicit editable model.
    /// Defaults to preserving physical source values; normal Python loading enables it.
    pub bind_hyperlink_values: bool,
}
impl LoadOptions {
    /// Options with one memory limit for the whole workbook: the source data,
    /// loaded sheets and pending edits must fit in `bytes`. The limit covers
    /// the data CrabXL keeps; it is not a hard limit on process memory.
    pub fn with_memory_limit(bytes: usize) -> Self {
        Self {
            memory_policy: MemoryPolicy::Budget(bytes),
            resources: ResourceLimits {
                max_materialized_bytes: bytes,
                ..Default::default()
            },
            workbook: WorkbookLimits {
                max_bytes: bytes,
                sheet: EditLimits {
                    max_bytes: bytes,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        }
    }
}
struct SourceSheet {
    id: SheetId,
    name: Box<str>,
    loaded: bool,
    kind: crate::SheetKind,
    original: Option<usize>,
    normalized_styles: bool,
    hyperlinks_requested: bool,
    hyperlinks_loaded: bool,
    hyperlink_values_dirty: bool,
    /// Source row extent found by a read-only scan for streamed appends;
    /// `Some(None)` means the sheet has merges and appends load the model.
    append_scan: Option<Option<u32>>,
    features: Option<Box<FeatureState<crabxl_core::SheetFeatures>>>,
    #[cfg(not(target_arch = "wasm32"))]
    created_spool: Option<created_spool::CreatedSheetSpool>,
}
/// Source and current features; save writes `current` when it differs.
struct FeatureState<T> {
    source: T,
    current: T,
}
/// Owns a seekable original package and the canonical workbook bank. Source
/// styles transfer into the bank without cloning; only date classifications stay
/// in the reader. Sheets decode lazily into independently bounded temporary
/// models before a stable-ID commit. This is explicit editable-model loading,
/// not a streaming row mode or a whole-process RSS cap.
///
/// Original source assets remain on the seekable source. Scalar/formula overlays
/// share this bank and preserve unrelated parts across repeat saves. Complete
/// typed-date/style mutation and structural feature edits remain staged.
pub struct LoadedWorkbook<R: Read + Seek = File> {
    editor: WorkbookEditor<R>,
    bank: Workbook,
    sheets: Vec<SourceSheet>,
    options: LoadOptions,
    allowance: MemoryAllowance,
    source_style_count: usize,
    workbook_features: Option<Box<FeatureState<crabxl_core::WorkbookFeatures>>>,
    copy_options: CopySheetOptions,
}
/// What a sheet copy keeps besides cells, styles, layout and objects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CopySheetOptions {
    /// Copy the sheet views: selection, panes, zoom and grid display.
    pub views: bool,
    /// Copy the header and footer.
    pub header_footer: bool,
}
impl Default for CopySheetOptions {
    fn default() -> Self {
        Self {
            views: true,
            header_footer: true,
        }
    }
}
impl LoadedWorkbook<File> {
    /// Open a path with default joint model/source allowances.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::with_options(
            File::open(path).map_err(|error| {
                Error::caused_by(ErrorKind::Io, "Cannot open loaded workbook", error)
            })?,
            LoadOptions::default(),
        )
    }
}
impl<R: Read + Seek> LoadedWorkbook<R> {
    /// Own a source with explicit managed policy and source/model limits.
    /// No worksheet cells are decoded during construction.
    pub fn with_options(source: R, mut options: LoadOptions) -> Result<Self> {
        if options.read.rows.is_some() || options.read.columns.is_some() {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "Loaded models require full-sheet coordinates",
            ));
        }
        let allowance = crate::memory_allowance(options.memory_policy, options.resources)?;
        options.resources.max_metadata_bytes = options
            .resources
            .max_metadata_bytes
            .min(allowance.retained_data_bytes as u64);
        let mut edit_options = options.editor.clone();
        edit_options.resources = options.resources;
        edit_options.memory_policy = options.memory_policy;
        let mut editor = WorkbookEditor::with_options(source, edit_options)?;
        editor.local_names_remapped = true;
        editor.structural_rich_text = options.read.rich_text;
        editor.structural_inline_rich_text = options
            .read
            .inline_rich_text
            .unwrap_or(options.read.rich_text);
        let original_package_bytes = editor.retained_package_bytes();
        let reader = &mut editor.book;
        reader.set_shared_string_options(options.shared_strings.clone());
        let mut limits = options.workbook;
        limits.max_bytes = limits.max_bytes.min(allowance.retained_data_bytes);
        limits.sheet.max_bytes = limits
            .sheet
            .max_bytes
            .min(options.resources.max_materialized_bytes);
        limits.max_sheets = limits.max_sheets.min(options.resources.max_sheets);
        let count = reader.sheets().len();
        let mapping = size_of::<Self>()
            .saturating_add(count.saturating_mul(256))
            .saturating_add(
                reader
                    .sheets()
                    .iter()
                    .map(|sheet| sheet.name().len())
                    .sum::<usize>(),
            );
        let source_fixed = original_package_bytes.saturating_add(mapping);
        limits.max_bytes = limits
            .max_bytes
            .checked_sub(source_fixed)
            .ok_or_else(budget)?;
        let mut bank = Workbook::new(limits)?;
        bank.set_epoch(if reader.date_1904() {
            DateEpoch::Mac1904
        } else {
            DateEpoch::Windows1900
        });
        if let Some(catalog) = reader.transfer_style_catalog(bank.remaining_bytes())? {
            bank.import_style_catalog(
                catalog,
                StyleLimits {
                    max_bytes: options.resources.max_style_bytes,
                    max_records: options.resources.max_style_records.min(u32::MAX as usize),
                },
            )?;
        }
        let mut sheets = Vec::new();
        sheets.try_reserve_exact(count).map_err(|error| {
            Error::caused_by(
                ErrorKind::MemoryBudgetExceeded,
                "Cannot allocate loaded sheet handles",
                error,
            )
        })?;
        for (index, sheet) in reader.sheets().iter().enumerate() {
            let id = bank.create_sheet(sheet.name())?;
            sheets.push(SourceSheet {
                id,
                name: sheet.name().into(),
                loaded: false,
                kind: sheet.kind(),
                original: Some(index),
                normalized_styles: false,
                hyperlinks_requested: false,
                hyperlinks_loaded: false,
                hyperlink_values_dirty: false,
                append_scan: None,
                features: None,
                #[cfg(not(target_arch = "wasm32"))]
                created_spool: None,
            });
        }
        bank.set_active_view_index(reader.active_view_index());
        // Original declarations can select a hidden sheet; preserve their read
        // state while explicit future selection still requires a visible target.
        for (source, info) in sheets.iter().zip(reader.sheets()) {
            bank.set_sheet_visibility(source.id, info.visibility())?;
        }
        let source_style_count = bank
            .style_catalog()
            .map_or(1, |catalog| catalog.cell_formats.len().max(1));
        let mut value = Self {
            editor,
            bank,
            sheets,
            options,
            allowance,
            source_style_count,
            workbook_features: None,
            copy_options: CopySheetOptions::default(),
        };
        value.rebalance()?;
        Ok(value)
    }
    /// Borrow the canonical bank; not-yet-loaded source sheets are placeholders.
    /// Use `sheet` to obtain a decoded model rather than reading placeholders.
    pub fn model(&self) -> &Workbook {
        &self.bank
    }
    /// Resolve a stable original worksheet identity without decoding cells.
    pub fn sheet_id(&self, name: &str) -> Option<SheetId> {
        self.bank.sheet_id(name)
    }
    /// Original worksheet/chartsheet/dialog kind. Unimplemented non-cell sheet
    /// models remain opaque source-backed catalog entries rather than preventing
    /// access to unrelated worksheets or dropping their parts on save.
    pub fn sheet_kind(&self, id: SheetId) -> Option<crate::SheetKind> {
        self.sheets
            .iter()
            .find(|sheet| sheet.id == id)
            .map(|sheet| sheet.kind)
    }
    /// Whether a source worksheet has committed its decoded model.
    pub fn is_materialized(&self, id: SheetId) -> bool {
        self.sheets
            .iter()
            .any(|sheet| sheet.id == id && sheet.loaded)
    }
    /// Resolved joint allowance and explicit I/O working reserve.
    pub fn memory_allowance(&self) -> &MemoryAllowance {
        &self.allowance
    }
    /// Current jointly accounted retained source, styles, handles and models.
    pub fn managed_retained_bytes(&self) -> usize {
        self.bank
            .charged_bytes()
            .saturating_add(self.source_bytes())
    }
    /// Actual source string placement, cache, lookup and temporary-byte counters.
    /// None means the shared-string table is absent or not yet prepared.
    pub fn shared_string_stats(&self) -> Option<crate::SharedStringStats> {
        self.editor.book.shared_string_stats()
    }
    pub(super) fn mapping_bytes(&self) -> usize {
        size_of::<Self>()
            .saturating_add(
                self.options
                    .shared_strings
                    .temp_directory
                    .as_ref()
                    .map_or(0, |path| path.capacity()),
            )
            .saturating_add(self.workbook_features.as_ref().map_or(0, |state| {
                size_of::<FeatureState<crabxl_core::WorkbookFeatures>>()
                    + state.source.heap_bytes()
                    + state.current.heap_bytes()
            }))
            .saturating_add(
                self.sheets
                    .iter()
                    .filter_map(|sheet| sheet.features.as_ref())
                    .map(|state| {
                        size_of::<FeatureState<crabxl_core::SheetFeatures>>()
                            + state.source.heap_bytes()
                            + state.current.heap_bytes()
                    })
                    .sum::<usize>(),
            )
            .saturating_add(self.sheets.capacity().saturating_mul(256))
            .saturating_add(
                self.sheets
                    .iter()
                    .map(|sheet| {
                        let base = sheet.name.len();
                        #[cfg(not(target_arch = "wasm32"))]
                        let spool = sheet
                            .created_spool
                            .as_ref()
                            .map_or(0, created_spool::CreatedSheetSpool::retained_bytes);
                        #[cfg(target_arch = "wasm32")]
                        let spool = 0;
                        base.saturating_add(spool)
                    })
                    .sum::<usize>(),
            )
    }
    pub(super) fn source_bytes(&self) -> usize {
        self.mapping_bytes()
            .saturating_add(self.editor.retained_package_bytes())
    }
    pub(super) fn package_extra_bytes(&self) -> usize {
        self.editor
            .retained_package_bytes()
            .saturating_sub(self.editor.book.retained_source_bytes())
    }
    pub(super) fn rebalance(&mut self) -> Result<()> {
        let mapping = self.mapping_bytes();
        let package_retained = self.editor.retained_package_bytes();
        let source_retained = self.editor.book.retained_source_bytes();
        let package_extra = package_retained.saturating_sub(source_retained);
        let retained = mapping
            .saturating_add(self.bank.charged_bytes())
            .saturating_add(package_extra);
        let maximum = self
            .allowance
            .retained_data_bytes
            .min(self.options.workbook.max_bytes);
        self.editor
            .book
            .rebalance_strings_for_retained(retained, maximum)?;
        let source_after = self.editor.book.retained_source_bytes();
        let available = maximum
            .checked_sub(
                mapping
                    .saturating_add(package_extra)
                    .saturating_add(source_after),
            )
            .ok_or_else(budget)?;
        self.bank.set_memory_allowance(available)
    }
    /// Borrow a pending source overlay without decoding the original worksheet.
    pub fn pending_value(&self, id: SheetId, address: CellAddress) -> Option<&CellValue> {
        let source = self
            .sheets
            .iter()
            .find(|sheet| sheet.id == id && sheet.original.is_some())?;
        self.editor.pending_value(&source.name, address)
    }
    /// Borrow pending source cells in sparse order, without materialization.
    /// Source appearance is retained by the preserving editor on save.
    pub fn pending_cells(&self, id: SheetId) -> impl Iterator<Item = &Cell> {
        self.sheets
            .iter()
            .filter(move |sheet| sheet.id == id && sheet.original.is_some())
            .flat_map(|sheet| self.editor.pending_cells(&sheet.name))
    }
    /// Current retained overlay bytes inside the joint source/model cap.
    pub fn patch_bytes(&self) -> usize {
        self.editor.patch_bytes()
    }
    /// Replace a physical source cell, preserving its source appearance/metadata.
    /// Target existence and affected source graph guards are checked during save.
    pub fn set_value(&mut self, id: SheetId, address: CellAddress, value: CellValue) -> Result<()> {
        self.edit_value(id, address, value, false)
    }
    /// Set a source cell or insert a missing scalar/formula cell without eagerly
    /// materializing its worksheet. Source overlays and cached models share the
    /// same managed cap. Temporal values register styles through the canonical
    /// model; affected-graph restrictions still apply.
    pub fn upsert_value(
        &mut self,
        id: SheetId,
        address: CellAddress,
        value: CellValue,
    ) -> Result<()> {
        self.edit_value(id, address, value, true)
    }
    /// Lazily decode a full supported worksheet. Failed parsing or allowance
    /// checks discard the incoming model and preserve the registered placeholder.
    /// Source SST preparation/cache adjustments may remain, within the joint cap.
    pub fn sheet(&mut self, id: SheetId) -> Result<&Worksheet> {
        let index = self
            .sheets
            .iter()
            .position(|sheet| sheet.id == id)
            .ok_or_else(|| Error::new(ErrorKind::SheetNotFound, "Unknown loaded sheet identity"))?;
        if self.sheets[index].kind == crate::SheetKind::ChartSheet {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "Chartsheets have no cells",
            ));
        }
        if !self.sheets[index].loaded {
            #[cfg(not(target_arch = "wasm32"))]
            if self.sheets[index].created_spool.is_some() {
                self.materialize_created_spool(index)?;
                return self.bank.sheet(id);
            }
            self.sheets[index].hyperlinks_requested |= self.options.bind_hyperlink_values;
            self.rebalance()?;
            let maximum = self
                .allowance
                .retained_data_bytes
                .min(self.options.workbook.max_bytes);
            // Auto can release its current RAM table by spilling; disk caches
            // can shrink. Do not freeze the incoming model's ceiling to the
            // current cache/table placement before the row pool can rebalance.
            let strict_strings =
                if self.options.shared_strings.storage == crate::SharedStringStorage::Memory {
                    self.editor
                        .book
                        .shared_string_stats()
                        .map_or(0, |stats| stats.managed_bytes)
                } else {
                    0
                };
            let fixed = self
                .bank
                .charged_bytes()
                .saturating_add(self.mapping_bytes())
                .saturating_add(self.editor.book.catalog_memory_bytes())
                .saturating_add(self.package_extra_bytes())
                .saturating_add(strict_strings);
            let temporary_limit = maximum
                .saturating_sub(fixed)
                .min(self.options.resources.max_materialized_bytes)
                .min(self.options.workbook.sheet.max_bytes);
            let name = self.sheets[index].name.as_ref();
            let mut incoming = Worksheet::new(
                self.bank.sheet(id)?.name(),
                EditLimits {
                    max_bytes: temporary_limit,
                    max_cells: self.options.workbook.sheet.max_cells.min(
                        self.options
                            .workbook
                            .max_cells
                            .saturating_sub(self.bank.cell_count()),
                    ),
                },
            )?;
            incoming.set_dimensions(self.editor.book.column_dimensions_with_allowance(
                name,
                temporary_limit.saturating_sub(incoming.charged_bytes()),
            )?)?;
            let retained = self
                .bank
                .charged_bytes()
                .saturating_add(self.mapping_bytes())
                .saturating_add(self.package_extra_bytes());
            let decode = (|| {
                let mut read_options = self.options.read.clone();
                read_options.cell_metadata_policy =
                    crabxl_core::CellMetadataReadPolicy::RetainAllReferences;
                let mut rows = self.editor.book.rows_with_catalog_allowance(
                    name,
                    read_options,
                    Some(maximum),
                    self.bank.style_catalog(),
                    retained.saturating_add(incoming.charged_bytes()),
                    true,
                )?;
                rows.capture_dimensions();
                rows.capture_merges();
                if self.sheets[index].hyperlinks_requested {
                    rows.capture_hyperlinks();
                }
                rows.read_into_worksheet(&mut incoming, retained)?;
                Ok((rows.take_merge_ranges(), rows.take_hyperlinks()))
            })();
            let (merges, links) = match decode {
                Ok(merges) => merges,
                Err(error) => {
                    drop(incoming);
                    self.rebalance()?;
                    return Err(error);
                }
            };
            let hyperlink_bytes = links.heap_bytes();
            let mut normalized_styles = false;
            let normalized = (|| {
                let geometry_bytes = merges
                    .capacity()
                    .saturating_mul(size_of::<crabxl_core::CellRange>())
                    .saturating_add(hyperlink_bytes);
                for range in &merges {
                    self.editor.book.rebalance_strings_for_retained(
                        self.bank
                            .charged_bytes()
                            .saturating_add(self.mapping_bytes())
                            .saturating_add(self.package_extra_bytes())
                            .saturating_add(incoming.charged_bytes())
                            .saturating_add(geometry_bytes),
                        maximum,
                    )?;
                    self.bank.set_memory_allowance(
                        maximum
                            .checked_sub(
                                self.source_bytes()
                                    .saturating_add(incoming.charged_bytes())
                                    .saturating_add(geometry_bytes),
                            )
                            .ok_or_else(budget)?,
                    )?;
                    let anchor = incoming.style_at(range.start);
                    let corner = (incoming.get(range.end).is_some()
                        || incoming.merged_ranges().virtual_style(range.end).is_some())
                    .then(|| incoming.style_at(range.end));
                    let (prepared, anchor) = self.bank.prepare_merge(*range, anchor, corner)?;
                    normalized_styles |= prepared
                        .appearances()
                        .iter()
                        .chain(std::iter::once(&anchor))
                        .any(|style| style.get() as usize >= self.source_style_count);
                    let available = maximum
                        .checked_sub(
                            self.source_bytes()
                                .saturating_add(self.bank.charged_bytes())
                                .saturating_add(geometry_bytes),
                        )
                        .ok_or_else(budget)?;
                    incoming.set_memory_allowance(
                        available
                            .min(self.options.workbook.sheet.max_bytes)
                            .min(self.options.resources.max_materialized_bytes),
                    )?;
                    incoming.edit().merge_prepared(prepared, anchor)?;
                }
                Ok(())
            })();
            drop(merges);
            if let Err(error) = normalized {
                drop(incoming);
                self.rebalance()?;
                return Err(error);
            }
            let mut hyperlink_values_dirty = false;
            if self.sheets[index].hyperlinks_requested {
                let available = maximum
                    .saturating_sub(self.managed_retained_bytes())
                    .saturating_sub(incoming.charged_bytes());
                let result = (|| {
                    let links = self.editor.book.resolve_hyperlinks(
                        self.sheets[index].name.as_ref(),
                        links,
                        available,
                    )?;
                    let model_maximum = incoming
                        .charged_bytes()
                        .saturating_add(available)
                        .min(self.options.workbook.sheet.max_bytes)
                        .min(self.options.resources.max_materialized_bytes);
                    incoming.set_memory_allowance(model_maximum)?;
                    if self.options.bind_hyperlink_values {
                        let value_maximum = model_maximum.saturating_sub(links.heap_bytes());
                        incoming.set_memory_allowance(value_maximum)?;
                        let name = self.sheets[index].name.as_ref();
                        if links.has_source_overlaps() {
                            let scan_allowance =
                                value_maximum.saturating_sub(incoming.charged_bytes());
                            self.editor.visit_hyperlink_values_in_source_order(
                                name,
                                scan_allowance,
                                |area, link, workspace, overridden| {
                                    let maximum = value_maximum.saturating_sub(workspace);
                                    incoming.set_memory_allowance(maximum)?;
                                    hyperlink_values_dirty |= hyperlink_values::bind_declaration(
                                        &mut incoming,
                                        area,
                                        link,
                                        self.options.resources,
                                        maximum,
                                        overridden,
                                    )?;
                                    Ok(())
                                },
                            )?;
                        } else {
                            hyperlink_values_dirty = hyperlink_values::bind(
                                &mut incoming,
                                &links,
                                self.options.resources,
                                value_maximum,
                                |address| self.editor.pending_value(name, address).is_some(),
                            )?;
                        }
                    }
                    incoming.set_memory_allowance(model_maximum)?;
                    incoming.set_hyperlinks(links)
                })();
                if let Err(error) = result {
                    drop(incoming);
                    self.rebalance()?;
                    return Err(error);
                }
            }
            let retained = self
                .bank
                .charged_bytes()
                .saturating_add(self.mapping_bytes())
                .saturating_add(self.package_extra_bytes());
            if let Err(error) = self.editor.apply_pending_model(
                self.sheets[index].name.as_ref(),
                &mut incoming,
                retained,
                maximum,
            ) {
                drop(incoming);
                self.rebalance()?;
                return Err(error);
            }
            incoming.set_visibility(self.bank.sheet(id)?.visibility());
            incoming.mark_clean();
            self.rebalance()?;
            self.bank.replace_sheet(id, incoming)?;
            self.sheets[index].hyperlink_values_dirty = hyperlink_values_dirty;
            self.sheets[index].hyperlinks_loaded = self.sheets[index].hyperlinks_requested;
            self.sheets[index].loaded = true;
            self.sheets[index].normalized_styles = normalized_styles;
            self.rebalance()?;
        }
        self.bank.sheet(id)
    }
    /// Save the original package without consuming source assets or loaded models.
    /// Materialization alone does not mark original parts dirty: untouched rich/
    /// unknown content stays preserved; queued overlays reuse the original editor.
    /// Caller-owned sinks can contain partial output on failure.
    pub fn save<W: Write + Seek>(
        &mut self,
        output: W,
        options: SaveOptions,
    ) -> Result<(W, SaveStats)> {
        self.prepare_hyperlink_values_for_save()?;
        self.prepare_features_for_save()?;
        #[cfg(not(target_arch = "wasm32"))]
        self.prepare_created_spools_for_save(options)?;
        let mapping_bytes = self.mapping_bytes();
        #[cfg(not(target_arch = "wasm32"))]
        let created_spools: std::collections::HashMap<
            SheetId,
            &created_spool::CreatedSheetSpool,
        > = self
            .sheets
            .iter()
            .filter_map(|source| {
                source
                    .created_spool
                    .as_ref()
                    .map(|spool| (source.id, spool))
            })
            .collect();
        let result = self.editor.save_with_models(
            output,
            options,
            Some(&self.bank),
            mapping_bytes,
            self.options.read.data_only,
            #[cfg(not(target_arch = "wasm32"))]
            &created_spools,
        );
        #[cfg(not(target_arch = "wasm32"))]
        drop(created_spools);
        self.editor.keep_model_caches = false;
        let result = result?;
        self.bank
            .set_active_view_index(self.editor.active_view_index());
        Ok(result)
    }
    /// Save to a path atomically: the target is replaced only after the
    /// complete package is written and flushed, and is unchanged on failure.
    /// Saving over the source path is safe. See [`crate::write_atomically`].
    pub fn save_path(&mut self, path: impl AsRef<Path>, options: SaveOptions) -> Result<SaveStats> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.prepare_hyperlink_values_for_save()?;
            self.prepare_features_for_save()?;
            self.prepare_created_spools_for_save(options)?;
            let mapping_bytes = self.mapping_bytes();
            let created_spools: std::collections::HashMap<
                SheetId,
                &created_spool::CreatedSheetSpool,
            > = self
                .sheets
                .iter()
                .filter_map(|source| {
                    source
                        .created_spool
                        .as_ref()
                        .map(|spool| (source.id, spool))
                })
                .collect();
            let result = self.editor.save_with_models_path(
                path,
                options,
                Some(&self.bank),
                mapping_bytes,
                self.options.read.data_only,
                &created_spools,
            );
            drop(created_spools);
            self.editor.keep_model_caches = false;
            let stats = result?;
            self.bank
                .set_active_view_index(self.editor.active_view_index());
            Ok(stats)
        }
        #[cfg(target_arch = "wasm32")]
        {
            crate::write_atomically(path, |file| Ok(self.save(file, options)?.1))
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn total_cell_count(&self) -> usize {
        self.sheets
            .iter()
            .filter_map(|sheet| sheet.created_spool.as_ref())
            .map(created_spool::CreatedSheetSpool::cell_count)
            .fold(self.bank.cell_count(), usize::saturating_add)
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn materialize_created_spool(&mut self, index: usize) -> Result<()> {
        let Some(mut spool) = self.sheets[index].created_spool.take() else {
            return Ok(());
        };
        let id = self.sheets[index].id;
        let result = (|| -> Result<()> {
            self.rebalance()?;
            let mut incoming = Worksheet::new(
                self.bank.sheet(id)?.name(),
                EditLimits {
                    max_bytes: self
                        .options
                        .workbook
                        .sheet
                        .max_bytes
                        .min(self.options.resources.max_materialized_bytes),
                    max_cells: self.options.workbook.sheet.max_cells.min(
                        self.options
                            .workbook
                            .max_cells
                            .saturating_sub(self.bank.cell_count()),
                    ),
                },
            )?;
            incoming.set_visibility(self.bank.sheet(id)?.visibility());
            let mut read_options = self.options.read.clone();
            read_options.cell_metadata_policy =
                crabxl_core::CellMetadataReadPolicy::RetainAllReferences;
            spool.materialize_into(
                &mut incoming,
                self.bank.style_catalog(),
                self.options.resources,
                read_options,
            )?;
            self.bank.replace_sheet(id, incoming)?;
            Ok(())
        })();
        if let Err(error) = result {
            self.sheets[index].created_spool = Some(spool);
            let _ = self.rebalance();
            return Err(error);
        }
        self.sheets[index].loaded = true;
        self.rebalance()?;
        Ok(())
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn materialize_created_spool_by_id(&mut self, id: SheetId) -> Result<()> {
        if let Some(index) = self
            .sheets
            .iter()
            .position(|sheet| sheet.id == id && sheet.created_spool.is_some())
        {
            self.materialize_created_spool(index)?;
        }
        Ok(())
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn prepare_created_spools_for_save(&mut self, options: SaveOptions) -> Result<()> {
        let target_level = options
            .compression_level
            .unwrap_or(crate::writer::DEFAULT_COMPRESSION_LEVEL);
        let iso_dates = self.editor.iso_dates();
        let data_only = self.options.read.data_only;
        let mut to_materialize = Vec::new();
        for (index, source) in self.sheets.iter_mut().enumerate() {
            let Some(spool) = source.created_spool.as_mut() else {
                continue;
            };
            let id = source.id;
            let sheet = self.bank.sheet(id)?;
            let eligible = spool.level() == target_level
                && (!spool.has_dates() || (spool.epoch() == self.bank.epoch() && !iso_dates))
                && !data_only
                && source
                    .features
                    .as_ref()
                    .is_none_or(|state| state.current == state.source)
                && !self.editor.has_created_feature_patch(id)
                && sheet.hyperlinks().is_empty()
                && sheet.merged_ranges().ranges().is_empty()
                && sheet.dimensions().rows().is_empty()
                && sheet.dimensions().columns().is_empty()
                && sheet.sheet_views().is_none()
                && sheet.print_settings().is_none()
                && spool.uncompressed() <= self.options.resources.max_part_bytes;
            if eligible {
                spool.finalize()?;
            } else {
                to_materialize.push(index);
            }
        }
        for index in to_materialize {
            self.materialize_created_spool(index)?;
        }
        Ok(())
    }
    /// Release all loaded models and source caches, returning the caller's
    /// original seekable source without closing a caller-owned borrowed handle.
    pub fn into_source(self) -> R {
        self.editor.into_source()
    }
}
fn budget() -> Error {
    Error::new(
        ErrorKind::MemoryBudgetExceeded,
        "Loaded source/model aggregate allowance exceeded",
    )
}
