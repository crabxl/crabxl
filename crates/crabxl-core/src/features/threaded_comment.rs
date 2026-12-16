//! Excel 365 threaded comments and workbook person directory (`xl/persons/person.xml`
//! and `xl/threadedComments/threadedComment*.xml`).

use crate::CellAddress;

/// An author entry in `xl/persons/person.xml`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    /// Stable person GUID, e.g. `{33333333-3333-3333-3333-333333333333}`.
    pub id: Box<str>,
    /// Human-readable display name shown in Excel.
    pub display_name: Box<str>,
    /// Optional user identifier (such as an email address or account ID).
    pub user_id: Option<Box<str>>,
    /// Optional identity provider name (such as `"None"` or `"AD"`).
    pub provider_id: Option<Box<str>>,
    /// Raw `<extLst>` of `<person>`, preserved unchanged across saves.
    pub ext_list: Option<Box<str>>,
}

impl Person {
    /// Construct a person entry with required `id` and `display_name`.
    #[must_use]
    pub fn new(id: impl Into<Box<str>>, display_name: impl Into<Box<str>>) -> Self {
        Self {
            id: id.into(),
            display_name: display_name.into(),
            user_id: None,
            provider_id: None,
            ext_list: None,
        }
    }

    /// Approximate owned heap bytes, used for memory accounting.
    #[must_use]
    pub fn heap_bytes(&self) -> usize {
        self.id.len()
            + self.display_name.len()
            + self.user_id.as_ref().map_or(0, |s| s.len())
            + self.provider_id.as_ref().map_or(0, |s| s.len())
            + self.ext_list.as_ref().map_or(0, |s| s.len())
    }
}

/// An `@mention` span inside a [`ThreadedComment`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommentMention {
    /// GUID of the mentioned [`Person`].
    pub mention_person_id: Box<str>,
    /// Unique GUID of this mention instance.
    pub mention_id: Box<str>,
    /// Zero-based UTF-16/character start index in the comment text.
    pub start_index: u32,
    /// Length of the mention span in the comment text.
    pub length: u32,
}

impl CommentMention {
    /// Approximate owned heap bytes, used for memory accounting.
    #[must_use]
    pub fn heap_bytes(&self) -> usize {
        self.mention_person_id.len() + self.mention_id.len()
    }
}

/// A single Excel 365 threaded comment or reply attached to a worksheet cell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadedComment {
    /// Cell the comment thread is anchored to.
    pub address: CellAddress,
    /// Unique GUID of this comment entry.
    pub id: Box<str>,
    /// GUID of the author in `xl/persons/person.xml`.
    pub person_id: Box<str>,
    /// Plain text body of the comment (`<text>`).
    pub text: Box<str>,
    /// Optional ISO-8601 timestamp (`dT` attribute).
    pub timestamp: Option<Box<str>>,
    /// Optional parent comment GUID (`parentId` attribute) for replies.
    pub parent_id: Option<Box<str>>,
    /// Optional resolved flag (`done` attribute) on the thread root.
    pub done: Option<bool>,
    /// Optional `@mention` spans (`<mentions>`).
    pub mentions: Vec<CommentMention>,
    /// Raw `<extLst>` of `<threadedComment>`, preserved unchanged across saves.
    pub ext_list: Option<Box<str>>,
}

impl ThreadedComment {
    /// Construct a threaded comment anchored to `address`.
    #[must_use]
    pub fn new(
        address: CellAddress,
        id: impl Into<Box<str>>,
        person_id: impl Into<Box<str>>,
        text: impl Into<Box<str>>,
    ) -> Self {
        Self {
            address,
            id: id.into(),
            person_id: person_id.into(),
            text: text.into(),
            timestamp: None,
            parent_id: None,
            done: None,
            mentions: Vec::new(),
            ext_list: None,
        }
    }

    /// Approximate owned heap bytes, used for memory accounting.
    #[must_use]
    pub fn heap_bytes(&self) -> usize {
        self.id.len()
            + self.person_id.len()
            + self.text.len()
            + self.timestamp.as_ref().map_or(0, |s| s.len())
            + self.parent_id.as_ref().map_or(0, |s| s.len())
            + self
                .mentions
                .iter()
                .map(|m| size_of::<CommentMention>() + m.heap_bytes())
                .sum::<usize>()
            + self.ext_list.as_ref().map_or(0, |s| s.len())
    }
}
