// SPDX-License-Identifier: MIT
// Style component/index composition adapted from umya-spreadsheet,
// Copyright (c) 2020 MathNya. IDs and budgets use shared CrabXL models.
use crate::{Alignment, Border, Color, Fill, Font, Protection, StyleId};
/// A declared number-format code without dense allocation from its numeric ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NumberFormat {
    id: u32,
    code: Box<str>,
    date_kind: Option<crate::DateKind>,
}
impl NumberFormat {
    /// Retain the literal code and its allocation-free canonical classification.
    pub fn new(id: u32, code: impl Into<Box<str>>) -> Self {
        let code = code.into();
        let date_kind = crate::classify_number_format(&code);
        Self {
            id,
            code,
            date_kind,
        }
    }
    /// Source identity, including custom declarations overriding built-ins.
    pub fn id(&self) -> u32 {
        self.id
    }
    /// Borrow the original format spelling.
    pub fn code(&self) -> &str {
        &self.code
    }
    /// Cached date/duration classification of the literal code.
    pub fn date_kind(&self) -> Option<crate::DateKind> {
        self.date_kind
    }
    /// Replace the code while keeping its classification consistent.
    pub fn set_code(&mut self, code: impl Into<Box<str>>) {
        let code = code.into();
        self.date_kind = crate::classify_number_format(&code);
        self.code = code;
    }
}
/// A format record referring to workbook component tables.
#[derive(Clone, Debug, Default, PartialEq, Hash)]
pub struct CellFormat {
    /// Number-format identity, default zero.
    pub number_format_id: u32,
    /// Font table index.
    pub font_id: u32,
    /// Fill table index.
    pub fill_id: u32,
    /// Border table index.
    pub border_id: u32,
    /// Optional base-style format index.
    pub base_format_id: Option<u32>,
    /// Apply number formatting.
    pub apply_number_format: Option<bool>,
    /// Apply font formatting.
    pub apply_font: Option<bool>,
    /// Apply fill formatting.
    pub apply_fill: Option<bool>,
    /// Apply border formatting.
    pub apply_border: Option<bool>,
    /// Apply alignment formatting.
    pub apply_alignment: Option<bool>,
    /// Apply protection formatting.
    pub apply_protection: Option<bool>,
    /// Quoted literal prefix indicator.
    pub quote_prefix: Option<bool>,
    /// Pivot button indicator.
    pub pivot_button: Option<bool>,
    /// Optional alignment; no inherited/default values are installed here.
    pub alignment: Option<Box<Alignment>>,
    /// Optional cell protection.
    pub protection: Option<Protection>,
    /// The original record contains an extension not modeled by this checkpoint.
    pub unmodeled_extensions: bool,
}
impl CellFormat {
    /// Retained heap payload of this record.
    pub fn heap_bytes(&self) -> usize {
        self.alignment
            .as_ref()
            .map_or(0, |_| size_of::<Alignment>())
    }
}
/// Named-style metadata retaining its base-format identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedStyle {
    /// Display name.
    pub name: Box<str>,
    /// Base-format table index.
    pub base_format_id: u32,
    /// Optional built-in identity.
    pub builtin_id: Option<u32>,
    /// Optional custom built-in indicator.
    pub custom_builtin: Option<bool>,
    /// Optional hidden flag.
    pub hidden: Option<bool>,
    /// Optional outline level.
    pub outline_level: Option<u32>,
}
/// Optional metadata for a newly registered named appearance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NamedStyleOptions {
    /// Built-in identity, if applicable.
    pub builtin_id: Option<u32>,
    /// Explicit custom-built-in indicator.
    pub custom_builtin: Option<bool>,
    /// Hide the name in spreadsheet application galleries.
    pub hidden: Option<bool>,
    /// Optional outline level retained independently of application defaults.
    pub outline_level: Option<u32>,
}
/// Borrowed appearance components for an existing cell-format identity.
/// Source application/base-style flags remain accessible through format.
/// This view installs no inferred defaults or locale-specific format codes.
#[derive(Clone, Copy, Debug)]
pub struct StyleView<'a> {
    /// Original format record, including flags and table identities.
    pub format: &'a CellFormat,
    /// Declared or portable built-in number format, absent for an unknown ID.
    pub number_format: Option<&'a str>,
    /// Shared font component.
    pub font: &'a Font,
    /// Shared fill component.
    pub fill: &'a Fill,
    /// Shared border component.
    pub border: &'a Border,
    /// Explicit alignment component, retaining source absence.
    pub alignment: Option<&'a Alignment>,
    /// Explicit protection overrides.
    pub protection: Option<&'a Protection>,
}
/// Shared imported style catalog. Original indices remain stable; declarations
/// never reserve from an advertised count. Number-format classification is cached
/// by canonical records; format codecs build bounded indexed cell lookups.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StyleCatalog {
    /// Declared number formats sorted by identity after validated import.
    pub number_formats: Vec<NumberFormat>,
    /// Font components shared with rich-text overrides.
    pub fonts: Vec<Font>,
    /// Pattern/gradient components.
    pub fills: Vec<Fill>,
    /// Complete border components.
    pub borders: Vec<Border>,
    /// Base formats used by named styles.
    pub base_formats: Vec<CellFormat>,
    /// Cell formats indexed by StyleId.
    pub cell_formats: Vec<CellFormat>,
    /// Named style metadata.
    pub named_styles: Vec<NamedStyle>,
    /// Explicit indexed ARGB palette; an absent palette is not resolved here.
    pub indexed_colors: Vec<crate::ArgbLiteral>,
    /// Explicit recently-used color identities.
    pub recent_colors: Vec<Color>,
    /// Source-ordered sparse differential formats, indexed by table/rule references.
    pub differential_styles: Vec<crate::DifferentialStyle>,
    /// Optional explicit table/pivot style defaults and named definitions.
    pub table_styles: Option<Box<crate::TableStyleCatalog>>,
    /// Raw `<extLst>` of `<styleSheet>`, kept unchanged so saves do not drop it.
    pub ext_list: Option<Box<str>>,
    /// Known staged/unknown root sections retained by the original package,
    /// not silently represented as editable typed support.
    pub unmodeled_sections: Vec<Box<str>>,
}
impl StyleCatalog {
    /// Project a format into the public indexed style representation.
    /// Alignment/protection IDs follow first occurrence, with defaults at zero.
    pub fn style_array(&self, id: StyleId) -> crate::Result<[u32; 9]> {
        if self.cell_format(id).is_none() {
            return Err(crate::Error::new(
                crate::ErrorKind::InvalidData,
                "Unknown cell style identity",
            ));
        }
        let mut result = [0; 9];
        self.project_style_arrays(id.get() as usize, |array| result = array)?;
        Ok(result)
    }
    /// Project the indexed metadata in one pass for explicit collection access.
    pub fn style_arrays(&self) -> crate::Result<Vec<[u32; 9]>> {
        let mut result = Vec::new();
        result
            .try_reserve_exact(self.cell_formats.len())
            .map_err(|e| {
                crate::Error::caused_by(
                    crate::ErrorKind::MemoryBudgetExceeded,
                    "Cannot project style identities",
                    e,
                )
            })?;
        self.project_style_arrays(self.cell_formats.len().saturating_sub(1), |array| {
            result.push(array)
        })?;
        Ok(result)
    }
    fn project_style_arrays(
        &self,
        end: usize,
        mut emit: impl FnMut([u32; 9]),
    ) -> crate::Result<()> {
        use std::collections::HashMap;
        let zero = |value: Option<f64>| {
            let value = value.unwrap_or(0.0);
            if value == 0.0 { 0 } else { value.to_bits() }
        };
        let alignment_key = |value: &Alignment| {
            (
                value.horizontal,
                value.vertical,
                value.rotation.unwrap_or(0),
                value.wrap_text,
                value.shrink_to_fit,
                zero(value.indent),
                zero(value.relative_indent),
                value.justify_last_line,
                zero(value.reading_order),
            )
        };
        let mut alignments = HashMap::new();
        let mut protections = HashMap::new();
        let mut numbers = HashMap::new();
        let allocation = || {
            crate::Error::new(
                crate::ErrorKind::MemoryBudgetExceeded,
                "Cannot project style identities",
            )
        };
        let count = end + 2;
        alignments.try_reserve(count).map_err(|_| allocation())?;
        protections
            .try_reserve(count.min(4))
            .map_err(|_| allocation())?;
        numbers.try_reserve(count).map_err(|_| allocation())?;
        alignments.insert(alignment_key(&Alignment::default()), 0);
        protections.insert((true, false), 0);
        for format in self.cell_formats.iter().take(end + 1) {
            let mut result = [
                format.font_id,
                format.fill_id,
                format.border_id,
                format.number_format_id,
                0,
                0,
                u32::from(format.pivot_button.unwrap_or(false)),
                u32::from(format.quote_prefix.unwrap_or(false)),
                format.base_format_id.unwrap_or(0),
            ];

            let alignment = format.alignment.as_deref().map_or(0, |value| {
                let next = alignments.len() as u32;
                *alignments.entry(alignment_key(value)).or_insert(next)
            });
            let protection = format.protection.as_ref().map_or(0, |value| {
                let next = protections.len() as u32;
                *protections
                    .entry((value.locked.unwrap_or(true), value.hidden.unwrap_or(false)))
                    .or_insert(next)
            });
            let number = if let Some(declared) = self
                .number_formats
                .iter()
                .find(|number| number.id() == format.number_format_id)
            {
                if let Some(builtin) = (0..164)
                    .find(|number| crate::builtin_number_format(*number) == Some(declared.code()))
                {
                    builtin
                } else {
                    let next = 164 + numbers.len() as u32;
                    *numbers.entry(declared.code()).or_insert(next)
                }
            } else {
                format.number_format_id
            };
            result[3] = number;
            result[4] = protection;
            result[5] = alignment;
            emit(result);
        }
        Ok(())
    }
    /// Borrow a cell format without cloning component payloads.
    pub fn cell_format(&self, id: StyleId) -> Option<&CellFormat> {
        self.cell_formats.get(id.get() as usize)
    }
    /// Resolve shared components without cloning names, gradients or wrappers.
    /// This does not invent base-style inheritance beyond explicit table links.
    pub fn cell_style(&self, id: StyleId) -> crate::Result<StyleView<'_>> {
        let invalid = || {
            crate::Error::new(
                crate::ErrorKind::InvalidData,
                "Cell format references a missing style component",
            )
        };
        let format = self.cell_format(id).ok_or_else(invalid)?;
        Ok(StyleView {
            format,
            number_format: self.number_format(format.number_format_id),
            font: self
                .fonts
                .get(format.font_id as usize)
                .ok_or_else(invalid)?,
            fill: self
                .fills
                .get(format.fill_id as usize)
                .ok_or_else(invalid)?,
            border: self
                .borders
                .get(format.border_id as usize)
                .ok_or_else(invalid)?,
            alignment: format.alignment.as_deref(),
            protection: format.protection.as_ref(),
        })
    }
    /// Validate component/base/custom-format links without cloning or dense IDs.
    /// Unknown extension markers remain explicit and are not interpreted here.
    pub fn validate_references(&self) -> crate::Result<()> {
        let invalid = || {
            crate::Error::new(
                crate::ErrorKind::InvalidData,
                "Style catalog contains a missing reference",
            )
        };
        for format in self.cell_formats.iter().chain(&self.base_formats) {
            self.validate_format(format)?;
        }
        if self
            .named_styles
            .iter()
            .any(|v| v.base_format_id as usize >= self.base_formats.len())
        {
            return Err(invalid());
        }
        if let Some(styles) = &self.table_styles {
            styles.validate_references(self.differential_styles.len())?;
        }
        Ok(())
    }
    /// Validate one candidate format against these existing canonical components.
    pub fn validate_format(&self, format: &CellFormat) -> crate::Result<()> {
        let invalid = || {
            crate::Error::new(
                crate::ErrorKind::InvalidData,
                "Style catalog contains a missing reference",
            )
        };
        if format.number_format_id >= 164
            && self
                .declared_number_format(format.number_format_id)
                .is_none()
        {
            return Err(invalid());
        }
        if format.font_id as usize >= self.fonts.len()
            || format.fill_id as usize >= self.fills.len()
            || format.border_id as usize >= self.borders.len()
            || format
                .base_format_id
                .is_some_and(|id| id as usize >= self.base_formats.len())
        {
            return Err(invalid());
        }
        if let Some(alignment) = &format.alignment {
            alignment.validate()?;
        }
        Ok(())
    }
    /// Borrow a declared format code; imported declarations take priority over built-ins.
    pub fn declared_number_format(&self, id: u32) -> Option<&str> {
        self.number_formats
            .binary_search_by_key(&id, |n| n.id)
            .ok()
            .map(|i| self.number_formats[i].code.as_ref())
            .or_else(|| {
                self.number_formats
                    .iter()
                    .find(|format| format.id == id)
                    .map(|format| format.code.as_ref())
            })
    }
    /// Borrow a declared or portable built-in code without per-call allocation.
    /// Unknown locale identities remain None; original numeric IDs stay intact.
    pub fn number_format(&self, id: u32) -> Option<&str> {
        self.declared_number_format(id)
            .or_else(|| crate::builtin_number_format(id))
    }
    /// Estimated retained heap including actual vector capacities and boxed payloads.
    pub fn memory_bytes(&self) -> usize {
        size_of::<Self>()
            + self.number_formats.capacity() * size_of::<NumberFormat>()
            + self
                .number_formats
                .iter()
                .map(|n| n.code.len())
                .sum::<usize>()
            + self.fonts.capacity() * size_of::<Font>()
            + self.fonts.iter().map(Font::heap_bytes).sum::<usize>()
            + self.fills.capacity() * size_of::<Fill>()
            + self.fills.iter().map(Fill::heap_bytes).sum::<usize>()
            + self.borders.capacity() * size_of::<Border>()
            + self.borders.iter().map(Border::heap_bytes).sum::<usize>()
            + self.base_formats.capacity() * size_of::<CellFormat>()
            + self
                .base_formats
                .iter()
                .map(CellFormat::heap_bytes)
                .sum::<usize>()
            + self.cell_formats.capacity() * size_of::<CellFormat>()
            + self
                .cell_formats
                .iter()
                .map(CellFormat::heap_bytes)
                .sum::<usize>()
            + self.named_styles.capacity() * size_of::<NamedStyle>()
            + self
                .named_styles
                .iter()
                .map(|s| s.name.len())
                .sum::<usize>()
            + self.indexed_colors.capacity() * size_of::<crate::ArgbLiteral>()
            + self.recent_colors.capacity() * size_of::<Color>()
            + self
                .recent_colors
                .iter()
                .map(Color::heap_bytes)
                .sum::<usize>()
            + self.differential_styles.capacity() * size_of::<crate::DifferentialStyle>()
            + self
                .differential_styles
                .iter()
                .map(crate::DifferentialStyle::heap_bytes)
                .sum::<usize>()
            + self.table_styles.as_ref().map_or(0, |v| {
                size_of::<crate::TableStyleCatalog>() + v.heap_bytes()
            })
            + self.ext_list.as_ref().map_or(0, |s| s.len())
            + self.unmodeled_sections.capacity() * size_of::<Box<str>>()
            + self
                .unmodeled_sections
                .iter()
                .map(|s| s.len())
                .sum::<usize>()
    }
}
