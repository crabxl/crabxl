//! Formula calculation for CrabXL workbooks, using the Formualizer engine.
//!
//! [`calculate`] evaluates every formula of a workbook and stores each result
//! as the formula's cached value, so the saved file shows values without
//! being opened in Excel first. [`Calculation`] takes the cells, tables and
//! names one by one, for workbooks that are not a [`Workbook`] model.
//! [`CalcOptions`] sets threads and iterative calculation.
//! [`Calculation::into_session`] keeps the calculated state, so that a
//! [`Session`] recalculates only the formulas that cell edits affect.
use crabxl_core::{
    Cell, CellAddress, CellError, CellRange, CellValue, DateEpoch, Error, ErrorKind, Formula,
    FormulaType, Result, SheetId, StyleId, Workbook, XmlElement,
    features::{DefinedName, Table},
};
use formualizer_common::{DateSystem, ExcelError, ExcelErrorKind, LiteralValue};
use formualizer_eval::engine::{
    CycleConfig, FormulaParsePolicy, TemporalEgress,
    named_range::{NameScope, NamedDefinition},
};
use formualizer_eval::traits::VolatileLevel;
use formualizer_workbook::{Workbook as Engine, WorkbookConfig, traits::CellData};
use std::collections::{BTreeMap, HashMap};

/// What [`calculate`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CalcStats {
    /// Formulas whose cached value was replaced.
    pub calculated: usize,
    /// Formulas with no result, whose cached value was removed: array and
    /// data-table formulas, rejected formulas and results XLSX cannot store.
    pub skipped: usize,
}

/// Iterative calculation: how circular references are calculated, as in
/// Excel's "Enable iterative calculation" setting.
///
/// Each pass calculates every formula of a circular reference once, using
/// the results of the previous pass. Calculation stops when no result
/// changes by `max_change` or more, or after `max_iterations` passes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Iteration {
    /// The most passes, at least 1. Excel's default is 100.
    pub max_iterations: u32,
    /// The change below which a result counts as final, at least 0.
    /// Excel's default is 0.001.
    pub max_change: f64,
}

impl Default for Iteration {
    /// Excel's defaults: 100 passes, maximum change 0.001.
    fn default() -> Self {
        Self {
            max_iterations: 100,
            max_change: 0.001,
        }
    }
}

impl Iteration {
    /// The iterative calculation setting of a workbook's calculation
    /// properties (the `calcPr` element): None unless `iterate` is on.
    /// A missing or invalid `iterateCount` or `iterateDelta` takes Excel's
    /// default.
    pub fn from_calc_properties(properties: &XmlElement) -> Option<Self> {
        if !matches!(properties.attribute("iterate"), Some("1" | "true")) {
            return None;
        }
        let default = Self::default();
        Some(Self {
            max_iterations: properties
                .attribute("iterateCount")
                .and_then(|count| count.trim().parse().ok())
                .unwrap_or(default.max_iterations),
            max_change: properties
                .attribute("iterateDelta")
                .and_then(|delta| delta.trim().parse().ok())
                .unwrap_or(default.max_change),
        })
    }

    /// Write this setting into calculation properties; None turns iterative
    /// calculation off. Other attributes are kept.
    pub fn apply_to(iteration: Option<Self>, properties: &mut XmlElement) {
        properties
            .attributes
            .retain(|(name, _)| !matches!(&**name, "iterate" | "iterateCount" | "iterateDelta"));
        if let Some(iteration) = iteration {
            properties.set_attribute("iterate", "1");
            properties.set_attribute("iterateCount", iteration.max_iterations.to_string());
            properties.set_attribute("iterateDelta", iteration.max_change.to_string());
        }
    }

    fn cycle(self) -> CycleConfig {
        let max_change = if self.max_change.is_finite() && self.max_change >= 0.0 {
            self.max_change
        } else {
            Self::default().max_change
        };
        CycleConfig::iterate(self.max_iterations.max(1), max_change)
    }
}

/// How to calculate.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct CalcOptions {
    /// The most engine threads; 1 calculates on the calling thread.
    pub threads: usize,
    /// Iterative calculation of circular references. With None, a formula
    /// in a circular reference gets no result.
    pub iteration: Option<Iteration>,
}

impl CalcOptions {
    /// Calculate on at most `threads` threads, without iteration.
    pub fn new(threads: usize) -> Self {
        Self {
            threads,
            iteration: None,
        }
    }
    /// Set iterative calculation.
    pub fn with_iteration(mut self, iteration: Option<Iteration>) -> Self {
        self.iteration = iteration;
        self
    }
}

fn failure(error: impl std::fmt::Display) -> Error {
    Error::new(
        ErrorKind::InvalidData,
        format!("Formula calculation failed: {error}"),
    )
}

/// Excel error codes that can be stored in a cell.
fn error_kind(code: &str) -> Option<ExcelErrorKind> {
    Some(match code {
        "#NULL!" => ExcelErrorKind::Null,
        "#REF!" => ExcelErrorKind::Ref,
        "#NAME?" => ExcelErrorKind::Name,
        "#VALUE!" => ExcelErrorKind::Value,
        "#DIV/0!" => ExcelErrorKind::Div,
        "#N/A" => ExcelErrorKind::Na,
        "#NUM!" => ExcelErrorKind::Num,
        "#SPILL!" => ExcelErrorKind::Spill,
        "#CALC!" => ExcelErrorKind::Calc,
        _ => return None,
    })
}

/// The engine input for a stored value; None for an empty cell.
fn literal(value: &CellValue) -> Result<Option<LiteralValue>> {
    Ok(Some(match value {
        CellValue::Number(number) => LiteralValue::Number(*number),
        CellValue::Integer(integer) => LiteralValue::Number(*integer as f64),
        CellValue::BigInteger(integer) => {
            LiteralValue::Number(integer.as_str().parse().map_err(failure)?)
        }
        CellValue::Decimal(decimal) => LiteralValue::Number(decimal.to_f64()),
        CellValue::Boolean(boolean) => LiteralValue::Boolean(*boolean),
        CellValue::Text(text) => LiteralValue::Text(text.as_str().into()),
        CellValue::RichText(text) => LiteralValue::Text(text.plain_text()?.into()),
        CellValue::Error(error) => match error_kind(error.as_str()) {
            Some(kind) => LiteralValue::Error(ExcelError::new(kind)),
            None => return Ok(None),
        },
        CellValue::DateTime(date) => LiteralValue::Number(date.serial()),
        CellValue::Annotated(annotated) => return literal(annotated.value.unannotated()),
        _ => return Ok(None),
    }))
}

/// The cached value for an engine result; None when XLSX cannot store it.
fn cached(value: LiteralValue) -> Option<CellValue> {
    Some(match value {
        LiteralValue::Number(number) if number.is_finite() => CellValue::Number(number),
        LiteralValue::Number(_) => CellValue::Error(Box::new(CellError::new("#NUM!"))),
        LiteralValue::Int(integer) => CellValue::Integer(integer),
        LiteralValue::Boolean(boolean) => CellValue::Boolean(boolean),
        LiteralValue::Text(text) => CellValue::text(text),
        // A reference to an empty cell shows 0, as in Excel.
        LiteralValue::Empty => CellValue::Integer(0),
        LiteralValue::Error(error) => {
            let code = error.kind.to_string();
            error_kind(&code)?;
            CellValue::Error(Box::new(CellError::new(code)))
        }
        // A spilled result stores its top-left value in the formula cell.
        LiteralValue::Array(rows) => {
            return cached(rows.into_iter().next()?.into_iter().next()?);
        }
        _ => return None,
    })
}

/// A formula cell: its sheet position, address and, unless it is not
/// calculated, its expression. An array formula also has the range it fills.
struct Pending {
    sheet: usize,
    address: CellAddress,
    expression: Option<Box<str>>,
    array: Option<CellRange>,
    /// The engine took the formula; set when the calculation starts.
    accepted: bool,
}

/// The range a legacy array formula at `address` fills: its stored range, or
/// its own cell. None for a dynamic array formula, which Excel marks with
/// cell metadata, and for a range that does not start at the formula.
fn legacy_array(formula: &Formula, address: CellAddress) -> Option<CellRange> {
    let metadata = formula.metadata();
    if metadata
        .and_then(|metadata| metadata.annotations.as_ref())
        .is_some_and(|annotations| annotations.cell_metadata.is_some())
    {
        return None;
    }
    let range = match metadata.and_then(|metadata| metadata.reference.as_ref()) {
        Some(reference) => reference.range().ok()?,
        None => CellRange {
            start: address,
            end: address,
        },
    };
    (range.start == address).then_some(range)
}

/// The cells of `range` other than its top-left one, in one-based engine
/// coordinates.
fn covered(range: CellRange) -> impl Iterator<Item = (u32, u32)> {
    let (first_row, first_column) = position(range.start);
    let (last_row, last_column) = position(range.end);
    (first_row..=last_row)
        .flat_map(move |row| (first_column..=last_column).map(move |column| (row, column)))
        .skip(1)
}

/// One calculation. Add sheets, then their cells, tables and names, then
/// [`run`](Self::run) it.
pub struct Calculation {
    engine: Engine,
    sheets: Vec<String>,
    /// Values of each sheet, loaded in one batch: one at a time is slow.
    values: Vec<BTreeMap<(u32, u32), CellData>>,
    names: Vec<DefinedName>,
    formulas: Vec<Pending>,
}

impl Calculation {
    /// Start a calculation with this date system. `threads` limits the
    /// engine's threads; 1 calculates on the calling thread.
    pub fn new(epoch: DateEpoch, threads: usize) -> Self {
        Self::with_options(epoch, &CalcOptions::new(threads))
    }

    /// Start a calculation with this date system and these options.
    pub fn with_options(epoch: DateEpoch, options: &CalcOptions) -> Self {
        let threads = options.threads;
        let mut config = WorkbookConfig::ephemeral();
        config.eval.enable_parallel = threads > 1;
        config.eval.max_threads = Some(threads.max(1));
        if let Some(iteration) = options.iteration {
            config.eval.cycle = iteration.cycle();
        }
        config.eval.temporal_egress = TemporalEgress::Serial;
        // RAND and RANDBETWEEN return new numbers on each recalculation.
        config.eval.volatile_level = VolatileLevel::OnRecalc;
        // A malformed formula becomes an error value instead of failing all.
        config.eval.formula_parse_policy = FormulaParsePolicy::CoerceToError;
        config.eval.date_system = match epoch {
            DateEpoch::Mac1904 => DateSystem::Excel1904,
            _ => DateSystem::Excel1900,
        };
        Self {
            engine: Engine::new_with_config(config),
            sheets: Vec::new(),
            values: Vec::new(),
            names: Vec::new(),
            formulas: Vec::new(),
        }
    }

    /// Add the next sheet in workbook order and return its position.
    /// Positions match `localSheetId` of defined names.
    pub fn add_sheet(&mut self, name: &str) -> Result<usize> {
        self.engine.add_sheet(name).map_err(failure)?;
        self.sheets.push(name.to_owned());
        self.values.push(BTreeMap::new());
        Ok(self.sheets.len() - 1)
    }

    /// Add one stored cell of a sheet. A legacy array formula fills the range
    /// it is stored with, and [`run`](Self::run) returns a value for each of
    /// its cells. Dynamic array and data-table formulas are not calculated;
    /// their cells take part with no value and get no result.
    pub fn add_cell(&mut self, sheet: usize, cell: &Cell) -> Result<()> {
        let values = self
            .values
            .get_mut(sheet)
            .ok_or_else(|| Error::new(ErrorKind::SheetNotFound, "Unknown calculation sheet"))?;
        let value = match &cell.value {
            CellValue::Annotated(annotated) => annotated.value.unannotated(),
            value => value,
        };
        if let CellValue::Formula(formula) = value {
            let (calculated, array) = match formula.formula_type() {
                FormulaType::Normal | FormulaType::Shared { .. } => (true, None),
                FormulaType::Array => match legacy_array(formula, cell.address) {
                    Some(range) => (true, Some(range)),
                    None => (false, None),
                },
                FormulaType::DataTable => (false, None),
            };
            self.formulas.push(Pending {
                sheet,
                address: cell.address,
                expression: calculated.then(|| formula.expression().into()),
                array,
                accepted: false,
            });
        } else if let Some(value) = literal(value)? {
            values.insert(
                position(cell.address),
                CellData {
                    value: Some(value),
                    formula: None,
                    style: None,
                },
            );
        }
        Ok(())
    }

    /// Add a table of a sheet, so structured references to it resolve.
    pub fn add_table(&mut self, sheet: usize, table: &Table) -> Result<()> {
        let name = self.sheet_name(sheet)?;
        let range: CellRange = table.ref_range.parse()?;
        let (first_row, first_column) = position(range.start);
        let (last_row, last_column) = position(range.end);
        let headers = table
            .table_columns
            .iter()
            .map(|column| column.name.to_string())
            .collect();
        self.engine
            .define_table(
                &table.display_name,
                &name,
                (first_row, first_column, last_row, last_column),
                headers,
                table.header_row_count != Some(0),
                table.totals_row_count.is_some_and(|count| count > 0),
            )
            .map_err(failure)
    }

    /// Add a defined name. Names that are not formulas Excel calculates, such
    /// as print areas, are ignored.
    pub fn add_name(&mut self, name: &DefinedName) {
        self.names.push(name.clone());
    }

    fn sheet_name(&self, sheet: usize) -> Result<String> {
        self.sheets
            .get(sheet)
            .cloned()
            .ok_or_else(|| Error::new(ErrorKind::SheetNotFound, "Unknown calculation sheet"))
    }

    /// Calculate. Calls `result` with each formula's sheet position, address
    /// and cached value; None means the formula has no result XLSX can store.
    /// After an array formula with a result, it also calls `result` with the
    /// other cells the formula fills and their new values; values stored in
    /// those cells before are ignored, as Excel replaces them.
    pub fn run(
        mut self,
        mut result: impl FnMut(usize, CellAddress, Option<CellValue>) -> Result<()>,
    ) -> Result<()> {
        if self
            .formulas
            .iter()
            .all(|formula| formula.expression.is_none())
        {
            for formula in &self.formulas {
                result(formula.sheet, formula.address, None)?;
            }
            return Ok(());
        }
        self.start()?;
        for formula in &self.formulas {
            for (address, value) in self.results(formula)? {
                result(formula.sheet, address, value)?;
            }
        }
        Ok(())
    }

    /// Calculate as [`run`](Self::run) does, and keep the calculated state,
    /// so that [`Session::recalculate`] after cell edits calculates only the
    /// formulas the edits affect.
    pub fn into_session(
        mut self,
        mut result: impl FnMut(usize, CellAddress, Option<CellValue>) -> Result<()>,
    ) -> Result<Session> {
        self.start()?;
        let mut results = HashMap::new();
        let mut formulas = HashMap::with_capacity(self.formulas.len());
        let mut arrays = Vec::new();
        for formula in std::mem::take(&mut self.formulas) {
            if let Some(range) = formula.array {
                arrays.push((formula.sheet, range));
            }
            for (address, value) in self.results(&formula)? {
                result(formula.sheet, address, value.clone())?;
                results.insert((formula.sheet, address), value);
            }
            formulas.insert((formula.sheet, formula.address), formula);
        }
        Ok(Session {
            calculation: self,
            formulas,
            arrays,
            results,
        })
    }

    /// Give the engine the cells, names and formulas, and calculate.
    fn start(&mut self) -> Result<()> {
        let arrays = self
            .formulas
            .iter()
            .filter(|formula| formula.expression.is_some())
            .filter_map(|formula| Some((formula.sheet, formula.array?)));
        let mut fixed = false;
        for (sheet, range) in arrays {
            fixed = true;
            for cell in covered(range) {
                self.values[sheet].remove(&cell);
            }
        }
        if fixed {
            // The engine calculates fixed arrays only cell by cell.
            self.engine.engine_mut().config.family_execution = false;
        }
        // Building the dependency graph once for all formulas is much faster
        // than per formula, but fixed arrays need each formula's vertex.
        self.engine.engine_mut().config.defer_graph_building = !fixed;
        for (name, values) in self.sheets.iter().zip(std::mem::take(&mut self.values)) {
            if !values.is_empty() {
                self.engine
                    .write_range(name, (1, 1), values)
                    .map_err(failure)?;
            }
        }
        for defined in &self.names {
            let Ok(ast) = formualizer_parse::parse(format!("={}", defined.value)) else {
                continue;
            };
            let scope = match defined.local_sheet_id {
                Some(index) => match self
                    .sheets
                    .get(index as usize)
                    .and_then(|name| self.engine.engine().sheet_id(name))
                {
                    Some(id) => NameScope::Sheet(id),
                    None => continue,
                },
                None => NameScope::Workbook,
            };
            let definition = NamedDefinition::Formula {
                ast,
                dependencies: Vec::new(),
                range_deps: Vec::new(),
            };
            // A name the engine cannot use leaves its formulas at #NAME?.
            let _ = self
                .engine
                .engine_mut()
                .define_name(&defined.name, definition, scope);
        }
        let mut formulas = std::mem::take(&mut self.formulas);
        for formula in &mut formulas {
            formula.accepted = self.accept(formula);
        }
        if !fixed {
            let built = self.engine.engine_mut().build_graph_all();
            self.engine.engine_mut().config.defer_graph_building = false;
            // The bulk build fails on a formula the engine rejects, such as
            // one that refers to another workbook: add them one at a time.
            if built.is_err() {
                for formula in &mut formulas {
                    formula.accepted = self.accept(formula);
                }
            }
        }
        self.engine.evaluate_all().map_err(failure)?;
        // The bulk build also takes formulas that refer to themselves, which
        // one at a time are rejected and leave their cell empty.
        if !fixed && self.reject_self_references(&mut formulas)? {
            self.engine.evaluate_all().map_err(failure)?;
        }
        self.formulas = formulas;
        Ok(())
    }

    /// Reject the formulas with a circular result that the engine rejects
    /// one at a time. True when there was one.
    fn reject_self_references(&mut self, formulas: &mut [Pending]) -> Result<bool> {
        let mut rejected = false;
        for formula in formulas.iter_mut().filter(|formula| formula.accepted) {
            let (row, column) = position(formula.address);
            let sheet = &self.sheets[formula.sheet];
            if matches!(
                self.engine.get_value(sheet, row, column),
                Some(LiteralValue::Error(error)) if error.kind == ExcelErrorKind::Circ
            ) && !self.accept(formula)
            {
                let sheet = &self.sheets[formula.sheet];
                self.engine
                    .set_value(sheet, row, column, LiteralValue::Empty)
                    .map_err(failure)?;
                formula.accepted = false;
                rejected = true;
            }
        }
        Ok(rejected)
    }

    /// Give the engine a formula. A formula the engine rejects, such as one
    /// that refers to itself or to another workbook, gets no result; the
    /// others still calculate.
    fn accept(&mut self, formula: &Pending) -> bool {
        let (row, column) = position(formula.address);
        let sheet = &self.sheets[formula.sheet];
        formula.expression.as_ref().is_some_and(|expression| {
            self.engine
                .set_formula(sheet, row, column, &format!("={expression}"))
                .is_ok()
        }) && formula.array.is_none_or(|range| {
            let rows = range.end.row.get() - range.start.row.get() + 1;
            let columns = range.end.column.get() - range.start.column.get() + 1;
            self.engine
                .engine_mut()
                .declare_fixed_array_formula(sheet, row, column, rows, columns)
                .is_ok()
        })
    }

    /// The calculated results of a formula: its own, then those of the other
    /// cells of its array range when it has a result.
    fn results(&self, formula: &Pending) -> Result<Vec<(CellAddress, Option<CellValue>)>> {
        let sheet = &self.sheets[formula.sheet];
        let (row, column) = position(formula.address);
        let value = formula
            .accepted
            .then(|| self.engine.get_value(sheet, row, column))
            .flatten()
            .and_then(cached);
        let range = formula.array.filter(|_| value.is_some());
        let mut results = vec![(formula.address, value)];
        for (row, column) in range.into_iter().flat_map(covered) {
            let value = self.engine.get_value(sheet, row, column).and_then(cached);
            results.push((CellAddress::new(row - 1, column - 1)?, value));
        }
        Ok(results)
    }
}

/// A calculated workbook that keeps the engine's formula graph. Edit cells
/// with [`set_cell`](Self::set_cell) and [`clear_cell`](Self::clear_cell),
/// then [`recalculate`](Self::recalculate): only the formulas that depend on
/// the edits, and volatile ones such as `NOW`, are calculated again.
///
/// Structural edits, such as inserting rows, renaming sheets or changing
/// names or tables, need a new [`Calculation`].
pub struct Session {
    calculation: Calculation,
    formulas: HashMap<(usize, CellAddress), Pending>,
    /// The ranges of legacy array formulas, whose cells cannot be edited.
    arrays: Vec<(usize, CellRange)>,
    /// The last reported result of each formula and array-filled cell.
    results: HashMap<(usize, CellAddress), Option<CellValue>>,
}

impl Session {
    /// Replace the value or formula of a cell of the sheet at this position.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::SheetNotFound`] for an unknown position, and
    /// [`ErrorKind::Unsupported`] for an array formula or a cell of a legacy
    /// array formula's range, which need a new [`Calculation`].
    pub fn set_cell(&mut self, sheet: usize, cell: &Cell) -> Result<()> {
        let name = self.calculation.sheet_name(sheet)?;
        if self
            .arrays
            .iter()
            .any(|(at, range)| *at == sheet && range.contains(cell.address))
        {
            return Err(unsupported("A cell of an array formula's range"));
        }
        let value = match &cell.value {
            CellValue::Annotated(annotated) => annotated.value.unannotated(),
            value => value,
        };
        let (literal, expression) = match value {
            CellValue::Formula(formula) => match formula.formula_type() {
                FormulaType::Normal | FormulaType::Shared { .. } => {
                    (LiteralValue::Empty, Some(Some(formula.expression().into())))
                }
                FormulaType::Array => return Err(unsupported("An array formula")),
                FormulaType::DataTable => (LiteralValue::Empty, Some(None)),
            },
            value => (literal(value)?.unwrap_or(LiteralValue::Empty), None),
        };
        let key = (sheet, cell.address);
        let (row, column) = position(cell.address);
        // A formula the engine rejects then leaves no old formula behind.
        self.calculation
            .engine
            .set_value(&name, row, column, literal)
            .map_err(failure)?;
        self.formulas.remove(&key);
        self.results.remove(&key);
        if let Some(expression) = expression {
            let mut pending = Pending {
                sheet,
                address: cell.address,
                expression,
                array: None,
                accepted: false,
            };
            pending.accepted = self.calculation.accept(&pending);
            self.formulas.insert(key, pending);
        }
        Ok(())
    }

    /// Clear the value or formula of a cell of the sheet at this position.
    ///
    /// # Errors
    ///
    /// As [`set_cell`](Self::set_cell).
    pub fn clear_cell(&mut self, sheet: usize, address: CellAddress) -> Result<()> {
        self.set_cell(
            sheet,
            &Cell {
                address,
                value: CellValue::Empty,
                style: StyleId::new(0),
            },
        )
    }

    /// Calculate the formulas the edits since the last calculation affect,
    /// and call `result` as [`Calculation::run`] does, for each formula or
    /// array-filled cell whose result changed and each new formula, in row
    /// order by sheet.
    pub fn recalculate(
        &mut self,
        mut result: impl FnMut(usize, CellAddress, Option<CellValue>) -> Result<()>,
    ) -> Result<()> {
        self.calculation.engine.evaluate_all().map_err(failure)?;
        let mut changed = Vec::new();
        for formula in self.formulas.values() {
            for (address, value) in self.calculation.results(formula)? {
                let key = (formula.sheet, address);
                if self.results.get(&key) != Some(&value) {
                    changed.push((key, value));
                }
            }
        }
        changed
            .sort_by_key(|((sheet, address), _)| (*sheet, address.row.get(), address.column.get()));
        for (key, value) in changed {
            result(key.0, key.1, value.clone())?;
            self.results.insert(key, value);
        }
        Ok(())
    }
}

fn unsupported(what: &str) -> Error {
    Error::new(
        ErrorKind::Unsupported,
        format!("{what} cannot be edited in a calculation session"),
    )
}

/// One-based engine coordinates.
fn position(address: CellAddress) -> (u32, u32) {
    (address.row.get() + 1, address.column.get() + 1)
}

/// Calculate every formula of `book` and store each result as the formula's
/// cached value; a formula without a result loses its old cached value.
/// `threads` limits the engine's threads; 1 calculates on the calling thread.
/// Circular references are calculated iteratively when the workbook's
/// calculation properties turn iteration on.
pub fn calculate(book: &mut Workbook, threads: usize) -> Result<CalcStats> {
    let iteration = book
        .features()
        .and_then(|features| features.calculation.as_ref())
        .and_then(Iteration::from_calc_properties);
    calculate_with(book, &CalcOptions::new(threads).with_iteration(iteration))
}

/// Calculate every formula of `book` with these options, ignoring the
/// workbook's own calculation properties, and store the results as in
/// [`calculate`].
pub fn calculate_with(book: &mut Workbook, options: &CalcOptions) -> Result<CalcStats> {
    let mut calculation = Calculation::with_options(book.epoch(), options);
    let ids: Vec<SheetId> = book.sheets().map(|(id, _)| id).collect();
    for (id, sheet) in book.sheets() {
        let position = calculation.add_sheet(sheet.name())?;
        debug_assert_eq!(ids[position], id);
        for cell in sheet.cells() {
            calculation.add_cell(position, cell)?;
        }
        for table in sheet
            .features()
            .map_or(&[][..], |features| &features.tables)
        {
            calculation.add_table(position, table)?;
        }
    }
    for name in book
        .features()
        .map_or(&[][..], |features| &features.defined_names)
    {
        calculation.add_name(name);
    }
    let mut results = Vec::new();
    calculation.run(|sheet, address, value| {
        results.push((sheet, address, value));
        Ok(())
    })?;
    let mut stats = CalcStats::default();
    for (position, address, value) in results {
        let mut cell = book
            .sheet(ids[position])?
            .get(address)
            .cloned()
            .unwrap_or(Cell {
                address,
                value: CellValue::Empty,
                style: StyleId::new(0),
            });
        let formula = match &mut cell.value {
            CellValue::Formula(formula) => formula,
            CellValue::Annotated(annotated) => match annotated.value.unannotated_mut() {
                CellValue::Formula(formula) => formula,
                _ => continue,
            },
            // A cell an array formula fills.
            _ => {
                cell.value = value.unwrap_or(CellValue::Empty);
                book.sheet_mut(ids[position])?.set(cell)?;
                continue;
            }
        };
        if value.is_some() {
            stats.calculated += 1;
        } else {
            stats.skipped += 1;
        }
        formula.set_cached(value)?;
        book.sheet_mut(ids[position])?.set(cell)?;
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crabxl_core::{
        FormulaAnnotations, FormulaMetadata, FormulaReference, WorkbookFeatures, WorkbookLimits,
    };

    fn set(book: &mut Workbook, id: SheetId, address: &str, value: CellValue) {
        let address: CellAddress = address.parse().unwrap();
        book.sheet_mut(id)
            .unwrap()
            .set(Cell {
                address,
                value,
                style: StyleId::new(0),
            })
            .unwrap();
    }

    fn formula(expression: &str) -> CellValue {
        CellValue::Formula(Box::new(Formula::new(expression, None).unwrap()))
    }

    fn cache(book: &Workbook, id: SheetId, address: &str) -> Option<CellValue> {
        let address: CellAddress = address.parse().unwrap();
        let sheet = book.sheet(id).unwrap();
        let cell = sheet.cells().find(|cell| cell.address == address).unwrap();
        match &cell.value {
            CellValue::Formula(formula) => formula.cached().cloned(),
            _ => None,
        }
    }

    #[test]
    fn formulas_get_their_results_as_cached_values() {
        let mut book = Workbook::new(WorkbookLimits::default()).unwrap();
        let data = book.create_sheet("Data").unwrap();
        let sums = book.create_sheet("Sums").unwrap();
        set(&mut book, data, "A1", CellValue::Integer(2));
        set(&mut book, data, "A2", CellValue::Number(3.5));
        set(&mut book, data, "B1", CellValue::text("x"));
        set(&mut book, sums, "A1", formula("=SUM(Data!A1:A2)"));
        set(&mut book, sums, "A2", formula("A1*2"));
        set(&mut book, sums, "A3", formula("Data!B1&\"y\""));
        set(&mut book, sums, "A4", formula("1/0"));
        set(&mut book, sums, "A5", formula("Data!C1"));

        let stats = calculate(&mut book, 1).unwrap();

        assert_eq!(
            stats,
            CalcStats {
                calculated: 5,
                skipped: 0
            }
        );
        assert_eq!(cache(&book, sums, "A1"), Some(CellValue::Number(5.5)));
        assert_eq!(cache(&book, sums, "A2"), Some(CellValue::Number(11.0)));
        assert_eq!(cache(&book, sums, "A3"), Some(CellValue::text("xy")));
        assert_eq!(
            cache(&book, sums, "A4"),
            Some(CellValue::Error(Box::new(CellError::new("#DIV/0!"))))
        );
        assert_eq!(cache(&book, sums, "A5"), Some(CellValue::Number(0.0)));
    }

    fn calc_properties(attributes: &[(&str, &str)]) -> XmlElement {
        let mut properties = XmlElement::new("calcPr");
        for (name, value) in attributes {
            properties.set_attribute(*name, *value);
        }
        properties
    }

    /// A1 = B1/2 + 1 and B1 = A1 meet at 2.
    fn circular_book() -> (Workbook, SheetId) {
        let mut book = Workbook::new(WorkbookLimits::default()).unwrap();
        let id = book.create_sheet("Loop").unwrap();
        set(&mut book, id, "A1", formula("B1/2+1"));
        set(&mut book, id, "B1", formula("A1"));
        set(&mut book, id, "C1", formula("C1+1"));
        set(&mut book, id, "D1", formula("A1*10"));
        (book, id)
    }

    fn number(value: Option<CellValue>) -> f64 {
        match value {
            Some(CellValue::Number(number)) => number,
            other => panic!("not a number: {other:?}"),
        }
    }

    #[test]
    fn circular_references_have_no_result_without_iteration() {
        let (mut book, id) = circular_book();
        calculate(&mut book, 1).unwrap();
        assert_eq!(cache(&book, id, "A1"), None);
        assert_eq!(cache(&book, id, "C1"), None);
    }

    #[test]
    fn a_self_reference_leaves_its_dependents_calculated() {
        let (mut book, id) = circular_book();
        set(&mut book, id, "E1", formula("C1*2+1"));
        calculate(&mut book, 1).unwrap();
        assert_eq!(cache(&book, id, "E1"), Some(CellValue::Number(1.0)));
    }

    #[test]
    fn an_external_reference_leaves_other_formulas_calculated() {
        let mut book = Workbook::new(WorkbookLimits::default()).unwrap();
        let id = book.create_sheet("Links").unwrap();
        set(&mut book, id, "A1", formula("[1]Sheet1!A1+1"));
        set(&mut book, id, "B1", formula("2+3"));
        calculate(&mut book, 1).unwrap();
        assert_eq!(cache(&book, id, "B1"), Some(CellValue::Number(5.0)));
    }

    #[test]
    fn iteration_converges_within_the_maximum_change() {
        let (mut book, id) = circular_book();
        let options = CalcOptions::new(1).with_iteration(Some(Iteration {
            max_iterations: 1000,
            max_change: 1e-9,
        }));
        calculate_with(&mut book, &options).unwrap();
        assert!((number(cache(&book, id, "A1")) - 2.0).abs() < 1e-6);
        assert!((number(cache(&book, id, "B1")) - 2.0).abs() < 1e-6);
        // A formula that depends on the loop sees its final result.
        assert!((number(cache(&book, id, "D1")) - 20.0).abs() < 1e-5);
    }

    #[test]
    fn iteration_stops_after_the_maximum_passes() {
        let (mut book, id) = circular_book();
        let options = CalcOptions::new(1).with_iteration(Some(Iteration {
            max_iterations: 7,
            max_change: 0.0,
        }));
        calculate_with(&mut book, &options).unwrap();
        // C1 = C1 + 1 adds 1 per pass.
        assert_eq!(number(cache(&book, id, "C1")), 7.0);
    }

    #[test]
    fn workbook_calculation_properties_turn_iteration_on() {
        let (mut book, id) = circular_book();
        book.set_features(Some(WorkbookFeatures {
            calculation: Some(calc_properties(&[("iterate", "1"), ("iterateCount", "3")])),
            ..WorkbookFeatures::default()
        }));
        calculate(&mut book, 2).unwrap();
        assert_eq!(number(cache(&book, id, "C1")), 3.0);
    }

    #[test]
    fn iteration_reads_calc_properties_with_excel_defaults() {
        assert_eq!(
            Iteration::from_calc_properties(&calc_properties(&[("iterateCount", "5")])),
            None
        );
        assert_eq!(
            Iteration::from_calc_properties(&calc_properties(&[("iterate", "0")])),
            None
        );
        assert_eq!(
            Iteration::from_calc_properties(&calc_properties(&[("iterate", "true")])),
            Some(Iteration::default())
        );
        assert_eq!(
            Iteration::from_calc_properties(&calc_properties(&[
                ("iterate", "1"),
                ("iterateCount", "250"),
                ("iterateDelta", "1E-4"),
            ])),
            Some(Iteration {
                max_iterations: 250,
                max_change: 1e-4
            })
        );
        assert_eq!(
            Iteration::from_calc_properties(&calc_properties(&[
                ("iterate", "1"),
                ("iterateCount", "-1"),
                ("iterateDelta", "x"),
            ])),
            Some(Iteration::default())
        );
    }

    #[test]
    fn invalid_limits_are_clamped_rather_than_rejected() {
        let (mut book, id) = circular_book();
        let options = CalcOptions::new(1).with_iteration(Some(Iteration {
            max_iterations: 0,
            max_change: f64::NAN,
        }));
        calculate_with(&mut book, &options).unwrap();
        assert_eq!(number(cache(&book, id, "C1")), 1.0);
    }

    #[test]
    fn iteration_writes_calc_properties_and_keeps_other_attributes() {
        let mut properties = calc_properties(&[("calcId", "191029"), ("iterateCount", "9")]);
        let iteration = Iteration {
            max_iterations: 50,
            max_change: 0.5,
        };
        Iteration::apply_to(Some(iteration), &mut properties);
        assert_eq!(properties.attribute("calcId"), Some("191029"));
        assert_eq!(
            Iteration::from_calc_properties(&properties),
            Some(iteration)
        );
        Iteration::apply_to(None, &mut properties);
        assert_eq!(properties.attributes.len(), 1);
        assert_eq!(Iteration::from_calc_properties(&properties), None);
    }

    fn array(expression: &str, range: &str) -> CellValue {
        let metadata = FormulaMetadata {
            kind: FormulaType::Array,
            reference: Some(FormulaReference::from_xml(range).unwrap()),
            ..FormulaMetadata::default()
        };
        CellValue::Formula(Box::new(
            Formula::with_metadata(expression, None, metadata).unwrap(),
        ))
    }

    fn value(book: &Workbook, id: SheetId, address: &str) -> Option<CellValue> {
        let address: CellAddress = address.parse().unwrap();
        book.sheet(id)
            .unwrap()
            .get(address)
            .map(|cell| cell.value.clone())
    }

    fn error(code: &str) -> CellValue {
        CellValue::Error(Box::new(CellError::new(code)))
    }

    #[test]
    fn array_formulas_fill_their_range_and_feed_dependents() {
        let mut book = Workbook::new(WorkbookLimits::default()).unwrap();
        let id = book.create_sheet("Arrays").unwrap();
        for row in 1..=3 {
            set(&mut book, id, &format!("B{row}"), CellValue::Integer(row));
            set(&mut book, id, &format!("C{row}"), CellValue::Integer(10));
        }
        set(&mut book, id, "A1", array("B1:B3*2", "A1:A3"));
        // Stale results, which the calculation replaces.
        set(&mut book, id, "A2", CellValue::Integer(99));
        set(&mut book, id, "A3", CellValue::Integer(99));
        set(&mut book, id, "D1", formula("SUM(A1:A3)"));
        // A single-cell array formula that sums products.
        set(&mut book, id, "E1", array("SUM(B1:B3*C1:C3)", "E1"));
        // A range larger than the result gets #N/A in the extra cells.
        set(&mut book, id, "F1", array("B1:B2", "F1:F3"));
        // A scalar fills the whole range.
        set(&mut book, id, "G1", array("7", "G1:H2"));

        let stats = calculate(&mut book, 1).unwrap();

        assert_eq!((stats.calculated, stats.skipped), (5, 0));
        assert_eq!(cache(&book, id, "A1"), Some(CellValue::Number(2.0)));
        assert_eq!(value(&book, id, "A2"), Some(CellValue::Number(4.0)));
        assert_eq!(value(&book, id, "A3"), Some(CellValue::Number(6.0)));
        assert_eq!(cache(&book, id, "D1"), Some(CellValue::Number(12.0)));
        assert_eq!(cache(&book, id, "E1"), Some(CellValue::Number(60.0)));
        assert_eq!(cache(&book, id, "F1"), Some(CellValue::Number(1.0)));
        assert_eq!(value(&book, id, "F2"), Some(CellValue::Number(2.0)));
        assert_eq!(value(&book, id, "F3"), Some(error("#N/A")));
        assert_eq!(cache(&book, id, "G1"), Some(CellValue::Number(7.0)));
        for address in ["G2", "H1", "H2"] {
            assert_eq!(value(&book, id, address), Some(CellValue::Number(7.0)));
        }
    }

    #[test]
    fn a_single_cell_array_formula_keeps_its_top_left_value() {
        let mut book = Workbook::new(WorkbookLimits::default()).unwrap();
        let id = book.create_sheet("Arrays").unwrap();
        set(&mut book, id, "A1", array("ROW(1:3)", "A1"));
        set(&mut book, id, "B1", formula("SUM(A1:A3)"));
        calculate(&mut book, 1).unwrap();
        // A legacy array formula does not spill over its neighbours.
        assert_eq!(cache(&book, id, "A1"), Some(CellValue::Number(1.0)));
        assert_eq!(value(&book, id, "A2"), None);
        assert_eq!(cache(&book, id, "B1"), Some(CellValue::Number(1.0)));
    }

    #[test]
    fn dynamic_array_formulas_are_not_calculated_yet() {
        let mut book = Workbook::new(WorkbookLimits::default()).unwrap();
        let id = book.create_sheet("Arrays").unwrap();
        let metadata = FormulaMetadata {
            kind: FormulaType::Array,
            reference: Some(FormulaReference::from_xml("A1:A2").unwrap()),
            annotations: Some(Box::new(FormulaAnnotations {
                cell_metadata: Some("1".into()),
                value_metadata: None,
            })),
            ..FormulaMetadata::default()
        };
        let dynamic = Formula::with_metadata("SEQUENCE(2)", None, metadata).unwrap();
        set(&mut book, id, "A1", CellValue::Formula(Box::new(dynamic)));
        set(&mut book, id, "A2", CellValue::Integer(2));
        let stats = calculate(&mut book, 1).unwrap();
        assert_eq!((stats.calculated, stats.skipped), (0, 1));
        assert_eq!(value(&book, id, "A2"), Some(CellValue::Integer(2)));
    }

    #[test]
    fn a_session_calculates_only_what_edits_affect() {
        let mut calculation = Calculation::new(DateEpoch::Windows1900, 1);
        let sheet = calculation.add_sheet("Sheet1").unwrap();
        for (at, value) in [
            ("A1", CellValue::Integer(1)),
            ("A2", formula("A1+1")),
            ("A3", formula("A2+1")),
            ("B1", CellValue::Integer(1)),
            ("B2", formula("B1+1")),
            ("B3", formula("B2+1")),
            ("B4", formula("B3+1")),
        ] {
            let address = at.parse().unwrap();
            let cell = Cell {
                address,
                value,
                style: StyleId::new(0),
            };
            calculation.add_cell(sheet, &cell).unwrap();
        }
        let mut session = calculation.into_session(|_, _, _| Ok(())).unwrap();
        let edit = Cell {
            address: "A1".parse().unwrap(),
            value: CellValue::Integer(5),
            style: StyleId::new(0),
        };
        session.set_cell(sheet, &edit).unwrap();
        let evaluated = session.calculation.engine.evaluate_all().unwrap();
        assert_eq!(evaluated.computed_vertices, 2);
    }
}
