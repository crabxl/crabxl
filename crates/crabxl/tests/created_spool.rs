//! Integration tests for created-sheet append-only spooling and lazy materialization.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[cfg(feature = "calc")]
use crabxl::features::DefinedName;
use crabxl::features::{Hyperlink, Table};
use crabxl::style::{Font, Style};
use crabxl::{
    CellInput, Error, ErrorKind, ErrorValue, Formula, OpenOptions, SaveOptions, Temporal,
    TemporalKind, Value, Workbook,
};
use std::io::Cursor;

fn assert_temporal(value: Value, expected: &Temporal) {
    let Value::Temporal(actual) = value else {
        panic!("expected temporal, got {value:?}");
    };
    assert_eq!(actual.kind(), expected.kind());
    assert!((actual.serial() - expected.serial()).abs() < 1e-9);
    if expected.kind() != TemporalKind::Duration {
        assert_eq!(actual.to_iso8601().unwrap(), expected.to_iso8601().unwrap());
    }
}

fn reopen(book: &mut Workbook) -> Workbook {
    let bytes = book
        .write_to(Cursor::new(Vec::new()), &SaveOptions::new())
        .unwrap();
    Workbook::from_reader(bytes, &OpenOptions::new()).unwrap()
}

#[test]
fn append_row_with_round_trips_all_scalar_types_and_preserves_identity() {
    let mut book = Workbook::new().unwrap();
    let date = Temporal::date(2024, 3, 15).unwrap();
    let dt = Temporal::datetime(2024, 3, 15, 13, 45, 30, 0).unwrap();
    let time = Temporal::time(9, 15, 0, 0).unwrap();
    let dur = Temporal::duration(0, 9000, 0).unwrap();

    {
        let mut sheet = book.add_worksheet("Types").unwrap();
        let r0 = sheet
            .append_row_with(|row| {
                row.integer(42)?;
                row.number(0.0)?;
                row.number(3.25)?;
                row.boolean(true)?;
                row.text("a < b & \"c\" 'd' > e")?;
                row.blank()?;
                row.temporal(&date)?;
                row.temporal(&dt)?;
                row.temporal(&time)?;
                row.temporal(&dur)?;
                row.input(CellInput::Value(Value::Error(ErrorValue::Div0)))
            })
            .unwrap();
        assert_eq!(r0, 0);

        let r1 = sheet
            .append_row_with(|row| {
                row.integer(-7)?;
                row.number(-12.0)?;
                row.boolean(false)?;
                row.text("  padded  ")
            })
            .unwrap();
        assert_eq!(r1, 1);
    }

    let tmp = tempfile::NamedTempFile::new().unwrap();
    book.save(tmp.path()).unwrap();

    for mut check in [Workbook::open(tmp.path()).unwrap(), reopen(&mut book)] {
        let mut sheet = check.worksheet("Types").unwrap();
        assert_eq!(sheet.value("A1").unwrap(), Value::from(42_i64));
        assert_eq!(sheet.value("B1").unwrap(), Value::from(0.0_f64));
        assert_eq!(sheet.value("C1").unwrap(), Value::from(3.25_f64));
        assert_eq!(sheet.value("D1").unwrap(), Value::Bool(true));
        assert_eq!(
            sheet.value("E1").unwrap(),
            Value::Text("a < b & \"c\" 'd' > e".into())
        );
        assert_eq!(sheet.value("F1").unwrap(), Value::Blank);
        assert_temporal(sheet.value("G1").unwrap(), &date);
        assert_temporal(sheet.value("H1").unwrap(), &dt);
        assert_temporal(sheet.value("I1").unwrap(), &time);
        assert_temporal(sheet.value("J1").unwrap(), &dur);
        let _ = TemporalKind::Date;
        assert_eq!(sheet.value("K1").unwrap(), Value::Error(ErrorValue::Div0));

        assert_eq!(sheet.value("A2").unwrap(), Value::from(-7_i64));
        assert_eq!(sheet.value("B2").unwrap(), Value::from(-12.0_f64));
        assert_eq!(sheet.value("C2").unwrap(), Value::Bool(false));
        assert_eq!(sheet.value("D2").unwrap(), Value::Text("  padded  ".into()));
    }
}

#[test]
fn repeat_saves_and_alternate_compression_levels_work() {
    let mut book = Workbook::new().unwrap();
    let date = Temporal::date(2025, 1, 2).unwrap();
    {
        let mut sheet = book.add_worksheet("Data").unwrap();
        for i in 0..200_i64 {
            sheet
                .append_row_with(|row| {
                    row.integer(i)?;
                    row.text("row")?;
                    row.temporal(&date)
                })
                .unwrap();
        }
    }

    let p1 = tempfile::NamedTempFile::new().unwrap();
    let p2 = tempfile::NamedTempFile::new().unwrap();
    let p3 = tempfile::NamedTempFile::new().unwrap();
    book.save(p1.path()).unwrap();
    book.save(p2.path()).unwrap();
    // Non-default compression forces lazy materialization and re-compression.
    book.save_with(p3.path(), &SaveOptions::new().with_compression(0))
        .unwrap();

    for path in [p1.path(), p2.path(), p3.path()] {
        let mut opened = Workbook::open(path).unwrap();
        let mut sheet = opened.worksheet("Data").unwrap();
        assert_eq!(sheet.value("A1").unwrap(), Value::from(0_i64));
        assert_eq!(sheet.value("A200").unwrap(), Value::from(199_i64));
        assert_temporal(sheet.value("C200").unwrap(), &date);
    }

    // Appending after save materializes the finalized spool and continues row order.
    {
        let mut sheet = book.worksheet("Data").unwrap();
        let next = sheet
            .append_row_with(|row| {
                row.integer(200)?;
                row.text("after-save")
            })
            .unwrap();
        assert_eq!(next, 200);
    }
    let mut after = reopen(&mut book);
    let mut sheet = after.worksheet("Data").unwrap();
    assert_eq!(sheet.value("A201").unwrap(), Value::from(200_i64));
    assert_eq!(
        sheet.value("B201").unwrap(),
        Value::Text("after-save".into())
    );
}

#[test]
fn failed_append_row_with_rolls_back_atomically() {
    let mut book = Workbook::new().unwrap();
    {
        let mut sheet = book.add_worksheet("Atomic").unwrap();
        assert_eq!(
            sheet
                .append_row_with(|row| {
                    row.integer(1)?;
                    row.text("ok-1")
                })
                .unwrap(),
            0
        );

        // Non-finite float rejects mid-row.
        let err = sheet
            .append_row_with(|row| {
                row.integer(999)?;
                row.number(f64::NAN)
            })
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidData);

        // Callback error rejects mid-row.
        let err = sheet
            .append_row_with(|row| {
                row.integer(888)?;
                Err(Error::new(ErrorKind::InvalidData, "caller abort"))
            })
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidData);

        // Next valid row must take row index 1 with no partial data from failed rows.
        assert_eq!(
            sheet
                .append_row_with(|row| {
                    row.integer(2)?;
                    row.text("ok-2")
                })
                .unwrap(),
            1
        );
    }

    let mut opened = reopen(&mut book);
    let mut sheet = opened.worksheet("Atomic").unwrap();
    assert_eq!(sheet.value("A1").unwrap(), Value::from(1_i64));
    assert_eq!(sheet.value("B1").unwrap(), Value::Text("ok-1".into()));
    assert_eq!(sheet.value("A2").unwrap(), Value::from(2_i64));
    assert_eq!(sheet.value("B2").unwrap(), Value::Text("ok-2".into()));
    assert_eq!(sheet.value("A3").unwrap(), Value::Blank);
}

#[test]
fn random_access_edits_and_formula_append_materialize_cleanly() {
    let mut book = Workbook::new().unwrap();
    let date = Temporal::date(2024, 6, 1).unwrap();
    {
        let mut sheet = book.add_worksheet("Mixed").unwrap();
        sheet.append_row((10_i64, "first", date)).unwrap();
        sheet.append_row((20_i64, "second", date)).unwrap();
        // Formula row forces materialization of the spooled rows before appending row 2.
        sheet
            .append_row((Formula::new("SUM(A1:A2)").unwrap(), "sum", ""))
            .unwrap();

        // Random access and edit on earlier spooled rows.
        assert_eq!(sheet.value("A1").unwrap(), Value::from(10_i64));
        assert_temporal(sheet.value("C2").unwrap(), &date);
        sheet.set_value("B1", "edited").unwrap();
        let mut font = Font::new();
        font.bold = Some(true);
        sheet
            .set_style("A1", &Style::new().with_font(font))
            .unwrap();
    }

    let mut opened = reopen(&mut book);
    let mut sheet = opened.worksheet("Mixed").unwrap();
    assert_eq!(sheet.value("A1").unwrap(), Value::from(10_i64));
    assert_eq!(sheet.value("B1").unwrap(), Value::Text("edited".into()));
    assert_eq!(sheet.value("A2").unwrap(), Value::from(20_i64));
    assert_temporal(sheet.value("C2").unwrap(), &date);
    assert_eq!(
        sheet.formula("A3").unwrap().map(|f| f.text().to_owned()),
        Some("SUM(A1:A2)".into())
    );
}

#[test]
fn sheet_operations_after_spooling_preserve_all_rows() {
    let mut book = Workbook::new().unwrap();
    let link = Hyperlink::url("https://example.com").unwrap();
    {
        let mut sheet = book.add_worksheet("Ops").unwrap();
        for i in 0..10_i64 {
            sheet
                .append_row_with(|row| {
                    row.integer(i)?;
                    row.text("v")
                })
                .unwrap();
        }
        sheet.freeze_panes("A2").unwrap();
        sheet.set_hyperlink("B1", link.clone()).unwrap();
        sheet.merge("C1:D1").unwrap();
    }
    book.copy_worksheet("Ops", "OpsCopy").unwrap();

    let mut opened = reopen(&mut book);
    for name in ["Ops", "OpsCopy"] {
        let mut sheet = opened.worksheet(name).unwrap();
        assert_eq!(sheet.value("A1").unwrap(), Value::from(0_i64));
        assert_eq!(sheet.value("A10").unwrap(), Value::from(9_i64));
        assert_eq!(sheet.hyperlink("B1").unwrap(), Some(link.clone()));
    }
}

#[test]
fn large_spool_spilling_to_disk_saves_and_materializes() {
    // Enough varied rows to exceed DeflateSpool's 1 MiB in-memory compressed cap.
    let mut book = Workbook::new().unwrap();
    let payload = "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    {
        let mut sheet = book.add_worksheet("Spill").unwrap();
        for i in 0..25_000_i64 {
            let suffix = i * 2654435761_i64;
            let text = format!("{i:06}-{suffix:016x}-{payload}");
            sheet
                .append_row_with(|row| {
                    row.integer(i)?;
                    row.text(&text)?;
                    row.number((i as f64) * 0.5)
                })
                .unwrap();
        }
    }

    // 1. Direct save from disk-backed spool.
    let tmp = tempfile::NamedTempFile::new().unwrap();
    book.save(tmp.path()).unwrap();
    {
        let mut opened = Workbook::open(tmp.path()).unwrap();
        let mut sheet = opened.worksheet("Spill").unwrap();
        assert_eq!(sheet.value("A1").unwrap(), Value::from(0_i64));
        assert_eq!(sheet.value("A25000").unwrap(), Value::from(24_999_i64));
        assert_eq!(sheet.value("C25000").unwrap(), Value::from(24_999.0 * 0.5));
    }

    // 2. Lazy materialization from disk-backed spool on random access.
    {
        let mut sheet = book.worksheet("Spill").unwrap();
        assert_eq!(sheet.value("A12345").unwrap(), Value::from(12_344_i64));
        sheet.set_value("A12345", 999_999_i64).unwrap();
    }
    let mut after = reopen(&mut book);
    let mut sheet = after.worksheet("Spill").unwrap();
    assert_eq!(sheet.value("A12345").unwrap(), Value::from(999_999_i64));
    assert_eq!(sheet.value("A25000").unwrap(), Value::from(24_999_i64));
}

#[test]
fn read_side_apis_materialize_or_answer_correctly_on_spooled_created_sheets() {
    // 1. used_range (max_row / max_column / dimensions) directly after spooling
    {
        let mut book = Workbook::new().unwrap();
        let mut sheet = book.add_worksheet("Dim").unwrap();
        sheet
            .append_row_with(|row| {
                row.integer(1)?;
                row.text("a")?;
                row.number(1.5)
            })
            .unwrap();
        sheet
            .append_row_with(|row| {
                row.integer(2)?;
                row.text("b")?;
                row.number(2.5)
            })
            .unwrap();
        let used = sheet.used_range().unwrap().unwrap();
        assert_eq!(used.to_string(), "A1:C2");
        assert_eq!(sheet.row_height("1").unwrap(), None);
        assert_eq!(sheet.column_width("A").unwrap(), None);
    }

    // 2. values() / rows_as() (iter_rows) and cell() / style() directly after spooling
    {
        let mut book = Workbook::new().unwrap();
        let mut sheet = book.add_worksheet("Iter").unwrap();
        for i in 1..=4_i64 {
            sheet
                .append_row_with(|row| {
                    row.integer(i)?;
                    row.text("x")
                })
                .unwrap();
        }
        let rows: Vec<(i64, String)> = sheet.rows_as("A1:B4").unwrap();
        assert_eq!(
            rows,
            vec![
                (1, "x".into()),
                (2, "x".into()),
                (3, "x".into()),
                (4, "x".into()),
            ]
        );
        let cell = sheet.cell("A3").unwrap();
        assert_eq!(cell.value, Value::from(3_i64));
        assert_eq!(cell.formula, None);
    }

    // 3. copy_worksheet() directly after spooling with zero prior reads on source
    {
        let mut book = Workbook::new().unwrap();
        {
            let mut sheet = book.add_worksheet("Src").unwrap();
            for i in 0..5_i64 {
                sheet
                    .append_row_with(|row| {
                        row.integer(i * 10)?;
                        row.text("copied")
                    })
                    .unwrap();
            }
        }
        {
            let mut copy = book.copy_worksheet("Src", "Dst").unwrap();
            assert_eq!(copy.used_range().unwrap().unwrap().to_string(), "A1:B5");
            assert_eq!(copy.value("A1").unwrap(), Value::from(0_i64));
            assert_eq!(copy.value("A5").unwrap(), Value::from(40_i64));
            assert_eq!(copy.value("B5").unwrap(), Value::Text("copied".into()));
        }
        let mut reopened = reopen(&mut book);
        let mut copy = reopened.worksheet("Dst").unwrap();
        assert_eq!(copy.value("A5").unwrap(), Value::from(40_i64));
    }

    // 4. defined_names() + calculate() referencing a spooled created sheet
    #[cfg(feature = "calc")]
    {
        let mut book = Workbook::new().unwrap();
        {
            let mut data = book.add_worksheet("Data").unwrap();
            for v in [10_i64, 20, 30] {
                data.append_row_with(|row| row.integer(v)).unwrap();
            }
        }
        book.add_defined_name(DefinedName::new("MyTotal", "Data!$A$1:$A$3").unwrap())
            .unwrap();
        assert_eq!(book.defined_names().unwrap().len(), 1);
        {
            let mut summary = book.add_worksheet("Summary").unwrap();
            summary.set_formula("A1", "SUM(Data!A1:A3)").unwrap();
            summary.set_formula("A2", "SUM(MyTotal)").unwrap();
        }
        book.calculate().unwrap();
        {
            let mut summary = book.worksheet("Summary").unwrap();
            assert_eq!(summary.value("A1").unwrap(), Value::from(60.0));
            assert_eq!(summary.value("A2").unwrap(), Value::from(60.0));
        }
        let mut reopened = reopen(&mut book);
        let mut summary = reopened.worksheet("Summary").unwrap();
        assert_eq!(summary.value("A1").unwrap(), Value::from(60.0));
        assert_eq!(summary.value("A2").unwrap(), Value::from(60.0));
        assert_eq!(reopened.defined_names().unwrap().len(), 1);
    }
}

#[test]
fn read_after_append_and_table_headers_on_created_sheet_of_loaded_workbook() {
    let mut seed = Workbook::new().unwrap();
    {
        let mut s = seed.add_worksheet("Existing").unwrap();
        s.set_value("A1", "seed").unwrap();
    }
    let mut loaded = reopen(&mut seed);
    {
        let mut ws = loaded.add_worksheet("Added").unwrap();
        ws.append_row_with(|row| {
            row.text("a")?;
            row.blank()?;
            row.text("c")
        })
        .unwrap();
        ws.append_row_with(|row| row.integer(20)).unwrap();

        assert_eq!(ws.used_range().unwrap().unwrap().to_string(), "A1:C2");
        assert_eq!(ws.value("C1").unwrap(), Value::Text("c".into()));
        assert_eq!(ws.value("A2").unwrap(), Value::from(20_i64));
    }

    // Table over appended headers on a spooled created sheet
    {
        let mut ws = loaded.add_worksheet("Tbl").unwrap();
        ws.append_row_with(|row| {
            row.text("a")?;
            row.text("b")
        })
        .unwrap();
        ws.append_row_with(|row| {
            row.integer(1)?;
            row.integer(2)
        })
        .unwrap();
        ws.add_table(Table::new("T1", "A1:B2").unwrap()).unwrap();
    }
    let mut saved = std::io::Cursor::new(Vec::new());
    loaded
        .write_to(&mut saved, &SaveOptions::default())
        .unwrap();
    saved.set_position(0);
    {
        let mut archive = zip::ZipArchive::new(&mut saved).unwrap();
        let mut table_xml = String::new();
        std::io::Read::read_to_string(
            &mut archive.by_name("xl/tables/table1.xml").unwrap(),
            &mut table_xml,
        )
        .unwrap();
        assert!(table_xml.contains(r#"name="a""#), "table xml: {table_xml}");
        assert!(table_xml.contains(r#"name="b""#), "table xml: {table_xml}");
    }
    saved.set_position(0);
    let mut reopened = Workbook::from_reader(saved, &OpenOptions::default()).unwrap();
    let mut tbl_ws = reopened.worksheet("Tbl").unwrap();
    let tables = tbl_ws.tables().unwrap();
    assert_eq!(tables.len(), 1);
    assert_eq!(tables[0].name(), "T1");
    assert_eq!(tbl_ws.value("A1").unwrap(), Value::Text("a".into()));
    assert_eq!(tbl_ws.value("B1").unwrap(), Value::Text("b".into()));
}

#[test]
fn loaded_workbook_append_keeps_created_sheet_materialized_for_model_reads() {
    use crabxl_core::{CellAddress, CellValue};
    use crabxl_xlsx::{LoadOptions, LoadedWorkbook};

    let mut seed = Workbook::new().unwrap();
    {
        let mut s = seed.add_worksheet("Existing").unwrap();
        s.set_value("A1", "seed").unwrap();
    }
    let mut bytes = std::io::Cursor::new(Vec::new());
    seed.write_to(&mut bytes, &SaveOptions::default()).unwrap();
    bytes.set_position(0);

    let mut loaded = LoadedWorkbook::with_options(bytes, LoadOptions::default()).unwrap();
    let id = loaded.create_sheet("Created").unwrap();
    loaded
        .append(
            id,
            vec![CellValue::text("a"), CellValue::Empty, CellValue::text("c")],
        )
        .unwrap();
    loaded.append(id, vec![CellValue::Integer(20)]).unwrap();

    // Direct model().sheet(id) reads (used by crabxl.openpyxl full mode) must
    // immediately observe appended cells without requiring an intermediate edit.
    assert!(loaded.is_materialized(id));
    let sheet = loaded.model().sheet(id).unwrap();
    assert_eq!(sheet.row_extent(), 2);
    assert_eq!(
        sheet.get(CellAddress::new(0, 2).unwrap()).map(|c| &c.value),
        Some(&CellValue::text("c"))
    );
    assert_eq!(
        sheet.get(CellAddress::new(1, 0).unwrap()).map(|c| &c.value),
        Some(&CellValue::Integer(20))
    );
}
