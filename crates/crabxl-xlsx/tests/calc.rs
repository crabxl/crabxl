//! Formula calculation before saving a loaded workbook.
#![cfg(feature = "calc")]
#![allow(clippy::unwrap_used)]
use crabxl_core::{
    Cell, CellAddress, CellValue, Formula, ReadOptions, Row, RowDimension, RowIndex, StyleId,
};
use crabxl_xlsx::{LoadOptions, LoadedWorkbook, SaveOptions, WorkbookReader, WorkbookWriter};
use std::{collections::HashMap, io::Cursor};

fn at(address: &str) -> CellAddress {
    address.parse().unwrap()
}

fn cell(address: &str, value: CellValue) -> Cell {
    Cell {
        address: at(address),
        value,
        style: StyleId::new(0),
    }
}

/// A formula with a wrong cached value, as an out-of-date file has.
fn stale(expression: &str) -> CellValue {
    CellValue::Formula(Box::new(
        Formula::new(expression, Some(CellValue::Integer(999))).unwrap(),
    ))
}

fn source() -> Vec<u8> {
    let mut writer = WorkbookWriter::new(Default::default()).unwrap();
    for name in ["Lazy", "Model"] {
        writer.start_sheet(name).unwrap();
        writer
            .write_row(&Row {
                index: RowIndex::new(0).unwrap(),
                cells: vec![
                    cell("A1", CellValue::Integer(2)),
                    cell("B1", stale("A1*3")),
                    cell("C1", stale("C1")),
                ],
            })
            .unwrap();
    }
    writer.finish(Cursor::new(Vec::new())).unwrap().into_inner()
}

/// Cached values of every cell, as readers that do not calculate see them.
fn cached(bytes: Vec<u8>) -> HashMap<String, CellValue> {
    let mut reader = WorkbookReader::new(Cursor::new(bytes)).unwrap();
    let names: Vec<String> = reader.sheets().iter().map(|s| s.name().into()).collect();
    let mut values = HashMap::new();
    for name in names {
        let options = ReadOptions {
            data_only: true,
            ..ReadOptions::default()
        };
        let mut rows = reader.rows_with_options(&name, options).unwrap();
        while let Some(row) = rows.next_row().unwrap() {
            for cell in row.cells {
                values.insert(format!("{name}!{}", cell.address), cell.value);
            }
        }
    }
    values
}

#[test]
fn saved_formulas_carry_their_calculated_results() {
    let mut book =
        LoadedWorkbook::with_options(Cursor::new(source()), LoadOptions::default()).unwrap();
    let lazy = book.sheet_id("Lazy").unwrap();
    let model = book.sheet_id("Model").unwrap();
    // A pending edit on a sheet that stays unloaded.
    book.set_value(lazy, at("A1"), CellValue::Integer(5))
        .unwrap();
    // A rewritten model, and a created sheet.
    book.set_row_dimension(
        model,
        RowDimension {
            height: Some(20.0),
            ..RowDimension::new(RowIndex::new(0).unwrap())
        },
    )
    .unwrap();
    book.set_value(model, at("A1"), CellValue::Integer(7))
        .unwrap();
    let created = book.create_sheet("Created").unwrap();
    book.upsert_value(created, at("A1"), stale("Lazy!B1+Model!B1"))
        .unwrap();

    let stats = book.calculate().unwrap();
    let (output, _) = book
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    let values = cached(output.into_inner());

    assert_eq!((stats.calculated, stats.skipped), (3, 2));
    assert_eq!(values["Lazy!B1"], CellValue::Number(15.0));
    assert_eq!(values["Model!B1"], CellValue::Number(21.0));
    assert_eq!(values["Created!A1"], CellValue::Number(36.0));
    // A formula that refers to itself has no result to keep.
    assert_eq!(values["Lazy!C1"], CellValue::Empty);
    assert_eq!(values["Model!C1"], CellValue::Empty);
}

#[test]
fn array_formulas_store_results_across_their_range() {
    use crabxl_core::{FormulaMetadata, FormulaReference, FormulaType};
    let array = |expression: &str, range: &str| {
        let metadata = FormulaMetadata {
            kind: FormulaType::Array,
            reference: Some(FormulaReference::from_xml(range).unwrap()),
            ..FormulaMetadata::default()
        };
        CellValue::Formula(Box::new(
            Formula::with_metadata(expression, Some(CellValue::Integer(999)), metadata).unwrap(),
        ))
    };
    let mut writer = WorkbookWriter::new(Default::default()).unwrap();
    for name in ["Lazy", "Model"] {
        writer.start_sheet(name).unwrap();
        for row in 0..2 {
            let cells = if row == 0 {
                vec![
                    cell("A1", CellValue::Integer(2)),
                    cell("B1", array("A1:A2*10", "B1:B2")),
                    cell("C1", stale("SUM(B1:B2)")),
                ]
            } else {
                vec![
                    cell("A2", CellValue::Integer(3)),
                    cell("B2", CellValue::Integer(999)),
                ]
            };
            writer
                .write_row(&Row {
                    index: RowIndex::new(row).unwrap(),
                    cells,
                })
                .unwrap();
        }
    }
    let source = writer.finish(Cursor::new(Vec::new())).unwrap().into_inner();
    let mut book =
        LoadedWorkbook::with_options(Cursor::new(source), LoadOptions::default()).unwrap();
    let model = book.sheet_id("Model").unwrap();
    book.set_value(model, at("A2"), CellValue::Integer(4))
        .unwrap();

    let stats = book.calculate().unwrap();
    let (output, _) = book
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    let output = output.into_inner();
    let mut reader = WorkbookReader::new(Cursor::new(output.clone())).unwrap();
    let row = reader.rows("Lazy").unwrap().next_row().unwrap().unwrap();
    let CellValue::Formula(formula) = &row.cells[1].value else {
        panic!("not a formula: {:?}", row.cells[1].value);
    };
    assert_eq!(formula.formula_type(), FormulaType::Array);
    let values = cached(output);

    assert_eq!((stats.calculated, stats.skipped), (4, 0));
    for (sheet, last) in [("Lazy", 30.0), ("Model", 40.0)] {
        assert_eq!(values[&format!("{sheet}!B1")], CellValue::Number(20.0));
        assert_eq!(values[&format!("{sheet}!B2")], CellValue::Number(last));
        assert_eq!(
            values[&format!("{sheet}!C1")],
            CellValue::Number(20.0 + last)
        );
    }
}

#[test]
fn names_tables_and_other_sheets_resolve_from_the_file() {
    use crabxl_core::features::{DefinedName, Table, TableColumn};
    let mut writer = WorkbookWriter::new(Default::default()).unwrap();
    writer.start_sheet("Sales Data").unwrap();
    let rows = [
        vec![
            cell("A1", CellValue::text("Item")),
            cell("B1", CellValue::text("Qty")),
        ],
        vec![
            cell("A2", CellValue::text("a")),
            cell("B2", CellValue::Integer(2)),
        ],
        vec![
            cell("A3", CellValue::text("b")),
            cell("B3", CellValue::Integer(5)),
        ],
    ];
    for (index, cells) in rows.into_iter().enumerate() {
        let index = RowIndex::new(index as u32).unwrap();
        writer.write_row(&Row { index, cells }).unwrap();
    }
    writer.start_sheet("Report").unwrap();
    let formulas = [
        ("A1", "SUM(Sales[Qty])"),
        ("A2", "Rate*'Sales Data'!B3"),
        ("A3", "_xlfn.XLOOKUP(\"b\",Sales[Item],Sales[Qty])"),
        ("A4", "Local"),
    ];
    for (row, (address, expression)) in formulas.into_iter().enumerate() {
        let index = RowIndex::new(row as u32).unwrap();
        let cells = vec![cell(address, stale(expression))];
        writer.write_row(&Row { index, cells }).unwrap();
    }
    let source = writer.finish(Cursor::new(Vec::new())).unwrap();
    let mut book = LoadedWorkbook::with_options(source, LoadOptions::default()).unwrap();
    let data = book.sheet_id("Sales Data").unwrap();
    let mut features = book.sheet_features(data).unwrap().clone();
    features.tables.push(Table {
        id: 1,
        name: Some("Sales".into()),
        display_name: "Sales".into(),
        ref_range: "A1:B3".into(),
        table_columns: ["Item", "Qty"]
            .into_iter()
            .zip(1..)
            .map(|(name, id)| TableColumn {
                id,
                name: name.into(),
                ..TableColumn::default()
            })
            .collect(),
        ..Table::default()
    });
    book.set_sheet_features(data, features).unwrap();
    let mut workbook = book.workbook_features().unwrap().clone();
    workbook.defined_names.push(DefinedName::new("Rate", "0.5"));
    let mut local = DefinedName::new("Local", "'Sales Data'!$B$2");
    local.local_sheet_id = Some(1);
    workbook.defined_names.push(local);
    book.set_workbook_features(workbook).unwrap();
    let (saved, _) = book
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();

    // The data sheet stays unloaded, so its cells and table are read from the file.
    let mut book =
        LoadedWorkbook::with_options(Cursor::new(saved.into_inner()), LoadOptions::default())
            .unwrap();
    let stats = book.calculate().unwrap();
    let (output, _) = book
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    let values = cached(output.into_inner());

    assert_eq!((stats.calculated, stats.skipped), (4, 0));
    assert_eq!(values["Report!A1"], CellValue::Number(7.0));
    assert_eq!(values["Report!A2"], CellValue::Number(2.5));
    assert_eq!(values["Report!A3"], CellValue::Number(5.0));
    assert_eq!(values["Report!A4"], CellValue::Number(2.0));
}
