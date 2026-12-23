//! XLSX package discovery and bounded scalar worksheet streaming.

mod adaptive;
mod created_spools;
#[cfg(not(target_arch = "wasm32"))]
mod direct_zip;
mod encode;
mod formula_codec;
mod package;
mod parallel_deflate;
mod pool;
pub use pool::{drop_on_worker, max_threads, set_max_threads};
mod reader;
mod spool;
mod styles;
mod writer;
mod xml;

pub use adaptive::{AdaptiveRead, ReadData};
pub use created_spools::CreatedSpools;
pub use package::resolve_relationship_targets;
pub use package::{SheetInfo, SheetKind, WorkbookReader};
pub use reader::{BorrowedValue, Rows};

pub use encode::RowCells;
pub use writer::{
    FormulaWritePolicy, NonFiniteWritePolicy, StyleWritePolicy, WorkbookWriter, WriteOptions,
    WriteStats,
};

mod editor;
pub use editor::{
    CalculationChainPolicy, EditorOptions, PartInfo, SaveOptions, SaveStats, WorkbookEditor,
};

pub use adaptive::memory_allowance;

mod strings;
pub use strings::{SharedStringOptions, SharedStringStats, SharedStringStorage};

mod hyperlinks;
pub use hyperlinks::output::{HyperlinkOutput, visit_owned_hyperlink_ids};
mod rich_text;
pub use rich_text::unprotect as unprotect_rich_text_literal;
mod rich_text_xml;
pub use rich_text_xml::{read_rich_text, write_rich_text};

mod formatting;

mod style_codec;

mod style_reader;

pub use formula_codec::SharedFormulaStats;

mod default_theme;
mod theme;
pub use theme::ThemeWritePolicy;

mod aggregate;

mod style_extras_codec;

mod worksheet_view;

mod features;
/// Convert features from and to SpreadsheetML XML, for language bindings.
pub use features::bridge as feature_xml;
mod metadata;
mod printing;

mod atomic;
pub use atomic::write_atomically;
mod loaded;
mod loss;
pub use loss::DataLossPolicy;
mod loaded_codec;
pub use loaded::{CopySheetOptions, LoadOptions, LoadedWorkbook, ReferenceUpdate};

mod dimension_codec;

mod drawing;

mod drawing_xml;

mod pivot;
pub use pivot::{PivotRecords, write_pivot_records};

mod complex;
