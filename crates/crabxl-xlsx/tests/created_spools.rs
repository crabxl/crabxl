//! Integration tests for `CreatedSpools` and `WorkbookWriter::write_workbook_with_spools`.
#![allow(clippy::expect_used)]

use crabxl_core::{
    CellAddress, CellRange, CellValue, DateEpoch, DateKind, ExcelDateTime, ReadOptions,
    ResourceLimits, StyleId, StyleLimits, Workbook, WorkbookLimits,
};
use crabxl_xlsx::{CreatedSpools, WorkbookReader, WorkbookWriter, WriteOptions};
use std::io::Cursor;

fn new_styled_workbook(epoch: DateEpoch) -> Workbook {
    let mut wb = Workbook::new(WorkbookLimits::default()).expect("workbook");
    wb.initialize_style_catalog(StyleLimits::default())
        .expect("style catalog");
    wb.set_epoch(epoch);
    wb
}

fn writer_for(wb: &Workbook, options: WriteOptions) -> WorkbookWriter {
    let catalog = wb.style_catalog().expect("catalog").clone();
    WorkbookWriter::from_canonical_style_catalog(options, catalog).expect("writer")
}

type SheetDump = (String, Vec<Vec<(u32, CellValue, StyleId)>>);

fn read_all_sheets(bytes: &[u8]) -> (DateEpoch, Vec<SheetDump>) {
    let mut reader = WorkbookReader::new(Cursor::new(bytes)).expect("open");
    let epoch = if reader.date_1904() {
        DateEpoch::Mac1904
    } else {
        DateEpoch::Windows1900
    };
    let names: Vec<String> = reader
        .sheets()
        .iter()
        .map(|info| info.name().to_owned())
        .collect();
    let mut out = Vec::new();
    for name in names {
        let output = reader
            .read_sheet_with_options(&name, ReadOptions::default())
            .expect("read_sheet");
        let sheet_rows = output
            .rows
            .into_iter()
            .map(|row| {
                row.cells
                    .into_iter()
                    .map(|c| (c.address.column.get(), c.value, c.style))
                    .collect()
            })
            .collect();
        out.push((name, sheet_rows));
    }
    (epoch, out)
}

fn sample_rows() -> Vec<Vec<CellValue>> {
    vec![
        vec![
            CellValue::Integer(42),
            CellValue::Number(12.75),
            CellValue::text("hello & <world>"),
            CellValue::Boolean(true),
            CellValue::Empty,
        ],
        vec![
            CellValue::DateTime(Box::new(
                ExcelDateTime::from_ymd(2026, 12, 20).expect("date"),
            )),
            CellValue::DateTime(Box::new(
                ExcelDateTime::from_ymd_hms_milli(2026, 12, 20, 14, 30, 45, 0).expect("datetime"),
            )),
            CellValue::DateTime(Box::new(
                ExcelDateTime::from_hms_micro(9, 15, 0, 0).expect("time"),
            )),
            CellValue::DateTime(Box::new(
                ExcelDateTime::from_duration_parts(25, 1, 1).expect("duration"),
            )),
            CellValue::Boolean(false),
        ],
    ]
}

#[test]
fn spooled_save_matches_materialized_save_cell_for_cell_both_epochs() {
    for epoch in [DateEpoch::Windows1900, DateEpoch::Mac1904] {
        let mut spooled_wb = new_styled_workbook(epoch);
        let s1 = spooled_wb.create_sheet("Data").expect("sheet");
        let s2 = spooled_wb.create_sheet("Streamed").expect("sheet");
        let mut spools = CreatedSpools::new();
        for row in sample_rows() {
            spools
                .append_row(&mut spooled_wb, s1, row)
                .expect("append_row");
        }
        let date = ExcelDateTime::from_ymd(2025, 3, 15).expect("date");
        let streamed_row = spools
            .append_row_with(&mut spooled_wb, s2, |cells, _row, dates, missing| {
                cells.integer(7)?;
                cells.number(2.5)?;
                cells.text("streamed")?;
                cells.boolean(true)?;
                let Some(style) = dates[DateKind::Date as usize] else {
                    *missing = Some(DateKind::Date);
                    return Err(crabxl_core::Error::new(
                        crabxl_core::ErrorKind::InvalidState,
                        "missing date style",
                    ));
                };
                cells.date(&date, style)
            })
            .expect("append_row_with");
        assert_eq!(streamed_row.map(|r| r.get()), Some(0));
        assert!(spools.is_spooled(s1));
        assert!(spools.is_spooled(s2));
        assert_eq!(spools.row_count(s1), Some(2));
        assert_eq!(spools.row_count(s2), Some(1));
        assert!(spools.retained_bytes() > 0);

        // Save spooled via Cursor (Write + Seek)
        let mut w_spooled = writer_for(&spooled_wb, WriteOptions::default());
        w_spooled
            .write_workbook_with_spools(&mut spooled_wb, &mut spools)
            .expect("write spooled");
        let spooled_bytes = w_spooled
            .finish(Cursor::new(Vec::new()))
            .expect("finish")
            .into_inner();

        // Materialize everything and save through regular write_workbook
        spools
            .materialize_all(&mut spooled_wb)
            .expect("materialize_all");
        assert!(spools.is_empty());
        assert_eq!(spools.retained_bytes(), 0);
        let mut w_mat = writer_for(&spooled_wb, WriteOptions::default());
        w_mat
            .write_workbook(&spooled_wb)
            .expect("write materialized");
        let mat_bytes = w_mat
            .finish(Cursor::new(Vec::new()))
            .expect("finish")
            .into_inner();

        let spooled_read = read_all_sheets(&spooled_bytes);
        let mat_read = read_all_sheets(&mat_bytes);
        assert_eq!(spooled_read.0, epoch);
        assert_eq!(spooled_read, mat_read);
    }
}

#[test]
fn repeat_saves_and_append_after_save_preserve_all_rows() {
    let mut wb = new_styled_workbook(DateEpoch::Windows1900);
    let s = wb.create_sheet("Log").expect("sheet");
    let mut spools = CreatedSpools::new();
    spools
        .append_row(&mut wb, s, vec![CellValue::Integer(1)])
        .expect("row 0");
    spools
        .append_row(&mut wb, s, vec![CellValue::Integer(2)])
        .expect("row 1");

    // First save
    let mut w1 = writer_for(&wb, WriteOptions::default());
    w1.write_workbook_with_spools(&mut wb, &mut spools)
        .expect("save 1");
    let b1 = w1.finish(Cursor::new(Vec::new())).expect("f1").into_inner();
    assert!(spools.is_spooled(s));

    // Second save (spool survives save)
    let mut w2 = writer_for(&wb, WriteOptions::default());
    w2.write_workbook_with_spools(&mut wb, &mut spools)
        .expect("save 2");
    let b2 = w2.finish(Cursor::new(Vec::new())).expect("f2").into_inner();
    assert_eq!(read_all_sheets(&b1), read_all_sheets(&b2));

    // Append after save materializes finalized spool and appends row 2
    let row = spools
        .append_row(&mut wb, s, vec![CellValue::Integer(3)])
        .expect("row 2");
    assert_eq!(row.get(), 2);
    assert!(!spools.is_spooled(s));

    let mut w3 = writer_for(&wb, WriteOptions::default());
    w3.write_workbook_with_spools(&mut wb, &mut spools)
        .expect("save 3");
    let b3 = w3.finish(Cursor::new(Vec::new())).expect("f3").into_inner();
    let (_, sheets) = read_all_sheets(&b3);
    assert_eq!(sheets[0].1.len(), 3);
    assert_eq!(sheets[0].1[0][0].1, CellValue::Integer(1));
    assert_eq!(sheets[0].1[1][0].1, CellValue::Integer(2));
    assert_eq!(sheets[0].1[2][0].1, CellValue::Integer(3));
}

#[test]
fn ineligible_spool_materializes_instead_of_dropping_data() {
    // 1. Different compression level (0 vs default 1)
    let mut wb = new_styled_workbook(DateEpoch::Windows1900);
    let s = wb.create_sheet("Comp").expect("sheet");
    let mut spools = CreatedSpools::new();
    spools
        .append_row(&mut wb, s, vec![CellValue::Integer(99)])
        .expect("row");
    let opts = WriteOptions {
        compression_level: Some(0),
        ..WriteOptions::default()
    };
    let mut w = writer_for(&wb, opts);
    w.write_workbook_with_spools(&mut wb, &mut spools)
        .expect("write");
    let bytes = w.finish(Cursor::new(Vec::new())).expect("f").into_inner();
    assert!(!spools.is_spooled(s));
    let (_, sheets) = read_all_sheets(&bytes);
    assert_eq!(sheets[0].1[0][0].1, CellValue::Integer(99));

    // 2. Added merge metadata before save preserves both merge and spooled rows
    let mut wb2 = new_styled_workbook(DateEpoch::Windows1900);
    let s2 = wb2.create_sheet("Merged").expect("sheet");
    let mut spools2 = CreatedSpools::new();
    spools2
        .append_row(&mut wb2, s2, vec![CellValue::text("title")])
        .expect("row");
    wb2.sheet_mut(s2)
        .expect("sheet_mut")
        .add_merge_declaration(
            CellRange::new(
                CellAddress::new(0, 0).expect("a1"),
                CellAddress::new(0, 2).expect("c1"),
            )
            .expect("range"),
        )
        .expect("add_merge_declaration");
    let mut w2 = writer_for(&wb2, WriteOptions::default());
    w2.write_workbook_with_spools(&mut wb2, &mut spools2)
        .expect("write2");
    let bytes2 = w2.finish(Cursor::new(Vec::new())).expect("f2").into_inner();
    assert!(!spools2.is_spooled(s2));
    assert_eq!(wb2.sheet(s2).expect("s2").merged_ranges().ranges().len(), 1);
    let (_, sheets2) = read_all_sheets(&bytes2);
    assert_eq!(sheets2[0].1[0][0].1, CellValue::text("title"));
}

#[test]
fn sheet_remove_rename_and_reorder_while_spooled() {
    let mut wb = new_styled_workbook(DateEpoch::Windows1900);
    let s1 = wb.create_sheet("One").expect("s1");
    let s2 = wb.create_sheet("Two").expect("s2");
    let s3 = wb.create_sheet("Three").expect("s3");
    let mut spools = CreatedSpools::new();
    spools
        .append_row(&mut wb, s1, vec![CellValue::Integer(1)])
        .expect("r1");
    spools
        .append_row(&mut wb, s2, vec![CellValue::Integer(2)])
        .expect("r2");
    spools
        .append_row(&mut wb, s3, vec![CellValue::Integer(3)])
        .expect("r3");
    let bytes_before = spools.retained_bytes();

    wb.rename_sheet(s1, "First").expect("rename");
    wb.move_sheet(s3, 0).expect("reorder");
    wb.remove_sheet(s2).expect("remove");
    spools.remove(s2);
    assert!(!spools.is_spooled(s2));
    assert!(spools.retained_bytes() < bytes_before);

    let mut w = writer_for(&wb, WriteOptions::default());
    w.write_workbook_with_spools(&mut wb, &mut spools)
        .expect("write");
    let bytes = w.finish(Cursor::new(Vec::new())).expect("f").into_inner();
    let (_, sheets) = read_all_sheets(&bytes);
    assert_eq!(sheets.len(), 2);
    assert_eq!(sheets[0].0, "Three");
    assert_eq!(sheets[0].1[0][0].1, CellValue::Integer(3));
    assert_eq!(sheets[1].0, "First");
    assert_eq!(sheets[1].1[0][0].1, CellValue::Integer(1));
}

#[test]
fn disk_spilled_spool_saves_repeatedly_via_direct_and_writer() {
    let mut wb = Workbook::new(WorkbookLimits::default()).expect("workbook");
    let s = wb.create_sheet("Big").expect("sheet");
    let mut spools = CreatedSpools::new();
    // Write enough varied rows to exceed the 1 MiB in-memory DeflateSpool cap.
    let rows = 15_000u32;
    for i in 0..rows {
        let mut h = (i as u64).wrapping_mul(6364136223846793005).wrapping_add(1);
        let mut next = || {
            h = h
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            h
        };
        let a = format!("v{:016x}{:016x}", next(), next());
        let b = format!("w{:016x}{:016x}", next(), next());
        spools
            .append_row_with(&mut wb, s, |cells, _row, _dates, _missing| {
                cells.integer(i64::from(i))?;
                cells.text(&a)?;
                cells.text(&b)
            })
            .expect("append");
    }
    assert!(spools.retained_bytes() < 2 * 1024 * 1024);

    let dir = tempfile::tempdir().expect("tempdir");
    let p1 = dir.path().join("big_direct.xlsx");
    let mut w1 = WorkbookWriter::create_file(&p1, WriteOptions::default()).expect("create_file");
    w1.write_workbook_with_spools(&mut wb, &mut spools)
        .expect("direct");
    w1.finish_file().expect("finish_file");

    let mut w2 = WorkbookWriter::new(WriteOptions::default()).expect("writer");
    w2.write_workbook_with_spools(&mut wb, &mut spools)
        .expect("cursor");
    let b2 = w2
        .finish(Cursor::new(Vec::new()))
        .expect("finish")
        .into_inner();

    let (_, sheets1) = read_all_sheets(&std::fs::read(&p1).expect("read p1"));
    let (_, sheets2) = read_all_sheets(&b2);
    assert_eq!(sheets1[0].1.len(), rows as usize);
    assert_eq!(sheets2[0].1.len(), rows as usize);
    assert_eq!(sheets1[0].1[0], sheets2[0].1[0]);
    assert_eq!(
        sheets1[0].1[rows as usize - 1],
        sheets2[0].1[rows as usize - 1]
    );
}

#[test]
fn resource_limits_and_max_cells_enforced_during_spooling() {
    let mut wb = new_styled_workbook(DateEpoch::Windows1900);
    let s = wb.create_sheet("Limited").expect("sheet");
    let limits = ResourceLimits {
        max_row_cells: 2,
        ..ResourceLimits::default()
    };
    let mut spools = CreatedSpools::with_options(None, limits).with_max_cells(3);
    spools
        .append_row(
            &mut wb,
            s,
            vec![CellValue::Integer(1), CellValue::Integer(2)],
        )
        .expect("row 0");
    // Exceeds max_row_cells (3 > 2)
    assert!(
        spools
            .append_row(
                &mut wb,
                s,
                vec![
                    CellValue::Integer(3),
                    CellValue::Integer(4),
                    CellValue::Integer(5),
                ],
            )
            .is_err()
    );
    // Exceeds max_cells (2 + 2 = 4 > 3)
    assert!(
        spools
            .append_row(
                &mut wb,
                s,
                vec![CellValue::Integer(3), CellValue::Integer(4)]
            )
            .is_err()
    );
    // Still fits (2 + 1 = 3 <= 3)
    spools
        .append_row(&mut wb, s, vec![CellValue::Integer(3)])
        .expect("row 1");
    assert_eq!(spools.row_count(s), Some(2));
    assert_eq!(spools.cell_count(s), Some(3));
}

#[test]
fn memory_budget_enforced_at_spool_append_and_materializes_cleanly() {
    let budget = 4 * 1024 * 1024;
    let limits = WorkbookLimits {
        max_bytes: budget,
        sheet: crabxl_core::EditLimits {
            max_bytes: budget,
            ..crabxl_core::EditLimits::default()
        },
        ..WorkbookLimits::default()
    };
    let mut wb = Workbook::new(limits).expect("wb");
    wb.initialize_style_catalog(StyleLimits::default())
        .expect("catalog");
    let s = wb.create_sheet("Budget").expect("sheet");
    let res = ResourceLimits {
        max_materialized_bytes: budget,
        ..ResourceLimits::default()
    };
    let mut spools = CreatedSpools::with_options(None, res);
    let payload = "x".repeat(30_000);
    let mut accepted = 0u32;
    let mut rejected = false;
    for _ in 0..200 {
        match spools.append_row_with(&mut wb, s, |cells, _row, _dates, _missing| {
            cells.text(&payload)
        }) {
            Ok(Some(_)) => accepted += 1,
            Ok(None) => panic!("expected spooled append"),
            Err(err) => {
                assert_eq!(err.kind(), crabxl_core::ErrorKind::MemoryBudgetExceeded);
                rejected = true;
                break;
            }
        }
    }
    assert!(rejected, "expected MemoryBudgetExceeded within 200 rows");
    assert!(accepted > 100 && accepted < 150, "accepted={accepted}");
    assert_eq!(spools.row_count(s), Some(accepted));
    spools
        .materialize(&mut wb, s)
        .expect("all accepted rows must materialize within budget");
    assert_eq!(wb.sheet(s).expect("sheet").row_extent(), accepted);
}

#[test]
fn empty_model_row_blocks_spool_start_and_preserves_row_extent() {
    let mut wb = new_styled_workbook(DateEpoch::Windows1900);
    let s = wb.create_sheet("Extent").expect("sheet");
    wb.sheet_mut(s)
        .expect("sheet")
        .append(vec![])
        .expect("empty row");
    assert_eq!(wb.sheet(s).expect("sheet").row_extent(), 1);

    let mut spools = CreatedSpools::default();
    let res = spools
        .append_row_with(&mut wb, s, |cells, _row, _dates, _missing| cells.integer(7))
        .expect("append_row_with");
    assert_eq!(res, None);
    assert!(!spools.is_spooled(s));

    let idx = spools
        .append_row(&mut wb, s, vec![CellValue::Integer(7)])
        .expect("append_row");
    assert_eq!(idx.get(), 1);
    assert!(!spools.is_spooled(s));
}

#[test]
fn default_spools_accept_populated_rows_and_reject_invalid_sheet_name() {
    let mut wb = new_styled_workbook(DateEpoch::Windows1900);
    let s = wb.create_sheet("Valid").expect("sheet");
    let mut spools = CreatedSpools::default();
    spools
        .append_row(&mut wb, s, vec![CellValue::Integer(1)])
        .expect("default spools must allow populated rows");
    assert!(spools.is_spooled(s));

    wb.rename_sheet(s, "Sales/EMEA").expect("model rename");
    let mut w = writer_for(&wb, WriteOptions::default());
    let err = w
        .write_workbook_with_spools(&mut wb, &mut spools)
        .expect_err("invalid XLSX sheet name must be rejected");
    assert_eq!(err.kind(), crabxl_core::ErrorKind::InvalidData);
}

#[test]
fn formula_duration_and_rich_text_survive_spool_paths() {
    let mut wb = new_styled_workbook(DateEpoch::Windows1900);
    let s = wb.create_sheet("Rich").expect("sheet");
    let mut spools = CreatedSpools::default();
    let run_value = CellValue::RichText(Box::new(crabxl_core::RichText {
        runs: vec![
            crabxl_core::RichTextRun {
                text: "hi ".into(),
                font: None,
            },
            crabxl_core::RichTextRun {
                text: "bold".into(),
                font: Some(Box::new(crabxl_core::RunFont {
                    bold: Some(true),
                    ..crabxl_core::RunFont::default()
                })),
            },
        ],
        ..crabxl_core::RichText::default()
    }));
    spools
        .append_row_with(&mut wb, s, |cells, _row, _dates, _missing| {
            cells.value(&run_value, StyleId::new(0))
        })
        .expect("spooled rich text");
    spools.materialize(&mut wb, s).expect("materialize");
    let stored = wb
        .sheet(s)
        .expect("sheet")
        .get(CellAddress::new(0, 0).expect("a1"))
        .expect("a1");
    assert!(matches!(stored.value, CellValue::RichText(_)));

    let s2 = wb.create_sheet("FormulaDur").expect("sheet2");
    let formula = crabxl_core::Formula::new(
        "A1+B1",
        Some(CellValue::DateTime(Box::new(
            ExcelDateTime::from_duration_parts(0, 3661, 0).expect("dur"),
        ))),
    )
    .expect("formula");
    spools
        .append_row(&mut wb, s2, vec![CellValue::Formula(Box::new(formula))])
        .expect("formula row");
    assert!(!spools.is_spooled(s2));
}
