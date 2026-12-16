#![allow(clippy::unwrap_used)]
//! Recalculation after cell edits, through a calculation session.

use crabxl_calc::{CalcOptions, Calculation, Session};
use crabxl_core::features::{DefinedName, Table, TableColumn};
use crabxl_core::{
    Cell, CellAddress, CellError, CellValue, DateEpoch, ErrorKind, Formula, FormulaMetadata,
    FormulaReference, FormulaType, StyleId,
};

fn address(text: &str) -> CellAddress {
    text.parse().unwrap()
}

fn cell(at: &str, value: CellValue) -> Cell {
    Cell {
        address: address(at),
        value,
        style: StyleId::new(0),
    }
}

fn formula(expression: &str) -> CellValue {
    CellValue::Formula(Box::new(Formula::new(expression, None).unwrap()))
}

fn error(code: &str) -> CellValue {
    CellValue::Error(Box::new(CellError::new(code)))
}

type Results = Vec<(usize, String, Option<CellValue>)>;

/// Start a session over sheets of `(address, value)` cells, returning the
/// results of the first calculation.
fn start(sheets: &[(&str, &[(&str, CellValue)])], names: &[(&str, &str)]) -> (Session, Results) {
    let mut calculation = Calculation::with_options(DateEpoch::Windows1900, &CalcOptions::new(1));
    for (name, cells) in sheets {
        let sheet = calculation.add_sheet(name).unwrap();
        for (at, value) in *cells {
            calculation
                .add_cell(sheet, &cell(at, value.clone()))
                .unwrap();
        }
    }
    for (name, value) in names {
        calculation.add_name(&DefinedName {
            name: (*name).into(),
            value: (*value).into(),
            ..DefinedName::default()
        });
    }
    let mut results = Vec::new();
    let session = calculation
        .into_session(|sheet, address, value| {
            results.push((sheet, address.to_string(), value));
            Ok(())
        })
        .unwrap();
    (session, results)
}

fn recalculate(session: &mut Session) -> Results {
    let mut results = Vec::new();
    session
        .recalculate(|sheet, address, value| {
            results.push((sheet, address.to_string(), value));
            Ok(())
        })
        .unwrap();
    results
}

fn result(sheet: usize, at: &str, value: CellValue) -> (usize, String, Option<CellValue>) {
    (sheet, at.into(), Some(value))
}

fn number(value: f64) -> CellValue {
    CellValue::Number(value)
}

#[test]
fn edits_recalculate_only_their_dependents() {
    let (mut session, results) = start(
        &[(
            "Sheet1",
            &[
                ("A1", CellValue::Integer(1)),
                ("A2", formula("A1*2")),
                ("A3", formula("A2+1")),
                ("B1", CellValue::Integer(5)),
                ("B2", formula("B1*10")),
            ],
        )],
        &[],
    );
    assert_eq!(
        results,
        [
            result(0, "A2", number(2.0)),
            result(0, "A3", number(3.0)),
            result(0, "B2", number(50.0)),
        ]
    );
    assert_eq!(recalculate(&mut session), []);
    session
        .set_cell(0, &cell("A1", CellValue::Integer(10)))
        .unwrap();
    assert_eq!(
        recalculate(&mut session),
        [result(0, "A2", number(20.0)), result(0, "A3", number(21.0))]
    );
    session.clear_cell(0, address("A1")).unwrap();
    assert_eq!(
        recalculate(&mut session),
        [result(0, "A2", number(0.0)), result(0, "A3", number(1.0))]
    );
}

#[test]
fn edits_reach_other_sheets_and_names() {
    let (mut session, _) = start(
        &[
            ("Inputs", &[("A1", number(0.25)), ("A2", number(100.0))]),
            (
                "Report",
                &[("A1", formula("Inputs!A2*Rate")), ("A2", formula("A1+1"))],
            ),
        ],
        &[("Rate", "Inputs!$A$1")],
    );
    session.set_cell(0, &cell("A1", number(0.5))).unwrap();
    assert_eq!(
        recalculate(&mut session),
        [result(1, "A1", number(50.0)), result(1, "A2", number(51.0))]
    );
    session.set_cell(0, &cell("A2", number(10.0))).unwrap();
    assert_eq!(
        recalculate(&mut session),
        [result(1, "A1", number(5.0)), result(1, "A2", number(6.0))]
    );
}

#[test]
fn edits_introduce_and_clear_errors() {
    let (mut session, _) = start(
        &[(
            "Sheet1",
            &[
                ("A1", number(4.0)),
                ("A2", number(2.0)),
                ("A3", formula("A1/A2")),
                ("A4", formula("IFERROR(A3,-1)")),
            ],
        )],
        &[],
    );
    session.set_cell(0, &cell("A2", number(0.0))).unwrap();
    assert_eq!(
        recalculate(&mut session),
        [
            result(0, "A3", error("#DIV/0!")),
            result(0, "A4", number(-1.0)),
        ]
    );
    session.set_cell(0, &cell("A1", error("#N/A"))).unwrap();
    session.set_cell(0, &cell("A2", number(1.0))).unwrap();
    assert_eq!(recalculate(&mut session), [result(0, "A3", error("#N/A"))]);
    session.set_cell(0, &cell("A1", number(3.0))).unwrap();
    assert_eq!(
        recalculate(&mut session),
        [result(0, "A3", number(3.0)), result(0, "A4", number(3.0))]
    );
}

#[test]
fn formulas_can_be_added_replaced_and_removed() {
    let (mut session, _) = start(
        &[(
            "Sheet1",
            &[
                ("A1", number(2.0)),
                ("A2", formula("A1*3")),
                ("A3", formula("A2+1")),
            ],
        )],
        &[],
    );
    session.set_cell(0, &cell("B1", formula("A3*2"))).unwrap();
    assert_eq!(recalculate(&mut session), [result(0, "B1", number(14.0))]);
    session.set_cell(0, &cell("A2", formula("A1-1"))).unwrap();
    assert_eq!(
        recalculate(&mut session),
        [
            result(0, "B1", number(4.0)),
            result(0, "A2", number(1.0)),
            result(0, "A3", number(2.0)),
        ]
    );
    session.set_cell(0, &cell("A2", number(10.0))).unwrap();
    assert_eq!(
        recalculate(&mut session),
        [result(0, "B1", number(22.0)), result(0, "A3", number(11.0))]
    );
    session.clear_cell(0, address("B1")).unwrap();
    session.set_cell(0, &cell("A1", number(7.0))).unwrap();
    assert_eq!(recalculate(&mut session), []);
}

#[test]
fn rejected_and_uncalculated_formulas_have_no_result() {
    let (mut session, _) = start(&[("Sheet1", &[("A1", number(1.0))])], &[]);
    session
        .set_cell(0, &cell("B1", formula("[1]Other!A1")))
        .unwrap();
    let metadata = FormulaMetadata {
        kind: FormulaType::DataTable,
        ..FormulaMetadata::default()
    };
    let table = Formula::with_metadata("A1", None, metadata).unwrap();
    session
        .set_cell(0, &cell("B2", CellValue::Formula(Box::new(table))))
        .unwrap();
    assert_eq!(
        recalculate(&mut session),
        [(0, "B1".into(), None), (0, "B2".into(), None)]
    );
    assert_eq!(recalculate(&mut session), []);
}

#[test]
fn volatile_formulas_recalculate_every_time() {
    let (mut session, results) = start(&[("Sheet1", &[("A1", formula("RAND()"))])], &[]);
    let first = results[0].2.clone();
    let second = recalculate(&mut session);
    assert_eq!(second.len(), 1);
    assert_ne!(second[0].2, first);
}

#[test]
fn array_formula_cells_cannot_be_edited() {
    let metadata = FormulaMetadata {
        kind: FormulaType::Array,
        reference: Some(FormulaReference::from_xml("B1:B2").unwrap()),
        ..FormulaMetadata::default()
    };
    let array = Formula::with_metadata("A1:A2*2", None, metadata).unwrap();
    let (mut session, results) = start(
        &[(
            "Sheet1",
            &[
                ("A1", number(1.0)),
                ("A2", number(2.0)),
                ("B1", CellValue::Formula(Box::new(array.clone()))),
                ("D1", formula("A2*3")),
            ],
        )],
        &[],
    );
    assert_eq!(
        results,
        [
            result(0, "B1", number(2.0)),
            result(0, "B2", number(4.0)),
            result(0, "D1", number(6.0)),
        ]
    );
    for at in ["B1", "B2"] {
        let edit = session.set_cell(0, &cell(at, number(1.0))).unwrap_err();
        assert_eq!(edit.kind(), ErrorKind::Unsupported);
    }
    // A rejected edit keeps the formula it would have replaced.
    let edit = session
        .set_cell(0, &cell("D1", CellValue::Formula(Box::new(array))))
        .unwrap_err();
    assert_eq!(edit.kind(), ErrorKind::Unsupported);
    session.set_cell(0, &cell("A2", number(5.0))).unwrap();
    assert_eq!(
        recalculate(&mut session),
        [result(0, "D1", number(15.0)), result(0, "B2", number(10.0))]
    );
    let unknown = session.set_cell(3, &cell("A1", number(1.0))).unwrap_err();
    assert_eq!(unknown.kind(), ErrorKind::SheetNotFound);
}

#[test]
fn edits_reach_structured_references() {
    let mut calculation = Calculation::new(DateEpoch::Windows1900, 1);
    let sheet = calculation.add_sheet("Sheet1").unwrap();
    for (at, value) in [
        ("A1", CellValue::text("Amount")),
        ("A2", number(10.0)),
        ("A3", number(20.0)),
        ("C1", formula("SUM(Sales[Amount])")),
    ] {
        calculation.add_cell(sheet, &cell(at, value)).unwrap();
    }
    let table = Table {
        id: 1,
        name: Some("Sales".into()),
        display_name: "Sales".into(),
        ref_range: "A1:A3".into(),
        table_columns: vec![TableColumn {
            id: 1,
            name: "Amount".into(),
            ..TableColumn::default()
        }],
        ..Table::default()
    };
    calculation.add_table(sheet, &table).unwrap();
    let mut session = calculation.into_session(|_, _, _| Ok(())).unwrap();
    session.set_cell(sheet, &cell("A3", number(5.0))).unwrap();
    assert_eq!(recalculate(&mut session), [result(0, "C1", number(15.0))]);
}
