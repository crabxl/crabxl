//! Runtime-independent spreadsheet values, coordinates, errors, and limits.

mod address;
mod cell_store;
mod cell_type;
pub use cell_type::CellStorageType;
mod date;
mod error;
mod formula;
mod formula_metadata;
mod hyperlink;
mod iso_date;
mod limits;
mod memory;
mod row;
mod scalar;
mod shared_formula_index;
mod style;

pub use address::{CellAddress, ColumnIndex, MAX_COLUMNS, MAX_ROWS, RowIndex};
pub use date::{DateEpoch, DateKind, ExcelDateTime};
pub use error::{Error, ErrorKind, Result};
pub use formula::Formula;
pub use formula_metadata::{
    DataTableOptions, FormulaAnnotations, FormulaFlag, FormulaFlags, FormulaMetadata, FormulaRange,
    FormulaReference, FormulaType,
};
pub use hyperlink::{Hyperlink, Hyperlinks};
pub use iso_date::parse_iso8601;
pub use limits::ResourceLimits;
pub use memory::{
    AccessPattern, AutoMemory, DecisionReason, MemoryAllowance, MemoryPolicy, MemorySource,
    ReadDecision, ReadMode,
};
pub use row::{
    Cell, CellMetadataReadPolicy, CellValue, DateReadPolicy, FormulaReadPolicy, ReadOptions, Row,
    RowBatch, SheetData, TemporalKindPolicy,
};
pub use scalar::{CellError, CellText, ExactDecimal, ExactInteger, StyleInteger};
pub use style::{CellStyle, Font, StyleComponent, StyleId};

mod dimensions;
pub use dimensions::{ColumnDimension, RowDimension, SheetDimensions};
mod merged_cells;
pub use merged_cells::{MergedCellRange, MergedRangeIter, MergedRanges};

mod worksheet;
pub use worksheet::{CellRange, EditLimits, SheetVisibility, Worksheet};
mod range;
pub use range::WorksheetRange;
mod sheet_selection;
pub use sheet_selection::{ActiveViewSelection, normalize_active_view, resolve_sheet_index};

mod references;
mod style_builders;
pub use references::{Axis, RangeUpdate, SheetEdit, StructuralEdit};
mod translate;
pub use translate::{formula_position, translate_axis, translate_expression};
mod tokenizer;
pub use tokenizer::{
    FormulaScan, FormulaToken, TokenKind, TokenSubtype, classify_formula_operand,
    formula_scientific_prefix, scan_formula_fragment, tokenize_formula,
};

mod workbook;
pub use workbook::{
    OwnedWorksheets, SheetId, Workbook, WorkbookLimits, WorkbookParts, WorksheetEditor,
};

mod rich_text;
pub use rich_text::{
    ArgbLiteral, Color, ColorKind, FontScheme, PhoneticProperties, PhoneticRun, RichText,
    RichTextRun, RunFont, TextVerticalAlignment, Underline,
};

mod style_components;
pub use style_components::{
    Alignment, Border, BorderLine, BorderSide, Fill, FillPattern, GradientFill, GradientKind,
    GradientStop, HorizontalAlignment, PatternFill, Protection, VerticalAlignment,
};

mod style_catalog;
pub use style_catalog::{
    CellFormat, NamedStyle, NamedStyleOptions, NumberFormat, StyleCatalog, StyleView,
};

mod number_formats;
pub use number_formats::{
    BUILTIN_NUMBER_FORMATS, builtin_number_format, builtin_number_format_id,
    classify_number_format, classify_temporal_format,
};

mod style_hash;
mod style_validation;

mod style_registry;
pub use style_registry::{StyleLimits, StyleRegistry, TemporalStyleIds};

mod theme;
mod theme_resolution;
pub use theme::{
    Theme, ThemeCatalog, ThemeColor, ThemeFontCollection, ThemeScriptFont, ThemeTypeface,
};

mod style_extras;
pub use style_components::TableStyleRegion;
pub use style_extras::{DifferentialStyle, TableStyle, TableStyleCatalog, TableStyleElement};

pub use shared_formula_index::SharedFormulaIndex;

mod worksheet_view;
pub use worksheet_view::{
    Pane, PanePosition, PaneState, Selection, SheetView, SheetViews, ViewMode,
};

pub mod features;
pub use features::{SheetFeatures, WorkbookFeatures};
mod printing;
pub use printing::{
    ElementAttributes, PageBreak, PageMargins, PageOrder, PageOrientation, PageSetup,
    PaperDimension, PrintOptions, PrintSettings, PrintSettingsChange, PrintedComments,
    PrintedErrors, SheetProperties,
};

pub mod drawing;
pub use drawing::{DrawingAnchor, DrawingEditAs, DrawingExtent, DrawingMarker, Image, ImageFormat};

pub use drawing::{Chart, ChartKind, PartGraph, Shape, XmlContent, XmlElement};

mod binary;
pub use binary::{BinaryPayload, BinaryReader};

pub use row::AnnotatedValue;
