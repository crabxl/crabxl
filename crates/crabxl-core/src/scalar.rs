use crate::{Error, ErrorKind, Result};
use std::sync::Arc;

const INLINE_TEXT_CAPACITY: usize = 22;

#[derive(Clone, Debug)]
enum IndexedTextStorage {
    Owned(Box<str>),
    Shared(Arc<str>),
}

#[derive(Clone, Debug)]
struct IndexedText {
    value: IndexedTextStorage,
    shared_string_index: u64,
}

#[derive(Clone, Debug)]
enum TextStorage {
    Inline {
        len: u8,
        bytes: [u8; INLINE_TEXT_CAPACITY],
    },
    Owned {
        value: Box<str>,
        sst_index: u32,
    },
    Shared {
        value: Arc<str>,
        sst_index: u32,
    },
    Indexed(Box<IndexedText>),
}

/// Owned literal text. Indirection keeps common numeric cells compact, while
/// short unindexed strings live inline inside `CellText` without a second heap
/// allocation.
#[derive(Clone, Debug)]
pub struct CellText {
    value: TextStorage,
}
impl CellText {
    /// Own a string without trimming meaningful whitespace.
    pub fn new(value: impl Into<Box<str>>) -> Self {
        let boxed = value.into();
        if boxed.len() <= INLINE_TEXT_CAPACITY {
            return Self::from_str_inline(&boxed);
        }
        Self {
            value: TextStorage::Owned {
                value: boxed,
                sst_index: u32::MAX,
            },
        }
    }
    /// Own a string slice, storing short strings inline without a second heap allocation.
    pub fn from_str_inline(value: &str) -> Self {
        if value.len() <= INLINE_TEXT_CAPACITY {
            let mut bytes = [0u8; INLINE_TEXT_CAPACITY];
            bytes[..value.len()].copy_from_slice(value.as_bytes());
            return Self {
                value: TextStorage::Inline {
                    len: value.len() as u8,
                    bytes,
                },
            };
        }
        Self {
            value: TextStorage::Owned {
                value: value.into(),
                sst_index: u32::MAX,
            },
        }
    }
    /// Borrow the original text.
    #[inline]
    pub fn as_str(&self) -> &str {
        match &self.value {
            TextStorage::Inline { len, bytes } => {
                std::str::from_utf8(&bytes[..*len as usize]).unwrap_or("")
            }
            TextStorage::Owned { value, .. } => value,
            TextStorage::Shared { value, .. } => value,
            TextStorage::Indexed(indexed) => match &indexed.value {
                IndexedTextStorage::Owned(value) => value,
                IndexedTextStorage::Shared(value) => value,
            },
        }
    }
    /// Retain an immutable shared payload without copying its text. The value
    /// remains independent of the source table/cache lifetime.
    pub fn from_shared(value: Arc<str>) -> Self {
        Self {
            value: TextStorage::Shared {
                value,
                sst_index: u32::MAX,
            },
        }
    }
    /// The zero-based index in the source workbook's shared-string table, if known.
    ///
    /// This is read provenance, not part of text equality. Compare indices only
    /// within the same source workbook and text projection.
    pub fn shared_string_index(&self) -> Option<u64> {
        match &self.value {
            TextStorage::Inline { .. } => None,
            TextStorage::Owned { sst_index, .. } | TextStorage::Shared { sst_index, .. } => {
                (*sst_index != u32::MAX).then_some(u64::from(*sst_index))
            }
            TextStorage::Indexed(indexed) if indexed.shared_string_index != u64::MAX => {
                Some(indexed.shared_string_index)
            }
            TextStorage::Indexed(_) => None,
        }
    }
    /// Record the source workbook's shared-string index.
    ///
    /// The caller must supply the index of this text in the source table.
    /// `u64::MAX` is not a valid index and clears the provenance.
    pub fn set_shared_string_index(&mut self, index: u64) {
        if index == u64::MAX {
            match &mut self.value {
                TextStorage::Inline { .. } => {}
                TextStorage::Owned { sst_index, .. } | TextStorage::Shared { sst_index, .. } => {
                    *sst_index = u32::MAX;
                }
                TextStorage::Indexed(indexed) => indexed.shared_string_index = u64::MAX,
            }
            return;
        }
        if let Ok(small) = u32::try_from(index)
            && small != u32::MAX
        {
            match &mut self.value {
                TextStorage::Owned { sst_index, .. } | TextStorage::Shared { sst_index, .. } => {
                    *sst_index = small;
                    return;
                }
                TextStorage::Inline { len, bytes } => {
                    let s = std::str::from_utf8(&bytes[..*len as usize]).unwrap_or("");
                    self.value = TextStorage::Owned {
                        value: s.into(),
                        sst_index: small,
                    };
                    return;
                }
                TextStorage::Indexed(indexed) => {
                    indexed.shared_string_index = index;
                    return;
                }
            }
        }
        match &mut self.value {
            TextStorage::Indexed(indexed) => indexed.shared_string_index = index,
            slot => {
                let old = std::mem::replace(
                    slot,
                    TextStorage::Inline {
                        len: 0,
                        bytes: [0; INLINE_TEXT_CAPACITY],
                    },
                );
                let inner = match old {
                    TextStorage::Inline { len, bytes } => {
                        let s = std::str::from_utf8(&bytes[..len as usize]).unwrap_or("");
                        IndexedTextStorage::Owned(s.into())
                    }
                    TextStorage::Owned { value, .. } => IndexedTextStorage::Owned(value),
                    TextStorage::Shared { value, .. } => IndexedTextStorage::Shared(value),
                    TextStorage::Indexed(indexed) => indexed.value,
                };
                *slot = TextStorage::Indexed(Box::new(IndexedText {
                    value: inner,
                    shared_string_index: index,
                }));
            }
        }
    }
    /// Transfer directly owned text without cloning; shared text is copied into
    /// a detached box because other source/model handles may retain its payload.
    pub fn into_string(self) -> Box<str> {
        match self.value {
            TextStorage::Inline { len, bytes } => {
                let s = std::str::from_utf8(&bytes[..len as usize]).unwrap_or("");
                s.into()
            }
            TextStorage::Owned { value, .. } => value,
            TextStorage::Shared { value, .. } => value.as_ref().into(),
            TextStorage::Indexed(indexed) => match indexed.value {
                IndexedTextStorage::Owned(value) => value,
                IndexedTextStorage::Shared(value) => value.as_ref().into(),
            },
        }
    }
    /// Conservative heap charge including the CellText allocation. Shared
    /// payloads and reference-count headers are charged per alias, not deduplicated.
    pub fn memory_bytes(&self) -> usize {
        match &self.value {
            TextStorage::Inline { .. } => size_of::<Self>(),
            TextStorage::Owned { value, .. } => size_of::<Self>() + value.len(),
            TextStorage::Shared { value, .. } => {
                size_of::<Self>() + value.len() + 2 * size_of::<usize>()
            }
            TextStorage::Indexed(indexed) => {
                size_of::<Self>()
                    + size_of::<IndexedText>()
                    + match &indexed.value {
                        IndexedTextStorage::Owned(value) => value.len(),
                        IndexedTextStorage::Shared(value) => value.len() + 2 * size_of::<usize>(),
                    }
            }
        }
    }
}
impl PartialEq for CellText {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}
impl Eq for CellText {}
impl std::hash::Hash for CellText {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

/// An exact signed decimal integer exceeding the reader's i64 fast path.
///
/// The canonical decimal representation enables conversion by future adapters
/// without routing the value through floating point.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ExactInteger {
    decimal: Box<str>,
}
impl ExactInteger {
    /// Validate and canonicalize a signed ASCII decimal integer.
    pub fn parse(value: &str) -> Result<Self> {
        let negative = value.starts_with('-');
        let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "Invalid exact integer literal",
            ));
        }
        let significant = digits.trim_start_matches('0');
        let canonical = if significant.is_empty() {
            "0".to_owned()
        } else if negative {
            format!("-{significant}")
        } else {
            significant.to_owned()
        };
        Ok(Self {
            decimal: canonical.into_boxed_str(),
        })
    }
    /// Borrow the canonical decimal representation.
    pub fn as_str(&self) -> &str {
        &self.decimal
    }
    /// Heap allocation including the boxed wrapper when stored in CellValue.
    pub fn memory_bytes(&self) -> usize {
        size_of::<Self>() + self.decimal.len()
    }
}

/// An exact decimal number as written in a file, kept as canonical text.
///
/// Readers produce it when a lexeme holds more precision than `f64`, or for
/// every non-integer when exact numbers are requested. Writers emit the text
/// unchanged, so no precision is lost on a round trip.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ExactDecimal {
    text: Box<str>,
}
impl ExactDecimal {
    /// Validate `[+-]digits[.digits][(e|E)[+-]digits]` with at least one
    /// digit in the mantissa. A leading `+` is removed and `e` becomes `E`.
    pub fn parse(value: &str) -> Result<Self> {
        let invalid = || Error::new(ErrorKind::InvalidData, "Invalid exact decimal literal");
        let unsigned = value.strip_prefix('+').unwrap_or(value);
        let body = unsigned.strip_prefix('-').unwrap_or(unsigned);
        let (mantissa, exponent) = match body.find(['e', 'E']) {
            Some(index) => (&body[..index], Some(&body[index + 1..])),
            None => (body, None),
        };
        let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        let digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
        if whole.len() + fraction.len() == 0 || !digits(whole) || !digits(fraction) {
            return Err(invalid());
        }
        if let Some(exponent) = exponent {
            let exponent = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
            if exponent.is_empty() || !digits(exponent) {
                return Err(invalid());
            }
        }
        Ok(Self {
            text: unsigned.replace('e', "E").into_boxed_str(),
        })
    }
    /// Borrow the canonical decimal text.
    pub fn as_str(&self) -> &str {
        &self.text
    }
    /// The nearest `f64`.
    pub fn to_f64(&self) -> f64 {
        self.text.parse().unwrap_or(f64::NAN)
    }
    /// Whether a decimal lexeme holds more precision than `f64` can keep:
    /// more than 17 significant digits after trailing fraction zeros.
    pub fn exceeds_f64(value: &str) -> bool {
        let body = value.trim_start_matches(['+', '-']);
        let mantissa = body.split(['e', 'E']).next().unwrap_or(body);
        let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        let fraction = fraction.trim_end_matches('0');
        let significant = whole
            .bytes()
            .chain(fraction.bytes())
            .skip_while(|byte| *byte == b'0')
            .count();
        let significant = if fraction.is_empty() {
            significant
                - whole
                    .bytes()
                    .rev()
                    .take_while(|byte| *byte == b'0')
                    .count()
                    .min(significant)
        } else {
            significant
        };
        significant > 17
    }
    /// Heap allocation including the boxed wrapper when stored in CellValue.
    pub fn memory_bytes(&self) -> usize {
        size_of::<Self>() + self.text.len()
    }
}

/// A literal spreadsheet error, separate from a library I/O/parser error.
/// Unknown future error tokens remain readable without losing their spelling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellError {
    code: Box<str>,
}
impl CellError {
    /// Own an error token, such as #DIV/0! or #VALUE!.
    pub fn new(code: impl Into<Box<str>>) -> Self {
        Self { code: code.into() }
    }
    /// Borrow the exact error token.
    pub fn as_str(&self) -> &str {
        &self.code
    }
    /// Heap allocation including the boxed wrapper when stored in CellValue.
    pub fn memory_bytes(&self) -> usize {
        size_of::<Self>() + self.code.len()
    }
}

/// Exact style integer with an allocation-free signed i64 fast path.
/// Large decimal identities are owned and never converted through floating point.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StyleInteger(StyleIntegerRepr);
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum StyleIntegerRepr {
    Small(i64),
    Large(Box<ExactInteger>),
}
impl StyleInteger {
    /// Validate a signed ASCII decimal identity and normalize leading zeros.
    pub fn parse(value: &str) -> Result<Self> {
        if let Ok(value) = value.parse::<i64>() {
            return Ok(value.into());
        }
        let value = ExactInteger::parse(value)?;
        Ok(match value.as_str().parse::<i64>() {
            Ok(value) => value.into(),
            Err(_) => Self(StyleIntegerRepr::Large(Box::new(value))),
        })
    }
    /// Construct an allocation-free small integer.
    pub const fn from_i64(value: i64) -> Self {
        Self(StyleIntegerRepr::Small(value))
    }
    /// Return the small integer when it fits, without coercion.
    pub fn as_i64(&self) -> Option<i64> {
        match self.0 {
            StyleIntegerRepr::Small(value) => Some(value),
            StyleIntegerRepr::Large(_) => None,
        }
    }
    /// Heap payload including the rare boxed exact-integer wrapper.
    pub fn heap_bytes(&self) -> usize {
        match &self.0 {
            StyleIntegerRepr::Small(_) => 0,
            StyleIntegerRepr::Large(value) => value.memory_bytes(),
        }
    }
}
impl From<i64> for StyleInteger {
    fn from(value: i64) -> Self {
        Self::from_i64(value)
    }
}
impl std::fmt::Display for StyleInteger {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            StyleIntegerRepr::Small(value) => write!(output, "{value}"),
            StyleIntegerRepr::Large(value) => output.write_str(value.as_str()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_text_inline_and_indexed_round_trip() {
        assert_eq!(size_of::<CellText>(), 24);
        let empty = CellText::from_str_inline("");
        assert_eq!(empty.as_str(), "");
        assert_eq!(empty.memory_bytes(), size_of::<CellText>());
        assert_eq!(empty.shared_string_index(), None);

        let exact = "1234567890123456789012"; // 22 bytes
        let mut short = CellText::from_str_inline(exact);
        assert_eq!(short.as_str(), exact);
        assert_eq!(short.memory_bytes(), size_of::<CellText>());
        assert_eq!(short.clone().into_string().as_ref(), exact);

        short.set_shared_string_index(7);
        assert_eq!(short.as_str(), exact);
        assert_eq!(short.shared_string_index(), Some(7));
        short.set_shared_string_index(u64::MAX);
        assert_eq!(short.shared_string_index(), None);

        let long = CellText::from_str_inline("12345678901234567890123"); // 23 bytes
        assert_eq!(long.as_str(), "12345678901234567890123");
        assert_eq!(long.memory_bytes(), size_of::<CellText>() + 23);

        let utf8 = CellText::from_str_inline("こんにちは"); // 15 UTF-8 bytes
        assert_eq!(utf8.as_str(), "こんにちは");
        assert_eq!(utf8.memory_bytes(), size_of::<CellText>());

        let mut shared = CellText::from_shared(Arc::from("North"));
        let shared_bytes = shared.memory_bytes();
        shared.set_shared_string_index(42);
        assert_eq!(shared.shared_string_index(), Some(42));
        assert_eq!(shared.memory_bytes(), shared_bytes);
        shared.set_shared_string_index(u64::from(u32::MAX) + 5);
        assert_eq!(shared.shared_string_index(), Some(u64::from(u32::MAX) + 5));
        assert_eq!(shared.as_str(), "North");
    }
}
