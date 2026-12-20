//! Catalog operations for the canonical LoadedWorkbook owner.
use super::*;

impl<R: Read + Seek> LoadedWorkbook<R> {
    /// Create a chart-only sheet that can receive drawings later.
    pub fn create_empty_chartsheet(&mut self, name: impl Into<Box<str>>) -> Result<SheetId> {
        self.add_sheet_kind(name.into(), None, crate::SheetKind::ChartSheet, None)
    }
    /// Create an empty worksheet in the same source-backed canonical bank.
    /// A bounded catalog/relationship/content-type transaction commits after
    /// source policies and aggregate model/metadata allowances are checked.
    pub fn create_sheet(&mut self, name: impl Into<Box<str>>) -> Result<SheetId> {
        self.add_sheet(name.into(), None)
    }
    /// Copy a sheet completely: cells, styles, dimensions, merges, views,
    /// header/footer, printing, tables, rules, notes and drawings. Table and
    /// pivot names get unique suffixes. Affected unmodeled graphs reject
    /// before mutation.
    pub fn copy_sheet(&mut self, id: SheetId, name: impl Into<Box<str>>) -> Result<SheetId> {
        self.copy_sheet_with(id, name, CopySheetOptions::default())
    }
    /// Copy a sheet and choose which view and header/footer state the copy keeps.
    pub fn copy_sheet_with(
        &mut self,
        id: SheetId,
        name: impl Into<Box<str>>,
        options: CopySheetOptions,
    ) -> Result<SheetId> {
        self.copy_options = options;
        let result = self.add_sheet(name.into(), Some(id));
        self.copy_options = CopySheetOptions::default();
        result
    }
    /// Create a chart-only sheet without materializing worksheet cells.
    pub fn create_chartsheet(
        &mut self,
        name: impl Into<Box<str>>,
        chart: crabxl_core::drawing::Chart,
    ) -> Result<SheetId> {
        chart.anchor.validate()?;
        self.add_sheet_kind(
            name.into(),
            None,
            crate::SheetKind::ChartSheet,
            Some(crabxl_core::SheetFeatures {
                charts: Some(vec![chart]),
                ..Default::default()
            }),
        )
    }
    pub(super) fn add_sheet(&mut self, name: Box<str>, source: Option<SheetId>) -> Result<SheetId> {
        let kind = source
            .and_then(|id| {
                self.sheets
                    .iter()
                    .find(|sheet| sheet.id == id)
                    .map(|sheet| sheet.kind)
            })
            .unwrap_or(crate::SheetKind::Worksheet);
        self.add_sheet_kind(name, source, kind, None)
    }
    fn add_sheet_kind(
        &mut self,
        name: Box<str>,
        source: Option<SheetId>,
        kind: crate::SheetKind,
        features: Option<crabxl_core::SheetFeatures>,
    ) -> Result<SheetId> {
        crate::encode::validate_catalog_name(&name)?;
        let template = if let Some(id) = source {
            #[cfg(not(target_arch = "wasm32"))]
            self.materialize_created_spool_by_id(id)?;
            let maximum = self
                .allowance
                .retained_data_bytes
                .min(self.options.workbook.max_bytes);
            self.editor
                .guard_copy_context(maximum.saturating_sub(self.managed_retained_bytes()))?;
            let source = self
                .sheets
                .iter()
                .find(|entry| entry.id == id)
                .ok_or_else(|| {
                    Error::new(ErrorKind::SheetNotFound, "Unknown copied sheet identity")
                })?;
            let mut template = source.original.or_else(|| self.editor.copy_template(id));
            if let Some(index) = template {
                match self.editor.prepare_copy_template(index) {
                    // The source part holds content the copy cannot carry: copy
                    // the model only, when the data-loss policy allows it.
                    Err(error)
                        if error.kind() == ErrorKind::Unsupported
                            && kind == crate::SheetKind::Worksheet =>
                    {
                        crate::loss::with_policy(self.options.editor.data_loss, || {
                            crate::loss::remove(format_args!(
                                "content of the source sheet that a copy cannot carry ({})",
                                error.message()
                            ))
                        })?;
                        template = None;
                    }
                    result => result?,
                }
            }
            if kind == crate::SheetKind::Worksheet {
                self.hyperlinks(id)?;
                crate::loaded_codec::validate_model(
                    self.bank.sheet(id)?,
                    self.bank.style_catalog(),
                )?;
            }
            template
        } else {
            None
        };
        let copied_features = match source {
            Some(id) => Some(self.copied_features(id, &name)?),
            None => features,
        };
        let copied_metadata = match source
            .filter(|_| kind == crate::SheetKind::Worksheet)
            .and_then(|id| self.sheets.iter().find(|entry| entry.id == id)?.original)
        {
            Some(original) => {
                let name = self.editor.book.sheets()[original].name().to_owned();
                let views = match self.editor.pending_sheet_views(&name).cloned() {
                    Some(views) => Some(views),
                    None if self.copy_options.views => Some(self.editor.sheet_views(&name)?),
                    None => None,
                };
                Some((views, self.editor.pending_print_settings(&name).cloned()))
            }
            None => None,
        };
        let originals = self.original_identities()?;
        let maximum = self
            .allowance
            .retained_data_bytes
            .min(self.options.workbook.max_bytes);
        let allowance = maximum.saturating_sub(self.managed_retained_bytes());
        let plan = if source.is_some() {
            self.editor.prepare_copy(originals, allowance, template)?
        } else {
            self.editor.prepare_create(originals, allowance)?
        };
        let plan = if kind == crate::SheetKind::ChartSheet {
            self.editor.chartsheet_plan(plan)
        } else {
            plan
        };
        self.sheets.try_reserve_exact(1).map_err(|cause| {
            Error::caused_by(
                ErrorKind::MemoryBudgetExceeded,
                "Cannot allocate created sheet handle",
                cause,
            )
        })?;
        if let Some(source) = source.filter(|_| kind == crate::SheetKind::Worksheet) {
            self.validate_normalized_styles(source)?;
        }
        self.reserve_workbook_patch(
            plan.bytes
                .saturating_add(plan.scratch_bytes)
                .saturating_add(copied_features.as_ref().map_or(0, |features| {
                    size_of::<FeatureState<crabxl_core::SheetFeatures>>() + features.heap_bytes()
                }))
                .saturating_add(copied_metadata.as_ref().map_or(0, |(views, printing)| {
                    views
                        .as_ref()
                        .map_or(0, crabxl_core::SheetViews::memory_bytes)
                        .saturating_add(
                            printing
                                .as_ref()
                                .map_or(0, crabxl_core::PrintSettings::memory_bytes),
                        )
                })),
        )?;
        let view = self.active_view_index();
        let incoming = if let Some(id) = source {
            self.bank.copy_sheet(id, name)
        } else {
            self.bank.create_sheet(name)
        };
        let id = match incoming {
            Ok(id) => id,
            Err(error) => {
                self.rebalance()?;
                return Err(error);
            }
        };
        if let Some((views, printing)) = copied_metadata {
            let result = (|| {
                if let Some(views) = views {
                    self.bank.sheet_mut(id)?.set_sheet_views(Some(views))?;
                }
                if let Some(printing) = printing {
                    self.bank
                        .sheet_mut(id)?
                        .set_print_settings(Some(printing))?;
                }
                Ok(())
            })();
            if let Err(error) = result {
                self.bank.remove_sheet(id)?;
                self.bank.set_active_view_index(view);
                self.rebalance()?;
                return Err(error);
            }
        }
        self.sheets.push(SourceSheet {
            id,
            name: "".into(),
            loaded: true,
            kind,
            original: None,
            normalized_styles: false,
            hyperlinks_requested: true,
            hyperlinks_loaded: true,
            hyperlink_values_dirty: false,
            append_scan: None,
            features: copied_features.map(|current| {
                Box::new(FeatureState {
                    source: crabxl_core::SheetFeatures::default(),
                    current,
                })
            }),
            #[cfg(not(target_arch = "wasm32"))]
            created_spool: None,
        });
        self.editor.commit_create(plan, id);
        if let Some(source) = source {
            self.export_normalized_styles(source);
        }
        self.bank.set_active_view_index(view);
        self.rebalance()?;
        Ok(id)
    }
    /// Remove a supported worksheet and return its detached canonical model.
    /// Package graph ownership is validated before loading or modifying cells.
    /// Source parts stay available as immutable templates for existing copies.
    pub fn remove_sheet(&mut self, id: SheetId) -> Result<Worksheet> {
        let index = self
            .sheets
            .iter()
            .position(|source| source.id == id)
            .ok_or_else(|| {
                Error::new(ErrorKind::SheetNotFound, "Unknown removed sheet identity")
            })?;
        let original = self.sheets[index].original;
        let maximum = self
            .allowance
            .retained_data_bytes
            .min(self.options.workbook.max_bytes);
        let drop_part = match original {
            Some(original) => self.editor.check_remove_graph(
                original,
                maximum.saturating_sub(self.managed_retained_bytes()),
            )?,
            None => true,
        };
        if self.sheets[index].kind == crate::SheetKind::Worksheet {
            self.hyperlinks(id)?;
        }
        let originals = self.original_identities()?;
        let plan = self.editor.prepare_remove(
            id,
            originals,
            original,
            drop_part,
            maximum.saturating_sub(self.managed_retained_bytes()),
        )?;
        let removed_name: Box<str> = self.bank.sheet(id)?.name().into();
        let removed_display = self
            .bank
            .sheets()
            .position(|(sheet, _)| sheet == id)
            .ok_or_else(|| Error::new(ErrorKind::SheetNotFound, "Unknown loaded sheet identity"))?
            as u32;
        let sheet_edit = crabxl_core::SheetEdit::Delete {
            name: removed_name.clone(),
            index: removed_display,
        };
        let ref_plan = self.plan_sheet_edit(&sheet_edit, Some(id))?;
        self.reserve_workbook_patch(plan.bytes.saturating_add(plan.scratch_bytes))?;
        let view = self.active_view_index();
        let detached = match self.bank.remove_sheet(id) {
            Ok(sheet) => sheet,
            Err(error) => {
                self.rebalance()?;
                return Err(error);
            }
        };
        self.sheets.remove(index);
        self.bank.set_active_view_index(view);
        self.editor.commit_remove(plan, view);
        self.apply_sheet_edit(ref_plan)?;
        self.rebalance()?;
        Ok(detached)
    }
    pub(super) fn original_identities(&self) -> Result<Vec<SheetId>> {
        let mut originals = Vec::new();
        if self.editor.membership_is_dirty() {
            return Ok(originals);
        }
        originals
            .try_reserve_exact(self.sheets.len())
            .map_err(|cause| {
                Error::caused_by(
                    ErrorKind::MemoryBudgetExceeded,
                    "Cannot allocate original catalog handles",
                    cause,
                )
            })?;
        originals.extend(
            self.sheets
                .iter()
                .filter(|source| source.original.is_some())
                .map(|source| source.id),
        );
        Ok(originals)
    }
    /// Rename a stable source-backed identity without decoding unaffected sheets
    /// or changing its original part. Rewrites formulas, defined names, charts, pivot caches,
    /// conditional formats, data validations, and internal hyperlinks that
    /// reference the renamed sheet.
    pub fn rename_sheet(&mut self, id: SheetId, name: impl Into<Box<str>>) -> Result<()> {
        self.rename_sheet_inner(id, name, true)
    }

    /// Rename a sheet without rewriting formulas, defined names, or other
    /// references that mention the old sheet name (matching openpyxl's
    /// `Worksheet.title` assignment).
    pub fn rename_sheet_without_rewriting(
        &mut self,
        id: SheetId,
        name: impl Into<Box<str>>,
    ) -> Result<()> {
        self.rename_sheet_inner(id, name, false)
    }

    fn rename_sheet_inner(
        &mut self,
        id: SheetId,
        name: impl Into<Box<str>>,
        rewrite_references: bool,
    ) -> Result<()> {
        let index = self
            .sheets
            .iter()
            .position(|sheet| sheet.id == id)
            .ok_or_else(|| Error::new(ErrorKind::SheetNotFound, "Unknown loaded sheet identity"))?;
        let name = name.into();
        crate::encode::validate_catalog_name(&name)?;
        let old_name: Box<str> = self.bank.sheet(id)?.name().into();
        if old_name.as_ref() == name.as_ref() {
            return Ok(());
        }
        let sheet_edit = rewrite_references.then(|| crabxl_core::SheetEdit::Rename {
            old_name,
            new_name: name.clone(),
        });
        if self.editor.membership_is_dirty() {
            let planned = self.editor.prepare_membership_metadata()?;
            self.reserve_workbook_patch(planned)?;
            let ref_plan = match sheet_edit.as_ref() {
                Some(edit) => Some(self.plan_sheet_edit(edit, None)?),
                None => None,
            };
            if let Err(error) = self.bank.rename_sheet(id, name) {
                self.rebalance()?;
                return Err(error);
            }
            self.editor
                .commit_active_view(self.active_view_index(), planned);
            if let Some(ref_plan) = ref_plan {
                self.apply_sheet_edit(ref_plan)?;
            }
            return self.rebalance();
        }
        let planned = self.editor.prepare_name(index, &name)?;
        self.reserve_workbook_patch(planned)?;
        let ref_plan = match sheet_edit.as_ref() {
            Some(edit) => Some(self.plan_sheet_edit(edit, None)?),
            None => None,
        };
        let patch_name = name.clone();
        if let Err(error) = self.bank.rename_sheet(id, name) {
            self.rebalance()?;
            return Err(error);
        }
        self.editor.commit_name(index, patch_name, planned);
        if let Some(ref_plan) = ref_plan {
            self.apply_sheet_edit(ref_plan)?;
        }
        self.rebalance()
    }
    /// Reorder a source sheet to a zero-based display position without decoding
    /// cells. Retain the active display index, matching public reference behavior.
    /// Affected local defined-name/catalog graphs reject before mutation.
    pub fn move_sheet(&mut self, id: SheetId, position: usize) -> Result<()> {
        let index = self
            .sheets
            .iter()
            .position(|sheet| sheet.id == id)
            .ok_or_else(|| Error::new(ErrorKind::SheetNotFound, "Unknown loaded sheet identity"))?;
        let current = self
            .bank
            .sheets()
            .position(|(sheet, _)| sheet == id)
            .ok_or_else(|| Error::new(ErrorKind::SheetNotFound, "Unknown loaded sheet identity"))?;
        if current == position {
            return Ok(());
        }
        if self.editor.membership_is_dirty() {
            let planned = self.editor.prepare_membership_metadata()?;
            self.reserve_workbook_patch(planned)?;
            let view = self.active_view_index();
            if let Err(error) = self.bank.move_sheet(id, position) {
                self.rebalance()?;
                return Err(error);
            }
            self.bank.set_active_view_index(view);
            self.editor.commit_active_view(view, planned);
            self.sync_defined_names_for_move(current as u32, position as u32)?;
            return self.rebalance();
        }
        self.rebalance()?;
        let maximum = self
            .allowance
            .retained_data_bytes
            .min(self.options.workbook.max_bytes);
        let plan = self.editor.prepare_order(
            index,
            position,
            maximum.saturating_sub(self.managed_retained_bytes()),
        )?;
        self.reserve_workbook_patch(plan.bytes.saturating_add(plan.scratch_bytes))?;
        let view = plan.view_index;
        self.bank.move_sheet(id, position)?;
        self.bank.set_active_view_index(view);
        self.editor.commit_order(plan);
        self.sync_defined_names_for_move(current as u32, position as u32)?;
        self.rebalance()
    }
    /// Select a visible original sheet by stable identity without materializing
    /// its cells. Signed/unsupported metadata and resource failures reject before
    /// changing the bank or its pending original-package view.
    pub fn set_active_sheet(&mut self, id: SheetId) -> Result<()> {
        let index = self
            .bank
            .sheets()
            .position(|(sheet, _)| sheet == id)
            .ok_or_else(|| Error::new(ErrorKind::SheetNotFound, "Unknown loaded sheet identity"))?;
        if self.editor.membership_is_dirty() {
            let planned = self.editor.prepare_membership_metadata()?;
            self.reserve_workbook_patch(planned)?;
            if let Err(error) = self.bank.set_active_sheet(id) {
                self.rebalance()?;
                return Err(error);
            }
            self.editor.commit_active_view(index as i64, planned);
            return self.rebalance();
        }
        let planned = self.editor.prepare_active(index)?;
        self.reserve_workbook_patch(planned)?;
        self.bank.set_active_sheet(id)?;
        self.editor.commit_active(index, planned);
        self.rebalance()
    }
    /// Select a deferred display view without loading worksheet cells.
    pub fn set_active_view_index(&mut self, index: i64) -> Result<()> {
        let planned = if self.editor.membership_is_dirty() {
            self.editor.prepare_membership_metadata()?
        } else {
            self.editor.prepare_active_view(index)?
        };
        self.reserve_workbook_patch(planned)?;
        self.bank.set_active_view_index(index);
        self.editor.commit_active_view(index, planned);
        self.rebalance()
    }
    /// Current signed view, including an unselected or relative request.
    pub fn active_view_index(&self) -> i64 {
        self.editor.active_view_index()
    }
    /// Change original catalog visibility without materializing worksheet cells.
    /// All-hidden intermediate states are allowed; saving requires a visible sheet.
    /// Validation and joint allowance checks precede model and overlay changes.
    pub fn set_sheet_visibility(
        &mut self,
        id: SheetId,
        visibility: crabxl_core::SheetVisibility,
    ) -> Result<()> {
        if self.editor.membership_is_dirty() {
            let planned = self.editor.prepare_membership_metadata()?;
            self.reserve_workbook_patch(planned)?;
            let view = self.active_view_index();
            if let Err(error) = self.bank.set_sheet_visibility(id, visibility) {
                self.rebalance()?;
                return Err(error);
            }
            self.bank.set_active_view_index(view);
            self.editor.commit_active_view(view, planned);
            return self.rebalance();
        }
        let index = self
            .sheets
            .iter()
            .position(|sheet| sheet.id == id)
            .ok_or_else(|| Error::new(ErrorKind::SheetNotFound, "Unknown loaded sheet identity"))?;
        let planned = self.editor.prepare_visibility(index)?;
        self.reserve_workbook_patch(planned)?;
        self.bank.set_sheet_visibility(id, visibility)?;
        self.editor.commit_visibility(index, visibility, planned);
        self.rebalance()
    }
    /// Atomically update visibility and a deferred view for a UI holding both
    /// controls. All validation/resource reservation precedes either change.
    pub fn set_sheet_visibility_and_active_view(
        &mut self,
        id: SheetId,
        visibility: crabxl_core::SheetVisibility,
        view_index: i64,
    ) -> Result<()> {
        if self.editor.membership_is_dirty() {
            let planned = self.editor.prepare_membership_metadata()?;
            self.reserve_workbook_patch(planned)?;
            if let Err(error) = self.bank.set_sheet_visibility(id, visibility) {
                self.rebalance()?;
                return Err(error);
            }
            self.bank.set_active_view_index(view_index);
            self.editor.commit_active_view(view_index, planned);
            return self.rebalance();
        }
        let index = self
            .sheets
            .iter()
            .position(|sheet| sheet.id == id)
            .ok_or_else(|| Error::new(ErrorKind::SheetNotFound, "Unknown loaded sheet identity"))?;
        let planned = self.editor.prepare_visibility(index)?;
        self.reserve_workbook_patch(planned)?;
        self.bank.set_sheet_visibility(id, visibility)?;
        self.bank.set_active_view_index(view_index);
        self.editor.commit_visibility(index, visibility, planned);
        self.editor.commit_active_view(view_index, planned);
        self.rebalance()
    }
    pub(super) fn reserve_workbook_patch(&mut self, planned: usize) -> Result<()> {
        let mapping = self.mapping_bytes();
        let package = self
            .package_extra_bytes()
            .saturating_sub(self.editor.patch_bytes())
            .saturating_add(planned);
        let retained = mapping
            .saturating_add(package)
            .saturating_add(self.bank.charged_bytes());
        let maximum = self
            .allowance
            .retained_data_bytes
            .min(self.options.workbook.max_bytes);
        self.editor
            .book
            .rebalance_strings_for_retained(retained, maximum)?;
        let available = maximum
            .checked_sub(
                mapping
                    .saturating_add(package)
                    .saturating_add(self.editor.book.retained_source_bytes()),
            )
            .ok_or_else(budget)?;
        self.bank.set_memory_allowance(available)
    }

    fn sync_defined_names_for_move(&mut self, from: u32, to: u32) -> Result<()> {
        if self.workbook_features.is_none() {
            return Ok(());
        }
        let edit = crabxl_core::SheetEdit::Move { from, to };
        let names = self.workbook_features()?.defined_names.clone();
        if let Some(updated) = edit.update_defined_names(&names)? {
            let mut features = self.workbook_features()?.clone();
            features.defined_names = updated;
            self.set_workbook_features(features)?;
        }
        Ok(())
    }

    fn plan_sheet_edit(
        &mut self,
        edit: &crabxl_core::SheetEdit,
        skip_sheet: Option<SheetId>,
    ) -> Result<SheetRefPlan> {
        let needle = match edit {
            crabxl_core::SheetEdit::Rename { old_name, .. } => old_name.as_ref(),
            crabxl_core::SheetEdit::Delete { name, .. } => name.as_ref(),
            crabxl_core::SheetEdit::Move { .. } => return Ok(SheetRefPlan::default()),
        };
        let mut plan = SheetRefPlan::default();

        // Check chartsheets (always small XML parts).
        let chartsheets: Vec<SheetId> = self
            .sheets
            .iter()
            .filter(|entry| {
                entry.kind == crate::SheetKind::ChartSheet && Some(entry.id) != skip_sheet
            })
            .map(|entry| entry.id)
            .collect();
        for other in chartsheets {
            let mut charts = self.sheet_charts(other)?.to_vec();
            let mut changed = false;
            for chart in &mut charts {
                if let Some(space) = edit.update_chart(&chart.space)? {
                    chart.space = space;
                    changed = true;
                }
            }
            if changed {
                plan.charts.push((other, charts));
            }
        }

        // Check worksheets lazily: skip unmaterialized source sheets whose XML
        // and drawing/chart/pivot parts cannot possibly reference `needle`.
        let worksheets: Vec<(SheetId, Option<usize>, bool, bool)> = self
            .sheets
            .iter()
            .filter(|entry| {
                entry.kind == crate::SheetKind::Worksheet && Some(entry.id) != skip_sheet
            })
            .map(|entry| {
                (
                    entry.id,
                    entry.original,
                    entry.loaded,
                    entry.features.is_some(),
                )
            })
            .collect();
        for (other, original, loaded, has_features) in worksheets {
            if !loaded
                && !has_features
                && let Some(orig) = original
                && !self.editor.sheet_may_reference(orig, needle)?
            {
                continue;
            }
            let host = self.bank.sheet(other)?.name().to_owned();

            // Pivot caches.
            let pivots = self.sheet_pivots(other)?.to_vec();
            if !pivots.is_empty() {
                let mut updated_pivots = pivots.clone();
                let mut pivots_changed = false;
                for pivot in &mut updated_pivots {
                    if let Some(updated) = edit.update_pivot(pivot, &host)? {
                        *pivot = updated;
                        pivots_changed = true;
                    }
                }
                if pivots_changed {
                    plan.pivots.push((other, updated_pivots));
                }
            }

            // Charts.
            let charts = self.sheet_charts(other)?.to_vec();
            if !charts.is_empty() {
                let mut updated_charts = charts.clone();
                let mut charts_changed = false;
                for chart in &mut updated_charts {
                    if let Some(space) = edit.update_chart(&chart.space)? {
                        chart.space = space;
                        charts_changed = true;
                    }
                }
                if charts_changed {
                    plan.charts.push((other, updated_charts));
                }
            }

            // Conditional formatting & data validation formulas.
            if let Some(features) = edit.update_sheet_features(self.sheet_features(other)?)? {
                plan.features.push((other, features));
            }

            // Internal hyperlink locations.
            let mut links = Vec::new();
            for (address, link) in self.hyperlinks(other)?.iter() {
                let Some(location) = link.location.as_deref() else {
                    continue;
                };
                if let Some(updated) = edit.update_formula(location)? {
                    let mut link = link.clone();
                    link.location = Some(updated.into());
                    links.push((address, link));
                }
            }
            if !links.is_empty() {
                plan.links.push((other, links));
            }

            // Cell formulas.
            let mut formulas = Vec::new();
            for cell in self.sheet(other)?.cells() {
                if let Some(value) = edit.update_value(&cell.value)? {
                    formulas.push((cell.address, value));
                }
            }
            if !formulas.is_empty() {
                plan.formulas.push((other, formulas));
            }
        }

        // Defined names (only load workbook_features if already loaded or present).
        if self.workbook_features.is_some() || self.editor.workbook_has_defined_names()? {
            let names = self.workbook_features()?.defined_names.clone();
            plan.names = edit.update_defined_names(&names)?;
        }

        Ok(plan)
    }

    fn apply_sheet_edit(&mut self, plan: SheetRefPlan) -> Result<()> {
        for (sheet, formulas) in plan.formulas {
            for (address, value) in formulas {
                self.upsert_value(sheet, address, value)?;
            }
        }
        for (sheet, links) in plan.links {
            for (address, link) in links {
                self.set_hyperlink(sheet, address, Some(link))?;
            }
        }
        for (sheet, features) in plan.features {
            self.set_sheet_features(sheet, features)?;
        }
        for (sheet, charts) in plan.charts {
            self.set_sheet_charts(sheet, charts)?;
        }
        for (sheet, pivots) in plan.pivots {
            self.set_sheet_pivots(sheet, pivots)?;
        }
        if let Some(names) = plan.names {
            let mut features = self.workbook_features()?.clone();
            features.defined_names = names;
            self.set_workbook_features(features)?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct SheetRefPlan {
    formulas: Vec<(SheetId, Vec<(CellAddress, CellValue)>)>,
    links: Vec<(SheetId, Vec<(CellAddress, crabxl_core::Hyperlink)>)>,
    features: Vec<(SheetId, crabxl_core::SheetFeatures)>,
    charts: Vec<(SheetId, Vec<crabxl_core::drawing::Chart>)>,
    pivots: Vec<(SheetId, Vec<crabxl_core::features::PivotTable>)>,
    names: Option<Vec<crabxl_core::features::DefinedName>>,
}
