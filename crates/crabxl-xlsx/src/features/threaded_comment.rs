//! XML codecs for Excel 365 person directory (`xl/persons/person.xml`) and
//! worksheet threaded comments (`xl/threadedComments/threadedComment*.xml`).

use super::{invalid, read_raw};
use crate::encode::{validate_xml_text, write_attribute, write_text};
use crate::xml::{XmlStream, append_xml_text, attribute};
use crabxl_core::features::{CommentMention, Person, ThreadedComment};
use crabxl_core::{CellAddress, Result};
use quick_xml::events::{BytesStart, Event};
use std::io::{self, BufRead, Write};

/// SpreadsheetML 2018 threaded-comments namespace.
pub(crate) const THREADED_COMMENTS_NS: &str =
    "http://schemas.microsoft.com/office/spreadsheetml/2018/threadedcomments";

/// Read a `xl/persons/person.xml` part (`<personList>`).
pub(crate) fn read_persons<B: BufRead>(xml: &mut XmlStream<B>) -> Result<Vec<Person>> {
    let mut persons = Vec::new();
    let mut seen_root = false;
    loop {
        let frame = xml.next()?;
        match frame.event {
            Event::Start(e) if frame.depth == 1 => {
                if e.local_name().as_ref() != "personList" {
                    return Err(invalid("Expected <personList> root element"));
                }
                seen_root = true;
            }
            Event::Start(e) if frame.depth == 2 && e.local_name().as_ref() == "person" => {
                let open = e.into_owned();
                persons.push(read_person(xml, &open)?);
            }
            Event::Start(_) if frame.depth == 2 => {
                crate::style_codec::skip(xml, 2)?;
            }
            Event::Eof => {
                if !seen_root {
                    return Err(invalid("Empty personList part"));
                }
                return Ok(persons);
            }
            _ => {}
        }
    }
}

fn read_person<B: BufRead>(xml: &mut XmlStream<B>, start: &BytesStart<'_>) -> Result<Person> {
    let id = attribute(start, b"id")?
        .ok_or_else(|| invalid("Person missing id attribute"))?
        .into_boxed_str();
    let display_name = attribute(start, b"displayName")?
        .ok_or_else(|| invalid("Person missing displayName attribute"))?
        .into_boxed_str();
    let user_id = attribute(start, b"userId")?.map(String::into_boxed_str);
    let provider_id = attribute(start, b"providerId")?.map(String::into_boxed_str);
    let mut ext_list = None;
    loop {
        let frame = xml.next()?;
        match frame.event {
            Event::Start(e)
                if frame.depth == 3
                    && e.local_name().as_ref() == "extLst"
                    && ext_list.is_none() =>
            {
                let open = e.into_owned();
                ext_list = Some(read_raw(xml, &open, 3)?);
            }
            Event::Start(_) if frame.depth == 3 => {
                crate::style_codec::skip(xml, 3)?;
            }
            Event::End(e) if frame.depth == 1 && e.local_name().as_ref() == "person" => {
                return Ok(Person {
                    id,
                    display_name,
                    user_id,
                    provider_id,
                    ext_list,
                });
            }
            Event::Eof => return Err(invalid("Incomplete <person> element")),
            _ => {}
        }
    }
}

/// Write a `xl/persons/person.xml` part.
pub(crate) fn write_persons(out: &mut impl Write, persons: &[Person]) -> io::Result<()> {
    write!(
        out,
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><personList xmlns=\"{THREADED_COMMENTS_NS}\">"
    )?;
    for person in persons {
        validate_xml_text(&person.id).map_err(io::Error::other)?;
        validate_xml_text(&person.display_name).map_err(io::Error::other)?;
        out.write_all(b"<person")?;
        write_attribute(out, "displayName", &person.display_name)?;
        write_attribute(out, "id", &person.id)?;
        if let Some(user_id) = &person.user_id {
            validate_xml_text(user_id).map_err(io::Error::other)?;
            write_attribute(out, "userId", user_id)?;
        }
        if let Some(provider_id) = &person.provider_id {
            validate_xml_text(provider_id).map_err(io::Error::other)?;
            write_attribute(out, "providerId", provider_id)?;
        }
        if let Some(ext) = &person.ext_list {
            out.write_all(b">")?;
            out.write_all(ext.as_bytes())?;
            out.write_all(b"</person>")?;
        } else {
            out.write_all(b"/>")?;
        }
    }
    out.write_all(b"</personList>")
}

/// Read a `xl/threadedComments/threadedComment*.xml` part (`<ThreadedComments>`).
pub(crate) fn read_comments<B: BufRead>(xml: &mut XmlStream<B>) -> Result<Vec<ThreadedComment>> {
    let mut comments = Vec::new();
    let mut seen_root = false;
    loop {
        let frame = xml.next()?;
        match frame.event {
            Event::Start(e) if frame.depth == 1 => {
                if e.local_name().as_ref() != "ThreadedComments" {
                    return Err(invalid("Expected <ThreadedComments> root element"));
                }
                seen_root = true;
            }
            Event::Start(e) if frame.depth == 2 && e.local_name().as_ref() == "threadedComment" => {
                let open = e.into_owned();
                comments.push(read_comment(xml, &open)?);
            }
            Event::Start(_) if frame.depth == 2 => {
                crate::style_codec::skip(xml, 2)?;
            }
            Event::Eof => {
                if !seen_root {
                    return Err(invalid("Empty ThreadedComments part"));
                }
                return Ok(comments);
            }
            _ => {}
        }
    }
}

fn parse_bool(raw: &str) -> Result<bool> {
    match raw {
        "1" | "true" => Ok(true),
        "0" | "false" => Ok(false),
        _ => Err(invalid("Invalid boolean attribute in threadedComment")),
    }
}

fn read_comment<B: BufRead>(
    xml: &mut XmlStream<B>,
    start: &BytesStart<'_>,
) -> Result<ThreadedComment> {
    let address: CellAddress = attribute(start, b"ref")?
        .ok_or_else(|| invalid("threadedComment missing ref attribute"))?
        .parse()
        .map_err(|_| invalid("Invalid threadedComment cell reference"))?;
    let id = attribute(start, b"id")?
        .ok_or_else(|| invalid("threadedComment missing id attribute"))?
        .into_boxed_str();
    let person_id = attribute(start, b"personId")?
        .ok_or_else(|| invalid("threadedComment missing personId attribute"))?
        .into_boxed_str();
    let timestamp = attribute(start, b"dT")?.map(String::into_boxed_str);
    let parent_id = attribute(start, b"parentId")?.map(String::into_boxed_str);
    let done = match attribute(start, b"done")? {
        Some(raw) => Some(parse_bool(&raw)?),
        None => None,
    };
    let mut text = String::new();
    let mut mentions = Vec::new();
    let mut ext_list = None;
    loop {
        let frame = xml.next()?;
        match frame.event {
            Event::Start(e) if frame.depth == 3 && e.local_name().as_ref() == "text" => {
                text = read_text_element(xml, 3)?;
            }
            Event::Start(e) if frame.depth == 3 && e.local_name().as_ref() == "mentions" => {
                read_mentions(xml, &mut mentions)?;
            }
            Event::Start(e)
                if frame.depth == 3
                    && e.local_name().as_ref() == "extLst"
                    && ext_list.is_none() =>
            {
                let open = e.into_owned();
                ext_list = Some(read_raw(xml, &open, 3)?);
            }
            Event::Start(_) if frame.depth == 3 => {
                crate::style_codec::skip(xml, 3)?;
            }
            Event::End(e) if frame.depth == 1 && e.local_name().as_ref() == "threadedComment" => {
                return Ok(ThreadedComment {
                    address,
                    id,
                    person_id,
                    text: text.into_boxed_str(),
                    timestamp,
                    parent_id,
                    done,
                    mentions,
                    ext_list,
                });
            }
            Event::Eof => return Err(invalid("Incomplete <threadedComment> element")),
            _ => {}
        }
    }
}

fn read_text_element<B: BufRead>(xml: &mut XmlStream<B>, depth: usize) -> Result<String> {
    const MAX_TEXT_BYTES: usize = 1 << 20;
    let mut out = String::new();
    loop {
        let frame = xml.next()?;
        match &frame.event {
            Event::Text(_) | Event::CData(_) | Event::GeneralRef(_) => {
                append_xml_text(&mut out, &frame.event, MAX_TEXT_BYTES)?;
            }
            Event::End(_) if frame.depth + 1 == depth => return Ok(out),
            Event::Eof => return Err(invalid("Incomplete <text> element")),
            _ => {}
        }
    }
}

fn read_mentions<B: BufRead>(
    xml: &mut XmlStream<B>,
    mentions: &mut Vec<CommentMention>,
) -> Result<()> {
    loop {
        let frame = xml.next()?;
        match frame.event {
            Event::Start(e) if frame.depth == 4 && e.local_name().as_ref() == "mention" => {
                let mention_person_id = attribute(&e, b"mentionpersonId")?
                    .ok_or_else(|| invalid("mention missing mentionpersonId"))?
                    .into_boxed_str();
                let mention_id = attribute(&e, b"mentionId")?
                    .ok_or_else(|| invalid("mention missing mentionId"))?
                    .into_boxed_str();
                let start_index: u32 = attribute(&e, b"startIndex")?
                    .ok_or_else(|| invalid("mention missing startIndex"))?
                    .parse()
                    .map_err(|_| invalid("Invalid mention startIndex"))?;
                let length: u32 = attribute(&e, b"length")?
                    .ok_or_else(|| invalid("mention missing length"))?
                    .parse()
                    .map_err(|_| invalid("Invalid mention length"))?;
                crate::style_codec::skip(xml, 4)?;
                mentions.push(CommentMention {
                    mention_person_id,
                    mention_id,
                    start_index,
                    length,
                });
            }
            Event::Start(_) if frame.depth == 4 => {
                crate::style_codec::skip(xml, 4)?;
            }
            Event::End(e) if frame.depth == 2 && e.local_name().as_ref() == "mentions" => {
                return Ok(());
            }
            Event::Eof => return Err(invalid("Incomplete <mentions> element")),
            _ => {}
        }
    }
}

/// Write a `xl/threadedComments/threadedComment*.xml` part.
pub(crate) fn write_comments(out: &mut impl Write, comments: &[ThreadedComment]) -> io::Result<()> {
    write!(
        out,
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><ThreadedComments xmlns=\"{THREADED_COMMENTS_NS}\">"
    )?;
    for comment in comments {
        validate_xml_text(&comment.id).map_err(io::Error::other)?;
        validate_xml_text(&comment.person_id).map_err(io::Error::other)?;
        validate_xml_text(&comment.text).map_err(io::Error::other)?;
        out.write_all(b"<threadedComment")?;
        write_attribute(out, "ref", &comment.address.to_string())?;
        if let Some(dt) = &comment.timestamp {
            validate_xml_text(dt).map_err(io::Error::other)?;
            write_attribute(out, "dT", dt)?;
        }
        write_attribute(out, "personId", &comment.person_id)?;
        write_attribute(out, "id", &comment.id)?;
        if let Some(parent_id) = &comment.parent_id {
            validate_xml_text(parent_id).map_err(io::Error::other)?;
            write_attribute(out, "parentId", parent_id)?;
        }
        if let Some(done) = comment.done {
            write!(out, " done=\"{}\"", u8::from(done))?;
        }
        out.write_all(b"><text>")?;
        write_text(out, &comment.text)?;
        out.write_all(b"</text>")?;
        if !comment.mentions.is_empty() {
            out.write_all(b"<mentions>")?;
            for m in &comment.mentions {
                validate_xml_text(&m.mention_person_id).map_err(io::Error::other)?;
                validate_xml_text(&m.mention_id).map_err(io::Error::other)?;
                out.write_all(b"<mention")?;
                write_attribute(out, "mentionpersonId", &m.mention_person_id)?;
                write_attribute(out, "mentionId", &m.mention_id)?;
                write!(
                    out,
                    " startIndex=\"{}\" length=\"{}\"/>",
                    m.start_index, m.length
                )?;
            }
            out.write_all(b"</mentions>")?;
        }
        if let Some(ext) = &comment.ext_list {
            out.write_all(ext.as_bytes())?;
        }
        out.write_all(b"</threadedComment>")?;
    }
    out.write_all(b"</ThreadedComments>")
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crabxl_core::ResourceLimits;

    #[test]
    fn persons_and_threaded_comments_round_trip_with_mentions_and_ext_list() {
        let mut person = Person::new("{33333333-3333-3333-3333-333333333333}", "Alice");
        person.user_id = Some("alice@example.com".into());
        person.provider_id = Some("None".into());
        person.ext_list = Some(r#"<extLst><ext uri="{1}"><x>1</x></ext></extLst>"#.into());

        let mut person_xml = Vec::new();
        write_persons(&mut person_xml, std::slice::from_ref(&person)).unwrap();
        let mut stream = XmlStream::new(
            io::Cursor::new(person_xml.as_slice()),
            "xl/persons/person.xml".into(),
            person_xml.len() as u64,
            ResourceLimits::default(),
        );
        assert_eq!(read_persons(&mut stream).unwrap(), vec![person]);

        let mut root = ThreadedComment::new(
            "A1".parse().unwrap(),
            "{44444444-4444-4444-4444-444444444444}",
            "{33333333-3333-3333-3333-333333333333}",
            "@Alice check Q1 & Q2",
        );
        root.timestamp = Some("2026-01-01T00:00:00.00".into());
        root.done = Some(false);
        root.mentions.push(CommentMention {
            mention_person_id: "{33333333-3333-3333-3333-333333333333}".into(),
            mention_id: "{55555555-5555-5555-5555-555555555555}".into(),
            start_index: 0,
            length: 6,
        });
        root.ext_list = Some(r#"<extLst><ext uri="{2}"><y>2</y></ext></extLst>"#.into());
        let mut reply = ThreadedComment::new(
            "A1".parse().unwrap(),
            "{66666666-6666-6666-6666-666666666666}",
            "{33333333-3333-3333-3333-333333333333}",
            "Looks good",
        );
        reply.parent_id = Some(root.id.clone());

        let comments = vec![root, reply];
        let mut comment_xml = Vec::new();
        write_comments(&mut comment_xml, &comments).unwrap();
        let mut stream = XmlStream::new(
            io::Cursor::new(comment_xml.as_slice()),
            "xl/threadedComments/threadedComment1.xml".into(),
            comment_xml.len() as u64,
            ResourceLimits::default(),
        );
        assert_eq!(read_comments(&mut stream).unwrap(), comments);
    }
}
