//! End-to-end tests of the public API.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crabxl::features::{
    Comparison, ConditionalFormat, DataValidation, DefinedName, Hyperlink, Image, Note, Table,
};
use crabxl::read::{Reader, RowOptions};
use crabxl::style::{Border, BorderLine, BorderSide, Color, Fill, Font, PartialStyle, Style};
use crabxl::write::{WriteOptions, Writer};
use crabxl::{
    CellRef, DataLossPolicy, ErrorKind, ErrorValue, Formula, Number, OpenOptions, SaveOptions,
    Temporal, TemporalKind, Value, Visibility, Workbook,
};
use std::io::Cursor;

#[test]
fn as_integer_returns_only_stored_i64_values() {
    for integer in [i64::MIN, 0, 42, i64::MAX] {
        let Value::Number(number) = Value::from(integer) else {
            panic!("expected a number");
        };
        assert_eq!(number.as_integer(), Some(integer));
    }
    for (float, integer) in [(42.0, 42), (-0.0, 0)] {
        let Value::Number(number) = Value::from(float) else {
            panic!("expected a number");
        };
        assert_eq!(number.as_integer(), None);
        assert_eq!(number.to_i64(), Some(integer));
    }
    for exact in ["42.0", "9223372036854775808", "-9223372036854775809"] {
        assert_eq!(Number::exact(exact).unwrap().as_integer(), None);
    }
}

fn reopen(book: &mut Workbook) -> Workbook {
    let bytes = book
        .write_to(Cursor::new(Vec::new()), &SaveOptions::new())
        .unwrap();
    Workbook::from_reader(bytes, &OpenOptions::new()).unwrap()
}

#[test]
fn remove_defined_name_from_only_the_requested_scope() {
    let mut book = Workbook::new().unwrap();
    book.add_worksheet("First").unwrap();
    book.add_worksheet("Second").unwrap();
    let name = DefinedName::new("Total", "First!$A$1").unwrap();
    book.add_defined_name(name.clone()).unwrap();
    book.add_defined_name(name.clone().with_sheet_scope("First"))
        .unwrap();
    book.add_defined_name(name.with_sheet_scope("Second"))
        .unwrap();

    assert_eq!(
        book.remove_defined_name_in_sheet("Total", "Missing")
            .unwrap_err()
            .kind(),
        ErrorKind::SheetNotFound
    );
    book.remove_defined_name_in_sheet("total", "fIRST").unwrap();
    assert_eq!(
        book.remove_defined_name_in_sheet("Total", "First")
            .unwrap_err()
            .kind(),
        ErrorKind::NotFound
    );
    assert_eq!(
        reopen(&mut book)
            .defined_names()
            .unwrap()
            .iter()
            .map(DefinedName::sheet)
            .collect::<Vec<_>>(),
        [None, Some("Second")]
    );

    book.remove_defined_name("total").unwrap();
    assert_eq!(book.defined_names().unwrap()[0].sheet(), Some("Second"));
}

fn png() -> Vec<u8> {
    // A valid 1x1 PNG.
    vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, 0x49, 0x48, 0x44, 0x52, 0, 0,
        0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 0x1F, 0x15, 0xC4, 0x89, 0, 0, 0, 10, 0x49, 0x44, 0x41,
        0x54, 0x78, 0x9C, 0x63, 0, 1, 0, 0, 5, 0, 1, 0x0D, 0x0A, 0x2D, 0xB4, 0, 0, 0, 0, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ]
}

#[test]
fn new_workbooks_start_empty_and_need_a_sheet() {
    let mut book = Workbook::new().unwrap();
    assert!(book.sheet_names().is_empty());
    let error = book
        .write_to(Cursor::new(Vec::new()), &SaveOptions::new())
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::NoVisibleSheet);
    book.add_worksheet("Data").unwrap();
    assert_eq!(book.sheet_names(), ["Data"]);
    assert_eq!(
        book.add_worksheet("data").unwrap_err().kind(),
        ErrorKind::InvalidData
    );
    assert_eq!(
        book.worksheet("Missing").err().unwrap().kind(),
        ErrorKind::SheetNotFound
    );
    let reopened = reopen(&mut book);
    assert_eq!(reopened.sheet_names(), ["Data"]);
}

#[test]
fn values_formulas_and_types_round_trip() {
    let mut book = Workbook::new().unwrap();
    let mut sheet = book.add_worksheet("Values").unwrap();
    let date = Temporal::date(2026, 11, 25).unwrap();
    let exact = Number::exact("3.14159265358979323846").unwrap();
    sheet
        .set_values(
            "A1",
            [vec![
                Value::from(42),
                Value::from(0.1),
                Value::from("=not a formula"),
                Value::from(true),
                Value::Temporal(date),
                Value::Number(exact.clone()),
                Value::Error(ErrorValue::Div0),
                Value::Blank,
            ]],
        )
        .unwrap();
    sheet.set_formula("I1", "=A1*2").unwrap();
    assert_eq!(sheet.value("Z99").unwrap(), Value::Blank);
    assert_eq!(sheet.used_range().unwrap().unwrap().to_string(), "A1:I1");

    let mut book = reopen(&mut book);
    let mut sheet = book.worksheet("values").unwrap();
    assert_eq!(sheet.value("A1").unwrap(), Value::from(42));
    assert_eq!(sheet.value("B1").unwrap().as_f64(), Some(0.1));
    assert_eq!(sheet.value("C1").unwrap().as_str(), Some("=not a formula"));
    assert_eq!(sheet.formula("C1").unwrap(), None);
    assert_eq!(sheet.value("D1").unwrap(), Value::Bool(true));
    let Value::Temporal(read) = sheet.value("E1").unwrap() else {
        panic!()
    };
    assert_eq!(read.kind(), TemporalKind::Date);
    assert_eq!(read.to_iso8601().unwrap(), "2026-11-25");
    let Value::Number(read) = sheet.value("F1").unwrap() else {
        panic!()
    };
    assert_eq!(read.to_exact_string(), "3.14159265358979323846");
    assert_eq!(sheet.value("G1").unwrap(), Value::Error(ErrorValue::Div0));
    assert_eq!(
        sheet.formula("I1").unwrap(),
        Some(Formula::new("A1*2").unwrap())
    );
    let typed: Vec<(i64, f64, String)> = sheet.rows_as("A1:C1").unwrap();
    assert_eq!(typed, [(42, 0.1, "=not a formula".to_owned())]);
    let error = sheet.rows_as::<(f64,)>("C1").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Conversion);
    assert_eq!(error.sheet(), Some("Values"));
    assert!(sheet.set_value("A2", f64::NAN).is_err());
    assert!(sheet.set_value("A3", "x".repeat(32_768)).is_err());
    assert_eq!(
        sheet.set_values("A1:B2", [(1, 2)]).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
}

#[test]
fn exact_number_mode_returns_every_decimal_as_written() {
    let mut book = Workbook::new().unwrap();
    book.add_worksheet("S")
        .unwrap()
        .set_value("A1", 0.5)
        .unwrap();
    let bytes = book
        .write_to(Cursor::new(Vec::new()), &SaveOptions::new())
        .unwrap();
    let mut exact =
        Workbook::from_reader(bytes, &OpenOptions::new().with_exact_numbers(true)).unwrap();
    let Value::Number(number) = exact.worksheet("S").unwrap().value("A1").unwrap() else {
        panic!()
    };
    assert_eq!(number.to_exact_string(), "0.5");
}

#[test]
fn styles_layout_and_merges() {
    let mut book = Workbook::new().unwrap();
    let mut sheet = book.add_worksheet("Report").unwrap();
    sheet.append_row(("Region", "Amount")).unwrap();
    sheet.append_row(("North", 12.5)).unwrap();
    let header = Style::new()
        .with_font(
            Font::new()
                .with_bold(true)
                .with_color(Color::rgb(255, 255, 255)),
        )
        .with_fill(Fill::solid(Color::hex("1F4E79").unwrap()))
        .with_border(Border::all(BorderSide::new(
            BorderLine::Thin,
            Color::rgb(0, 0, 0),
        )));
    sheet.set_style("A1:B1", &header).unwrap();
    sheet
        .map_style("B2", |style| style.with_number_format("#,##0.00"))
        .unwrap();
    sheet.set_column_width("A:B", 18.0).unwrap();
    sheet.set_row_height("1", 24.0).unwrap();
    sheet.set_rows_hidden("3:4", true).unwrap();
    sheet.set_columns_hidden("C", true).unwrap();
    sheet.freeze_panes("A2").unwrap();
    sheet.merge("D1:E2").unwrap();

    let mut book = reopen(&mut book);
    let mut sheet = book.worksheet("Report").unwrap();
    let style = sheet.style("A1").unwrap();
    assert_eq!(style.font().bold, Some(true));
    assert_eq!(style.font().name.as_deref(), Some("Calibri"));
    assert_eq!(style.fill(), &Fill::solid(Color::hex("1F4E79").unwrap()));
    assert_eq!(sheet.style("B2").unwrap().number_format(), "#,##0.00");
    assert_eq!(sheet.column_width("B").unwrap(), Some(18.0));
    assert_eq!(sheet.row_height("1").unwrap(), Some(24.0));
    assert!(sheet.row_hidden("4").unwrap());
    assert!(!sheet.row_hidden("2").unwrap());
    assert!(sheet.column_hidden("C").unwrap());
    assert!(!sheet.column_hidden("D").unwrap());
    assert_eq!(sheet.frozen_panes().unwrap(), Some("A2".parse().unwrap()));
    assert_eq!(sheet.merged_ranges().unwrap(), ["D1:E2".parse().unwrap()]);
    sheet.unmerge("D1:E2").unwrap();
    assert!(sheet.unmerge("D1:E2").is_err());
}

#[test]
fn worksheet_views_round_trip_and_preserve_cells() {
    use crabxl::features::{Pane, PanePosition, PaneState, Selection, ViewMode};

    let mut book = Workbook::new().unwrap();
    let mut sheet = book.add_worksheet("Report").unwrap();
    sheet.set_value("B3", 42).unwrap();
    let mut views = sheet.sheet_views().unwrap();
    let view = &mut views.views[0];
    view.show_grid_lines = Some(false);
    view.mode = Some(ViewMode::PageLayout);
    view.zoom_scale = Some(125);
    view.pane = Some(Box::new(Pane {
        y_split: Some(2.0),
        top_left_cell: Some("A3".into()),
        active_pane: PanePosition::BottomLeft,
        state: PaneState::Frozen,
        ..Pane::default()
    }));
    view.selections = vec![Selection {
        pane: Some(PanePosition::BottomLeft),
        active_cell: Some("B3".into()),
        ranges: Some("B3:C4".into()),
        ..Selection::default()
    }];
    sheet.set_sheet_views(views.clone()).unwrap();

    let mut book = reopen(&mut book);
    let mut sheet = book.worksheet("Report").unwrap();
    assert_eq!(sheet.sheet_views().unwrap(), views);
    assert_eq!(sheet.frozen_panes().unwrap(), Some("A3".parse().unwrap()));

    views.views[0].zoom_scale = Some(80);
    sheet.set_sheet_views(views.clone()).unwrap();
    assert_eq!(sheet.sheet_views().unwrap(), views);
    let mut invalid = views.clone();
    invalid.views[0].pane.as_mut().unwrap().x_split = Some(f64::NAN);
    let error = sheet.set_sheet_views(invalid).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert_eq!(error.sheet(), Some("Report"));
    assert_eq!(sheet.sheet_views().unwrap(), views);

    let mut book = reopen(&mut book);
    let mut sheet = book.worksheet("Report").unwrap();
    assert_eq!(sheet.sheet_views().unwrap(), views);
    assert_eq!(sheet.value("B3").unwrap(), 42.into());
}

#[test]
fn worksheet_views_reject_invalid_text_on_new_sheet() {
    let mut book = Workbook::new().unwrap();
    let mut sheet = book.add_worksheet("Report").unwrap();
    let original = sheet.sheet_views().unwrap();
    let mut views = original.clone();
    views.views[0].top_left_cell = Some("A1\u{b}".into());
    let error = sheet.set_sheet_views(views).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert_eq!(error.sheet(), Some("Report"));
    assert_eq!(sheet.sheet_views().unwrap(), original);
}

#[test]
fn objects_round_trip() {
    let mut book = Workbook::new().unwrap();
    let mut sheet = book.add_worksheet("Sales").unwrap();
    sheet.append_row(("Region", "Amount")).unwrap();
    sheet.append_rows([("North", 10), ("South", 20)]).unwrap();
    sheet
        .add_table(Table::new("SalesTable", "A1:B3").unwrap())
        .unwrap();
    assert!(
        sheet
            .add_table(Table::new("salestable", "D1:E3").unwrap())
            .is_err()
    );
    sheet
        .add_data_validation(
            DataValidation::list(["North", "South"])
                .unwrap()
                .with_range("A2:A3")
                .unwrap(),
        )
        .unwrap();
    let red = PartialStyle::new().with_fill(Fill::solid(Color::rgb(255, 199, 206)));
    sheet
        .add_conditional_format(
            ConditionalFormat::cell("B2:B3", Comparison::GreaterThan, 15, None, red).unwrap(),
        )
        .unwrap();
    sheet
        .set_note("B2", Note::new("Preliminary", "Finance"))
        .unwrap();
    sheet
        .set_hyperlink("A2", Hyperlink::url("https://example.com/north").unwrap())
        .unwrap();
    sheet
        .set_hyperlink("A3", Hyperlink::location("Sales!B3").unwrap())
        .unwrap();
    sheet
        .add_image(&Image::from_bytes(png()).unwrap(), "D5")
        .unwrap();
    sheet.protect(Some("secret")).unwrap();
    book.add_defined_name(DefinedName::new("Total", "Sales!$B$2:$B$3").unwrap())
        .unwrap();
    let mut properties = book.properties().unwrap();
    properties.title = Some("Q3".into());
    book.set_properties(properties).unwrap();

    let mut book = reopen(&mut book);
    assert_eq!(book.properties().unwrap().title.as_deref(), Some("Q3"));
    let names = book.defined_names().unwrap();
    assert!(
        names
            .iter()
            .any(|name| name.name() == "Total" && name.formula() == "Sales!$B$2:$B$3")
    );
    let mut sheet = book.worksheet("Sales").unwrap();
    let tables = sheet.tables().unwrap();
    assert_eq!(
        (tables[0].name(), tables[0].range().to_string()),
        ("SalesTable", "A1:B3".into())
    );
    assert_eq!(
        sheet.data_validations().unwrap()[0].formula1(),
        Some("\"North,South\"")
    );
    let formats = sheet.conditional_formats().unwrap();
    assert_eq!(formats[0].formulas().collect::<Vec<_>>(), ["15"]);
    assert_eq!(
        sheet.note("B2").unwrap(),
        Some(Note::new("Preliminary", "Finance"))
    );
    assert_eq!(
        sheet.hyperlink("A2").unwrap(),
        Some(Hyperlink::url("https://example.com/north").unwrap())
    );
    assert_eq!(
        sheet.hyperlink("A3").unwrap(),
        Some(Hyperlink::location("Sales!B3").unwrap())
    );
    assert_eq!(sheet.image_count().unwrap(), 1);
    assert!(sheet.is_protected().unwrap());
    sheet.remove_table("SalesTable").unwrap();
    assert_eq!(
        sheet.remove_table("SalesTable").unwrap_err().kind(),
        ErrorKind::NotFound
    );
    assert!(sheet.remove_note("B2").unwrap());
}

#[test]
fn table_and_rule_settings_read_back_as_written() {
    use crabxl::features::{ConditionalKind, ValidationKind};
    let mut book = Workbook::new().unwrap();
    let mut sheet = book.add_worksheet("S").unwrap();
    sheet.append_row(("Item", "Amount")).unwrap();
    sheet
        .append_rows([("a", 1), ("b", 2), ("Total", 3)])
        .unwrap();
    assert!(
        sheet
            .add_table(Table::new("Short", "D1:E2").unwrap().with_totals_row(true))
            .is_err()
    );
    let table = Table::new("T", "A1:B4")
        .unwrap()
        .with_style(None)
        .with_banded_rows(false)
        .with_totals_row(true);
    // Excel rejects a plain number in a totals row.
    assert!(sheet.add_table(table.clone()).is_err());
    sheet.set_formula("B4", "SUBTOTAL(109,B2:B3)").unwrap();
    sheet.add_table(table).unwrap();
    sheet
        .add_data_validation(
            DataValidation::whole_number(Comparison::Between, 1, Some(9))
                .unwrap()
                .with_allow_blank(false)
                .with_prompt("Amount", "1 to 9")
                .with_error("Wrong", "Out of range")
                .with_range("B2:B3")
                .unwrap()
                .with_range("D2")
                .unwrap(),
        )
        .unwrap();
    let red = PartialStyle::new().with_fill(Fill::solid(Color::rgb(255, 199, 206)));
    sheet
        .add_conditional_format(
            ConditionalFormat::cell("B2:B3", Comparison::Between, 1, Some("5"), red.clone())
                .unwrap()
                .with_range("D2:D3")
                .unwrap()
                .with_stop_if_true(true),
        )
        .unwrap();

    let mut book = reopen(&mut book);
    let mut sheet = book.worksheet("S").unwrap();
    let table = &sheet.tables().unwrap()[0];
    assert_eq!(
        (table.style(), table.banded_rows(), table.has_totals_row()),
        (None, false, true)
    );
    let rule = &sheet.data_validations().unwrap()[0];
    assert_eq!(rule.kind(), ValidationKind::WholeNumber);
    assert_eq!(rule.comparison(), Some(Comparison::Between));
    assert_eq!((rule.formula1(), rule.formula2()), (Some("1"), Some("9")));
    assert!(!rule.allows_blank());
    assert_eq!(rule.prompt(), Some(("Amount", "1 to 9")));
    assert_eq!(rule.error(), Some(("Wrong", "Out of range")));
    assert_eq!(rule.ranges().len(), 2);
    let format = &sheet.conditional_formats().unwrap()[0];
    assert_eq!(format.kind(), ConditionalKind::CellValue);
    assert_eq!(format.comparison(), Some(Comparison::Between));
    assert_eq!(format.formulas().collect::<Vec<_>>(), ["1", "5"]);
    assert_eq!(format.ranges().len(), 2);
    assert!(format.stops_if_true());
    assert_eq!(format.style(), Some(&red));
}

#[test]
fn structural_edits_update_references_across_sheets() {
    let mut book = Workbook::new().unwrap();
    let mut data = book.add_worksheet("Data").unwrap();
    data.append_rows([[1], [2], [3]]).unwrap();
    data.set_formula("A4", "SUM(A1:A3)").unwrap();
    let mut summary = book.add_worksheet("Summary").unwrap();
    summary.set_formula("A1", "Data!A4*2").unwrap();
    book.add_defined_name(DefinedName::new("Total", "Data!$A$4").unwrap())
        .unwrap();

    book.worksheet("Data").unwrap().insert_rows("2:3").unwrap();
    assert_eq!(
        book.worksheet("Data")
            .unwrap()
            .formula("A6")
            .unwrap()
            .unwrap()
            .text(),
        "SUM(A1:A5)"
    );
    assert_eq!(
        book.worksheet("Summary")
            .unwrap()
            .formula("A1")
            .unwrap()
            .unwrap()
            .text(),
        "Data!A6*2"
    );
    assert_eq!(book.defined_names().unwrap()[0].formula(), "Data!$A$6");

    book.worksheet("Data").unwrap().delete_columns("A").unwrap();
    assert_eq!(
        book.worksheet("Summary")
            .unwrap()
            .formula("A1")
            .unwrap()
            .unwrap()
            .text(),
        "Data!#REF!*2"
    );
}

#[test]
fn sheets_can_be_copied_moved_hidden_and_removed() {
    let mut book = Workbook::new().unwrap();
    book.add_worksheet("One")
        .unwrap()
        .set_value("A1", 1)
        .unwrap();
    book.add_worksheet("Two").unwrap();
    let mut copy = book.copy_worksheet("One", "Copy").unwrap();
    assert_eq!(copy.value("A1").unwrap(), Value::from(1));
    book.move_sheet("Copy", 0).unwrap();
    assert_eq!(book.sheet_names(), ["Copy", "One", "Two"]);
    book.set_visibility("Two", Visibility::Hidden).unwrap();
    book.set_active_sheet("One").unwrap();
    assert_eq!(book.active_sheet().as_deref(), Some("One"));
    book.remove_sheet("Copy").unwrap();
    let mut book = reopen(&mut book);
    assert_eq!(book.sheet_names(), ["One", "Two"]);
    assert_eq!(book.visibility("Two").unwrap(), Visibility::Hidden);
    assert_eq!(book.worksheet_at(0).unwrap().name(), "One");
}

#[test]
fn saving_over_the_source_path_is_atomic_and_safe() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("book.xlsx");
    let mut book = Workbook::new().unwrap();
    book.add_worksheet("S")
        .unwrap()
        .set_value("A1", "first")
        .unwrap();
    book.save(&path).unwrap();
    let mut book = Workbook::open(&path).unwrap();
    book.worksheet("S")
        .unwrap()
        .set_value("A2", "second")
        .unwrap();
    book.save(&path).unwrap();
    let mut again = Workbook::open(&path).unwrap();
    let mut sheet = again.worksheet("S").unwrap();
    assert_eq!(sheet.value("A1").unwrap().as_str(), Some("first"));
    assert_eq!(sheet.value("A2").unwrap().as_str(), Some("second"));
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    let saves = |book: &mut Workbook| {
        book.write_to(Cursor::new(Vec::new()), &SaveOptions::new())
            .unwrap()
            .into_inner()
    };
    assert_eq!(
        saves(&mut again),
        saves(&mut again),
        "Saves are byte-stable"
    );
}

#[test]
fn reader_streams_rows_with_projection() {
    let mut book = Workbook::new().unwrap();
    let mut sheet = book.add_worksheet("Events").unwrap();
    sheet.append_row(("id", "kind", "amount", "note")).unwrap();
    for id in 1..=5_i64 {
        sheet
            .append_row((
                id,
                "sale",
                id as f64 * 1.5,
                Formula::new(format!("C{}*2", id + 1)).unwrap(),
            ))
            .unwrap();
    }
    let bytes = book
        .write_to(Cursor::new(Vec::new()), &SaveOptions::new())
        .unwrap();
    let mut reader = Reader::from_reader(bytes, &OpenOptions::new()).unwrap();
    assert_eq!(reader.sheet_names(), ["Events"]);
    let options = RowOptions::new()
        .with_columns("A:C")
        .unwrap()
        .with_skip_rows(1)
        .with_max_rows(3);
    let rows: Vec<(i64, String, f64)> = reader
        .rows("events", &options)
        .unwrap()
        .map(|row| row.unwrap().parse().unwrap())
        .collect();
    assert_eq!(
        rows,
        [
            (1, "sale".into(), 1.5),
            (2, "sale".into(), 3.0),
            (3, "sale".into(), 4.5)
        ]
    );
    let mut all = reader.rows("Events", &RowOptions::new()).unwrap();
    let mut row = crabxl::read::Row::new();
    all.read_into(&mut row).unwrap();
    all.read_into(&mut row).unwrap();
    assert_eq!(row.index(), 1);
    assert_eq!(row.formula(3).unwrap().text(), "C2*2");
    drop(all);
    assert_eq!(
        reader
            .rows("Missing", &RowOptions::new())
            .err()
            .unwrap()
            .kind(),
        ErrorKind::SheetNotFound
    );
}

#[test]
fn writer_streams_sheets_with_layout_and_rules() {
    let header = Style::new().with_font(Font::new().with_bold(true));
    let mut writer = Writer::new(&WriteOptions::new().with_compression(1)).unwrap();
    let mut events = writer.add_worksheet("Events").unwrap();
    events.set_column_width("A:C", 16.0).unwrap();
    events.freeze_panes("A2").unwrap();
    events
        .append_row_styled(("id", "kind", "amount"), &header)
        .unwrap();
    for id in 0..100_i64 {
        events.append_row((id, "sale", 9.5)).unwrap();
    }
    assert_eq!(
        events.freeze_panes("B2").unwrap_err().kind(),
        ErrorKind::InvalidState
    );
    events.merge("E1:F1").unwrap();
    events
        .add_data_validation(
            DataValidation::whole_number(Comparison::Between, 0, Some(1000))
                .unwrap()
                .with_range("A2:A101")
                .unwrap(),
        )
        .unwrap();
    let mut other = writer.add_worksheet("Other").unwrap();
    other.append_row(["x"]).unwrap();
    writer
        .worksheet("Events")
        .unwrap()
        .append_row((100, "late", 1.0))
        .unwrap();
    let bytes = writer.finish_into(Cursor::new(Vec::new())).unwrap();

    let mut book = Workbook::from_reader(bytes, &OpenOptions::new()).unwrap();
    let mut sheet = book.worksheet("Events").unwrap();
    // The merge anchor E1 is a present cell.
    assert_eq!(sheet.used_range().unwrap().unwrap().to_string(), "A1:E102");
    assert_eq!(sheet.style("A1").unwrap().font().bold, Some(true));
    assert_eq!(
        sheet.frozen_panes().unwrap(),
        Some(CellRef::new(1, 0).unwrap())
    );
    assert_eq!(sheet.merged_ranges().unwrap().len(), 1);
    assert_eq!(sheet.data_validations().unwrap().len(), 1);
    assert_eq!(sheet.value("B102").unwrap().as_str(), Some("late"));
}

#[test]
fn saves_fail_rather_than_drop_unmodeled_content() {
    use std::io::{Read, Write};
    // A sheet protection element with an attribute that CrabXL does not model.
    let mut book = Workbook::new().unwrap();
    book.add_worksheet("S").unwrap().protect(None).unwrap();
    let bytes = book
        .write_to(Cursor::new(Vec::new()), &SaveOptions::new())
        .unwrap()
        .into_inner();
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut output = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for index in 0..archive.len() {
        let mut file = archive.by_index(index).unwrap();
        let name = file.name().unwrap().to_string();
        let mut data = Vec::new();
        file.read_to_end(&mut data).unwrap();
        if name.starts_with("xl/worksheets/") && name.ends_with(".xml") {
            data = String::from_utf8(data)
                .unwrap()
                .replace("<sheetProtection ", "<sheetProtection futureFlag=\"1\" ")
                .into_bytes();
        }
        output
            .start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        output.write_all(&data).unwrap();
    }
    let source = output.finish().unwrap().into_inner();

    let mut strict =
        Workbook::from_reader(Cursor::new(source.clone()), &OpenOptions::new()).unwrap();
    strict.worksheet("S").unwrap().unprotect().unwrap();
    let error = strict
        .write_to(Cursor::new(Vec::new()), &SaveOptions::new())
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Unsupported);

    let mut allowing = Workbook::from_reader(
        Cursor::new(source),
        &OpenOptions::new().with_data_loss(DataLossPolicy::Allow),
    )
    .unwrap();
    allowing.worksheet("S").unwrap().unprotect().unwrap();
    allowing
        .write_to(Cursor::new(Vec::new()), &SaveOptions::new())
        .unwrap();
}

#[test]
fn appended_dates_and_times_keep_their_kind() {
    let row = || {
        vec![
            Value::Temporal(Temporal::date(2026, 11, 25).unwrap()),
            Value::Temporal(Temporal::datetime(2026, 11, 25, 9, 30, 0, 0).unwrap()),
            Value::Temporal(Temporal::time(9, 30, 0, 0).unwrap()),
            Value::Temporal(Temporal::duration(1, 3600, 0).unwrap()),
        ]
    };
    let kinds = [
        TemporalKind::Date,
        TemporalKind::DateTime,
        TemporalKind::Time,
        TemporalKind::Duration,
    ];
    let check = |book: &mut Workbook, row_number: u32| {
        let mut sheet = book.worksheet("S").unwrap();
        for (column, kind) in kinds.iter().enumerate() {
            let at = CellRef::new(row_number - 1, column as u32).unwrap();
            let Value::Temporal(read) = sheet.value(at).unwrap() else {
                panic!("{at} is not a date or time")
            };
            assert_eq!(read.kind(), *kind, "{at}");
        }
    };

    // A new sheet.
    let mut book = Workbook::new().unwrap();
    book.add_worksheet("S").unwrap().append_row(row()).unwrap();
    check(&mut book, 1);
    let mut book = reopen(&mut book);
    check(&mut book, 1);

    // A sheet from a file: the streamed append path.
    book.worksheet("S").unwrap().append_row(row()).unwrap();
    check(&mut book, 2);
    let mut book = reopen(&mut book);
    check(&mut book, 2);

    // A sheet from a file that a style edit has already decoded.
    let mut sheet = book.worksheet("S").unwrap();
    sheet
        .set_style("H1", &Style::new().with_number_format("0.00"))
        .unwrap();
    sheet.append_row(row()).unwrap();
    check(&mut book, 3);
    let mut book = reopen(&mut book);
    check(&mut book, 3);
}

#[test]
fn written_dates_get_a_format_only_when_the_cell_needs_one() {
    let date = Temporal::date(2026, 11, 25).unwrap();
    let datetime = Temporal::datetime(2026, 11, 25, 9, 30, 0, 0).unwrap();
    let mut book = Workbook::new().unwrap();
    let mut sheet = book.add_worksheet("S").unwrap();
    sheet.set_value("A1", 1).unwrap();
    sheet
        .set_style("B1", &Style::new().with_number_format("dd/mm/yyyy"))
        .unwrap();
    sheet
        .set_style("C1", &Style::new().with_number_format("0.00"))
        .unwrap();
    let mut book = reopen(&mut book);
    for loaded in [false, true] {
        let mut sheet = book.worksheet("S").unwrap();
        if loaded {
            // Decode the sheet first, so the second pass uses the model path.
            sheet
                .set_style("Z1", &Style::new().with_number_format("0"))
                .unwrap();
        }
        sheet.set_value("A2", date).unwrap();
        sheet.set_value("B1", date).unwrap();
        sheet.set_value("C1", datetime).unwrap();
        assert_eq!(sheet.style("B1").unwrap().number_format(), "dd/mm/yyyy");
        let mut again = reopen(&mut book);
        let mut sheet = again.worksheet("S").unwrap();
        for (at, kind) in [
            ("A2", TemporalKind::Date),
            ("B1", TemporalKind::Date),
            ("C1", TemporalKind::DateTime),
        ] {
            let Value::Temporal(read) = sheet.value(at).unwrap() else {
                panic!("{at} is not a date (loaded: {loaded})")
            };
            assert_eq!(read.kind(), kind, "{at} (loaded: {loaded})");
        }
        assert_eq!(sheet.style("B1").unwrap().number_format(), "dd/mm/yyyy");
    }
}

#[test]
fn printing_filters_outline_charts_and_pictures_round_trip() {
    use crabxl::Span;
    use crabxl::features::{Chart, ChartKind, Margins, Orientation, PageSetup, Series};
    let mut book = Workbook::new().unwrap();
    let mut sheet = book.add_worksheet("Q 1").unwrap();
    sheet.append_row(("Region", "Amount", "Due")).unwrap();
    sheet
        .append_rows([("North", 10, 1), ("South", 20, 2), ("West", 30, 3)])
        .unwrap();
    let page = PageSetup {
        orientation: Some(Orientation::Landscape),
        paper_size: Some(9),
        fit_to: Some((1, 0)),
        margins: Margins {
            left: 0.5,
            ..Margins::default()
        },
        center_horizontally: true,
        grid_lines: true,
        print_area: Some("A1:C4".parse().unwrap()),
        title_rows: Some(Span::rows("1").unwrap()),
        title_columns: Some(Span::columns("A").unwrap()),
        ..PageSetup::default()
    };
    sheet.set_page_setup(&page).unwrap();
    assert!(
        sheet
            .set_page_setup(&PageSetup {
                scale: Some(5),
                ..PageSetup::default()
            })
            .is_err()
    );
    sheet.set_auto_filter("A1:C4").unwrap();
    sheet.set_tab_color(Some(&Color::rgb(255, 0, 0))).unwrap();
    sheet.set_rows_outline_level("2:3", 1).unwrap();
    sheet.set_columns_outline_level("C", 2).unwrap();
    assert!(sheet.set_rows_outline_level("2", 8).is_err());
    let chart = Chart::new(ChartKind::Bar, "E2:K12")
        .unwrap()
        .with_title("Sales")
        .with_series(
            Series::new("'Q 1'!$B$2:$B$4")
                .unwrap()
                .with_categories("'Q 1'!$A$2:$A$4")
                .with_title("Amount"),
        );
    sheet.add_chart(&chart).unwrap();
    let pie = Chart::new(ChartKind::Pie, "E14:K24")
        .unwrap()
        .with_legend(false)
        .with_series(Series::new("'Q 1'!$B$2:$B$4").unwrap());
    sheet.add_chart(&pie).unwrap();
    sheet
        .add_image(&Image::from_bytes(png()).unwrap(), "M2")
        .unwrap();
    sheet
        .add_data_validation(
            DataValidation::date(
                Comparison::Between,
                Temporal::date(2026, 1, 1).unwrap(),
                Some(Temporal::date(2026, 12, 31).unwrap()),
            )
            .unwrap()
            .with_range("C2:C4")
            .unwrap(),
        )
        .unwrap();
    sheet
        .add_data_validation(
            DataValidation::time(
                Comparison::GreaterThan,
                Temporal::time(9, 30, 0, 0).unwrap(),
                None,
            )
            .unwrap()
            .with_range("D2")
            .unwrap(),
        )
        .unwrap();
    sheet
        .add_conditional_format(
            ConditionalFormat::formula("B2:B4", "$B2>15", PartialStyle::new()).unwrap(),
        )
        .unwrap();

    let mut again = reopen(&mut book);
    let mut sheet = again.worksheet("Q 1").unwrap();
    assert_eq!(sheet.page_setup().unwrap(), page);
    assert_eq!(sheet.auto_filter().unwrap().unwrap().to_string(), "A1:C4");
    assert_eq!(sheet.tab_color().unwrap(), Some(Color::rgb(255, 0, 0)));
    assert_eq!(sheet.row_outline_level("2").unwrap(), 1);
    assert_eq!(sheet.row_outline_level("4").unwrap(), 0);
    assert_eq!(sheet.column_outline_level("C").unwrap(), 2);
    assert_eq!(sheet.charts().unwrap(), vec![chart, pie]);
    let images = sheet.images().unwrap();
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].at, Some("M2".parse().unwrap()));
    assert_eq!(images[0].image.size(), (1, 1));
    let rules = sheet.data_validations().unwrap();
    assert_eq!(rules[0].formula1(), Some("DATE(2026,1,1)"));
    assert_eq!(rules[1].formula1(), Some("TIME(9,30,0)"));
    assert_eq!(sheet.remove_conditional_formats("B3").unwrap(), 1);
    assert_eq!(sheet.remove_charts("E2:E2").unwrap(), 1);
    assert_eq!(sheet.remove_images("A1:Z9").unwrap(), 1);
    sheet.remove_auto_filter().unwrap();
    sheet.set_tab_color(None).unwrap();
    sheet.set_page_setup(&PageSetup::default()).unwrap();
    let mut last = reopen(&mut again);
    let mut sheet = last.worksheet("Q 1").unwrap();
    assert_eq!(sheet.charts().unwrap().len(), 1);
    assert!(sheet.images().unwrap().is_empty() && sheet.conditional_formats().unwrap().is_empty());
    assert_eq!(sheet.auto_filter().unwrap(), None);
    assert_eq!(sheet.tab_color().unwrap(), None);
    assert_eq!(sheet.page_setup().unwrap(), PageSetup::default());
    assert!(
        sheet
            .set_auto_filter("A1:B2")
            .and_then(|()| sheet.add_table(Table::new("T", "A1:C4").unwrap()))
            .is_err()
    );
}

#[cfg(feature = "calc")]
#[test]
fn iterative_calculation_setting_round_trips_and_calculates() {
    use crabxl::{CalcOptions, Iteration};
    let mut book = Workbook::new().unwrap();
    let mut sheet = book.add_worksheet("Loop").unwrap();
    sheet.set_formula("A1", "=A1+1").unwrap();
    assert_eq!(book.iteration().unwrap(), None);
    let iteration = Iteration {
        max_iterations: 4,
        max_change: 0.0,
    };
    book.set_iteration(Some(iteration)).unwrap();

    let mut book = reopen(&mut book);
    assert_eq!(book.iteration().unwrap(), Some(iteration));
    book.calculate().unwrap();
    let value = |book: &mut Workbook| book.worksheet("Loop").unwrap().value("A1").unwrap();
    assert_eq!(value(&mut book), Value::from(4));

    let options = CalcOptions::new(1).with_iteration(Some(Iteration {
        max_iterations: 2,
        max_change: 0.0,
    }));
    book.calculate_with(&options).unwrap();
    assert_eq!(value(&mut book), Value::from(2));

    book.set_iteration(None).unwrap();
    let mut book = reopen(&mut book);
    assert_eq!(book.iteration().unwrap(), None);
    book.calculate().unwrap();
    assert_eq!(value(&mut book), Value::Blank);
}

#[test]
fn threaded_comments_and_persons_round_trip_through_workbook_api() {
    use crabxl::features::{Person, ThreadedComment};

    let mut book = Workbook::new().unwrap();
    let mut alice = Person::new("{11111111-1111-1111-1111-111111111111}", "Alice");
    alice.user_id = Some("alice@example.com".into());
    book.add_person(alice.clone()).unwrap();

    let comment = ThreadedComment::new(
        "B2".parse().unwrap(),
        "{22222222-2222-2222-2222-222222222222}",
        alice.id.clone(),
        "Verify Q4 total",
    );
    {
        let mut sheet = book.add_worksheet("Review").unwrap();
        sheet.set_value("B2", 100).unwrap();
        sheet.add_threaded_comment(comment.clone()).unwrap();
    }

    let mut book = reopen(&mut book);
    assert_eq!(book.persons().unwrap(), vec![alice]);
    assert_eq!(
        book.worksheet("Review")
            .unwrap()
            .threaded_comments()
            .unwrap(),
        vec![comment]
    );

    // Clearing threaded comments and persons removes both parts cleanly.
    book.worksheet("Review")
        .unwrap()
        .set_threaded_comments(Vec::new())
        .unwrap();
    book.set_persons(Vec::new()).unwrap();
    let mut book = reopen(&mut book);
    assert!(book.persons().unwrap().is_empty());
    assert!(
        book.worksheet("Review")
            .unwrap()
            .threaded_comments()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn advanced_workbook_and_worksheet_editing_api_round_trips() {
    use crabxl::features::{ThreadedComment, WorkbookFormat};

    let mut book = Workbook::new().unwrap();
    {
        let mut sheet = book.add_worksheet("Data").unwrap();
        sheet
            .add_threaded_comment(ThreadedComment::new(
                "A1".parse().unwrap(),
                "{aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa}",
                "{bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb}",
                "First",
            ))
            .unwrap();
        assert!(
            sheet
                .remove_threaded_comment("{aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa}")
                .unwrap()
        );
        assert!(!sheet.remove_threaded_comment("{missing}").unwrap());
        assert!(sheet.pivot_tables().unwrap().is_empty());
        assert!(sheet.shapes().unwrap().is_empty());
    }

    assert!(!book.is_protected().unwrap());
    book.protect(Some("secret")).unwrap();
    assert!(book.is_protected().unwrap());
    assert_eq!(book.workbook_format(), WorkbookFormat::Xlsx);
    book.set_workbook_format(WorkbookFormat::Xltx).unwrap();
    assert!(book.external_links().unwrap().is_empty());
    assert!(book.vba_project().unwrap().is_none());
    assert!(book.workbook_metadata().unwrap().is_empty());

    let mut book = reopen(&mut book);
    assert!(book.is_protected().unwrap());
    assert!(
        book.protection()
            .unwrap()
            .and_then(|p| p.workbook_password)
            .is_some()
    );
    assert_eq!(book.workbook_format(), WorkbookFormat::Xltx);

    book.unprotect().unwrap();
    let mut book = reopen(&mut book);
    assert!(!book.is_protected().unwrap());
}

#[cfg(feature = "calc")]
#[test]
fn range_functions_calculate_on_added_and_renamed_sheets() {
    let formulas = [
        ("C1", "SUM(B2:B4)"),
        ("C2", "B2+B3+B4"),
        ("C3", "AVERAGE(B2:B4)"),
        ("C4", "COUNT(B2:B4)"),
        ("C5", "SUMIF(B2:B4,\">15\")"),
        ("C6", "VLOOKUP(\"y\",A2:B4,2,FALSE)"),
        ("C7", "INDEX(B2:B4,3)"),
        ("C8", "SUM(Data!B2:B4)"),
    ];
    let expected = [60, 60, 20, 3, 50, 20, 30, 60].map(Value::from);
    let fill = |sheet: &mut crabxl::Worksheet<'_>| {
        for (row, (key, number)) in [("x", 10), ("y", 20), ("z", 30)].into_iter().enumerate() {
            sheet
                .set_value(format!("A{}", row + 2).as_str(), key)
                .unwrap();
            sheet
                .set_value(format!("B{}", row + 2).as_str(), number)
                .unwrap();
        }
        for (at, formula) in formulas {
            sheet.set_formula(at, formula).unwrap();
        }
    };
    let check = |book: &mut Workbook, name: &str| {
        book.calculate().unwrap();
        let mut sheet = book.worksheet(name).unwrap();
        let values: Vec<Value> = formulas
            .iter()
            .map(|(at, _)| sheet.value(*at).unwrap())
            .collect();
        assert_eq!(values, expected, "{name}");
    };

    let mut book = Workbook::new().unwrap();
    fill(&mut book.add_worksheet("Data").unwrap());
    check(&mut book, "Data");

    let mut book = reopen(&mut book);
    let mut sheet = book.worksheet("Data").unwrap();
    sheet.rename("Renamed").unwrap();
    sheet.set_formula("C8", "SUM(Renamed!B2:B4)").unwrap();
    check(&mut book, "Renamed");
}

#[test]
fn writer_appends_rows_from_cell_calls_like_rows() {
    let dates = [
        Temporal::date(2026, 1, 2).unwrap(),
        Temporal::datetime(2026, 1, 2, 3, 4, 5, 0).unwrap(),
        Temporal::time(6, 7, 8, 0).unwrap(),
        Temporal::duration(1, 30, 0).unwrap(),
    ];
    let formula = || crabxl::CellInput::Formula(Formula::new("SUM(A1:B1)").unwrap());
    let options = WriteOptions::new().with_compression(1);
    let mut rows = Writer::new(&options).unwrap();
    let mut calls = Writer::new(&options).unwrap();
    let mut by_row = rows.add_worksheet("S").unwrap();
    let mut by_call = calls.add_worksheet("S").unwrap();
    for i in 0..50_i64 {
        let text = format!("t{i} <&>");
        let value = crabxl::CellInput::Value;
        let mut row = vec![
            value(Value::from(i)),
            value(Value::from(i as f64 * 1.5)),
            value(Value::from(text.as_str())),
            value(Value::from(i % 2 == 0)),
            value(Value::Blank),
        ];
        row.extend(dates.iter().map(|date| value(Value::Temporal(*date))));
        row.push(formula());
        assert_eq!(by_row.append_row(row).unwrap(), i as u32);
        let index = by_call
            .append_row_with(|cells| {
                cells.integer(i)?;
                cells.number(i as f64 * 1.5)?;
                cells.text(&text)?;
                cells.boolean(i % 2 == 0)?;
                cells.blank()?;
                // A fallback for failed dates must not replace valid ones.
                for date in &dates {
                    cells.temporal(date).or_else(|_| cells.blank())?;
                }
                cells.input(formula())
            })
            .unwrap();
        assert_eq!(index, i as u32);
        // A failed row writes nothing and keeps its index for the next row.
        for bad in [f64::NAN, f64::INFINITY] {
            let error = by_call
                .append_row_with(|cells| {
                    cells.integer(1)?;
                    cells.number(bad)
                })
                .unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidData);
        }
        let error = by_call
            .append_row_with(|cells| cells.text(&"é".repeat(32_768)))
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::LimitExceeded);
    }
    by_call
        .append_row_with(|cells| cells.text(&"é".repeat(32_767)))
        .unwrap();
    by_row.append_row(["é".repeat(32_767)]).unwrap();
    let unzip = |writer: Writer| {
        let bytes = writer.finish_into(Cursor::new(Vec::new())).unwrap();
        let mut archive = zip::ZipArchive::new(bytes).unwrap();
        (0..archive.len())
            .map(|index| {
                let mut entry = archive.by_index(index).unwrap();
                let mut data = Vec::new();
                std::io::Read::read_to_end(&mut entry, &mut data).unwrap();
                (
                    entry.name().unwrap().into_owned(),
                    String::from_utf8(data).unwrap(),
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(unzip(calls), unzip(rows));
}

#[test]
fn workbook_save_streams_direct_zip_and_preserves_scalar_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("direct_workbook.xlsx");
    let mut book = Workbook::new().unwrap();
    {
        let mut sheet = book.add_worksheet("Data").unwrap();
        let date = Temporal::date(2024, 3, 15).unwrap();
        sheet
            .append_row((
                0_i64, 0.0_f64, 1.0_f64, -42.0_f64, 3.25_f64, true, "plain", " padded ", date,
            ))
            .unwrap();
        sheet
            .append_row((
                99_i64, -0.0_f64, 100.0_f64, 0.5_f64, -0.25_f64, false, "a & b", "line\n2", date,
            ))
            .unwrap();
        // Force model materialization so save exercises DirectZip worksheet streaming.
        let _ = sheet.value("A1").unwrap();
    }
    book.save(&path).unwrap();

    // Verify local-header bit 3 (data descriptor) on the streamed worksheet entry.
    let bytes = std::fs::read(&path).unwrap();
    let mut archive = zip::ZipArchive::new(Cursor::new(&bytes)).unwrap();
    let mut saw_sheet_dd = false;
    for index in 0..archive.len() {
        let entry = archive.by_index(index).unwrap();
        let name = entry.name().unwrap();
        if name.starts_with("xl/worksheets/") && name.ends_with(".xml") {
            let off = entry.header_start() as usize;
            let flags = u16::from_le_bytes([bytes[off + 6], bytes[off + 7]]);
            assert_ne!(flags & 0x0008, 0, "expected bit-3 data descriptor flag");
            saw_sheet_dd = true;
        }
    }
    assert!(saw_sheet_dd);

    // Verify scalar round-trip types (especially integral floats remaining Number::Float).
    let mut loaded = Workbook::open(&path).unwrap();
    let mut sheet = loaded.worksheet("Data").unwrap();
    assert_eq!(sheet.value("A1").unwrap(), Value::from(0_i64));
    assert_eq!(sheet.value("B1").unwrap(), Value::from(0.0_f64));
    assert_eq!(sheet.value("C1").unwrap(), Value::from(1.0_f64));
    assert_eq!(sheet.value("D1").unwrap(), Value::from(-42.0_f64));
    assert_eq!(sheet.value("E1").unwrap(), Value::from(3.25_f64));
    assert_eq!(sheet.value("F1").unwrap(), Value::Bool(true));
    assert_eq!(sheet.value("G1").unwrap(), Value::Text("plain".into()));
    assert_eq!(sheet.value("H1").unwrap(), Value::Text(" padded ".into()));
    assert!(matches!(
        sheet.value("I1").unwrap(),
        Value::Temporal(t) if t.to_iso8601().unwrap() == "2024-03-15"
    ));
    assert_eq!(sheet.value("B2").unwrap(), Value::from(-0.0_f64));
    assert_eq!(sheet.value("G2").unwrap(), Value::Text("a & b".into()));
    assert_eq!(sheet.value("H2").unwrap(), Value::Text("line\n2".into()));
}

#[cfg(unix)]
#[test]
fn direct_zip_saves_preserve_existing_file_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let wb_path = dir.path().join("wb_perms.xlsx");
    let mut book = Workbook::new().unwrap();
    book.add_worksheet("S")
        .unwrap()
        .set_value("A1", 1_i64)
        .unwrap();
    book.save(&wb_path).unwrap();
    std::fs::set_permissions(&wb_path, std::fs::Permissions::from_mode(0o640)).unwrap();

    // Overwrite through Workbook::save (DirectZip path) and verify mode is kept.
    let mut loaded = Workbook::open(&wb_path).unwrap();
    loaded
        .worksheet("S")
        .unwrap()
        .set_value("A2", 2_i64)
        .unwrap();
    loaded.save(&wb_path).unwrap();
    let mode = std::fs::metadata(&wb_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o640);

    // Overwrite through Writer::create (DirectZip path) and verify mode is kept.
    let writer_path = dir.path().join("writer_perms.xlsx");
    std::fs::write(&writer_path, b"placeholder").unwrap();
    std::fs::set_permissions(&writer_path, std::fs::Permissions::from_mode(0o640)).unwrap();
    let mut writer = Writer::create(&writer_path, &WriteOptions::default()).unwrap();
    writer
        .add_worksheet("S")
        .unwrap()
        .append_row(("ok",))
        .unwrap();
    writer.finish().unwrap();
    let mode = std::fs::metadata(&writer_path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o640);
}
