//! Formula results checked against Excel's.
#![allow(clippy::unwrap_used)]

use crabxl_calc::calculate;
use crabxl_core::features::{DefinedName, Table, TableColumn};
use crabxl_core::{
    Cell, CellAddress, CellError, CellValue, Formula, SheetFeatures, SheetId, StyleId, Workbook,
    WorkbookFeatures, WorkbookLimits,
};

struct Book {
    book: Workbook,
    names: Vec<DefinedName>,
}

impl Book {
    fn new(sheets: &[&str]) -> Self {
        let mut book = Workbook::new(WorkbookLimits::default()).unwrap();
        for name in sheets {
            book.create_sheet(*name).unwrap();
        }
        Self {
            book,
            names: Vec::new(),
        }
    }

    fn id(&self, sheet: &str) -> SheetId {
        self.book
            .sheets()
            .find(|(_, candidate)| candidate.name() == sheet)
            .unwrap()
            .0
    }

    fn set(&mut self, at: &str, value: impl Into<Input>) -> &mut Self {
        let (sheet, address) = at.split_once('!').unwrap();
        let id = self.id(sheet);
        let value = match value.into() {
            Input::Value(value) => value,
            Input::Formula(expression) => {
                CellValue::Formula(Box::new(Formula::new(expression, None).unwrap()))
            }
        };
        self.book
            .sheet_mut(id)
            .unwrap()
            .set(Cell {
                address: address.parse().unwrap(),
                value,
                style: StyleId::new(0),
            })
            .unwrap();
        self
    }

    fn name(&mut self, name: &str, value: &str, sheet: Option<u32>) -> &mut Self {
        let mut name = DefinedName::new(name, value);
        name.local_sheet_id = sheet;
        self.names.push(name);
        self
    }

    fn table(&mut self, sheet: &str, name: &str, range: &str, columns: &[&str], totals: bool) {
        let table = Table {
            id: 1,
            name: Some(name.into()),
            display_name: name.into(),
            ref_range: range.into(),
            totals_row_count: totals.then_some(1),
            table_columns: columns
                .iter()
                .zip(1..)
                .map(|(column, id)| TableColumn {
                    id,
                    name: (*column).into(),
                    ..TableColumn::default()
                })
                .collect(),
            ..Table::default()
        };
        let id = self.id(sheet);
        self.book
            .sheet_mut(id)
            .unwrap()
            .set_features(Some(SheetFeatures {
                tables: vec![table],
                ..SheetFeatures::default()
            }))
            .unwrap();
    }

    fn calculate(&mut self) -> &mut Self {
        self.book.set_features(Some(WorkbookFeatures {
            defined_names: std::mem::take(&mut self.names),
            ..WorkbookFeatures::default()
        }));
        calculate(&mut self.book, 1).unwrap();
        self
    }

    fn get(&self, at: &str) -> Option<CellValue> {
        let (sheet, address) = at.split_once('!').unwrap();
        let address: CellAddress = address.parse().unwrap();
        let cell = self.book.sheet(self.id(sheet)).unwrap().get(address)?;
        match &cell.value {
            CellValue::Formula(formula) => formula.cached().cloned(),
            value => Some(value.clone()),
        }
    }

    #[track_caller]
    fn expect(&self, at: &str, expected: impl Into<Input>) -> &Self {
        let expected = match expected.into() {
            Input::Value(value) => value,
            Input::Formula(_) => unreachable!(),
        };
        assert_eq!(self.get(at), Some(expected), "{at}");
        self
    }
}

enum Input {
    Value(CellValue),
    Formula(String),
}

impl From<&str> for Input {
    /// `=` starts a formula; anything else is text.
    fn from(text: &str) -> Self {
        match text.strip_prefix('=') {
            Some(expression) => Self::Formula(expression.into()),
            None => Self::Value(CellValue::text(text)),
        }
    }
}

impl From<f64> for Input {
    fn from(number: f64) -> Self {
        Self::Value(CellValue::Number(number))
    }
}

impl From<bool> for Input {
    fn from(value: bool) -> Self {
        Self::Value(CellValue::Boolean(value))
    }
}

impl From<CellValue> for Input {
    fn from(value: CellValue) -> Self {
        Self::Value(value)
    }
}

fn error(code: &str) -> CellValue {
    CellValue::Error(Box::new(CellError::new(code)))
}

#[test]
fn error_values_follow_excel() {
    let mut book = Book::new(&["S"]);
    book.set("S!A1", error("#N/A"))
        .set("S!B1", "=1/0")
        .set("S!B2", "=A1+1")
        .set("S!B3", "=\"a\"+1")
        .set("S!B4", "=NOSUCHFUNCTION(1)")
        .set("S!B5", "=SQRT(-1)")
        .set("S!B6", "=VLOOKUP(9,A1:A1,1,FALSE)")
        .set("S!B7", "=INDEX(A1:A1,5)")
        .set("S!B8", "=IFERROR(1/0,\"div\")")
        .set("S!B9", "=IFNA(A1,\"na\")")
        .set("S!B10", "=ISERROR(B1)")
        .set("S!B11", "=ISNA(A1)")
        .set("S!B12", "=ERROR.TYPE(B1)")
        .set("S!B13", "=#REF!")
        .set("S!B14", "=SUM(B1,1)")
        .set("S!B15", "=AGGREGATE(9,6,B1,1)")
        .set("S!B16", "=COUNT(A1,B1,1)")
        .calculate();
    book.expect("S!B1", error("#DIV/0!"))
        .expect("S!B2", error("#N/A"))
        .expect("S!B3", error("#VALUE!"))
        .expect("S!B4", error("#NAME?"))
        .expect("S!B5", error("#NUM!"))
        .expect("S!B6", error("#N/A"))
        .expect("S!B7", error("#REF!"))
        .expect("S!B8", "div")
        .expect("S!B9", "na")
        .expect("S!B10", true)
        .expect("S!B11", true)
        .expect("S!B12", 2.0)
        .expect("S!B13", error("#REF!"))
        .expect("S!B14", error("#DIV/0!"))
        .expect("S!B15", 1.0)
        .expect("S!B16", 1.0);
}

#[test]
fn defined_names_follow_excel_scoping() {
    let mut book = Book::new(&["One", "Two Words"]);
    book.set("One!A1", 2.0)
        .set("One!A2", 3.0)
        .set("Two Words!A1", 10.0)
        .name("Rate", "0.5", None)
        .name("Values", "One!$A$1:$A$2", None)
        .name("Doubled", "Rate*2", None)
        .name("Local", "'Two Words'!$A$1", Some(1))
        .name("Rate", "4", Some(1))
        .set("One!B1", "=SUM(Values)*Rate")
        .set("One!B2", "=Doubled")
        .set("One!B3", "=Rate")
        .set("Two Words!B1", "=Rate")
        .set("Two Words!B2", "=Local+1")
        .set("One!B4", "='Two Words'!Local")
        .set("One!B5", "=Local")
        .set("One!B6", "=Missing")
        .calculate();
    book.expect("One!B1", 2.5)
        .expect("One!B2", 1.0)
        .expect("One!B3", 0.5)
        .expect("Two Words!B1", 4.0)
        .expect("Two Words!B2", 11.0)
        .expect("One!B4", 10.0)
        .expect("One!B5", error("#NAME?"))
        .expect("One!B6", error("#NAME?"));
}

#[test]
fn cross_sheet_references_follow_excel() {
    let mut book = Book::new(&["Jan", "Feb", "Mar", "It's", "Sum"]);
    for (sheet, value) in [("Jan", 1.0), ("Feb", 2.0), ("Mar", 4.0), ("It's", 8.0)] {
        book.set(&format!("{sheet}!A1"), value);
    }
    book.set("Sum!A1", "=Jan!A1+Feb!A1")
        .set("Sum!A2", "=SUM(Jan:Mar!A1)")
        .set("Sum!A3", "='It''s'!A1*2")
        .set("Sum!A4", "=Sum!A1+1")
        .set("Sum!A5", "=Nowhere!A1")
        .set("Sum!A6", "=INDIRECT(\"Feb!A1\")")
        .set("Sum!A7", "=SUM(Jan!A1:A3,Feb!A1)")
        .calculate();
    book.expect("Sum!A1", 3.0)
        .expect("Sum!A2", 7.0)
        .expect("Sum!A3", 16.0)
        .expect("Sum!A4", 4.0)
        .expect("Sum!A5", error("#REF!"))
        .expect("Sum!A6", 2.0)
        .expect("Sum!A7", 3.0);
}

#[test]
fn structured_references_follow_excel() {
    let mut book = Book::new(&["S"]);
    book.set("S!A1", "Item")
        .set("S!B1", "Qty")
        .set("S!A2", "a")
        .set("S!B2", 2.0)
        .set("S!A3", "b")
        .set("S!B3", 5.0)
        .set("S!A4", "Total")
        .set("S!B4", "=SUBTOTAL(109,Sales[Qty])")
        .set("S!C2", "=Sales[@Qty]*10")
        .set("S!D1", "=SUM(Sales[Qty])")
        .set("S!D2", "=ROWS(Sales[#Data])")
        .set("S!D3", "=Sales[[#Headers],[Qty]]")
        .set("S!D4", "=Sales[[#Totals],[Qty]]")
        .set("S!D5", "=COUNTA(Sales[#All])")
        .set("S!D6", "=SUM(Sales[Nope])");
    book.table("S", "Sales", "A1:B4", &["Item", "Qty"], true);
    book.calculate();
    book.expect("S!B4", 7.0)
        .expect("S!C2", 20.0)
        .expect("S!D1", 7.0)
        .expect("S!D2", 2.0)
        .expect("S!D3", "Qty")
        .expect("S!D4", 7.0)
        .expect("S!D5", 8.0)
        .expect("S!D6", error("#REF!"));
}

#[test]
fn volatile_functions_get_fresh_results() {
    let mut book = Book::new(&["S"]);
    book.set("S!A1", "=RAND()")
        .set("S!A2", "=RANDBETWEEN(5,5)")
        .set("S!A3", "=TODAY()")
        .set("S!A4", "=NOW()-TODAY()")
        .set("S!A5", "=ISNUMBER(NOW())")
        .set("S!A6", "=OFFSET(B1,1,0)")
        .set("S!B2", 9.0)
        .calculate();
    let number = |at: &str| match book.get(at) {
        Some(CellValue::Number(number)) => number,
        other => panic!("{at}: {other:?}"),
    };
    assert!((0.0..1.0).contains(&number("S!A1")));
    // 2026-01-01 is serial 46023.
    assert!(number("S!A3") > 46_000.0, "{}", number("S!A3"));
    assert_eq!(number("S!A3").fract(), 0.0);
    assert!((0.0..1.0).contains(&number("S!A4")));
    book.expect("S!A2", 5.0)
        .expect("S!A5", true)
        .expect("S!A6", 9.0);
}

#[test]
fn operators_and_coercion_follow_excel() {
    let mut book = Book::new(&["S"]);
    book.set("S!A2", "7")
        .set("S!A3", true)
        .set("S!B1", "=A1")
        .set("S!B2", "=A1=\"\"")
        .set("S!B3", "=A1+1")
        .set("S!B4", "=TRUE+1")
        .set("S!B5", "=\"1\"+1")
        .set("S!B6", "=SUM(A2:A3)")
        .set("S!B7", "=SUM(\"2\",TRUE)")
        .set("S!B8", "=\"a\"<\"B\"")
        .set("S!B9", "=\"abc\"=\"ABC\"")
        .set("S!B10", "=-2^2")
        .set("S!B11", "=50%*2")
        .set("S!B12", "=1&2")
        .set("S!B13", "=0.1+0.2=0.3")
        .set("S!B14", "=1/3*3=1")
        .set("S!B16", "=\"x\"&TRUE")
        .set("S!B17", "=A2*2")
        .set("S!B18", "=10>\"9\"")
        .calculate();
    book.expect("S!B1", 0.0)
        .expect("S!B2", true)
        .expect("S!B3", 1.0)
        .expect("S!B4", 2.0)
        .expect("S!B5", 2.0)
        .expect("S!B6", 0.0)
        .expect("S!B7", 3.0)
        .expect("S!B8", true)
        .expect("S!B9", true)
        .expect("S!B10", 4.0)
        .expect("S!B11", 1.0)
        .expect("S!B12", "12")
        .expect("S!B13", true)
        .expect("S!B14", true)
        .expect("S!B16", "xTRUE")
        .expect("S!B17", 14.0)
        .expect("S!B18", false);
}

#[test]
fn common_functions_follow_excel() {
    let mut book = Book::new(&["S"]);
    book.set("S!A1", "b")
        .set("S!A2", "a")
        .set("S!A3", "c")
        .set("S!B1", 2.0)
        .set("S!B2", 1.0)
        .set("S!B3", 3.0)
        .set("S!C1", "=XLOOKUP(\"c\",A1:A3,B1:B3)")
        .set("S!C2", "=INDEX(B1:B3,MATCH(\"a\",A1:A3,0))")
        .set("S!C3", "=SUMIFS(B1:B3,A1:A3,\"<>a\")")
        .set("S!C4", "=COUNTIF(B1:B3,\">=2\")")
        .set("S!C5", "=LET(x,B1*10,x+1)")
        .set("S!C6", "=TEXT(1234.5,\"#,##0.00\")")
        .set("S!C7", "=DATE(2024,2,29)")
        .set("S!C8", "=EOMONTH(DATE(2024,1,31),1)")
        .set("S!C9", "=ROUND(2.5,0)")
        .set("S!C10", "=ROUND(-2.5,0)")
        .set("S!C11", "=MOD(-3,2)")
        .set("S!C12", "=TEXTJOIN(\",\",TRUE,A1:A3)")
        .set("S!C13", "=SUMPRODUCT(B1:B3,B1:B3)")
        .set("S!C14", "=IFS(B1>5,\"big\",TRUE,\"small\")")
        .set("S!C15", "=VLOOKUP(\"A\",A1:B3,2,FALSE)")
        .set("S!C16", "=LAMBDA(x,x*2)(4)")
        .set("S!C17", "=SUM(SORT(B1:B3))")
        .set("S!C18", "=WEEKDAY(DATE(2024,1,1))")
        .calculate();
    book.expect("S!C1", 3.0)
        .expect("S!C2", 1.0)
        .expect("S!C3", 5.0)
        .expect("S!C4", 2.0)
        .expect("S!C5", 21.0)
        .expect("S!C6", "1,234.50")
        .expect("S!C7", 45351.0)
        .expect("S!C8", 45351.0)
        .expect("S!C9", 3.0)
        .expect("S!C10", -3.0)
        .expect("S!C11", 1.0)
        .expect("S!C12", "b,a,c")
        .expect("S!C13", 14.0)
        .expect("S!C14", "small")
        .expect("S!C15", 1.0)
        .expect("S!C16", 8.0)
        .expect("S!C17", 6.0)
        .expect("S!C18", 2.0);
}

#[test]
fn formulas_as_stored_in_files_calculate() {
    let mut book = Book::new(&["S"]);
    book.set("S!A1", 3.0)
        .set("S!A2", 1.0)
        .set("S!B1", "=_xlfn.XLOOKUP(1,A1:A2,A1:A2)")
        .set("S!B2", "=SUM(_xlfn._xlws.SORT(A1:A2))")
        .set("S!B3", "=_xlfn.LET(_xlpm.x,A1,_xlpm.x*2)")
        .set("S!B4", "=_xlfn.CONCAT(\"a\",\"b\")")
        .set("S!B5", "=_xlfn.IFS(A1>2,\"y\",TRUE,\"n\")")
        .set("S!B6", "=SUM(_xlfn.SEQUENCE(3))")
        .set("S!B7", "=_xlfn.LAMBDA(_xlpm.n,_xlpm.n+1)(1)")
        .calculate();
    book.expect("S!B1", 1.0)
        .expect("S!B2", 4.0)
        .expect("S!B3", 6.0)
        .expect("S!B4", "ab")
        .expect("S!B5", "y")
        .expect("S!B6", 6.0)
        .expect("S!B7", 2.0);
}
