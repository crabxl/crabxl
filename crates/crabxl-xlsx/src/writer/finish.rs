// SPDX-License-Identifier: MIT
// Sequential spooling, scalar XML layouts and packaging adapted from rust_xlsxwriter,
// Copyright 2022-2026 John McNamara. Source provenance: third_party/ports.json.

//! Finish operations for the single workbook writer owner.
use super::*;

impl WorkbookWriter {
    /// Return progress and peak logical temporary storage.
    pub fn stats(&self) -> WriteStats {
        self.stats
    }
    /// Set the ZIP level for packaging without changing worksheet spools.
    pub fn set_compression_level(&mut self, level: Option<u8>) -> Result<()> {
        self.ensure_open()?;
        validate_compression_level(level)?;
        self.options.compression_level = level;
        Ok(())
    }
    /// Set the active display sheet before packaging. Finish validates the index.
    pub fn set_active_sheet(&mut self, index: usize) -> Result<()> {
        self.ensure_open()?;
        self.options.active_sheet = index;
        self.view_index = None;
        Ok(())
    }
    /// Request a relative, hidden or out-of-range view for compatible output.
    /// This does not change which temporary worksheet receives new rows.
    pub fn set_active_view_index(&mut self, index: i64) -> Result<()> {
        self.ensure_open()?;
        self.view_index = Some(index);
        Ok(())
    }
    /// Preflight a deferred view against stored, paused and active sheet states.
    /// No temporary files are packaged and no output sink is touched.
    pub fn active_view_selection(&self) -> Result<crabxl_core::ActiveViewSelection> {
        self.ensure_open()?;
        crabxl_core::normalize_active_view(
            self.view_index.unwrap_or(self.options.active_sheet as i64),
            self.sheet_order.len(),
            |position| {
                let index = self
                    .sheet_order
                    .get(position)
                    .copied()
                    .unwrap_or(usize::MAX);
                self.sheets
                    .iter()
                    .find(|sheet| sheet.id == index)
                    .map(|sheet| sheet.visibility)
                    .or_else(|| {
                        self.paused
                            .iter()
                            .find(|sheet| sheet.id == index)
                            .map(|sheet| sheet.visibility)
                    })
                    .or_else(|| {
                        self.active
                            .as_ref()
                            .filter(|sheet| sheet.id == index)
                            .map(|sheet| sheet.visibility)
                    })
                    .unwrap_or(crabxl_core::SheetVisibility::Visible)
            },
        )
    }
    /// Set temporal storage before any rows are committed. Already serialized
    /// values cannot be reinterpreted by changing the epoch or ISO policy.
    pub fn set_temporal_options(&mut self, date_1904: bool, iso_dates: bool) -> Result<()> {
        self.ensure_open()?;
        if self.stats.rows != 0 {
            return Err(state(
                "Temporal options cannot change after rows are written",
            ));
        }
        self.options.date_1904 = date_1904;
        self.options.iso_dates = iso_dates;
        Ok(())
    }
    /// Bytes currently retained in owned temporary worksheets, including buffers.
    pub fn temporary_bytes(&self) -> u64 {
        self.temporary_bytes
    }
    /// Remove all owned temporary files without producing a workbook. Idempotent;
    /// attempts every cleanup even if one fails and retains failed paths for retry.
    /// Caller output has not been opened.
    pub fn abort(&mut self) -> Result<()> {
        self.aborted = true;
        let mut first_error = None;
        let mut remaining = Vec::new();
        for path in self.cleanup_paths.drain(..) {
            if let Err(error) = std::fs::remove_file(&path)
                && error.kind() != io::ErrorKind::NotFound
            {
                if first_error.is_none() {
                    first_error = Some(io_error(
                        "Cannot retry worksheet temporary-file cleanup",
                        error,
                    ));
                }
                remaining.push(path);
            }
        }
        let mut cleanup = |file: NamedSpool| {
            if let Err((path, error)) = file.remove() {
                if first_error.is_none() {
                    first_error = Some(io_error("Cannot remove writer temporary file", error));
                }
                remaining.push(path);
            }
        };
        for active in self.active.take().into_iter().chain(self.paused.drain(..)) {
            if let Some(file) = active.output.into_file() {
                cleanup(file);
            }
            if let Some(events) = active.live_events {
                cleanup(events.into_file());
            }
            for file in active
                .link_spool
                .into_iter()
                .flat_map(hyperlinks::LinkSpool::into_files)
            {
                cleanup(file);
            }
        }
        for sheet in self.sheets.drain(..) {
            if let Some(file) = sheet.file {
                cleanup(file);
            }
            if let Some(events) = sheet.live_events {
                cleanup(events.into_file());
            }
            if let Some(file) = sheet.relationship_spool {
                cleanup(file);
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.direct_zip = None;
        }
        if let Some(store) = self.live_links.take() {
            for file in store.into_files() {
                cleanup(file);
            }
        }
        self.cleanup_paths = remaining;
        self.sheets = Vec::new();
        self.paused = Vec::new();
        self.styles = None;
        self.options.theme = crate::ThemeWritePolicy::Omit;
        self.row_buffer.data = Vec::new();
        self.temporary_bytes = 0;
        first_error.map_or(Ok(()), Err)
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn has_direct_zip(&self) -> bool {
        self.direct_zip.is_some()
            || self
                .active
                .as_ref()
                .is_some_and(|s| matches!(s.output, SheetOutput::Direct(_)))
            || self
                .paused
                .iter()
                .any(|s| matches!(s.output, SheetOutput::Direct(_)))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn finish_direct_archive(
        &mut self,
        mut identity: impl FnMut(u64, Option<&str>) -> Result<()>,
    ) -> Result<crate::direct_zip::DirectZip> {
        if self.poisoned {
            return Err(state("Writer is poisoned after a previous failure"));
        }
        if !self.has_direct_zip() {
            return Err(state("Writer was not created with create_file; use finish"));
        }
        self.close_sheet()?;
        while let Some(active) = self.paused.pop() {
            self.active = Some(active);
            self.close_sheet()?;
        }
        let mut direct = self
            .direct_zip
            .take()
            .ok_or_else(|| state("Direct ZIP staging file is unavailable"))?;
        let order = &self.sheet_order;
        self.sheets
            .sort_by_cached_key(|sheet| order.iter().position(|id| *id == sheet.id));
        if self.sheets.is_empty() {
            return Err(state("A workbook requires at least one worksheet"));
        }
        let active_view = if self.view_index.is_some() {
            Some(self.active_view_selection()?)
        } else {
            None
        };
        if active_view.is_none() && self.options.active_sheet >= self.sheets.len() {
            return Err(state("Active sheet index is outside the completed catalog"));
        }
        let first_visible = self
            .sheets
            .iter()
            .position(|sheet| sheet.visibility == crabxl_core::SheetVisibility::Visible)
            .ok_or_else(|| state("A workbook requires at least one visible sheet"))?;
        if active_view.is_none()
            && self.sheets[self.options.active_sheet].visibility
                != crabxl_core::SheetVisibility::Visible
        {
            self.options.active_sheet = self
                .sheets
                .iter()
                .enumerate()
                .skip(self.options.active_sheet)
                .find(|(_, sheet)| sheet.visibility == crabxl_core::SheetVisibility::Visible)
                .map_or(first_visible, |(index, _)| index);
        }
        let counts = self.metadata_counts.unwrap_or((0, 0));
        if self.annotation_maxima.0 > counts.0 || self.annotation_maxima.1 > counts.1 {
            return Err(state(
                "Workbook metadata changed after annotated cells were written",
            ));
        }
        let level = self
            .options
            .compression_level
            .unwrap_or(DEFAULT_COMPRESSION_LEVEL);
        let options = compression_options(self.options.compression_level);
        let live_maximum = self
            .options
            .max_metadata_bytes
            .saturating_sub(self.catalog_bytes())
            .saturating_sub(self.style_memory_bytes());
        let sheet_parts = assign_sheet_parts(&self.sheets);
        // Drop any direct-streamed worksheet entries whose sheet was removed before finish.
        direct.retain_entries(|name| sheet_parts.iter().any(|p| p == name));
        for (sheet, part) in self.sheets.iter_mut().zip(sheet_parts.iter()) {
            let mut external = false;
            if sheet.direct_part.is_none() {
                let precompressed = sheet
                    .compressed_level
                    .filter(|_| sheet.live_events.is_none());
                if let Some(compressed_level) = precompressed {
                    if compressed_level == level {
                        let copy_res = if let Some(bytes) = sheet.compressed_memory.as_deref() {
                            (|| -> io::Result<()> {
                                let mut archive = zip::ZipArchive::new(io::Cursor::new(bytes))
                                    .map_err(io::Error::other)?;
                                let mut entry =
                                    archive.by_index_raw(0).map_err(io::Error::other)?;
                                let method = match entry.compression() {
                                    zip::CompressionMethod::Stored => 0u16,
                                    _ => 8u16,
                                };
                                direct.write_raw_entry(
                                    part,
                                    method,
                                    entry.crc32(),
                                    entry.compressed_size(),
                                    entry.size(),
                                    &mut entry,
                                )
                            })()
                        } else if let Some(reopened) = sheet.reopened_spool.as_mut() {
                            (|| -> io::Result<()> {
                                reopened.rewind()?;
                                let mut archive = zip::ZipArchive::new(BufReader::with_capacity(
                                    self.options.buffer_bytes.max(256 * 1024),
                                    reopened,
                                ))
                                .map_err(io::Error::other)?;
                                let mut entry =
                                    archive.by_index_raw(0).map_err(io::Error::other)?;
                                let method = match entry.compression() {
                                    zip::CompressionMethod::Stored => 0u16,
                                    _ => 8u16,
                                };
                                direct.write_raw_entry(
                                    part,
                                    method,
                                    entry.crc32(),
                                    entry.compressed_size(),
                                    entry.size(),
                                    &mut entry,
                                )
                            })()
                        } else {
                            let file = sheet
                                .file
                                .as_mut()
                                .ok_or_else(|| state("Missing worksheet temporary file"))?;
                            (|| -> io::Result<()> {
                                file.rewind()?;
                                let mut archive = zip::ZipArchive::new(BufReader::with_capacity(
                                    self.options.buffer_bytes.max(256 * 1024),
                                    file,
                                ))
                                .map_err(io::Error::other)?;
                                let mut entry =
                                    archive.by_index_raw(0).map_err(io::Error::other)?;
                                let method = match entry.compression() {
                                    zip::CompressionMethod::Stored => 0u16,
                                    _ => 8u16,
                                };
                                direct.write_raw_entry(
                                    part,
                                    method,
                                    entry.crc32(),
                                    entry.compressed_size(),
                                    entry.size(),
                                    &mut entry,
                                )
                            })()
                        };
                        copy_res.map_err(|error| {
                            io_error("Cannot package worksheet temporary file", error)
                                .with_part(part)
                        })?;
                    } else {
                        let copy_res = (|| -> io::Result<crate::direct_zip::DirectZip> {
                            if let Some(bytes) = sheet.compressed_memory.as_deref() {
                                let mut archive = zip::ZipArchive::new(io::Cursor::new(bytes))
                                    .map_err(io::Error::other)?;
                                let mut entry = archive.by_index(0).map_err(io::Error::other)?;
                                direct.write_streamed_reader(part.clone(), level, &mut entry)
                            } else if let Some(reopened) = sheet.reopened_spool.as_mut() {
                                reopened.rewind()?;
                                let mut archive = zip::ZipArchive::new(BufReader::with_capacity(
                                    self.options.buffer_bytes.max(256 * 1024),
                                    reopened,
                                ))
                                .map_err(io::Error::other)?;
                                let mut entry = archive.by_index(0).map_err(io::Error::other)?;
                                direct.write_streamed_reader(part.clone(), level, &mut entry)
                            } else {
                                let file = sheet.file.as_mut().ok_or_else(|| {
                                    io::Error::other("Missing worksheet temporary file")
                                })?;
                                file.rewind()?;
                                let mut archive = zip::ZipArchive::new(BufReader::with_capacity(
                                    self.options.buffer_bytes.max(256 * 1024),
                                    file,
                                ))
                                .map_err(io::Error::other)?;
                                let mut entry = archive.by_index(0).map_err(io::Error::other)?;
                                direct.write_streamed_reader(part.clone(), level, &mut entry)
                            }
                        })();
                        direct = copy_res.map_err(|error| {
                            io_error("Cannot package worksheet temporary file", error)
                                .with_part(part)
                        })?;
                    }
                } else {
                    let file = sheet
                        .file
                        .as_mut()
                        .ok_or_else(|| state("Missing worksheet temporary file"))?;
                    let size = file.spool_len().map_err(|error| {
                        io_error("Cannot inspect worksheet temporary file", error).with_part(part)
                    })?;
                    if let Some(events) = &mut sheet.live_events {
                        use std::io::Read;
                        file.rewind().map_err(|error| {
                            io_error("Cannot rewind worksheet temporary file", error)
                                .with_part(part)
                        })?;
                        let (body, envelope) = sheet.live_insert.ok_or_else(|| {
                            state("Missing deferred hyperlink insertion position")
                        })?;
                        let mut stream =
                            direct.start_stream(part.clone(), level).map_err(|error| {
                                io_error("Cannot start live hyperlink worksheet", error)
                                    .with_part(part)
                            })?;
                        io::copy(&mut (&mut *file).take(body), &mut stream).map_err(|cause| {
                            io_error("Cannot package live hyperlink worksheet", cause)
                        })?;
                        let store = self
                            .live_links
                            .as_mut()
                            .ok_or_else(|| state("Missing live hyperlink store"))?;
                        external = live_hyperlinks::write_events(
                            &mut stream,
                            events,
                            store,
                            live_maximum,
                            live_hyperlinks::EventOutput::Links {
                                prefix: &hyperlinks::relationship_prefix(
                                    sheet.relationships.as_deref(),
                                )?,
                                envelope,
                            },
                            self.options.max_sheet_bytes.saturating_sub(size),
                            &mut identity,
                        )?;
                        io::copy(&mut *file, &mut stream).map_err(|cause| {
                            io_error("Cannot finish live worksheet footer", cause)
                        })?;
                        let (returned, _) = stream.finish().map_err(|error| {
                            io_error("Cannot finish live hyperlink worksheet", error)
                                .with_part(part)
                        })?;
                        direct = returned;
                    } else {
                        file.rewind().map_err(|error| {
                            io_error("Cannot rewind worksheet temporary file", error)
                                .with_part(part)
                        })?;
                        let mut reader = BufReader::with_capacity(
                            self.options.buffer_bytes.max(256 * 1024),
                            file,
                        );
                        direct = direct
                            .write_streamed_reader(part.clone(), level, &mut reader)
                            .map_err(|error| {
                                io_error("Cannot package worksheet temporary file", error)
                                    .with_part(part)
                            })?;
                    }
                }
            }
            if external {
                let rel_part = crate::package::relationship_part(part);
                let mut stream = direct
                    .start_stream(rel_part.clone(), level)
                    .map_err(|error| {
                        io_error("Cannot start hyperlink relationships", error).with_part(&rel_part)
                    })?;
                if let Some(base) = &sheet.relationships {
                    stream
                        .write_all(&base[..base.len() - b"</Relationships>".len()])
                        .map_err(|cause| io_error("Cannot merge feature relationships", cause))?;
                }
                live_hyperlinks::write_events(
                    &mut stream,
                    sheet
                        .live_events
                        .as_mut()
                        .ok_or_else(|| state("Missing live hyperlink events"))?,
                    self.live_links
                        .as_mut()
                        .ok_or_else(|| state("Missing live hyperlink store"))?,
                    live_maximum,
                    live_hyperlinks::EventOutput::Relationships {
                        prefix: &hyperlinks::relationship_prefix(sheet.relationships.as_deref())?,
                        envelope: sheet.relationships.is_none(),
                    },
                    self.options.max_sheet_bytes.saturating_sub(
                        sheet
                            .relationships
                            .as_ref()
                            .map_or(0, |bytes| bytes.len() as u64),
                    ),
                    |_, _| Ok(()),
                )?;
                if sheet.relationships.is_some() {
                    stream
                        .write_all(b"</Relationships>")
                        .map_err(|cause| io_error("Cannot close combined relationships", cause))?;
                }
                let (returned, _) = stream.finish().map_err(|error| {
                    io_error("Cannot package hyperlink relationships", error).with_part(rel_part)
                })?;
                direct = returned;
            }
            if let Some(file) = &mut sheet.relationship_spool {
                let rel_part = crate::package::relationship_part(part);
                file.rewind()
                    .map_err(|cause| io_error("Cannot rewind hyperlink relationships", cause))?;
                direct = direct
                    .write_streamed_reader(rel_part.clone(), level, file)
                    .map_err(|cause| {
                        io_error("Cannot package hyperlink relationships", cause)
                            .with_part(rel_part)
                    })?;
            }
            if let Some(relationships) = &sheet.relationships
                && !external
            {
                let relationship_part = crate::package::relationship_part(part);
                direct
                    .write_part_bytes(&relationship_part, level, relationships)
                    .map_err(|error| {
                        io_error("Cannot package hyperlink relationships", error)
                            .with_part(relationship_part)
                    })?;
            }
            if let Some(output) = &sheet.features {
                for feature_part in &output.parts {
                    let mut stream = direct
                        .start_stream(feature_part.name.clone(), level)
                        .map_err(|error| {
                            io_error("Cannot package worksheet feature part", error)
                                .with_part(&feature_part.name)
                        })?;
                    feature_part.bytes.write_to(&mut stream).map_err(|error| {
                        io_error("Cannot package worksheet feature part", error)
                            .with_part(&feature_part.name)
                    })?;
                    let (returned, _) = stream.finish().map_err(|error| {
                        io_error("Cannot package worksheet feature part", error)
                            .with_part(&feature_part.name)
                    })?;
                    direct = returned;
                }
            }
        }
        let workbook_features = self.workbook_features.take();
        let mut sink = DirectPackageSink {
            zip: Some(direct),
            level,
        };
        package_metadata(
            &mut sink,
            &self.sheets,
            &sheet_parts,
            self.styles
                .as_ref()
                .ok_or_else(|| state("Writer style catalog is released"))?
                .catalog(),
            &self.options,
            options,
            active_view,
            workbook_features.as_deref(),
        )?;
        sink.zip
            .take()
            .ok_or_else(|| state("Direct ZIP archive is unavailable"))
    }

    /// Package completed worksheets directly into the atomic staging file opened by
    /// [`WorkbookWriter::create_file`] and persist it to the target path.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn finish_file(mut self) -> Result<()> {
        let direct = self.finish_direct_archive(|_, _| Ok(()))?;
        direct
            .finish()
            .map_err(|error| io_error("Cannot finalize direct XLSX ZIP", error))?;
        self.abort()?;
        Ok(())
    }
    /// Package completed worksheets and return the output sink. An I/O failure
    /// may leave partial bytes in caller output; abort/Drop never imply save.
    pub fn finish<W: Write + Seek>(self, output: W) -> Result<W> {
        self.finish_with_hyperlink_ids(output, 0, |_, _| Ok(()))
    }
    /// Package live metadata and report writer-local group output identities in
    /// worksheet creation and owner order. Apply public IDs only after success.
    pub fn finish_with_hyperlink_ids<W: Write + Seek>(
        mut self,
        output: W,
        workspace_bytes: usize,
        mut identity: impl FnMut(u64, Option<&str>) -> Result<()>,
    ) -> Result<W> {
        #[cfg(not(target_arch = "wasm32"))]
        if self.has_direct_zip() {
            let direct = self.finish_direct_archive(identity)?;
            let output = direct
                .finish_into_writer(output)
                .map_err(|error| io_error("Cannot finalize direct XLSX ZIP", error))?;
            self.abort()?;
            return Ok(output);
        }
        self.options.max_metadata_bytes = self
            .options
            .max_metadata_bytes
            .checked_sub(workspace_bytes)
            .ok_or_else(|| limit("Hyperlink visitor workspace exceeds metadata budget"))?;
        if self
            .catalog_bytes()
            .saturating_add(self.style_memory_bytes())
            > self.options.max_metadata_bytes
        {
            return Err(limit(
                "Hyperlink visitor workspace exceeds remaining metadata allowance",
            ));
        }
        self.close_sheet()?;
        while let Some(active) = self.paused.pop() {
            self.active = Some(active);
            self.close_sheet()?;
        }
        let order = &self.sheet_order;
        self.sheets
            .sort_by_cached_key(|sheet| order.iter().position(|id| *id == sheet.id));
        if self.sheets.is_empty() {
            return Err(state("A workbook requires at least one worksheet"));
        }
        let active_view = if self.view_index.is_some() {
            Some(self.active_view_selection()?)
        } else {
            None
        };
        if active_view.is_none() && self.options.active_sheet >= self.sheets.len() {
            return Err(state("Active sheet index is outside the completed catalog"));
        }
        let first_visible = self
            .sheets
            .iter()
            .position(|sheet| sheet.visibility == crabxl_core::SheetVisibility::Visible)
            .ok_or_else(|| state("A workbook requires at least one visible sheet"))?;
        if active_view.is_none()
            && self.sheets[self.options.active_sheet].visibility
                != crabxl_core::SheetVisibility::Visible
        {
            self.options.active_sheet = self
                .sheets
                .iter()
                .enumerate()
                .skip(self.options.active_sheet)
                .find(|(_, sheet)| sheet.visibility == crabxl_core::SheetVisibility::Visible)
                .map_or(first_visible, |(index, _)| index);
        }
        let counts = self.metadata_counts.unwrap_or((0, 0));
        if self.annotation_maxima.0 > counts.0 || self.annotation_maxima.1 > counts.1 {
            return Err(state(
                "Workbook metadata changed after annotated cells were written",
            ));
        }
        let mut zip = ZipWriter::new(BufWriter::with_capacity(self.options.buffer_bytes, output));
        let options = compression_options(self.options.compression_level);
        let live_maximum = self
            .options
            .max_metadata_bytes
            .saturating_sub(self.catalog_bytes())
            .saturating_sub(self.style_memory_bytes());
        let sheet_parts = assign_sheet_parts(&self.sheets);
        for (sheet, part) in self.sheets.iter_mut().zip(sheet_parts.iter()) {
            #[cfg(not(target_arch = "wasm32"))]
            let precompressed = sheet
                .compressed_level
                .filter(|_| sheet.live_events.is_none());
            #[cfg(target_arch = "wasm32")]
            let precompressed: Option<u8> = None;
            let external = if let Some(compressed_level) = precompressed {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let target_level = self
                        .options
                        .compression_level
                        .unwrap_or(DEFAULT_COMPRESSION_LEVEL);
                    let copy_result = if let Some(bytes) = sheet.compressed_memory.as_deref() {
                        crate::parallel_deflate::DeflateSpool::copy_memory_into_zip(
                            bytes,
                            compressed_level,
                            target_level,
                            &mut zip,
                            part,
                            options,
                        )
                    } else if let Some(reopened) = sheet.reopened_spool.as_mut() {
                        crate::parallel_deflate::DeflateSpool::copy_into_zip(
                            reopened,
                            compressed_level,
                            target_level,
                            &mut zip,
                            part,
                            options,
                            self.options.buffer_bytes,
                        )
                    } else {
                        let sheet_file = sheet.file.as_mut().ok_or_else(|| {
                            state("Direct-streamed worksheet must be finalized with finish_file")
                        })?;
                        crate::parallel_deflate::DeflateSpool::copy_into_zip(
                            sheet_file,
                            compressed_level,
                            target_level,
                            &mut zip,
                            part,
                            options,
                            self.options.buffer_bytes,
                        )
                    };
                    copy_result.map_err(|error| {
                        io_error("Cannot package worksheet temporary file", error).with_part(part)
                    })?;
                }
                #[cfg(target_arch = "wasm32")]
                let _ = compressed_level;
                false
            } else {
                let sheet_file = sheet.file.as_mut().ok_or_else(|| {
                    state("Direct-streamed worksheet must be finalized with finish_file")
                })?;
                let size = sheet_file.spool_len().map_err(|error| {
                    io_error("Cannot inspect worksheet temporary file", error).with_part(part)
                })?;
                let parallel = if sheet.live_events.is_none() {
                    crate::parallel_deflate::threads(self.options.compression_level, size)
                } else {
                    None
                };
                if parallel.is_none() {
                    start_part(
                        &mut zip,
                        part,
                        options
                            .large_file(sheet.live_events.is_some() || size >= u64::from(u32::MAX)),
                    )?;
                }
                sheet_file.rewind().map_err(|error| {
                    io_error("Cannot rewind worksheet temporary file", error).with_part(part)
                })?;
                if let Some(events) = &mut sheet.live_events {
                    use std::io::Read;
                    let (body, envelope) = sheet
                        .live_insert
                        .ok_or_else(|| state("Missing deferred hyperlink insertion position"))?;
                    io::copy(&mut (&mut *sheet_file).take(body), &mut zip).map_err(|cause| {
                        io_error("Cannot package live hyperlink worksheet", cause)
                    })?;
                    let maximum = live_maximum;
                    let store = self
                        .live_links
                        .as_mut()
                        .ok_or_else(|| state("Missing live hyperlink store"))?;
                    let external = live_hyperlinks::write_events(
                        &mut zip,
                        events,
                        store,
                        maximum,
                        live_hyperlinks::EventOutput::Links {
                            prefix: &hyperlinks::relationship_prefix(
                                sheet.relationships.as_deref(),
                            )?,
                            envelope,
                        },
                        self.options.max_sheet_bytes.saturating_sub(size),
                        &mut identity,
                    )?;
                    io::copy(&mut *sheet_file, &mut zip)
                        .map_err(|cause| io_error("Cannot finish live worksheet footer", cause))?;
                    external
                } else if let Some(threads) = parallel {
                    let packed = (|| {
                        let mut packed = crate::parallel_deflate::ParallelDeflate::new(
                            self.options.compression_level,
                            threads,
                            self.options.temp_directory.as_deref(),
                        )?;
                        io::copy(
                            &mut BufReader::with_capacity(
                                self.options.buffer_bytes.max(256 * 1024),
                                sheet_file,
                            ),
                            &mut packed,
                        )?;
                        packed.finish_into(&mut zip, part)
                    })();
                    packed.map_err(|error| {
                        io_error("Cannot package worksheet temporary file", error).with_part(part)
                    })?;
                    false
                } else {
                    io::copy(
                        &mut BufReader::with_capacity(
                            self.options.buffer_bytes.max(256 * 1024),
                            sheet_file,
                        ),
                        &mut zip,
                    )
                    .map_err(|error| {
                        io_error("Cannot package worksheet temporary file", error).with_part(part)
                    })?;
                    false
                }
            };
            if external {
                let rel_part = crate::package::relationship_part(part);
                start_part(&mut zip, &rel_part, options.large_file(true))?;
                let maximum = live_maximum;
                if let Some(base) = &sheet.relationships {
                    zip.write_all(&base[..base.len() - b"</Relationships>".len()])
                        .map_err(|cause| io_error("Cannot merge feature relationships", cause))?;
                }
                live_hyperlinks::write_events(
                    &mut zip,
                    sheet
                        .live_events
                        .as_mut()
                        .ok_or_else(|| state("Missing live hyperlink events"))?,
                    self.live_links
                        .as_mut()
                        .ok_or_else(|| state("Missing live hyperlink store"))?,
                    maximum,
                    live_hyperlinks::EventOutput::Relationships {
                        prefix: &hyperlinks::relationship_prefix(sheet.relationships.as_deref())?,
                        envelope: sheet.relationships.is_none(),
                    },
                    self.options.max_sheet_bytes.saturating_sub(
                        sheet
                            .relationships
                            .as_ref()
                            .map_or(0, |bytes| bytes.len() as u64),
                    ),
                    |_, _| Ok(()),
                )?;
                if sheet.relationships.is_some() {
                    zip.write_all(b"</Relationships>")
                        .map_err(|cause| io_error("Cannot close combined relationships", cause))?;
                }
            }
            if let Some(file) = &mut sheet.relationship_spool {
                let rel_part = crate::package::relationship_part(part);
                let size = file
                    .spool_len()
                    .map_err(|cause| io_error("Cannot inspect hyperlink spool", cause))?;
                start_part(
                    &mut zip,
                    &rel_part,
                    options.large_file(sheet.live_events.is_some() || size >= u64::from(u32::MAX)),
                )?;
                file.rewind()
                    .map_err(|cause| io_error("Cannot rewind hyperlink relationships", cause))?;
                io::copy(file, &mut zip).map_err(|cause| {
                    io_error("Cannot package hyperlink relationships", cause).with_part(&rel_part)
                })?;
            }
            if let Some(relationships) = &sheet.relationships
                && !external
            {
                let relationship_part = crate::package::relationship_part(part);
                start_part(&mut zip, &relationship_part, options)?;
                zip.write_all(relationships).map_err(|error| {
                    io_error("Cannot package hyperlink relationships", error)
                        .with_part(relationship_part)
                })?;
            }
            if let Some(output) = &sheet.features {
                for part in &output.parts {
                    start_part(&mut zip, &part.name, options)?;
                    part.bytes.write_to(&mut zip).map_err(|error| {
                        io_error("Cannot package worksheet feature part", error)
                            .with_part(&part.name)
                    })?;
                }
            }
        }
        let workbook_features = self.workbook_features.take();
        package_metadata(
            &mut zip,
            &self.sheets,
            &sheet_parts,
            self.styles
                .as_ref()
                .ok_or_else(|| state("Writer style catalog is released"))?
                .catalog(),
            &self.options,
            options,
            active_view,
            workbook_features.as_deref(),
        )?;
        let output = zip
            .finish()
            .map_err(|error| zip_error("Cannot finalize XLSX ZIP", error))?;
        let mut output = output
            .into_inner()
            .map_err(|error| io_error("Cannot flush XLSX output", error.into_error()))?;
        output
            .flush()
            .map_err(|error| io_error("Cannot flush XLSX output", error))?;
        self.abort()?;
        Ok(output)
    }
}
