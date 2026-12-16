#![allow(clippy::unwrap_used)]

//! Property-based round-trip robustness tests for lossless XLSX editing.
//!
//! Generates synthetic XLSX packages containing arbitrary unknown parts,
//! custom relationships, and modern Excel 365 extensions, applies random
//! sequences of edits, saves, reopens, and asserts that untouched unknown
//! parts, relationships, content-type overrides, and `<extLst>` blocks
//! survive byte-for-byte identical.

use crabxl_core::features::{Comment, Person, ThreadedComment};
use crabxl_core::{CellAddress, CellStyle, CellValue, Font, RowIndex, SheetView, SheetViews};
use crabxl_xlsx::{LoadedWorkbook, SaveOptions, WorkbookReader};
use proptest::prelude::*;
use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

fn pack(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default();
        for (name, data) in entries {
            zip.start_file(*name, opts).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
    }
    cursor.into_inner()
}

fn unpack(bytes: &[u8]) -> BTreeMap<String, Vec<u8>> {
    let mut zip = ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut map = BTreeMap::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).unwrap();
        let mut buf = Vec::new();
        entry.read_to_end(&mut buf).unwrap();
        map.insert(entry.name().unwrap().into_owned(), buf);
    }
    map
}

#[derive(Clone, Debug)]
enum EditOp {
    SetInt { row: u32, col: u32, val: i64 },
    SetText { row: u32, col: u32, text: String },
    SetBool { row: u32, col: u32, val: bool },
    SetBlank { row: u32, col: u32 },
    SetFreeze { row: u32, col: u32 },
    AddStyle,
    SetNote { row: u32, col: u32, text: String },
    ClearNotes,
    AddSheet { suffix: u16 },
    RenameSheet1 { suffix: u16 },
    ReorderSheets,
    InsertRow { row: u32 },
    SaveAndReopen,
}

fn edit_op_strategy() -> impl Strategy<Value = EditOp> {
    prop_oneof![
        (0u32..8, 0u32..6, -10_000i64..10_000).prop_map(|(row, col, val)| EditOp::SetInt {
            row,
            col,
            val,
        }),
        (0u32..8, 0u32..6, "[A-Za-z0-9 _&<>\"']{1,24}")
            .prop_map(|(row, col, text)| { EditOp::SetText { row, col, text } }),
        (0u32..8, 0u32..6, any::<bool>()).prop_map(|(row, col, val)| EditOp::SetBool {
            row,
            col,
            val,
        }),
        (0u32..8, 0u32..6).prop_map(|(row, col)| EditOp::SetBlank { row, col }),
        (1u32..4, 1u32..4).prop_map(|(row, col)| EditOp::SetFreeze { row, col }),
        Just(EditOp::AddStyle),
        (0u32..5, 0u32..4, "[A-Za-z0-9 _&<>]{1,20}").prop_map(|(row, col, text)| EditOp::SetNote {
            row,
            col,
            text,
        }),
        Just(EditOp::ClearNotes),
        (1u16..500).prop_map(|suffix| EditOp::AddSheet { suffix }),
        (1u16..500).prop_map(|suffix| EditOp::RenameSheet1 { suffix }),
        Just(EditOp::ReorderSheets),
        (1u32..4).prop_map(|row| EditOp::InsertRow { row }),
        Just(EditOp::SaveAndReopen),
    ]
}

fn build_fixture(
    custom_bin: &[u8],
    label_payload: &[u8],
    custom_xml_payload: &[u8],
    include_threaded: bool,
) -> (Vec<u8>, Vec<String>) {
    let mut untouched_parts = vec![
        "customXml/item1.xml".to_owned(),
        "docMetadata/LabelInfo.xml".to_owned(),
        "xl/customParts/opaque1.bin".to_owned(),
        "xl/slicers/slicer1.xml".to_owned(),
        "xl/timelines/timeline1.xml".to_owned(),
    ];

    let mut content_types = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Default Extension="bin" ContentType="application/octet-stream"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
  <Override PartName="/xl/worksheets/sheet2.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
  <Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/>
  <Override PartName="/docMetadata/LabelInfo.xml" ContentType="application/vnd.ms-office.classificationlabels+xml"/>
  <Override PartName="/xl/slicers/slicer1.xml" ContentType="application/vnd.ms-excel.slicer+xml"/>
  <Override PartName="/xl/timelines/timeline1.xml" ContentType="application/vnd.ms-excel.timeline+xml"/>
  <Override PartName="/xl/customParts/opaque1.bin" ContentType="application/vnd.example.opaque"/>"#,
    );
    if include_threaded {
        content_types.push_str(
            r#"
  <Override PartName="/xl/persons/person.xml" ContentType="application/vnd.ms-excel.person+xml"/>
  <Override PartName="/xl/threadedComments/threadedComment1.xml" ContentType="application/vnd.ms-excel.threadedcomments+xml"/>"#,
        );
        untouched_parts.push("xl/persons/person.xml".to_owned());
        untouched_parts.push("xl/threadedComments/threadedComment1.xml".to_owned());
    }
    content_types.push_str("\n</Types>");

    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
  <Relationship Id="rIdLabel" Type="http://schemas.microsoft.com/office/2020/02/relationships/classificationlabels" Target="docMetadata/LabelInfo.xml"/>
</Relationships>"#;

    let mut wb_rels = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
  <Relationship Id="rIdCustomXml" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/customXml" Target="../customXml/item1.xml"/>
  <Relationship Id="rIdOpaque" Type="http://schemas.example.com/relationships/opaque" Target="customParts/opaque1.bin"/>"#,
    );
    if include_threaded {
        wb_rels.push_str(
            r#"
  <Relationship Id="rIdPerson" Type="http://schemas.microsoft.com/office/2017/10/relationships/person" Target="persons/person.xml"/>"#,
        );
    }
    wb_rels.push_str("\n</Relationships>");

    let mut sheet1_rels = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdSlicer" Type="http://schemas.microsoft.com/office/2007/relationships/slicer" Target="../slicers/slicer1.xml"/>
  <Relationship Id="rIdTimeline" Type="http://schemas.microsoft.com/office/2011/relationships/timeline" Target="../timelines/timeline1.xml"/>"#,
    );
    if include_threaded {
        sheet1_rels.push_str(
            r#"
  <Relationship Id="rIdTc" Type="http://schemas.microsoft.com/office/2017/10/relationships/threadedComment" Target="../threadedComments/threadedComment1.xml"/>"#,
        );
    }
    sheet1_rels.push_str("\n</Relationships>");

    let workbook_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets>
    <sheet name="Alpha" sheetId="1" r:id="rId1"/>
    <sheet name="Beta" sheetId="2" r:id="rId2"/>
  </sheets>
</workbook>"#;

    let sheet1_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:x14="http://schemas.microsoft.com/office/spreadsheetml/2009/9/main">
  <sheetViews>
    <sheetView workbookViewId="0">
      <extLst><ext uri="{VIEW-EXT}"><x14:viewTag val="keep"/></ext></extLst>
    </sheetView>
    <extLst><ext uri="{VIEWS-EXT}"><x14:viewsTag val="keep"/></ext></extLst>
  </sheetViews>
  <sheetData>
    <row r="1"><c r="A1"><v>42</v></c></row>
  </sheetData>
  <extLst>
    <ext uri="{SHEET-EXT}"><x14:slicerList><x14:slicer r:id="rIdSlicer"/></x14:slicerList></ext>
  </extLst>
</worksheet>"#;

    let sheet2_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1"><c r="A1"><v>99</v></c></row>
  </sheetData>
</worksheet>"#;

    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:x14="http://schemas.microsoft.com/office/spreadsheetml/2009/9/main">
  <fonts count="1"><font><sz val="11"/><name val="Calibri"/></font></fonts>
  <fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills>
  <borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders>
  <cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>
  <cellXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/></cellXfs>
  <extLst><ext uri="{STYLE-EXT}"><x14:slicerStyles defaultSlicerStyle="SlicerStyleLight1"/></ext></extLst>
</styleSheet>"#;

    let slicer_xml = b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><slicers xmlns=\"http://schemas.microsoft.com/office/spreadsheetml/2009/9/main\"><slicer name=\"S1\" cache=\"Slicer_1\"/></slicers>";
    let timeline_xml = b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><timelines xmlns=\"http://schemas.microsoft.com/office/spreadsheetml/2010/11/main\"><timeline name=\"T1\" cache=\"Timeline_1\"/></timelines>";
    let person_xml = b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><personList xmlns=\"http://schemas.microsoft.com/office/spreadsheetml/2018/threadedcomments\"><person displayName=\"Alice\" id=\"{33333333-3333-3333-3333-333333333333}\"/></personList>";
    let tc_xml = b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><ThreadedComments xmlns=\"http://schemas.microsoft.com/office/spreadsheetml/2018/threadedcomments\"><threadedComment ref=\"A1\" personId=\"{33333333-3333-3333-3333-333333333333}\" id=\"{44444444-4444-4444-4444-444444444444}\"><text>Keep me</text></threadedComment></ThreadedComments>";

    let mut entries: Vec<(&str, &[u8])> = vec![
        ("[Content_Types].xml", content_types.as_bytes()),
        ("_rels/.rels", root_rels.as_bytes()),
        ("xl/workbook.xml", workbook_xml.as_bytes()),
        ("xl/_rels/workbook.xml.rels", wb_rels.as_bytes()),
        ("xl/worksheets/sheet1.xml", sheet1_xml.as_bytes()),
        (
            "xl/worksheets/_rels/sheet1.xml.rels",
            sheet1_rels.as_bytes(),
        ),
        ("xl/worksheets/sheet2.xml", sheet2_xml.as_bytes()),
        ("xl/styles.xml", styles_xml.as_bytes()),
        ("customXml/item1.xml", custom_xml_payload),
        ("docMetadata/LabelInfo.xml", label_payload),
        ("xl/customParts/opaque1.bin", custom_bin),
        ("xl/slicers/slicer1.xml", slicer_xml),
        ("xl/timelines/timeline1.xml", timeline_xml),
    ];
    if include_threaded {
        entries.push(("xl/persons/person.xml", person_xml));
        entries.push(("xl/threadedComments/threadedComment1.xml", tc_xml));
    }

    (pack(&entries), untouched_parts)
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 32,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn random_edit_sequences_preserve_untouched_parts_relationships_and_ext_lists(
        custom_bin in proptest::collection::vec(any::<u8>(), 1..64),
        label_suffix in "[a-z0-9]{1,16}",
        custom_xml_suffix in "[a-z0-9]{1,16}",
        include_threaded in any::<bool>(),
        ops in proptest::collection::vec(edit_op_strategy(), 1..10),
    ) {
        let label_payload = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><label id=\"{label_suffix}\"/>"
        );
        let custom_xml_payload = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><custom id=\"{custom_xml_suffix}\"/>"
        );
        let (initial_bytes, untouched_parts) = build_fixture(
            &custom_bin,
            label_payload.as_bytes(),
            custom_xml_payload.as_bytes(),
            include_threaded,
        );
        let initial_archive = unpack(&initial_bytes);

        let mut current_bytes = initial_bytes;
        let mut book =
            LoadedWorkbook::with_options(Cursor::new(current_bytes.clone()), Default::default())
                .unwrap();
        let mut sheet1_name = "Alpha".to_owned();
        let mut added_count = 0u32;

        for op in ops {
            let s1 = book.sheet_id(&sheet1_name).unwrap();
            match op {
                EditOp::SetInt { row, col, val } => {
                    book.upsert_value(
                        s1,
                        CellAddress::new(row, col).unwrap(),
                        CellValue::Integer(val),
                    )
                    .unwrap();
                }
                EditOp::SetText { row, col, text } => {
                    book.upsert_value(
                        s1,
                        CellAddress::new(row, col).unwrap(),
                        CellValue::text(text),
                    )
                    .unwrap();
                }
                EditOp::SetBool { row, col, val } => {
                    book.upsert_value(
                        s1,
                        CellAddress::new(row, col).unwrap(),
                        CellValue::Boolean(val),
                    )
                    .unwrap();
                }
                EditOp::SetBlank { row, col } => {
                    book.upsert_value(s1, CellAddress::new(row, col).unwrap(), CellValue::Empty)
                        .unwrap();
                }
                EditOp::SetFreeze { row, col } => {
                    let mut views = book.sheet_views(s1).unwrap();
                    if views.views.is_empty() {
                        views = SheetViews::default();
                        views.views.push(SheetView::default());
                    }
                    views.views[0]
                        .freeze_at(Some(CellAddress::new(row, col).unwrap()))
                        .unwrap();
                    book.set_sheet_views(s1, views).unwrap();
                }
                EditOp::AddStyle => {
                    let font = Font {
                        bold: Some(true),
                        ..Default::default()
                    };
                    let style = CellStyle {
                        font,
                        ..Default::default()
                    };
                    let style_id = book.register_style(style).unwrap();
                    let _ = style_id;
                }
                EditOp::SetNote { row, col, text } => {
                    let mut features = book.sheet_features(s1).unwrap().clone();
                    let addr = CellAddress::new(row, col).unwrap();
                    features.comments.retain(|c| c.address != addr);
                    features.comments.push(Comment::new(addr, text, "Tester"));
                    book.set_sheet_features(s1, features).unwrap();
                }
                EditOp::ClearNotes => {
                    let mut features = book.sheet_features(s1).unwrap().clone();
                    features.comments.clear();
                    book.set_sheet_features(s1, features).unwrap();
                }
                EditOp::AddSheet { suffix } => {
                    added_count += 1;
                    let name = format!("Extra_{added_count}_{suffix}");
                    if book.sheet_id(&name).is_none() {
                        let _ = book.create_sheet(name.as_str()).unwrap();
                    }
                }
                EditOp::RenameSheet1 { suffix } => {
                    let candidate = format!("Alpha_{suffix}");
                    if book.sheet_id(&candidate).is_none() {
                        book.rename_sheet(s1, candidate.as_str()).unwrap();
                        sheet1_name = candidate;
                    }
                }
                EditOp::ReorderSheets => {
                    book.move_sheet(s1, 0).unwrap();
                }
                EditOp::InsertRow { row } => {
                    book.insert_rows(s1, RowIndex::new(row).unwrap(), 1)
                        .unwrap();
                }
                EditOp::SaveAndReopen => {
                    let (out, _) = book
                        .save(Cursor::new(Vec::new()), SaveOptions::default())
                        .unwrap();
                    current_bytes = out.into_inner();
                    book = LoadedWorkbook::with_options(
                        Cursor::new(current_bytes.clone()),
                        Default::default(),
                    )
                    .unwrap();
                }
            }
        }

        let (out, _) = book
            .save(Cursor::new(Vec::new()), SaveOptions::default())
            .unwrap();
        let final_bytes = out.into_inner();
        let final_archive = unpack(&final_bytes);

        // 1. Every untouched unknown / modern part must survive byte-for-byte identical.
        for part in &untouched_parts {
            prop_assert_eq!(
                final_archive.get(part),
                initial_archive.get(part),
                "untouched part {} changed or was dropped",
                part
            );
        }

        // 2. Untouched root, workbook, and sheet1 relationships must survive.
        let root_rels = String::from_utf8(final_archive["_rels/.rels"].clone()).unwrap();
        prop_assert!(root_rels.contains("rIdLabel"));
        prop_assert!(root_rels.contains("docMetadata/LabelInfo.xml"));

        let wb_rels = String::from_utf8(final_archive["xl/_rels/workbook.xml.rels"].clone()).unwrap();
        prop_assert!(wb_rels.contains("rIdCustomXml"));
        prop_assert!(wb_rels.contains("../customXml/item1.xml"));
        prop_assert!(wb_rels.contains("rIdOpaque"));
        prop_assert!(wb_rels.contains("customParts/opaque1.bin"));
        if include_threaded {
            prop_assert!(wb_rels.contains("persons/person.xml"));
        }

        let s1_rels =
            String::from_utf8(final_archive["xl/worksheets/_rels/sheet1.xml.rels"].clone()).unwrap();
        prop_assert!(s1_rels.contains("rIdSlicer"));
        prop_assert!(s1_rels.contains("../slicers/slicer1.xml"));
        prop_assert!(s1_rels.contains("rIdTimeline"));
        prop_assert!(s1_rels.contains("../timelines/timeline1.xml"));
        if include_threaded {
            prop_assert!(s1_rels.contains("threadedComments/threadedComment1.xml"));
        }

        // 3. Content types overrides for unknown parts must survive.
        let ct = String::from_utf8(final_archive["[Content_Types].xml"].clone()).unwrap();
        prop_assert!(ct.contains("/docMetadata/LabelInfo.xml"));
        prop_assert!(ct.contains("/xl/customParts/opaque1.bin"));
        prop_assert!(ct.contains("/xl/slicers/slicer1.xml"));
        prop_assert!(ct.contains("/xl/timelines/timeline1.xml"));

        // 4. <extLst> blocks on styleSheet, sheetViews, sheetView, and worksheet must survive.
        let styles = String::from_utf8(final_archive["xl/styles.xml"].clone()).unwrap();
        let has_style_ext = styles.contains("{STYLE-EXT}");
        prop_assert!(has_style_ext);

        let sheet1_xml = String::from_utf8(final_archive["xl/worksheets/sheet1.xml"].clone()).unwrap();
        let has_view_ext = sheet1_xml.contains("{VIEW-EXT}");
        let has_views_ext = sheet1_xml.contains("{VIEWS-EXT}");
        let has_sheet_ext = sheet1_xml.contains("{SHEET-EXT}");
        prop_assert!(has_view_ext);
        prop_assert!(has_views_ext);
        prop_assert!(has_sheet_ext);

        // 5. Reopening with WorkbookReader succeeds cleanly.
        let mut reader = WorkbookReader::new(Cursor::new(&final_bytes)).unwrap();
        prop_assert!(reader.sheets().iter().any(|s| s.name() == sheet1_name));
        if include_threaded {
            let persons = reader.persons().unwrap();
            prop_assert_eq!(persons.len(), 1);
            let features = reader.sheet_features(&sheet1_name).unwrap();
            prop_assert_eq!(features.threaded_comments.len(), 1);
        }
    }

    #[test]
    fn threaded_comment_and_person_edits_preserve_untouched_parts(
        display_name in "[A-Za-z0-9 _&<>]{1,20}",
        comment_text in "[A-Za-z0-9 _&<>\"']{1,40}",
        custom_bin in proptest::collection::vec(any::<u8>(), 1..32),
    ) {
        let (initial_bytes, _) = build_fixture(
            &custom_bin,
            b"<label/>",
            b"<custom/>",
            true,
        );
        let initial_archive = unpack(&initial_bytes);

        let mut book =
            LoadedWorkbook::with_options(Cursor::new(initial_bytes), Default::default()).unwrap();
        let mut persons = book.persons().unwrap().to_vec();
        let bob = Person::new("{77777777-7777-7777-7777-777777777777}", display_name.clone());
        persons.push(bob);
        book.set_persons(persons).unwrap();

        let s1 = book.sheet_id("Alpha").unwrap();
        let mut features = book.sheet_features(s1).unwrap().clone();
        features.threaded_comments.push(ThreadedComment::new(
            CellAddress::new(1, 1).unwrap(),
            "{88888888-8888-8888-8888-888888888888}",
            "{77777777-7777-7777-7777-777777777777}",
            comment_text.clone(),
        ));
        book.set_sheet_features(s1, features).unwrap();

        let (out, _) = book
            .save(Cursor::new(Vec::new()), SaveOptions::default())
            .unwrap();
        let saved = out.into_inner();
        let final_archive = unpack(&saved);

        for untouched in [
            "customXml/item1.xml",
            "docMetadata/LabelInfo.xml",
            "xl/customParts/opaque1.bin",
            "xl/slicers/slicer1.xml",
            "xl/timelines/timeline1.xml",
        ] {
            prop_assert_eq!(final_archive.get(untouched), initial_archive.get(untouched));
        }

        let mut reader = WorkbookReader::new(Cursor::new(&saved)).unwrap();
        let persons = reader.persons().unwrap();
        prop_assert_eq!(persons.len(), 2);
        prop_assert_eq!(persons[1].display_name.as_ref(), display_name.as_str());
        let reread = reader.sheet_features("Alpha").unwrap();
        prop_assert_eq!(reread.threaded_comments.len(), 2);
        prop_assert_eq!(reread.threaded_comments[1].text.as_ref(), comment_text.as_str());
    }
}
