//! Aggregate owned-workbook allowances and stable identity behavior.
#![allow(clippy::unwrap_used)]
use crabxl_core::{
    Cell, CellAddress, CellValue, DateEpoch, EditLimits, ErrorKind, RowIndex, StyleId, Workbook,
    WorkbookLimits,
};
fn cell(row: u32, value: i64) -> Cell {
    Cell {
        address: CellAddress::new(row, 0).unwrap(),
        value: CellValue::Integer(value),
        style: StyleId::new(0),
    }
}
#[test]
fn sheet_ids_survive_copy_reorder_rename_and_reject_removed_foreign_handles() {
    let mut book = Workbook::new(WorkbookLimits::default()).unwrap();
    let first = book.create_sheet("First").unwrap();
    let second = book.create_sheet("Second").unwrap();
    book.sheet_mut(first).unwrap().set(cell(0, 1)).unwrap();
    book.sheet_mut(first).unwrap().append(vec![]).unwrap();
    book.sheet_mut(first)
        .unwrap()
        .append(vec![CellValue::Integer(3)])
        .unwrap();
    use crabxl_core::SheetVisibility::{Hidden, VeryHidden, Visible};
    book.set_sheet_visibility(first, Hidden).unwrap();
    assert!(book.set_active_sheet(first).is_err());
    assert_eq!(book.active_sheet(), Some(first));
    let copied = book.copy_sheet(first, "Copy").unwrap();
    assert_eq!(book.sheet(first).unwrap().visibility(), Hidden);
    assert_eq!(book.sheet(copied).unwrap().visibility(), Visible);
    assert_eq!(book.sheet(copied).unwrap().row_extent(), 3);
    book.sheet_mut(copied).unwrap().set(cell(0, 7)).unwrap();
    assert_eq!(
        book.sheet(first)
            .unwrap()
            .get(CellAddress::new(0, 0).unwrap())
            .unwrap()
            .value,
        CellValue::Integer(1)
    );
    book.rename_sheet(first, "Renamed").unwrap();
    book.set_active_sheet(copied).unwrap();
    book.move_sheet(copied, 0).unwrap();
    assert_eq!(book.active_index(), Some(0));
    assert_eq!(book.sheet_id("Renamed"), Some(first));
    book.set_sheet_visibility(second, VeryHidden).unwrap();
    let transferred = book.remove_sheet(second).unwrap();
    assert_eq!(transferred.name(), "Second");
    assert_eq!(transferred.visibility(), VeryHidden);
    assert_eq!(
        book.sheet(second).err().unwrap().kind(),
        ErrorKind::SheetNotFound
    );
    let new = book.create_sheet("Second").unwrap();
    assert_eq!(book.sheet(new).unwrap().visibility(), Visible);
    assert_ne!(new, second);
    let other = Workbook::new(WorkbookLimits::default()).unwrap();
    assert_eq!(
        other.sheet(first).err().unwrap().kind(),
        ErrorKind::SheetNotFound
    );
    assert!(book.rename_sheet(new, "renamed").is_err());
    assert_eq!(book.sheet(new).unwrap().name(), "Second");
    book.set_epoch(DateEpoch::Mac1904);
    assert_eq!(book.epoch(), DateEpoch::Mac1904);
    for index in 0..1025 {
        book.create_sheet(format!("Additional{index}")).unwrap();
    }
    assert_eq!(book.sheets().count(), 1028);
    assert_eq!(book.active_sheet(), Some(copied));
    // Full-grid geometry remains sparse, and non-anchor writes cannot erase it.
    let mut merged = Workbook::new(WorkbookLimits::default()).unwrap();
    let id = merged.create_sheet("Merged").unwrap();
    merged
        .merge_cells(id, "A1:XFD1048576".parse().unwrap())
        .unwrap();
    assert_eq!(merged.sheet(id).unwrap().len(), 1);
    assert!(merged.charged_bytes() < 1024 * 1024);
    merged
        .sheet_mut(id)
        .unwrap()
        .unmerge_cells("A1:XFD1048576".parse().unwrap())
        .unwrap();
    let normal_protection = merged
        .register_style(crabxl_core::CellStyle {
            protection: crabxl_core::Protection {
                locked: Some(true),
                hidden: Some(false),
            },
            ..Default::default()
        })
        .unwrap();
    merged
        .sheet_mut(id)
        .unwrap()
        .set_style("A1".parse().unwrap(), normal_protection)
        .unwrap();
    merged
        .merge_cells(id, "A1:XFD1048576".parse().unwrap())
        .unwrap();
    assert!(
        !merged
            .sheet(id)
            .unwrap()
            .merged_ranges()
            .has_virtual_styles()
    );
    // Exercise ordered and reverse interval insertions, overlap precedence and rebuilds.
    let mut ranges = crabxl_core::MergedRanges::default();
    for row in (0..512u32).rev() {
        let range = crabxl_core::CellRange::new(
            CellAddress::new(row * 2, 0).unwrap(),
            CellAddress::new(row * 2 + 1, 2).unwrap(),
        )
        .unwrap();
        ranges
            .insert_with_limit(
                crabxl_core::MergedCellRange::new(range, [StyleId::new(row + 1); 16]).unwrap(),
                1024 * 1024,
            )
            .unwrap();
    }
    for row in 0..1024u32 {
        let address = CellAddress::new(row, 1).unwrap();
        assert_eq!(
            ranges.virtual_style(address),
            Some(StyleId::new(row / 2 + 1))
        );
        assert_eq!(ranges.styled_ranges_at(row).count(), 1);
    }
    let removed = "A1:C2".parse().unwrap();
    ranges.remove(removed).unwrap();
    assert_eq!(ranges.virtual_style("B1".parse().unwrap()), None);
    assert_eq!(
        ranges.virtual_style("B3".parse().unwrap()),
        Some(StyleId::new(2))
    );
    let overlap = "B3:D5".parse().unwrap();
    ranges
        .insert_with_limit(
            crabxl_core::MergedCellRange::new(overlap, [StyleId::new(900); 16]).unwrap(),
            1024 * 1024,
        )
        .unwrap();
    assert_eq!(
        ranges.virtual_style("C4".parse().unwrap()),
        Some(StyleId::new(900))
    );
    assert!(ranges.contains("C4:D5".parse().unwrap()));

    assert_eq!(
        merged.sheet(id).unwrap().display_row_extent(),
        crabxl_core::MAX_ROWS
    );
    assert_eq!(
        merged
            .sheet_mut(id)
            .unwrap()
            .set(cell(1, 7))
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidState
    );
    let bytes = merged.charged_bytes();
    let cloned = merged.copy_sheet(id, "Copy").unwrap();
    assert_eq!(
        merged.sheet(cloned).unwrap().merged_ranges().ranges().len(),
        1
    );
    assert!(merged.charged_bytes() > bytes);
    merged
        .sheet_mut(id)
        .unwrap()
        .unmerge_cells("A1:XFD1048576".parse().unwrap())
        .unwrap();
    assert!(
        merged
            .sheet(id)
            .unwrap()
            .merged_ranges()
            .ranges()
            .is_empty()
    );
    // Sparse cleanup crosses block boundaries without removing adjacent columns,
    // and releases payload bytes while preserving later insertion/append lookup.
    let sparse = merged.create_sheet("Sparse").unwrap();
    for row in 0..260 {
        for column in 0..4 {
            merged
                .sheet_mut(sparse)
                .unwrap()
                .set(Cell {
                    address: CellAddress::new(row, column).unwrap(),
                    value: CellValue::text("payload".repeat(100)),
                    style: StyleId::new(0),
                })
                .unwrap();
        }
    }
    let before = merged.charged_bytes();
    merged
        .merge_cells(sparse, "B2:C259".parse().unwrap())
        .unwrap();
    assert_eq!(merged.sheet(sparse).unwrap().len(), 1040 - 515);
    assert!(merged.charged_bytes() + 515 * 700 < before);
    for row in 0..260 {
        for column in [0, 3] {
            assert_eq!(
                merged
                    .sheet(sparse)
                    .unwrap()
                    .get(CellAddress::new(row, column).unwrap())
                    .unwrap()
                    .value,
                CellValue::text("payload".repeat(100))
            );
        }
    }
    merged
        .sheet_mut(sparse)
        .unwrap()
        .unmerge_cells("B2:C259".parse().unwrap())
        .unwrap();
    merged
        .sheet_mut(sparse)
        .unwrap()
        .set(Cell {
            address: "C129".parse().unwrap(),
            value: CellValue::Integer(9),
            style: StyleId::new(0),
        })
        .unwrap();
    assert_eq!(
        merged
            .sheet_mut(sparse)
            .unwrap()
            .append(vec![CellValue::Integer(10)])
            .unwrap()
            .get(),
        260
    );
    assert_eq!(
        merged
            .sheet(sparse)
            .unwrap()
            .get("C129".parse().unwrap())
            .unwrap()
            .value,
        CellValue::Integer(9)
    );
}
#[test]
fn aggregate_bytes_cells_and_work_budget_fail_without_changing_models() {
    let mut book = Workbook::new(WorkbookLimits {
        max_bytes: 8192,
        max_cells: 2,
        max_sheets: 4,
        sheet: EditLimits {
            max_bytes: 4096,
            max_cells: 2,
        },
    })
    .unwrap();
    let a = book.create_sheet("A").unwrap();
    let b = book.create_sheet("B").unwrap();
    book.sheet_mut(a).unwrap().set(cell(0, 1)).unwrap();
    book.sheet_mut(b).unwrap().set(cell(0, 2)).unwrap();
    let bytes = book.charged_bytes();
    assert!(bytes <= 8192);
    assert_eq!(
        book.sheet_mut(a)
            .unwrap()
            .set(cell(1, 3))
            .unwrap_err()
            .kind(),
        ErrorKind::MemoryBudgetExceeded
    );
    assert_eq!(book.cell_count(), 2);
    assert_eq!(book.charged_bytes(), bytes);
    book.set_memory_allowance(bytes).unwrap();
    assert!(
        book.sheet_mut(a)
            .unwrap()
            .insert_rows(RowIndex::new(0).unwrap(), 1)
            .is_err()
    );
    assert!(
        book.sheet(a)
            .unwrap()
            .get(CellAddress::new(0, 0).unwrap())
            .is_some()
    );
    assert!(book.copy_sheet(a, "Copy").is_err());
    assert_eq!(book.len(), 2);
    assert!(book.rename_sheet(a, "x".repeat(16384)).is_err());
    assert_eq!(book.sheet(a).unwrap().name(), "A");
    book.set_memory_allowance(8192).unwrap();
    book.sheet_mut(b)
        .unwrap()
        .remove(CellAddress::new(0, 0).unwrap())
        .unwrap();
    book.sheet_mut(a).unwrap().set(cell(1, 3)).unwrap();
    assert_eq!(book.cell_count(), 2);
}
#[test]
fn freed_space_is_reusable_and_slot_capacity_remains_accounted() {
    let mut book = Workbook::new(WorkbookLimits {
        max_bytes: 1600,
        max_cells: 10,
        max_sheets: 2,
        ..WorkbookLimits::default()
    })
    .unwrap();
    let a = book.create_sheet("A").unwrap();
    book.sheet_mut(a)
        .unwrap()
        .append(vec![CellValue::Integer(1), CellValue::Integer(2)])
        .unwrap();
    let b = book.create_sheet("B").unwrap();
    let populated = book.charged_bytes();
    assert!(populated <= 1600);
    assert_eq!(
        book.create_sheet("C").unwrap_err().kind(),
        ErrorKind::LimitExceeded
    );
    book.remove_sheet(a).unwrap();
    let empty = book.charged_bytes();
    assert!(empty < populated);
    book.sheet_mut(b)
        .unwrap()
        .append(vec![
            CellValue::Integer(1),
            CellValue::Integer(2),
            CellValue::Integer(3),
            CellValue::Integer(4),
        ])
        .unwrap();
    assert!(book.charged_bytes() > empty);
    assert!(book.charged_bytes() <= 1600);
    assert_eq!(book.active_sheet(), Some(b));
    // Removing numeric values cannot fund a shrinking buffer when the bank has
    // no operation headroom. Retained capacity stays charged until released.
    let held = book.charged_bytes();
    book.set_memory_allowance(held).unwrap();
    for column in 1..4 {
        book.sheet_mut(b)
            .unwrap()
            .remove(CellAddress::new(0, column).unwrap())
            .unwrap();
    }
    assert_eq!(book.cell_count(), 1);
    assert_eq!(book.charged_bytes(), held);
    book.sheet_mut(b)
        .unwrap()
        .remove(CellAddress::new(0, 0).unwrap())
        .unwrap();
    assert_eq!(book.cell_count(), 0);
    assert_eq!(book.charged_bytes(), empty);
}

#[test]
fn decoded_models_transfer_without_clones_and_replace_stable_handles_atomically() {
    let mut book = Workbook::new(WorkbookLimits {
        max_bytes: 8192,
        max_cells: 3,
        sheet: EditLimits {
            max_bytes: 1000,
            max_cells: 2,
        },
        ..WorkbookLimits::default()
    })
    .unwrap();
    let placeholder = book.create_sheet("Loaded").unwrap();
    let mut incoming = crabxl_core::Worksheet::new("Loaded", EditLimits::default()).unwrap();
    let value = std::sync::Arc::new(crabxl_core::CellText::new("loaded text"));
    let pointer = value.as_str().as_ptr();
    incoming
        .set(Cell {
            address: CellAddress::new(0, 0).unwrap(),
            value: CellValue::Text(value),
            style: StyleId::new(0),
        })
        .unwrap();
    incoming.mark_clean();
    let former = book.replace_sheet(placeholder, incoming).unwrap();
    assert!(former.is_empty());
    let CellValue::Text(value) = &book
        .sheet(placeholder)
        .unwrap()
        .get(CellAddress::new(0, 0).unwrap())
        .unwrap()
        .value
    else {
        panic!("Expected transferred text");
    };
    assert_eq!(value.as_str().as_ptr(), pointer);
    assert_eq!(book.sheet_id("Loaded"), Some(placeholder));
    let bytes = book.charged_bytes();
    assert_eq!(book.remaining_bytes(), 8192 - bytes);
    assert!(book.set_memory_allowance(bytes - 1).is_err());
    assert_eq!(book.remaining_bytes(), 8192 - bytes);
    book.set_memory_allowance(bytes).unwrap();
    assert_eq!(book.remaining_bytes(), 0);
    assert!(book.set_memory_allowance(0).is_err());
    book.set_memory_allowance(8192).unwrap();
    let mut too_many = crabxl_core::Worksheet::new("Loaded", EditLimits::default()).unwrap();
    for row in 0..3 {
        too_many.set(cell(row, row.into())).unwrap();
    }
    assert_eq!(
        book.replace_sheet(placeholder, too_many)
            .err()
            .unwrap()
            .kind(),
        ErrorKind::MemoryBudgetExceeded
    );
    assert_eq!(book.charged_bytes(), bytes);
    assert_eq!(book.sheet(placeholder).unwrap().len(), 1);
    let wrong_name = crabxl_core::Worksheet::new("Other", EditLimits::default()).unwrap();
    assert_eq!(
        book.replace_sheet(placeholder, wrong_name)
            .err()
            .unwrap()
            .kind(),
        ErrorKind::InvalidData
    );
    let mut added = crabxl_core::Worksheet::new("Added", EditLimits::default()).unwrap();
    added.set(cell(2, 9)).unwrap();
    let id = book.adopt_sheet(added).unwrap();
    assert_eq!(book.sheet(id).unwrap().row_extent(), 3);
    assert_eq!(book.cell_count(), 2);
    let duplicate = crabxl_core::Worksheet::new("added", EditLimits::default()).unwrap();
    assert!(book.adopt_sheet(duplicate).is_err());
    assert_eq!(book.len(), 2);
    book.remove_sheet(id).unwrap();
    let removed = crabxl_core::Worksheet::new("Added", EditLimits::default()).unwrap();
    assert_eq!(
        book.replace_sheet(id, removed).err().unwrap().kind(),
        ErrorKind::SheetNotFound
    );
    // Source style identities must resolve in an initialized bank before commit.
    let mut styled = Workbook::new(WorkbookLimits::default()).unwrap();
    styled
        .register_style(crabxl_core::CellStyle::default())
        .unwrap();
    let mut invalid = crabxl_core::Worksheet::new("Invalid", EditLimits::default()).unwrap();
    let mut value = cell(0, 1);
    value.style = StyleId::new(u32::MAX);
    invalid.set(value).unwrap();
    assert_eq!(
        styled.adopt_sheet(invalid).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
    assert!(styled.is_empty());
}

#[test]
fn themes_share_immutable_bytes_and_obey_the_bank_allowance_atomically() {
    use crabxl_core::Theme;
    let mut book = Workbook::new(WorkbookLimits {
        max_bytes: 8192,
        ..Default::default()
    })
    .unwrap();
    let id = book.create_sheet("Sheet").unwrap();
    let base = book.charged_bytes();
    let theme = Theme::from_bytes(vec![b'x'; 4096].into_boxed_slice());
    let shared = theme.clone();
    assert!(std::ptr::eq(
        theme.bytes().as_ptr(),
        shared.bytes().as_ptr()
    ));
    book.set_theme(Some(theme)).unwrap();
    assert_eq!(book.charged_bytes(), base + shared.memory_bytes());
    let before = book.charged_bytes();
    assert_eq!(
        book.set_theme(Some(Theme::from_bytes(vec![b'y'; 8192].into_boxed_slice())))
            .unwrap_err()
            .kind(),
        ErrorKind::MemoryBudgetExceeded
    );
    assert_eq!(book.charged_bytes(), before);
    assert_eq!(book.theme().unwrap().bytes(), shared.bytes());
    assert!(
        book.sheet_mut(id)
            .unwrap()
            .set(Cell {
                address: CellAddress::new(0, 0).unwrap(),
                value: CellValue::text("z".repeat(5000)),
                style: StyleId::new(0)
            })
            .is_err()
    );
    assert!(book.copy_sheet(id, "Copy").is_ok());
    book.set_theme(None).unwrap();
    assert!(book.theme().is_none());
    book.sheet_mut(id).unwrap().set(cell(0, 7)).unwrap();
}

#[test]
fn canonical_styles_share_bank_budgets_and_transfer_without_payload_clones() {
    use crabxl_core::{CellStyle, StyleLimits, StyleRegistry, Theme};
    let mut source = StyleRegistry::new(StyleLimits::default()).unwrap();
    let mut style = CellStyle::default();
    style.font.name = Some("Imported".into());
    style.number_format = "0.000".into();
    let id = source.register(style.clone()).unwrap();
    let catalog = source.catalog().clone();
    let font_pointer = catalog.fonts[1].name.as_ref().unwrap().as_ptr();
    let mut bank = Workbook::new(WorkbookLimits::default()).unwrap();
    let sheet = bank.create_sheet("Imported").unwrap();
    let mut styled = cell(0, 1);
    styled.style = id;
    bank.sheet_mut(sheet).unwrap().set(styled).unwrap();
    bank.import_style_catalog(catalog, StyleLimits::default())
        .unwrap();
    assert_eq!(bank.register_style(style).unwrap(), id);
    assert_eq!(
        bank.style_catalog().unwrap().fonts[1]
            .name
            .as_ref()
            .unwrap()
            .as_ptr(),
        font_pointer
    );
    assert!(
        bank.import_style_catalog(source.catalog().clone(), StyleLimits::default())
            .is_err()
    );
    let mut tight = Workbook::new(WorkbookLimits {
        max_bytes: bank.charged_bytes(),
        ..Default::default()
    })
    .unwrap();
    let tight_sheet = tight.create_sheet("Imported").unwrap();
    let mut styled = cell(0, 1);
    styled.style = id;
    tight.sheet_mut(tight_sheet).unwrap().set(styled).unwrap();
    tight
        .import_style_catalog(source.catalog().clone(), StyleLimits::default())
        .unwrap();
    let before = tight.charged_bytes();
    assert!(
        tight
            .set_theme(Some(Theme::from_bytes(vec![1; 4096].into_boxed_slice())))
            .is_err()
    );
    assert!(
        tight
            .sheet_mut(tight_sheet)
            .unwrap()
            .set(cell(1, 2))
            .is_err()
    );
    assert_eq!(tight.charged_bytes(), before);
    assert_eq!(tight.cell_count(), 1);
    let mut parts = bank.into_parts();
    assert_eq!(parts.active_sheet, Some(0));
    assert_eq!(
        parts.styles.as_ref().unwrap().catalog().fonts[1]
            .name
            .as_ref()
            .unwrap()
            .as_ptr(),
        font_pointer
    );
    assert_eq!(parts.sheets.len(), 1);
    assert_eq!(
        parts
            .sheets
            .next()
            .unwrap()
            .get(CellAddress::new(0, 0).unwrap())
            .unwrap()
            .style,
        id
    );
    assert!(parts.sheets.next().is_none());
}

#[test]
fn failed_style_import_and_registration_leave_owned_cells_usable() {
    use crabxl_core::{CellStyle, StyleLimits, StyleRegistry};
    let mut bank = Workbook::new(WorkbookLimits::default()).unwrap();
    let sheet = bank.create_sheet("Sheet").unwrap();
    let mut wrong = cell(0, 1);
    wrong.style = StyleId::new(100);
    bank.sheet_mut(sheet).unwrap().set(wrong).unwrap();
    let source = StyleRegistry::new(StyleLimits::default()).unwrap();
    assert!(
        bank.import_style_catalog(source.catalog().clone(), StyleLimits::default())
            .is_err()
    );
    assert!(bank.style_catalog().is_none());
    bank.sheet_mut(sheet).unwrap().set(cell(0, 1)).unwrap();
    let mut invalid = CellStyle::default();
    invalid.font.size = Some(f64::NAN);
    assert!(bank.register_style(invalid).is_err());
    assert!(bank.style_catalog().is_none());
    assert_eq!(
        bank.register_style(CellStyle::default()).unwrap(),
        StyleId::new(0)
    );
    assert_eq!(bank.cell_count(), 1);
}

#[test]
fn imported_bank_raw_format_edits_reuse_components_and_source_identities() {
    use crabxl_core::{CellStyle, StyleLimits, StyleRegistry};
    let mut bank = Workbook::new(WorkbookLimits::default()).unwrap();
    assert!(bank.register_number_format("0.00".into()).is_err());
    let mut source = StyleRegistry::new(StyleLimits::default()).unwrap();
    let mut style = CellStyle::default();
    style.font.name = Some("SharedComponent".into());
    let id = source.register(style).unwrap();
    bank.import_style_catalog(source.catalog().clone(), StyleLimits::default())
        .unwrap();
    let pointer = bank.style_catalog().unwrap().fonts[1]
        .name
        .as_ref()
        .unwrap()
        .as_ptr();
    let mut format = bank
        .style_catalog()
        .unwrap()
        .cell_format(id)
        .unwrap()
        .clone();
    format.number_format_id = bank.register_number_format("0.0000".into()).unwrap();
    let edited = bank.register_format(format.clone()).unwrap();
    assert_eq!(bank.register_format(format).unwrap(), edited);
    let catalog = bank.style_catalog().unwrap();
    assert_eq!(catalog.fonts.len(), 2);
    assert_eq!(catalog.fonts[1].name.as_ref().unwrap().as_ptr(), pointer);
    assert_eq!(
        catalog.cell_style(id).unwrap().number_format,
        Some("General")
    );
    assert_eq!(
        catalog.cell_style(edited).unwrap().number_format,
        Some("0.0000")
    );
}

#[test]
fn releasing_sheet_storage_restores_style_registration_allowance() {
    use crabxl_core::{CellStyle, StyleLimits, StyleRegistry};
    let mut bank = Workbook::new(WorkbookLimits {
        max_bytes: 64 * 1024,
        ..Default::default()
    })
    .unwrap();
    let sheet = bank.create_sheet("Large").unwrap();
    bank.sheet_mut(sheet)
        .unwrap()
        .set(Cell {
            address: CellAddress::new(0, 0).unwrap(),
            value: CellValue::text("x".repeat(48 * 1024)),
            style: StyleId::new(0),
        })
        .unwrap();
    let source = StyleRegistry::new(StyleLimits::default()).unwrap();
    bank.import_style_catalog(source.catalog().clone(), StyleLimits::default())
        .unwrap();
    let mut appearance = CellStyle::default();
    appearance.font.name = Some("y".repeat(20 * 1024).into());
    assert!(bank.register_style(appearance.clone()).is_err());
    let removed = bank.remove_sheet(sheet).unwrap();
    drop(removed);
    let id = bank.register_style(appearance).unwrap();
    assert_eq!(
        bank.style_catalog()
            .unwrap()
            .cell_style(id)
            .unwrap()
            .font
            .name
            .as_ref()
            .unwrap()
            .len(),
        20 * 1024
    );
    assert!(bank.charged_bytes() <= 64 * 1024);
}

fn temporal(kind: crabxl_core::DateKind) -> CellValue {
    CellValue::DateTime(Box::new(
        crabxl_core::ExcelDateTime::from_serial(
            if kind == crabxl_core::DateKind::Time {
                0.25
            } else {
                2.0
            },
            DateEpoch::Windows1900,
            kind,
        )
        .unwrap(),
    ))
}

#[test]
fn owned_temporal_assignment_exposes_final_shared_formats_before_save() {
    use crabxl_core::{Alignment, CellStyle, DateKind, Font};
    let mut book = Workbook::new(WorkbookLimits::default()).unwrap();
    let sheet = book.create_sheet("Sheet").unwrap();
    let base = book
        .register_style(CellStyle {
            number_format: "0.000".into(),
            font: Font {
                name: Some("Shared temporal font".into()),
                ..Default::default()
            },
            alignment: Alignment {
                wrap_text: Some(true),
                ..Default::default()
            },
            ..Default::default()
        })
        .unwrap();
    for (row, kind) in [
        DateKind::Date,
        DateKind::DateTime,
        DateKind::Time,
        DateKind::Duration,
    ]
    .into_iter()
    .enumerate()
    {
        let address = CellAddress::new(row as u32, 0).unwrap();
        book.sheet_mut(sheet)
            .unwrap()
            .set(Cell {
                address,
                value: temporal(kind),
                style: base,
            })
            .unwrap();
        let style = book.sheet(sheet).unwrap().get(address).unwrap().style;
        assert_ne!(style, base);
        let catalog = book.style_catalog().unwrap();
        let format = catalog.cell_format(style).unwrap();
        let original = catalog.cell_format(base).unwrap();
        assert_eq!(
            catalog.number_format(format.number_format_id),
            Some(kind.default_number_format())
        );
        assert_eq!(format.font_id, original.font_id);
        assert_eq!(format.fill_id, original.fill_id);
        assert_eq!(format.border_id, original.border_id);
        assert_eq!(format.alignment, original.alignment);
        assert_eq!(format.apply_number_format, Some(true));
        let bytes = book.charged_bytes();
        book.sheet_mut(sheet)
            .unwrap()
            .set(Cell {
                address,
                value: temporal(kind),
                style: base,
            })
            .unwrap();
        assert_eq!(book.charged_bytes(), bytes);
        assert_eq!(
            book.sheet(sheet).unwrap().get(address).unwrap().style,
            style
        );
    }
    let date_style = book
        .register_style(CellStyle {
            number_format: "yyyy-mm-dd".into(),
            ..Default::default()
        })
        .unwrap();
    let address = CellAddress::new(8, 0).unwrap();
    book.sheet_mut(sheet)
        .unwrap()
        .set(Cell {
            address,
            value: temporal(DateKind::Duration),
            style: date_style,
        })
        .unwrap();
    assert_eq!(
        book.sheet(sheet).unwrap().get(address).unwrap().style,
        date_style
    );
}

#[test]
fn owned_temporal_append_shares_styles_and_formula_cache_interpretation() {
    use crabxl_core::{DateKind, Formula};
    let mut book = Workbook::new(WorkbookLimits::default()).unwrap();
    let sheet = book.create_sheet("Sheet").unwrap();
    let row = book
        .sheet_mut(sheet)
        .unwrap()
        .append(vec![
            temporal(DateKind::Date),
            temporal(DateKind::DateTime),
            temporal(DateKind::Time),
            temporal(DateKind::Duration),
            CellValue::Formula(Box::new(
                Formula::new("1", Some(temporal(DateKind::Date))).unwrap(),
            )),
            CellValue::Integer(7),
        ])
        .unwrap();
    assert_eq!(row.get(), 0);
    let styles: Vec<_> = book
        .sheet(sheet)
        .unwrap()
        .row_cells(row)
        .map(|cell| cell.style)
        .collect();
    assert_eq!(styles[0], styles[4]);
    assert_eq!(styles[5], StyleId::new(0));
    let catalog = book.style_catalog().unwrap();
    for (index, kind) in [
        DateKind::Date,
        DateKind::DateTime,
        DateKind::Time,
        DateKind::Duration,
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(
            catalog.number_format(catalog.cell_format(styles[index]).unwrap().number_format_id),
            Some(kind.default_number_format())
        );
    }
    let style_count = catalog.cell_formats.len();
    book.sheet_mut(sheet)
        .unwrap()
        .append(vec![temporal(DateKind::Date)])
        .unwrap();
    assert_eq!(
        book.style_catalog().unwrap().cell_formats.len(),
        style_count
    );
}

#[test]
fn temporal_style_growth_cannot_spend_bytes_reserved_for_pending_cells() {
    use crabxl_core::DateKind;
    let mut probe = Workbook::new(WorkbookLimits::default()).unwrap();
    probe.create_sheet("Sheet").unwrap();
    let raw = crabxl_core::Worksheet::new("Sheet", EditLimits::default()).unwrap();
    let needed = probe.charged_bytes() + raw.preflight_append(&[temporal(DateKind::Date)]).unwrap()
        - raw.charged_bytes()
        + 1;
    let mut book = Workbook::new(WorkbookLimits {
        max_bytes: needed - 1,
        ..Default::default()
    })
    .unwrap();
    let sheet = book.create_sheet("Sheet").unwrap();
    let initial = book.charged_bytes();
    let error = book
        .sheet_mut(sheet)
        .unwrap()
        .append(vec![temporal(DateKind::Date)])
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::MemoryBudgetExceeded);
    assert!(book.style_catalog().is_none());
    assert_eq!(book.sheet(sheet).unwrap().row_extent(), 0);
    assert!(book.sheet(sheet).unwrap().is_empty());
    assert_eq!(book.charged_bytes(), initial);
    book.sheet_mut(sheet)
        .unwrap()
        .append(vec![CellValue::Integer(1)])
        .unwrap();
    assert!(book.charged_bytes() < needed);
    let invalid = Cell {
        address: CellAddress::new(2, 0).unwrap(),
        value: temporal(DateKind::Date),
        style: StyleId::new(500),
    };
    assert!(book.sheet_mut(sheet).unwrap().set(invalid).is_err());
    assert!(
        book.sheet(sheet)
            .unwrap()
            .get(CellAddress::new(2, 0).unwrap())
            .is_none()
    );
}

#[test]
fn raw_standalone_sheet_retains_caller_style_and_source_zero_date_is_preserved() {
    use crabxl_core::{DateKind, StyleLimits, Worksheet};
    let mut raw = Worksheet::new("Raw", EditLimits::default()).unwrap();
    raw.edit().append(vec![temporal(DateKind::Date)]).unwrap();
    assert_eq!(raw.cells().next().unwrap().style, StyleId::new(0));
    let mut catalog = crabxl_core::StyleRegistry::new(StyleLimits::default())
        .unwrap()
        .catalog()
        .clone();
    catalog.cell_formats[0].number_format_id = 14;
    let mut book = Workbook::new(WorkbookLimits::default()).unwrap();
    let sheet = book.create_sheet("Sheet").unwrap();
    book.import_style_catalog(catalog, StyleLimits::default())
        .unwrap();
    book.sheet_mut(sheet)
        .unwrap()
        .append(vec![temporal(DateKind::Duration)])
        .unwrap();
    assert_eq!(
        book.sheet(sheet).unwrap().cells().next().unwrap().style,
        StyleId::new(0)
    );
    let general = book
        .register_style(crabxl_core::CellStyle::default())
        .unwrap();
    let address = CellAddress::new(0, 0).unwrap();
    let original = book
        .sheet(sheet)
        .unwrap()
        .get(address)
        .unwrap()
        .value
        .clone();
    let charged = book.charged_bytes();
    book.sheet_mut(sheet)
        .unwrap()
        .set_style(address, general)
        .unwrap();
    assert_eq!(
        book.sheet(sheet).unwrap().get(address).unwrap().value,
        original
    );
    assert_eq!(
        book.sheet(sheet).unwrap().get(address).unwrap().style,
        general
    );
    assert_eq!(book.charged_bytes(), charged);
    assert_eq!(
        book.style_catalog()
            .unwrap()
            .cell_style(general)
            .unwrap()
            .number_format,
        Some("General")
    );
    assert_eq!(
        book.sheet_mut(sheet)
            .unwrap()
            .set_style(address, StyleId::new(u32::MAX))
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidData
    );
    assert_eq!(
        book.sheet(sheet).unwrap().get(address).unwrap().style,
        general
    );
    let missing = CellAddress::new(5, 3).unwrap();
    assert_eq!(
        book.sheet_mut(sheet)
            .unwrap()
            .set_style(missing, StyleId::new(u32::MAX))
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidData
    );
    assert!(book.sheet(sheet).unwrap().get(missing).is_none());
    book.sheet_mut(sheet)
        .unwrap()
        .set_style(missing, general)
        .unwrap();
    assert_eq!(
        book.sheet(sheet).unwrap().get(missing).unwrap().value,
        CellValue::Empty
    );
}

#[test]
fn failed_multi_kind_append_keeps_cells_atomic_and_valid_styles_reusable() {
    use crabxl_core::{DateKind, StyleLimits, StyleRegistry};
    let mut book = Workbook::new(WorkbookLimits::default()).unwrap();
    let sheet = book.create_sheet("Sheet").unwrap();
    let limits = StyleLimits {
        max_records: 2,
        ..Default::default()
    };
    let catalog = StyleRegistry::new(limits).unwrap().catalog().clone();
    book.import_style_catalog(catalog, limits).unwrap();
    let error = book
        .sheet_mut(sheet)
        .unwrap()
        .append(vec![temporal(DateKind::Date), temporal(DateKind::DateTime)])
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::MemoryBudgetExceeded);
    assert!(book.sheet(sheet).unwrap().is_empty());
    assert_eq!(book.sheet(sheet).unwrap().row_extent(), 0);
    assert_eq!(book.style_catalog().unwrap().cell_formats.len(), 2);
    let charged = book.charged_bytes();
    book.sheet_mut(sheet)
        .unwrap()
        .append(vec![temporal(DateKind::Date)])
        .unwrap();
    assert_eq!(book.style_catalog().unwrap().cell_formats.len(), 2);
    let added = book.charged_bytes() - charged;
    assert!(added > temporal(DateKind::Date).heap_bytes());
    assert!(added < 1024);
}

#[test]
fn canonical_sheet_views_copy_and_aggregate_mutation_are_budgeted() {
    let mut book = Workbook::new(WorkbookLimits::default()).unwrap();
    let source = book.create_sheet("Source").unwrap();
    let mut views = crabxl_core::SheetViews::default();
    views.views[0]
        .freeze_at(Some("B3".parse().unwrap()))
        .unwrap();
    book.sheet_mut(source)
        .unwrap()
        .set_sheet_views(Some(views))
        .unwrap();
    let copied = book.copy_sheet(source, "Copy").unwrap();
    assert_eq!(
        book.sheet(source).unwrap().sheet_views(),
        book.sheet(copied).unwrap().sheet_views()
    );
    book.sheet_mut(copied)
        .unwrap()
        .set_sheet_views(None)
        .unwrap();
    assert!(book.sheet(source).unwrap().sheet_views().is_some());
    assert!(book.sheet(copied).unwrap().sheet_views().is_none());
    let mut limited = Workbook::new(WorkbookLimits {
        max_bytes: 1024,
        ..WorkbookLimits::default()
    })
    .unwrap();
    let id = limited.create_sheet("Sheet").unwrap();
    let before = limited.charged_bytes();
    let mut huge = crabxl_core::SheetViews::default();
    huge.views[0].top_left_cell = Some("x".repeat(4096).into());
    assert_eq!(
        limited
            .sheet_mut(id)
            .unwrap()
            .set_sheet_views(Some(huge))
            .unwrap_err()
            .kind(),
        ErrorKind::MemoryBudgetExceeded
    );
    assert_eq!(limited.charged_bytes(), before);
    assert!(limited.sheet(id).unwrap().sheet_views().is_none());
}

#[test]
fn printing_metadata_copy_recounts_and_failed_replacement_preserve_aggregate_charge() {
    let mut book = Workbook::new(WorkbookLimits::default()).unwrap();
    let id = book.create_sheet("Sheet").unwrap();
    let mut printing = crabxl_core::PrintSettings::default();
    printing.setup.scale = Some(85);
    printing.row_breaks.push(crabxl_core::PageBreak {
        id: Some(10),
        ..crabxl_core::PageBreak::default()
    });
    book.sheet_mut(id)
        .unwrap()
        .set_print_settings(Some(printing))
        .unwrap();
    let before = book.charged_bytes();
    book.sheet_mut(id)
        .unwrap()
        .insert_rows(RowIndex::new(0).unwrap(), 1)
        .unwrap();
    assert_eq!(book.charged_bytes(), before);
    let copied = book.copy_sheet(id, "Copy").unwrap();
    assert_eq!(
        book.sheet(id).unwrap().print_settings(),
        book.sheet(copied).unwrap().print_settings()
    );
    book.sheet_mut(copied)
        .unwrap()
        .set_print_settings(None)
        .unwrap();
    assert!(book.sheet(id).unwrap().print_settings().is_some());
    let mut limited = Workbook::new(WorkbookLimits {
        max_bytes: 1024,
        ..WorkbookLimits::default()
    })
    .unwrap();
    let id = limited.create_sheet("Sheet").unwrap();
    let before = limited.charged_bytes();
    let huge = crabxl_core::PrintSettings {
        row_breaks: vec![crabxl_core::PageBreak::default(); 100],
        ..crabxl_core::PrintSettings::default()
    };
    assert_eq!(
        limited
            .sheet_mut(id)
            .unwrap()
            .set_print_settings(Some(huge))
            .unwrap_err()
            .kind(),
        ErrorKind::MemoryBudgetExceeded
    );
    assert_eq!(limited.charged_bytes(), before);
}

#[test]
fn printing_component_updates_share_aggregate_budget_and_preserve_unrelated_vectors() {
    use crabxl_core::{PageBreak, PageMargins, PrintOptions, PrintSettingsChange};
    let mut book = Workbook::new(WorkbookLimits {
        max_bytes: 4096,
        ..WorkbookLimits::default()
    })
    .unwrap();
    let id = book.create_sheet("Sheet").unwrap();
    let other = book.create_sheet("Other").unwrap();
    book.sheet_mut(other)
        .unwrap()
        .update_print_settings(PrintSettingsChange::Options(PrintOptions::default()))
        .unwrap();
    let before = book.charged_bytes();
    assert!(
        book.sheet_mut(id)
            .unwrap()
            .update_print_settings(PrintSettingsChange::RowBreaks(vec![
                PageBreak::default();
                100
            ]))
            .is_err()
    );
    assert_eq!(book.charged_bytes(), before);
    assert!(book.sheet(id).unwrap().print_settings().is_none());
    book.sheet_mut(id)
        .unwrap()
        .update_print_settings(PrintSettingsChange::RowBreaks(vec![
            PageBreak::default();
            2
        ]))
        .unwrap();
    let pointer = book
        .sheet(id)
        .unwrap()
        .print_settings()
        .unwrap()
        .row_breaks
        .as_ptr();
    let before = book.charged_bytes();
    book.sheet_mut(id)
        .unwrap()
        .update_print_settings(PrintSettingsChange::Margins(Some(PageMargins {
            left: 0.25,
            ..PageMargins::default()
        })))
        .unwrap();
    assert_eq!(book.charged_bytes(), before);
    assert_eq!(
        book.sheet(id)
            .unwrap()
            .print_settings()
            .unwrap()
            .row_breaks
            .as_ptr(),
        pointer
    );
    assert!(
        book.sheet(other)
            .unwrap()
            .print_settings()
            .unwrap()
            .row_breaks
            .is_empty()
    );
}

#[test]
fn cell_ranges_parse_whole_rows_and_columns() {
    let range: crabxl_core::CellRange = "A:B".parse().unwrap();
    assert_eq!(range.to_string(), "A1:B1048576");
    let range: crabxl_core::CellRange = "$2:$3".parse().unwrap();
    assert_eq!(range.to_string(), "A2:XFD3");
    let range: crabxl_core::CellRange = "$B$2:$C$4".parse().unwrap();
    assert_eq!(range.to_string(), "B2:C4");
    assert!("A1:".parse::<crabxl_core::CellRange>().is_err());
}
