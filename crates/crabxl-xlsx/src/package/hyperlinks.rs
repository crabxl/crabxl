//! Relationship-resolved hyperlink metadata without materializing worksheet XML.
use super::*;

impl<R: Read + Seek> WorkbookReader<R> {
    /// Read point declarations and resolved relationship targets in a bounded scan.
    /// Range declarations reject typed access instead of allocating a dense grid.
    pub fn hyperlinks(&mut self, name: &str) -> Result<crabxl_core::Hyperlinks> {
        self.hyperlinks_with_allowance(
            name,
            self.limits.max_metadata_bytes.min(usize::MAX as u64) as usize,
        )
    }
    /// Fast check for whether an unloaded worksheet contains any `<hyperlinks>`
    /// declarations. Scans decompressed bytes with SIMD substring search first
    /// so worksheets without hyperlinks skip full XML event parsing; falls back
    /// to [`Self::hyperlinks_with_allowance`] when `"hyperlinks"` (or UTF-16)
    /// appears.
    pub(crate) fn sheet_has_hyperlinks(&mut self, name: &str, maximum: usize) -> Result<bool> {
        let part = self.hyperlink_sheet_part(name)?;
        let mut file = self.archive.by_name(&part).map_err(|cause| {
            Error::caused_by(ErrorKind::Archive, "Cannot open hyperlink worksheet", cause)
                .with_part(&part)
        })?;
        let needle = b"hyperlinks";
        let finder = memchr::memmem::Finder::new(needle);
        let overlap = needle.len() - 1;
        let max_bytes = self.limits.max_part_bytes;
        let mut buf = vec![0u8; 64 * 1024 + overlap];
        let mut keep = 0usize;
        let mut total = 0u64;
        let mut first_chunk = true;
        let mut maybe_present = false;
        loop {
            let read = file.read(&mut buf[keep..]).map_err(|cause| {
                Error::caused_by(ErrorKind::Io, "Cannot scan hyperlink worksheet", cause)
                    .with_part(&part)
            })?;
            if read == 0 {
                break;
            }
            total = total.saturating_add(read as u64);
            if total > max_bytes {
                return Err(Error::new(
                    ErrorKind::LimitExceeded,
                    "Worksheet exceeds configured part byte limit",
                )
                .with_part(&part));
            }
            let filled = keep + read;
            let window = &buf[..filled];
            if first_chunk {
                first_chunk = false;
                if window.starts_with(&[0xFF, 0xFE])
                    || window.starts_with(&[0xFE, 0xFF])
                    || window.get(..4).is_some_and(|head| head.contains(&0))
                {
                    maybe_present = true;
                    break;
                }
            }
            if finder.find(window).is_some() {
                maybe_present = true;
                break;
            }
            keep = filled.min(overlap);
            buf.copy_within(filled - keep..filled, 0);
        }
        drop(file);
        if !maybe_present {
            return Ok(false);
        }
        let links = self.hyperlinks_with_allowance(name, maximum)?;
        Ok(!links.is_empty())
    }
    pub(crate) fn hyperlinks_with_allowance(
        &mut self,
        name: &str,
        maximum: usize,
    ) -> Result<crabxl_core::Hyperlinks> {
        let maximum = maximum.min(self.limits.max_metadata_bytes.min(usize::MAX as u64) as usize);
        let part = self.hyperlink_sheet_part(name)?;
        let file = self.archive.by_name(&part).map_err(|cause| {
            Error::caused_by(ErrorKind::Archive, "Cannot open hyperlink worksheet", cause)
                .with_part(&part)
        })?;
        let limits = self.limits;
        let mut xml = XmlStream::new(
            BufReader::with_capacity(limits.input_buffer_bytes, file),
            part.clone(),
            limits.max_part_bytes,
            limits,
        );
        let mut capture = crate::hyperlinks::Capture::default();
        loop {
            let frame = xml.next()?;
            if let Event::Start(e) = &frame.event
                && frame.depth == 1
                && (frame.scope != Scope::Spreadsheet
                    || e.local_name().as_ref().as_bytes() != b"worksheet")
            {
                return Err(invalid("Invalid hyperlink worksheet root").with_part(&part));
            }
            capture
                .observe(&frame, maximum, |_| Ok(()))
                .map_err(|error| error.with_part(&part))?;
            if matches!(frame.event, Event::Eof) {
                break;
            }
        }
        drop(xml);
        self.resolve_hyperlinks(name, capture.links, maximum)
    }
    /// Replay declarations only when normalized coverage cannot recover original
    /// first-fill value order. Ordinary non-overlapping loads keep one cell pass.
    pub(crate) fn visit_hyperlinks_in_source_order(
        &mut self,
        name: &str,
        maximum: usize,
        mut visit: impl FnMut(crabxl_core::CellRange, &crabxl_core::Hyperlink, usize) -> Result<()>,
    ) -> Result<()> {
        let part = self.hyperlink_sheet_part(name)?;
        let relation_part = relationship_part(&part);
        let limits = self.limits;
        let working = limits
            .input_buffer_bytes
            .saturating_add(limits.max_xml_event_bytes.saturating_mul(2));
        let available = maximum.checked_sub(working).ok_or_else(|| {
            Error::new(
                ErrorKind::MemoryBudgetExceeded,
                "Ordered hyperlink scan exceeds allowance",
            )
        })?;
        let mut remaining =
            available.min(limits.max_metadata_bytes.min(usize::MAX as u64) as usize) as u64;
        let initial = remaining;
        let relationships = if self
            .archive
            .file_names()
            .any(|name| name.is_ok_and(|name| name == relation_part))
        {
            read_relationships(&mut self.archive, &relation_part, limits, &mut remaining)?
        } else {
            HashMap::new()
        };
        let workspace = working.saturating_add((initial - remaining) as usize);
        let file = self.archive.by_name(&part).map_err(|cause| {
            Error::caused_by(
                ErrorKind::Archive,
                "Cannot open ordered hyperlink worksheet",
                cause,
            )
            .with_part(&part)
        })?;
        let mut xml = XmlStream::new(
            BufReader::with_capacity(limits.input_buffer_bytes, file),
            part.clone(),
            limits.max_part_bytes,
            limits,
        );
        let mut capture = crate::hyperlinks::Capture::default();
        loop {
            let frame = xml.next()?;
            if let Event::Start(e) = &frame.event
                && frame.depth == 1
                && (frame.scope != Scope::Spreadsheet
                    || e.local_name().as_ref().as_bytes() != b"worksheet")
            {
                return Err(invalid("Invalid hyperlink worksheet root").with_part(&part));
            }
            capture
                .observe_with(
                    &frame,
                    remaining as usize,
                    |_| Ok(()),
                    |range, mut link| {
                        let target = if let Some(id) = link.relationship_id.as_deref() {
                            let relation = relationships.get(id).ok_or_else(|| {
                                invalid("Unknown hyperlink relationship").with_cell(range.start)
                            })?;
                            if !relationship_is(&relation.kind, "hyperlink") {
                                return Err(invalid("Hyperlink relationship has a different type")
                                    .with_cell(range.start));
                            }
                            Some(relation)
                        } else {
                            None
                        };
                        let charge = link
                            .heap_bytes()
                            .saturating_add(size_of::<crabxl_core::Hyperlink>())
                            .saturating_add(target.map_or(0, |relation| relation.target.len()));
                        if charge > remaining as usize {
                            return Err(Error::new(
                                ErrorKind::MemoryBudgetExceeded,
                                "Ordered hyperlink declaration exceeds allowance",
                            )
                            .with_cell(range.start));
                        }
                        if let Some(relation) = target {
                            link.target = Some(relation.target.clone().into_boxed_str());
                            link.external = relation.external;
                        }
                        visit(range, &link, workspace.saturating_add(charge))?;
                        Ok(None)
                    },
                )
                .map_err(|error| error.with_part(&part))?;
            if matches!(frame.event, Event::Eof) {
                return Ok(());
            }
        }
    }

    fn hyperlink_sheet_part(&self, name: &str) -> Result<String> {
        let sheet = self
            .sheets
            .iter()
            .find(|sheet| sheet.name == name)
            .ok_or_else(|| Error::new(ErrorKind::SheetNotFound, "Worksheet not found"))?;
        if sheet.kind == SheetKind::ChartSheet {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "Non-cell-sheet hyperlinks remain unimplemented",
            ));
        }
        Ok(sheet.part.clone())
    }
    /// Resolve captured declarations after their row-stream borrow has ended.
    /// Ownership transfer keeps partially resolved metadata private on failure.
    pub fn resolve_hyperlinks(
        &mut self,
        name: &str,
        mut links: crabxl_core::Hyperlinks,
        maximum: usize,
    ) -> Result<crabxl_core::Hyperlinks> {
        let maximum = maximum.min(self.limits.max_metadata_bytes.min(usize::MAX as u64) as usize);
        if links.heap_bytes() > maximum {
            return Err(Error::new(
                ErrorKind::MemoryBudgetExceeded,
                "Captured hyperlinks exceed resolution allowance",
            ));
        }
        let part = self.hyperlink_sheet_part(name)?;
        if !links.iter().any(|(_, link)| link.relationship_id.is_some()) {
            return Ok(links);
        }
        let relationship_part = relationship_part(&part);
        let available = maximum.checked_sub(links.heap_bytes()).ok_or_else(|| {
            Error::new(
                ErrorKind::MemoryBudgetExceeded,
                "Captured hyperlinks exceed resolution allowance",
            )
        })?;
        let count = links
            .iter()
            .filter(|(_, link)| link.relationship_id.is_some())
            .count();
        let scratch = count
            .checked_mul(size_of::<crabxl_core::CellAddress>())
            .ok_or_else(|| limit("Hyperlink resolution scratch overflows"))?;
        if scratch > available {
            return Err(Error::new(
                ErrorKind::MemoryBudgetExceeded,
                "Hyperlink resolution scratch exceeds allowance",
            ));
        }
        let mut addresses = Vec::new();
        addresses.try_reserve_exact(count).map_err(|cause| {
            Error::caused_by(
                ErrorKind::MemoryBudgetExceeded,
                "Cannot reserve hyperlink resolution scratch",
                cause,
            )
        })?;
        addresses.extend(
            links
                .iter()
                .filter(|(_, link)| link.relationship_id.is_some())
                .map(|(address, _)| address),
        );
        let mut remaining = available
            .saturating_sub(addresses.capacity() * size_of::<crabxl_core::CellAddress>())
            as u64;
        let relationships = read_relationships(
            &mut self.archive,
            &relationship_part,
            self.limits,
            &mut remaining,
        )?;
        let link_maximum = links
            .heap_bytes()
            .saturating_add(remaining.min(usize::MAX as u64) as usize);
        for address in addresses {
            let id = links
                .get(address)
                .and_then(|link| link.relationship_id.as_deref())
                .ok_or_else(|| invalid("Missing retained hyperlink relationship"))?;
            let relation = relationships.get(id).ok_or_else(|| {
                invalid("Unknown hyperlink relationship")
                    .with_part(&part)
                    .with_cell(address)
            })?;
            if !relationship_is(&relation.kind, "hyperlink") {
                return Err(invalid("Hyperlink relationship has a different type")
                    .with_part(&part)
                    .with_cell(address));
            }
            let prospective = links
                .heap_bytes()
                .saturating_sub(
                    links
                        .get(address)
                        .and_then(|link| link.target.as_ref())
                        .map_or(0, |value| value.len()),
                )
                .saturating_add(relation.target.len());
            if prospective > link_maximum {
                return Err(Error::new(
                    ErrorKind::MemoryBudgetExceeded,
                    "Resolved hyperlink target exceeds allowance",
                )
                .with_part(&part)
                .with_cell(address));
            }
            links.set_relationship_target(
                address,
                relation.target.clone().into_boxed_str(),
                relation.external,
                link_maximum,
            )?;
        }
        Ok(links)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::io::{Cursor, Write};

    use crabxl_core::{CellAddress, CellValue, EditLimits, Worksheet};
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    use crate::{LoadOptions, LoadedWorkbook, SaveOptions, WorkbookReader, WorkbookWriter};

    fn workbook_with_sheet_xml(sheet_xml: &[u8], method: CompressionMethod) -> Vec<u8> {
        let mut sheet = Worksheet::new("Links", EditLimits::default()).unwrap();
        sheet.append(vec![CellValue::Integer(1)]).unwrap();
        let mut writer = WorkbookWriter::new(Default::default()).unwrap();
        writer.write_worksheet(&sheet).unwrap();
        let base = writer.finish(Cursor::new(Vec::new())).unwrap().into_inner();
        let mut reader = zip::ZipArchive::new(Cursor::new(base)).unwrap();
        let mut out = ZipWriter::new(Cursor::new(Vec::new()));
        let opts = SimpleFileOptions::default().compression_method(method);
        for index in 0..reader.len() {
            let mut entry = reader.by_index(index).unwrap();
            let name = entry.name().unwrap().into_owned();
            out.start_file(&name, opts).unwrap();
            if name == "xl/worksheets/sheet1.xml" {
                out.write_all(sheet_xml).unwrap();
            } else {
                std::io::copy(&mut entry, &mut out).unwrap();
            }
        }
        out.finish().unwrap().into_inner()
    }

    #[test]
    fn prescan_detects_internal_hyperlinks_straddling_64kib_chunk_boundary() {
        let prefix = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">"#,
            r#"<sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>go</t></is></c><c r="B1"><v>1</v></c></row></sheetData>"#,
        );
        let tag = r#"<hyperlinks><hyperlink ref="A1" location="Links!B2"/></hyperlinks>"#;
        let suffix = "</worksheet>";

        // Straddle both 64 KiB (65536) and the first-read buffer boundary (64 KiB + 9 = 65545)
        // at every byte split within `hyperlinks`.
        for boundary in [64 * 1024usize, 64 * 1024 + 9] {
            for split in 1..b"hyperlinks".len() {
                // `<` is 1 byte before `hyperlinks`, so `hyperlinks` starts at `boundary - split`.
                let pad_end = boundary - split - 1;
                let comment_overhead = "<!---->".len();
                let spaces = pad_end - prefix.len() - comment_overhead;
                let mut xml = String::with_capacity(pad_end + tag.len() + suffix.len());
                xml.push_str(prefix);
                xml.push_str("<!--");
                xml.extend(std::iter::repeat_n(' ', spaces));
                xml.push_str("-->");
                assert_eq!(xml.len() + 1, boundary - split);
                xml.push_str(tag);
                xml.push_str(suffix);

                for method in [CompressionMethod::Stored, CompressionMethod::Deflated] {
                    let bytes = workbook_with_sheet_xml(xml.as_bytes(), method);
                    let mut reader = WorkbookReader::new(Cursor::new(bytes.clone())).unwrap();
                    assert!(
                        reader.sheet_has_hyperlinks("Links", usize::MAX).unwrap(),
                        "missed <hyperlinks> straddling {boundary} at split {split} ({method:?})"
                    );

                    // Verify end-to-end save with bind_hyperlink_values on an unloaded sheet.
                    if split == 5 && method == CompressionMethod::Stored {
                        let opts = LoadOptions {
                            bind_hyperlink_values: true,
                            ..Default::default()
                        };
                        let mut loaded =
                            LoadedWorkbook::with_options(Cursor::new(bytes), opts).unwrap();
                        let id = loaded.sheet_id("Links").unwrap();
                        let b1: CellAddress = "B1".parse().unwrap();
                        loaded.set_value(id, b1, CellValue::Integer(42)).unwrap();
                        let (saved, _) = loaded
                            .save(Cursor::new(Vec::new()), SaveOptions::default())
                            .unwrap();
                        let mut reopened =
                            WorkbookReader::new(Cursor::new(saved.into_inner())).unwrap();
                        let a1: CellAddress = "A1".parse().unwrap();
                        assert_eq!(
                            reopened
                                .hyperlinks("Links")
                                .unwrap()
                                .get(a1)
                                .and_then(|link| link.location.as_deref()),
                            Some("Links!B2")
                        );
                    }
                }
            }
        }

        // Control: >64 KiB worksheet without <hyperlinks> returns false.
        let mut no_links = String::from(prefix);
        no_links.push_str("<!--");
        no_links.extend(std::iter::repeat_n(' ', 70 * 1024));
        no_links.push_str("-->");
        no_links.push_str(suffix);
        let bytes = workbook_with_sheet_xml(no_links.as_bytes(), CompressionMethod::Stored);
        let mut reader = WorkbookReader::new(Cursor::new(bytes)).unwrap();
        assert!(!reader.sheet_has_hyperlinks("Links", usize::MAX).unwrap());
    }
}
