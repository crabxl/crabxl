//! Generated original-package preservation and atomic-output/failure fixtures.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crabxl_core::{
    Cell, CellAddress as Address, CellValue as Value, ErrorKind, Formula, ResourceLimits, Row,
    RowIndex, StyleId,
};
use crabxl_xlsx::{
    CalculationChainPolicy, EditorOptions, SaveOptions, WorkbookEditor, WorkbookReader,
    WorkbookWriter, WriteOptions,
};
use std::{
    collections::BTreeMap,
    io::{Cursor, Read, Write},
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};
const MAIN: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
fn source() -> Vec<u8> {
    let mut writer = WorkbookWriter::new(WriteOptions::default()).unwrap();
    for name in ["Sheet", "Other"] {
        writer.start_sheet(name).unwrap();
        writer
            .write_row(&Row {
                index: RowIndex::new(0).unwrap(),
                cells: vec![
                    Cell {
                        address: Address::new(0, 0).unwrap(),
                        value: Value::Integer(1),
                        style: StyleId::new(0),
                    },
                    Cell {
                        address: Address::new(0, 1).unwrap(),
                        value: Value::Formula(Box::new(
                            Formula::new("=A1+1", Some(Value::Integer(2))).unwrap(),
                        )),
                        style: StyleId::new(0),
                    },
                ],
            })
            .unwrap();
    }
    writer.finish(Cursor::new(Vec::new())).unwrap().into_inner()
}
fn parts(bytes: &[u8]) -> BTreeMap<String, Vec<u8>> {
    let mut zip = ZipArchive::new(Cursor::new(bytes)).unwrap();
    (0..zip.len())
        .map(|index| {
            let mut file = zip.by_index(index).unwrap();
            let name = file.name().unwrap().into();
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).unwrap();
            (name, bytes)
        })
        .collect()
}
fn packed(parts: &BTreeMap<String, Vec<u8>>) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.set_comment("Original package comment").unwrap();
    for (name, bytes) in parts {
        zip.start_file(
            name,
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
        )
        .unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}
fn rich_source() -> Vec<u8> {
    let mut data = parts(&source());
    data.insert("xl/media/image1.png".into(), vec![0, 1, 2, 255]);
    data.insert("xl/vbaProject.bin".into(), vec![255, 254, 253, 0]);
    data.insert(
        "custom/original.xml".into(),
        b"<u:root xmlns:u=\"urn:unknown\"><u:node><![CDATA[opaque <text>]]></u:node></u:root>"
            .to_vec(),
    );
    let sheet=String::from_utf8(data["xl/worksheets/sheet1.xml"].clone()).unwrap().replace("</worksheet>","<extLst><ext uri=\"opaque\"><f><v>keep me</v></f><x:data xmlns:x=\"urn:custom\" x:flag=\"yes\"><![CDATA[ unchanged ]]></x:data></ext></extLst></worksheet>");
    data.insert("xl/worksheets/sheet1.xml".into(), sheet.into_bytes());
    packed(&data)
}
#[test]
fn upsert_preserves_excel_workbook_absolute_path_alternative() {
    let mut data = parts(&source());
    let workbook = String::from_utf8(data["xl/workbook.xml"].clone()).unwrap();
    let alternative = concat!(
        "<m:AlternateContent xmlns:m=\"http://schemas.openxmlformats.org/markup-compatibility/2006\">",
        "<m:Choice Requires=\"x\" xmlns:x=\"http://schemas.microsoft.com/office/spreadsheetml/2010/11/main\">",
        "<p:absPath xmlns:p=\"http://schemas.microsoft.com/office/spreadsheetml/2010/11/ac\" url=\"C:\\Reports\\\"></p:absPath>",
        "</m:Choice></m:AlternateContent>",
    );
    for (markup, supported) in [
        (alternative.to_owned(), true),
        (
            alternative.replace("</m:Choice>", "<calcPr/></m:Choice>"),
            false,
        ),
    ] {
        let xml = workbook.replacen("<sheets>", &format!("{markup}<sheets>"), 1);
        assert_ne!(xml, workbook);
        data.insert("xl/workbook.xml".into(), xml.into_bytes());
        let mut editor = WorkbookEditor::new(Cursor::new(packed(&data))).unwrap();
        editor.set_active_sheet("Other").unwrap();
        editor
            .upsert_value("Sheet", "E9".parse().unwrap(), Value::Integer(12))
            .unwrap();
        let result = editor.save(Cursor::new(Vec::new()), SaveOptions::default());
        if supported {
            let (output, _) = result.unwrap();
            let output = parts(output.get_ref());
            assert!(String::from_utf8_lossy(&output["xl/workbook.xml"]).contains(alternative));
            assert!(
                String::from_utf8_lossy(&output["xl/worksheets/sheet1.xml"]).contains("r=\"E9\"")
            );
        } else {
            // Other alternatives cannot be rewritten: the save fails unless
            // the data-loss policy allows their removal.
            assert_eq!(result.unwrap_err().kind(), ErrorKind::Unsupported);
            let mut editor = WorkbookEditor::with_options(
                Cursor::new(packed(&data)),
                EditorOptions {
                    data_loss: crabxl_xlsx::DataLossPolicy::Allow,
                    ..EditorOptions::default()
                },
            )
            .unwrap();
            editor.set_active_sheet("Other").unwrap();
            let (output, _) = editor
                .save(Cursor::new(Vec::new()), SaveOptions::default())
                .unwrap();
            let output = parts(output.get_ref());
            assert!(
                !String::from_utf8_lossy(&output["xl/workbook.xml"]).contains("AlternateContent")
            );
        }
    }
}

#[test]
fn copy_preserves_excel_row_descent_without_reusing_sheet_revision_identity() {
    let mut data = parts(&source());
    let part = "xl/worksheets/sheet1.xml";
    let original = String::from_utf8(data[part].clone()).unwrap();
    let sheet = original
        .replacen(
            "<worksheet ",
            concat!(
                "<worksheet xmlns:m=\"http://schemas.openxmlformats.org/markup-compatibility/2006\" ",
                "xmlns:d=\"http://schemas.microsoft.com/office/spreadsheetml/2009/9/ac\" ",
                "xmlns:r1=\"http://schemas.microsoft.com/office/spreadsheetml/2014/revision\" ",
                "m:Ignorable=\"d r1\" r1:uid=\"{00000000-0001-0000-0000-000000000000}\" ",
            ),
            1,
        )
        .replace("<row r=\"1\"", "<row r=\"1\" d:dyDescent=\"0.3\"")
        .replace("</sheetData>", "</sheetData><phoneticPr fontId=\"0\"/>");
    assert!(sheet.contains("d:dyDescent"));
    data.insert(part.into(), sheet.into_bytes());
    let mut book = crabxl_xlsx::LoadedWorkbook::with_options(
        Cursor::new(packed(&data)),
        crabxl_xlsx::LoadOptions::default(),
    )
    .unwrap();
    let id = book.sheet_id("Sheet").unwrap();
    let copy = book.copy_sheet(id, "Copy").unwrap();
    let (output, _) = book
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    let output_parts = parts(output.get_ref());
    let reader = WorkbookReader::new(Cursor::new(output.get_ref())).unwrap();
    let part = reader
        .sheets()
        .iter()
        .find(|sheet| sheet.name() == "Copy")
        .unwrap()
        .part();
    let copied = String::from_utf8_lossy(&output_parts[part]);
    assert!(copied.contains("x14ac:dyDescent=\"0.3\""));
    assert!(copied.contains("phoneticPr"));
    assert!(!copied.contains("r1:uid"));
    assert_eq!(
        book.sheet(copy).unwrap().dimensions().rows()[0].descent,
        Some(0.3)
    );
}

#[test]
fn unchanged_saves_keep_every_original_part_and_repeat_with_owned_source() {
    let original = rich_source();
    let expected = parts(&original);
    let mut editor = WorkbookEditor::new(Cursor::new(original.clone())).unwrap();
    assert_eq!(editor.parts().len(), expected.len());
    assert!(!editor.is_dirty());
    for verify_unchanged in [false, true] {
        let (output, stats) = editor
            .save(
                Cursor::new(Vec::new()),
                SaveOptions {
                    verify_unchanged,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(stats.rewritten_parts, 0);
        assert_eq!(stats.copied_parts, expected.len());
        assert_eq!(parts(output.get_ref()), expected);
        assert_eq!(
            ZipArchive::new(output).unwrap().comment(),
            b"Original package comment"
        );
    }
    assert_eq!(editor.into_source().into_inner(), original);
}
#[test]
fn one_cell_edit_preserves_assets_extensions_and_clears_caches_across_sheets() {
    let original = rich_source();
    let expected = parts(&original);
    let mut editor = WorkbookEditor::new(Cursor::new(original)).unwrap();
    editor
        .set_value(
            "Sheet",
            Address::new(0, 0).unwrap(),
            Value::text(" <&>\r\n "),
        )
        .unwrap();
    assert!(editor.is_dirty());
    assert!(editor.patch_bytes() > 0);
    let mut previous = None;
    for _ in 0..2 {
        let (output, stats) = editor
            .save(Cursor::new(Vec::new()), SaveOptions::default())
            .unwrap();
        assert_eq!(stats.rewritten_parts, 3);
        let actual = parts(output.get_ref());
        for (name, bytes) in &expected {
            if ![
                "xl/worksheets/sheet1.xml",
                "xl/worksheets/sheet2.xml",
                "xl/workbook.xml",
            ]
            .contains(&name.as_str())
            {
                assert_eq!(&actual[name], bytes, "Part {name}");
            }
        }
        let sheet = String::from_utf8(actual["xl/worksheets/sheet1.xml"].clone()).unwrap();
        assert!(sheet.contains("keep me"));
        assert!(sheet.contains("<![CDATA[ unchanged ]]>"));
        assert!(sheet.contains("x:flag=\"yes\""));
        let mut book = WorkbookReader::new(output).unwrap();
        assert_eq!(
            book.read_sheet("Sheet").unwrap().rows[0].cells[0].value,
            Value::text(" <&>\r\n ")
        );
        for name in ["Sheet", "Other"] {
            let row = book.read_sheet(name).unwrap().rows.remove(0);
            assert!(
                matches!(&row.cells[1].value,Value::Formula(formula) if formula.cached().is_none() && formula.expression()=="A1+1")
            );
        }
        let workbook = String::from_utf8(actual["xl/workbook.xml"].clone()).unwrap();
        assert!(workbook.contains("fullCalcOnLoad=\"1\""));
        if let Some(previous) = &previous {
            assert_eq!(&actual, previous);
        }
        previous = Some(actual);
    }
    assert!(editor.is_dirty());
    editor.clear_edits();
    assert!(!editor.is_dirty());
    assert_eq!(editor.patch_bytes(), 0);
    let (output, _) = editor
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    assert_eq!(parts(output.get_ref()), expected);
}
#[test]
fn prefixes_strict_namespaces_inferred_addresses_and_styles_are_preserved() {
    for uri in [MAIN, "http://purl.oclc.org/ooxml/spreadsheetml/main"] {
        let mut data = parts(&source());
        let sheet = format!(
            "<s:worksheet xmlns:s=\"{uri}\" xmlns:x=\"urn:custom\"><s:sheetData><s:row r=\"1\" x:row=\"keep\"><s:c s=\"2\" x:cell=\"keep\"><s:v>1</s:v></s:c><s:c><s:f>A1+1</s:f><s:v>2</s:v></s:c></s:row></s:sheetData></s:worksheet>"
        );
        data.insert("xl/worksheets/sheet1.xml".into(), sheet.into_bytes());
        let mut editor = WorkbookEditor::new(Cursor::new(packed(&data))).unwrap();
        editor
            .set_value("Sheet", Address::new(0, 0).unwrap(), Value::Boolean(false))
            .unwrap();
        let (output, _) = editor
            .save(Cursor::new(Vec::new()), SaveOptions::default())
            .unwrap();
        let data = parts(output.get_ref());
        let xml = String::from_utf8(data["xl/worksheets/sheet1.xml"].clone()).unwrap();
        assert!(xml.contains(&format!("xmlns=\"{uri}\"")));
        assert!(xml.contains("s=\"2\""));
        assert!(xml.contains("x:cell=\"keep\""));
        assert!(xml.contains("x:row=\"keep\""));
        assert!(xml.contains("<v>0</v>"));
    }
}
#[test]
fn macro_and_template_main_types_and_relationships_survive_edits() {
    for kind in [
        "application/vnd.ms-excel.sheet.macroEnabled.main+xml",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.template.main+xml",
        "application/vnd.ms-excel.template.macroEnabled.main+xml",
    ] {
        let mut data = parts(&rich_source());
        let types = String::from_utf8(data["[Content_Types].xml"].clone())
            .unwrap()
            .replace(
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml",
                kind,
            );
        data.insert("[Content_Types].xml".into(), types.into_bytes());
        let mut editor = WorkbookEditor::new(Cursor::new(packed(&data))).unwrap();
        editor
            .set_value("Sheet", Address::new(0, 0).unwrap(), Value::Integer(9))
            .unwrap();
        let (output, _) = editor
            .save(Cursor::new(Vec::new()), SaveOptions::default())
            .unwrap();
        let actual = parts(output.get_ref());
        assert_eq!(actual["[Content_Types].xml"], data["[Content_Types].xml"]);
        assert_eq!(actual["xl/vbaProject.bin"], data["xl/vbaProject.bin"]);
        assert_eq!(
            actual["xl/_rels/workbook.xml.rels"],
            data["xl/_rels/workbook.xml.rels"]
        );
    }
}
#[test]
fn unsupported_targets_and_missing_cells_leave_atomic_path_target_unchanged() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("target.xlsx");
    std::fs::write(&target, b"original target").unwrap();
    // A replaced cell drops its old formula and unknown content, as in openpyxl.
    for (cell, replaced) in [
        (
            "<c r=\"A1\"><f t=\"shared\" si=\"0\">A1+1</f><v>2</v></c>",
            true,
        ),
        ("<c r=\"A1\"><extLst><ext/></extLst><v>1</v></c>", true),
        ("<c r=\"B1\"><v>1</v></c>", false),
    ] {
        let mut data = parts(&source());
        data.insert("xl/worksheets/sheet1.xml".into(),format!("<worksheet xmlns=\"{MAIN}\"><sheetData><row r=\"1\">{cell}</row></sheetData></worksheet>").into_bytes());
        let mut editor = WorkbookEditor::new(Cursor::new(packed(&data))).unwrap();
        editor
            .set_value("Sheet", Address::new(0, 0).unwrap(), Value::Integer(9))
            .unwrap();
        if replaced {
            editor.save_path(&target, SaveOptions::default()).unwrap();
            let mut read = WorkbookReader::new(std::fs::File::open(&target).unwrap()).unwrap();
            let sheet = read.read_sheet("Sheet").unwrap();
            assert_eq!(sheet.rows[0].cells[0].value, Value::Integer(9));
            std::fs::write(&target, b"original target").unwrap();
            continue;
        }
        assert!(editor.save_path(&target, SaveOptions::default()).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"original target");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
        editor.clear_edits();
        assert!(
            editor
                .save(Cursor::new(Vec::new()), SaveOptions::default())
                .is_ok()
        );
    }
}
#[test]
fn save_over_original_path_and_resave_retain_original_source_images() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("book.xlsx");
    std::fs::write(&path, rich_source()).unwrap();
    let mut editor = WorkbookEditor::open(&path).unwrap();
    editor
        .set_value("Sheet", Address::new(0, 0).unwrap(), Value::Integer(42))
        .unwrap();
    editor.save_path(&path, SaveOptions::default()).unwrap();
    let once = parts(&std::fs::read(&path).unwrap());
    editor.save_path(&path, SaveOptions::default()).unwrap();
    assert_eq!(parts(&std::fs::read(&path).unwrap()), once);
    assert_eq!(once["xl/media/image1.png"], vec![0, 1, 2, 255]);
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
}
#[test]
fn patch_budgets_signed_sources_and_calculation_chain_edits_are_guarded() {
    let mut editor = WorkbookEditor::with_options(
        Cursor::new(source()),
        EditorOptions {
            max_patch_bytes: 600,
            max_patch_cells: 1,
            ..EditorOptions::default()
        },
    )
    .unwrap();
    editor
        .set_value("Sheet", Address::new(0, 0).unwrap(), Value::Integer(2))
        .unwrap();
    let before = editor.patch_bytes();
    assert!(
        editor
            .set_value("Other", Address::new(0, 0).unwrap(), Value::Integer(3))
            .is_err()
    );
    assert_eq!(editor.patch_bytes(), before);
    assert!(
        editor
            .set_value(
                "Sheet",
                Address::new(0, 0).unwrap(),
                Value::text("x".repeat(2000).into_boxed_str())
            )
            .is_err()
    );
    assert_eq!(
        editor.pending_value("Sheet", Address::new(0, 0).unwrap()),
        Some(&Value::Integer(2))
    );
    for kind in [
        "application/vnd.openxmlformats-package.digital-signature-xmlsignature+xml",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.calcChain+xml",
    ] {
        let mut data = parts(&source());
        let types = String::from_utf8(data["[Content_Types].xml"].clone())
            .unwrap()
            .replace(
                "</Types>",
                &format!(
                    "<Override PartName=\"/custom/guard.xml\" ContentType=\"{kind}\"/></Types>"
                ),
            );
        data.insert("[Content_Types].xml".into(), types.into_bytes());
        data.insert("custom/guard.xml".into(), b"<opaque/>".to_vec());
        let mut editor = WorkbookEditor::with_options(
            Cursor::new(packed(&data)),
            EditorOptions {
                calculation_chain: CalculationChainPolicy::RejectEdits,
                ..EditorOptions::default()
            },
        )
        .unwrap();
        // Signatures do not block edits; only the chain policy does. Saving an
        // edited signed package removes the signature, which needs consent.
        let result = editor.set_value("Sheet", Address::new(0, 0).unwrap(), Value::Integer(9));
        if kind.contains("calcChain") {
            assert_eq!(result.unwrap_err().kind(), ErrorKind::InvalidState);
            assert!(
                editor
                    .save(Cursor::new(Vec::new()), SaveOptions::default())
                    .is_ok()
            );
        } else {
            result.unwrap();
            let error = editor
                .save(Cursor::new(Vec::new()), SaveOptions::default())
                .unwrap_err();
            assert_eq!(error.kind(), ErrorKind::Unsupported);
            assert!(error.message().contains("digital signature"));
        }
    }
}
#[test]
fn signature_declared_as_a_default_content_type_requires_save_consent() {
    let mut data = parts(&source());
    let types = data.get_mut("[Content_Types].xml").unwrap();
    *types = String::from_utf8(std::mem::take(types))
        .unwrap()
        .replace(
            "</Types>",
            "<Default Extension=\"sig\" ContentType=\"application/vnd.openxmlformats-package.digital-signature-xmlsignature+xml\"/></Types>",
        )
        .into_bytes();
    data.insert("custom/guard.sig".into(), b"<opaque/>".to_vec());
    let mut editor = WorkbookEditor::new(Cursor::new(packed(&data))).unwrap();
    editor
        .set_value("Sheet", Address::new(0, 0).unwrap(), Value::Integer(9))
        .unwrap();
    let error = editor
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Unsupported);
    assert!(error.message().contains("digital signature"));
}

#[test]
fn source_inventory_and_rewritten_part_limits_are_enforced() {
    let options = EditorOptions {
        resources: ResourceLimits {
            max_metadata_bytes: 2000,
            ..ResourceLimits::default()
        },
        ..EditorOptions::default()
    };
    assert!(WorkbookEditor::with_options(Cursor::new(rich_source()), options).is_err());
    let mut data = parts(&source());
    data.insert("xl/worksheets/sheet1.xml".into(),format!("<worksheet xmlns=\"{MAIN}\"><sheetData><row><c><v>1</v></c></row></sheetData></worksheet>").into_bytes());
    // The largest metadata part fits, but the replacement can exceed it.
    let largest = data.values().map(|value| value.len() as u64).max().unwrap();
    let mut editor = WorkbookEditor::with_options(
        Cursor::new(packed(&data)),
        EditorOptions {
            resources: ResourceLimits {
                max_part_bytes: largest + 100,
                ..ResourceLimits::default()
            },
            ..EditorOptions::default()
        },
    )
    .unwrap();
    editor
        .set_value(
            "Sheet",
            Address::new(0, 0).unwrap(),
            Value::text("x".repeat(largest as usize + 200).into_boxed_str()),
        )
        .unwrap();
    assert!(
        editor
            .save(Cursor::new(Vec::new()), SaveOptions::default())
            .is_err()
    );
}

#[test]
fn editor_auto_and_explicit_budgets_share_the_reader_policy() {
    use crabxl_core::{AutoMemory, MemoryPolicy, MemorySource};
    let mut allowances = Vec::new();
    for available in [32 * 1024 * 1024, 1024 * 1024 * 1024] {
        let editor = WorkbookEditor::with_options(
            Cursor::new(source()),
            EditorOptions {
                memory_policy: MemoryPolicy::Auto(AutoMemory {
                    available_bytes: Some(available),
                    ..AutoMemory::default()
                }),
                ..EditorOptions::default()
            },
        )
        .unwrap();
        assert_eq!(
            editor.memory_allowance().memory_source,
            MemorySource::CallerAvailability
        );
        assert_eq!(
            editor.patch_allowance(),
            editor.memory_allowance().retained_data_bytes
        );
        allowances.push(editor.patch_allowance());
    }
    assert!(allowances[1] > allowances[0]);
    let editor = WorkbookEditor::with_options(
        Cursor::new(source()),
        EditorOptions {
            memory_policy: MemoryPolicy::Budget(4 * 1024 * 1024),
            max_patch_bytes: 1000,
            ..EditorOptions::default()
        },
    )
    .unwrap();
    assert_eq!(editor.patch_allowance(), 1000);
    assert_eq!(
        editor.memory_allowance().memory_source,
        MemorySource::ExplicitBudget
    );
    assert!(
        WorkbookEditor::with_options(
            Cursor::new(source()),
            EditorOptions {
                memory_policy: MemoryPolicy::Budget(1),
                ..EditorOptions::default()
            }
        )
        .is_err()
    );
}
#[test]
fn injected_output_failure_retains_source_overlays_and_allows_retry() {
    struct Failure {
        position: u64,
    }
    impl Write for Failure {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("Injected edit output failure"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl std::io::Seek for Failure {
        fn seek(&mut self, from: std::io::SeekFrom) -> std::io::Result<u64> {
            if let std::io::SeekFrom::Start(position) = from {
                self.position = position;
            }
            Ok(self.position)
        }
    }
    let mut editor = WorkbookEditor::new(Cursor::new(rich_source())).unwrap();
    editor
        .set_value("Sheet", Address::new(0, 0).unwrap(), Value::Integer(7))
        .unwrap();
    let error = match editor.save(Failure { position: 0 }, SaveOptions::default()) {
        Ok(_) => panic!("Injected failure unexpectedly succeeded"),
        Err(error) => error,
    };
    assert_eq!(error.kind(), ErrorKind::Io);
    assert!(std::error::Error::source(&error).is_some());
    assert_eq!(
        editor.pending_value("Sheet", Address::new(0, 0).unwrap()),
        Some(&Value::Integer(7))
    );
    let (output, _) = editor
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    assert_eq!(
        WorkbookReader::new(output)
            .unwrap()
            .read_sheet("Sheet")
            .unwrap()
            .rows[0]
            .cells[0]
            .value,
        Value::Integer(7)
    );
}
#[test]
fn optional_validation_detects_opaque_part_crc_corruption() {
    let mut data = parts(&source());
    data.insert("custom/binary.bin".into(), b"payload CRC marker".to_vec());
    // Stored opaque entry makes corruption reproducible without changing ZIP metadata.
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in &data {
        zip.start_file(
            name,
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        zip.write_all(bytes).unwrap();
    }
    let mut bytes = zip.finish().unwrap().into_inner();
    let position = bytes
        .windows(b"payload CRC marker".len())
        .position(|bytes| bytes == b"payload CRC marker")
        .unwrap();
    bytes[position] ^= 1;
    let mut editor = WorkbookEditor::new(Cursor::new(bytes)).unwrap();
    assert!(
        editor
            .save(Cursor::new(Vec::new()), SaveOptions::default())
            .is_ok()
    );
    assert!(
        editor
            .save(
                Cursor::new(Vec::new()),
                SaveOptions {
                    verify_unchanged: true,
                    ..Default::default()
                }
            )
            .is_err()
    );
}

#[test]
fn shared_string_ids_rich_runs_and_optional_reference_counts_remain_consistent() {
    let mut data = parts(&source());
    let types=String::from_utf8(data["[Content_Types].xml"].clone()).unwrap().replace("</Types>","<Override PartName=\"/custom/strings.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml\"/></Types>");
    data.insert("[Content_Types].xml".into(), types.into_bytes());
    data.insert("custom/strings.xml".into(),format!("<sst xmlns=\"{MAIN}\" xmlns:x=\"urn:custom\" count=\"2\" uniqueCount=\"1\" x:flag=\"keep\"><si><r><rPr><b/></rPr><t xml:space=\"preserve\"> shared </t></r></si></sst>").into_bytes());
    data.insert("xl/worksheets/sheet1.xml".into(),format!("<worksheet xmlns=\"{MAIN}\"><sheetData><row><c t=\"s\"><v>0</v></c><c t=\"s\"><v>0</v></c></row></sheetData></worksheet>").into_bytes());
    let mut editor = WorkbookEditor::new(Cursor::new(packed(&data))).unwrap();
    editor
        .set_value(
            "Sheet",
            Address::new(0, 0).unwrap(),
            Value::text("new inline text"),
        )
        .unwrap();
    let (output, stats) = editor
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    assert_eq!(stats.rewritten_parts, 4);
    let actual = parts(output.get_ref());
    let strings = String::from_utf8(actual["custom/strings.xml"].clone()).unwrap();
    assert!(!strings.contains(" count="));
    assert!(strings.contains("uniqueCount=\"1\""));
    assert!(strings.contains(" shared "));
    assert!(strings.contains("<b></b>"));
    assert!(strings.contains("x:flag=\"keep\""));
    let sheet = String::from_utf8(actual["xl/worksheets/sheet1.xml"].clone()).unwrap();
    assert!(sheet.contains("new inline text"));
    assert!(sheet.contains("t=\"s\" r=\"B1\"><v>0</v>"));
}

#[test]
fn upserts_fill_sparse_gaps_and_preserve_inferred_positions_and_row_metadata() {
    let mut data = parts(&source());
    data.insert("xl/worksheets/sheet1.xml".into(),format!("<worksheet xmlns=\"{MAIN}\" xmlns:x=\"urn:opaque\"><dimension ref=\"C2:D3\"/><sheetData><row r=\"2\" spans=\"3:4\" ht=\"22\"><c r=\"C2\"><v>3</v></c><c><v>4</v></c><extLst><x:keep/></extLst></row><row><c><v>5</v></c></row></sheetData></worksheet>").into_bytes());
    let mut editor = WorkbookEditor::new(Cursor::new(packed(&data))).unwrap();
    for (row, column, value) in [
        (0, 0, 10),
        (1, 0, 20),
        (1, 1, 21),
        (1, 4, 24),
        (2, 2, 32),
        (999_999, 16_383, 99),
    ] {
        editor
            .upsert_value(
                "Sheet",
                Address::new(row, column).unwrap(),
                Value::Integer(value),
            )
            .unwrap();
    }
    let before = editor.patch_bytes();
    let (saved, _) = editor
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    let output = parts(saved.get_ref());
    let xml = String::from_utf8(output["xl/worksheets/sheet1.xml"].clone()).unwrap();
    assert!(xml.contains("ref=\"A1:XFD1000000\""));
    assert!(xml.contains("ht=\"22\" r=\"2\""));
    assert!(!xml.contains("spans="));
    assert!(xml.find("r=\"E2\"").unwrap() < xml.find("<extLst>").unwrap());
    assert!(xml.contains("<x:keep>"));
    // Row extension decoding is still staged. Its preservation is asserted
    // above; omit that opaque subtree only from the scalar readback fixture.
    let mut readable = output.clone();
    readable.insert(
        "xl/worksheets/sheet1.xml".into(),
        xml.replace("<extLst><x:keep></x:keep></extLst>", "")
            .into_bytes(),
    );
    let mut reader = WorkbookReader::new(Cursor::new(packed(&readable))).unwrap();
    let sheet = reader.read_sheet("Sheet").unwrap();
    let actual: Vec<_> = sheet
        .rows
        .iter()
        .flat_map(|row| row.cells.iter())
        .map(|cell| (cell.address.to_string(), cell.value.clone()))
        .collect();
    let expected = [
        ("A1", 10),
        ("A2", 20),
        ("B2", 21),
        ("C2", 3),
        ("D2", 4),
        ("E2", 24),
        ("A3", 5),
        ("C3", 32),
        ("XFD1000000", 99),
    ];
    assert_eq!(
        actual,
        expected
            .into_iter()
            .map(|(address, value)| (address.to_string(), Value::Integer(value)))
            .collect::<Vec<_>>()
    );
    assert_eq!(editor.patch_bytes(), before);
    let (second, _) = editor
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    assert_eq!(parts(second.get_ref()), output);
}
#[test]
fn upserts_create_rows_in_empty_strict_sheet_and_reject_non_anchor_merges_atomically() {
    let mut data = parts(&source());
    let strict = "http://purl.oclc.org/ooxml/spreadsheetml/main";
    data.insert(
        "xl/worksheets/sheet1.xml".into(),
        format!("<s:worksheet xmlns:s=\"{strict}\"><s:sheetData/></s:worksheet>").into_bytes(),
    );
    let mut editor = WorkbookEditor::new(Cursor::new(packed(&data))).unwrap();
    editor
        .upsert_value("Sheet", Address::new(2, 3).unwrap(), Value::text(" new "))
        .unwrap();
    let (saved, _) = editor
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    let mut reader = WorkbookReader::new(saved).unwrap();
    let sheet = reader.read_sheet("Sheet").unwrap();
    assert_eq!(sheet.rows[0].cells[0].address, Address::new(2, 3).unwrap());
    assert_eq!(sheet.rows[0].cells[0].value, Value::text(" new "));
    data.insert("xl/worksheets/sheet1.xml".into(),format!("<worksheet xmlns=\"{MAIN}\"><sheetData/><mergeCells count=\"1\"><mergeCell ref=\"A1:C3\"/></mergeCells></worksheet>").into_bytes());
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("output.xlsx");
    std::fs::write(&target, b"original").unwrap();
    let mut editor = WorkbookEditor::new(Cursor::new(packed(&data))).unwrap();
    editor
        .upsert_value("Sheet", Address::new(1, 1).unwrap(), Value::Integer(7))
        .unwrap();
    assert_eq!(
        editor
            .save_path(&target, SaveOptions::default())
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidData
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"original");
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    editor.clear_edits();
    editor
        .upsert_value("Sheet", Address::new(0, 0).unwrap(), Value::Integer(7))
        .unwrap();
    assert!(editor.save_path(&target, SaveOptions::default()).is_ok());
}

fn calculation_chain_source() -> BTreeMap<String, Vec<u8>> {
    let mut data = parts(&rich_source());
    let types=String::from_utf8(data["[Content_Types].xml"].clone()).unwrap().replace("</Types>","<Override PartName=\"/custom/order.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.calcChain+xml\"/></Types>");
    data.insert("[Content_Types].xml".into(), types.into_bytes());
    let rels=String::from_utf8(data["xl/_rels/workbook.xml.rels"].clone()).unwrap().replace("</Relationships>","<Relationship Id=\"order\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/calcChain\" Target=\"../custom/order.xml\"/></Relationships>");
    data.insert("xl/_rels/workbook.xml.rels".into(), rels.into_bytes());
    data.insert(
        "custom/order.xml".into(),
        format!("<calcChain xmlns=\"{MAIN}\"><c r=\"B1\" i=\"1\"/></calcChain>").into_bytes(),
    );
    data.insert(
        "custom/_rels/order.xml.rels".into(),
        b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"/>"
            .to_vec(),
    );
    data
}
#[test]
fn edited_chain_removes_part_and_package_refs_with_repeat_save_and_revert() {
    let data = calculation_chain_source();
    let mut editor = WorkbookEditor::new(Cursor::new(packed(&data))).unwrap();
    let unchanged = editor
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    assert_eq!(parts(unchanged.0.get_ref()), data);
    editor
        .set_value("Sheet", Address::new(0, 0).unwrap(), Value::Integer(9))
        .unwrap();
    for _ in 0..2 {
        let (saved, stats) = editor
            .save(
                Cursor::new(Vec::new()),
                SaveOptions {
                    verify_unchanged: true,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(stats.removed_parts, 2);
        let changed = parts(saved.get_ref());
        assert!(!changed.contains_key("custom/order.xml"));
        assert!(!changed.contains_key("custom/_rels/order.xml.rels"));
        assert!(
            !String::from_utf8(changed["[Content_Types].xml"].clone())
                .unwrap()
                .contains("calcChain")
        );
        let rels = String::from_utf8(changed["xl/_rels/workbook.xml.rels"].clone()).unwrap();
        assert!(
            !rels.contains("calcChain") && rels.contains("worksheet") && rels.contains("styles")
        );
        for name in [
            "xl/media/image1.png",
            "xl/vbaProject.bin",
            "custom/original.xml",
        ] {
            assert_eq!(changed[name], data[name]);
        }
        let xml = String::from_utf8(changed["xl/workbook.xml"].clone()).unwrap();
        assert!(xml.contains("fullCalcOnLoad=\"1\"") && xml.contains("forceFullCalc=\"1\""));
        let mut read = WorkbookReader::new(saved).unwrap();
        assert_eq!(
            read.read_sheet("Sheet").unwrap().rows[0].cells[0].value,
            Value::Integer(9)
        );
    }
    editor.clear_edits();
    let (saved, stats) = editor
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    assert_eq!(stats.removed_parts, 0);
    assert_eq!(parts(saved.get_ref()), data);
}
#[test]
fn foreign_chain_consumers_and_chain_extensions_reject_edits_without_loss() {
    for (name, xml) in [
        (
            "xl/worksheets/_rels/sheet1.xml.rels",
            "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"opaque\" Type=\"urn:unknown\" Target=\"../../custom/order.xml\"/></Relationships>",
        ),
        (
            "custom/_rels/order.xml.rels",
            "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"opaque\" Type=\"urn:unknown\" Target=\"original.xml\"/></Relationships>",
        ),
    ] {
        let mut data = calculation_chain_source();
        data.insert(name.into(), xml.as_bytes().to_vec());
        let mut editor = WorkbookEditor::new(Cursor::new(packed(&data))).unwrap();
        editor
            .set_value("Sheet", Address::new(0, 0).unwrap(), Value::Integer(9))
            .unwrap();
        let (saved, _) = editor
            .save(Cursor::new(Vec::new()), SaveOptions::default())
            .unwrap();
        let mut read = WorkbookReader::new(saved).unwrap();
        assert_eq!(
            read.read_sheet("Sheet").unwrap().rows[0].cells[0].value,
            Value::Integer(9)
        );
    }
}
#[test]
fn strict_chain_relationships_are_removed_but_untyped_targets_are_guarded() {
    let mut data = calculation_chain_source();
    data.remove("custom/_rels/order.xml.rels");
    let rels = String::from_utf8(data["xl/_rels/workbook.xml.rels"].clone())
        .unwrap()
        .replace(
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/calcChain",
            "http://purl.oclc.org/ooxml/officeDocument/relationships/calcChain",
        );
    data.insert("xl/_rels/workbook.xml.rels".into(), rels.into_bytes());
    let mut editor = WorkbookEditor::new(Cursor::new(packed(&data))).unwrap();
    editor
        .set_value("Other", Address::new(0, 0).unwrap(), Value::Integer(3))
        .unwrap();
    let (saved, stats) = editor
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    assert_eq!(stats.removed_parts, 1);
    assert!(
        !String::from_utf8(parts(saved.get_ref())["xl/_rels/workbook.xml.rels"].clone())
            .unwrap()
            .contains("calcChain")
    );
    let types = String::from_utf8(data["[Content_Types].xml"].clone())
        .unwrap()
        .replace(
            "application/vnd.openxmlformats-officedocument.spreadsheetml.calcChain+xml",
            "application/x-opaque",
        );
    data.insert("[Content_Types].xml".into(), types.into_bytes());
    let mut editor = WorkbookEditor::new(Cursor::new(packed(&data))).unwrap();
    editor
        .set_value("Other", Address::new(0, 0).unwrap(), Value::Integer(3))
        .unwrap();
    let (saved, _) = editor
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    let mut read = WorkbookReader::new(saved).unwrap();
    assert_eq!(
        read.read_sheet("Other").unwrap().rows[0].cells[0].value,
        Value::Integer(3)
    );
}

#[test]
fn chain_graph_scan_is_bounded_and_alternate_consumers_guarded() {
    let mut data = calculation_chain_source();
    let xml = format!(
        "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><!--{}--></Relationships>",
        "x".repeat(9000)
    );
    data.insert("custom/_rels/original.xml.rels".into(), xml.into_bytes());
    let error = WorkbookEditor::with_options(
        Cursor::new(packed(&data)),
        EditorOptions {
            resources: ResourceLimits {
                max_metadata_bytes: 8192,
                ..ResourceLimits::default()
            },
            ..EditorOptions::default()
        },
    )
    .err()
    .unwrap();
    assert_eq!(error.kind(), ErrorKind::LimitExceeded);
    data.remove("custom/_rels/original.xml.rels");
    data.insert("custom/_rels/original.xml.rels".into(),b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><mc:AlternateContent xmlns:mc=\"http://schemas.openxmlformats.org/markup-compatibility/2006\"><mc:Choice Requires=\"x\" xmlns:x=\"urn:unknown\"><Relationship Id=\"chain\" Type=\"urn:opaque\" Target=\"order.xml\"/></mc:Choice></mc:AlternateContent></Relationships>".to_vec());
    let mut editor = WorkbookEditor::new(Cursor::new(packed(&data))).unwrap();
    editor
        .set_value("Sheet", Address::new(0, 0).unwrap(), Value::Integer(9))
        .unwrap();
    editor.clear_edits();
    assert_eq!(
        parts(
            editor
                .save(Cursor::new(Vec::new()), SaveOptions::default())
                .unwrap()
                .0
                .get_ref()
        ),
        data
    );
}

#[test]
fn structured_formula_targets_replace_without_rewriting_unrelated_cells() {
    use crabxl_core::{FormulaMetadata, FormulaRange, FormulaType};
    for (kind, xml_type) in [
        (FormulaType::Array, "array"),
        (FormulaType::DataTable, "dataTable"),
    ] {
        let mut data = parts(&source());
        data.insert("xl/worksheets/sheet1.xml".into(), format!("<worksheet xmlns=\"{MAIN}\"><sheetData><row r=\"1\"><c r=\"A1\"><f t=\"{xml_type}\" ref=\"A1:B2\"/><v>5</v></c><c r=\"B1\"><v>7</v></c></row></sheetData></worksheet>").into_bytes());
        data.insert("xl/worksheets/sheet2.xml".into(), format!("<worksheet xmlns=\"{MAIN}\"><sheetData><row r=\"1\"><c r=\"A1\"><v>19</v></c></row></sheetData></worksheet>").into_bytes());
        let untouched = data["xl/worksheets/sheet2.xml"].clone();
        let mut editor = WorkbookEditor::new(Cursor::new(packed(&data))).unwrap();
        let formula = Formula::with_metadata(
            "",
            None,
            FormulaMetadata {
                kind: kind.clone(),
                reference: Some(FormulaRange::from_xml("A1:B3").unwrap()),
                ..Default::default()
            },
        )
        .unwrap();
        editor
            .set_value(
                "Sheet",
                Address::new(0, 0).unwrap(),
                Value::Formula(Box::new(formula)),
            )
            .unwrap();
        for _ in 0..2 {
            let (output, _) = editor
                .save(Cursor::new(Vec::new()), SaveOptions::default())
                .unwrap();
            assert_eq!(
                parts(output.get_ref())["xl/worksheets/sheet2.xml"],
                untouched
            );
            let mut reader = WorkbookReader::new(output).unwrap();
            let sheet = reader.read_sheet("Sheet").unwrap();
            let Value::Formula(formula) = &sheet.rows[0].cells[0].value else {
                panic!("Expected structured formula");
            };
            assert_eq!(formula.formula_type(), kind);
            assert_eq!(
                formula
                    .metadata()
                    .unwrap()
                    .reference
                    .as_ref()
                    .unwrap()
                    .spelling(),
                "A1:B3"
            );
            assert!(formula.cached().is_none());
            assert_eq!(sheet.rows[0].cells[1].value, Value::Integer(7));
        }
    }
}

#[test]
fn nonfinite_editor_policy_rejects_by_default_and_blanks_on_request() {
    let mut strict = WorkbookEditor::new(Cursor::new(source())).unwrap();
    assert_eq!(
        strict
            .set_value(
                "Sheet",
                Address::new(0, 0).unwrap(),
                Value::Number(f64::INFINITY)
            )
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidData
    );
    let (unchanged, _) = strict
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    let mut reader = WorkbookReader::new(unchanged).unwrap();
    assert_eq!(
        reader.read_sheet("Sheet").unwrap().rows[0].cells[0].value,
        Value::Integer(1)
    );
    let mut blanking = WorkbookEditor::with_options(
        Cursor::new(source()),
        EditorOptions {
            non_finite: crabxl_xlsx::NonFiniteWritePolicy::Blank,
            ..Default::default()
        },
    )
    .unwrap();
    blanking
        .set_value(
            "Sheet",
            Address::new(0, 0).unwrap(),
            Value::Number(f64::NEG_INFINITY),
        )
        .unwrap();
    let (output, _) = blanking
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    let mut reader = WorkbookReader::new(output).unwrap();
    assert_eq!(
        reader.read_sheet("Sheet").unwrap().rows[0].cells[0].value,
        Value::Empty
    );
}

#[test]
fn replacing_annotated_cells_drops_only_target_references_and_preserves_metadata_parts() {
    let mut data = parts(&source());
    data.insert("xl/worksheets/sheet1.xml".into(), format!("<worksheet xmlns=\"{MAIN}\"><sheetData><row r=\"1\"><c r=\"A1\" cm=\"1\" vm=\"2\"><f t=\"array\" ref=\"A1:A2\">_xlfn.SEQUENCE(2)</f><v>7</v></c><c r=\"B1\" cm=\"1\" vm=\"2\"><v>42</v></c></row></sheetData></worksheet>").into_bytes());
    let metadata = format!(
        "<metadata xmlns=\"{MAIN}\"><extLst><ext uri=\"opaque-source\"/></extLst></metadata>"
    )
    .into_bytes();
    data.insert("xl/metadata.xml".into(), metadata.clone());
    data.insert("xl/worksheets/sheet2.xml".into(), format!("<worksheet xmlns=\"{MAIN}\"><sheetData><row r=\"1\"><c><v>11</v></c></row></sheetData></worksheet>").into_bytes());
    let other = data["xl/worksheets/sheet2.xml"].clone();
    let mut editor = WorkbookEditor::new(Cursor::new(packed(&data))).unwrap();
    editor
        .set_value("Sheet", Address::new(0, 0).unwrap(), Value::Integer(88))
        .unwrap();
    for _ in 0..2 {
        let (output, _) = editor
            .save(Cursor::new(Vec::new()), SaveOptions::default())
            .unwrap();
        let actual = parts(output.get_ref());
        assert_eq!(actual["xl/metadata.xml"], metadata);
        assert_eq!(actual["xl/worksheets/sheet2.xml"], other);
        let xml = String::from_utf8(actual["xl/worksheets/sheet1.xml"].clone()).unwrap();
        assert_eq!(xml.matches("cm=\"1\"").count(), 1);
        assert_eq!(xml.matches("vm=\"2\"").count(), 1);
        let mut book = WorkbookReader::new(output).unwrap();
        let values = book.read_sheet("Sheet").unwrap();
        assert_eq!(values.rows[0].cells[0].value, Value::Integer(88));
        assert_eq!(values.rows[0].cells[1].value, Value::Integer(42));
    }
}

#[test]
fn assigned_formula_attributes_follow_the_same_writer_policy_on_repeated_saves() {
    use crabxl_core::{DataTableOptions, FormulaMetadata, FormulaRange, FormulaType};
    use crabxl_xlsx::FormulaWritePolicy;
    for policy in [
        FormulaWritePolicy::OmitDefaults,
        FormulaWritePolicy::RetainExplicit,
    ] {
        let mut editor = WorkbookEditor::with_options(
            Cursor::new(source()),
            EditorOptions {
                formula_attributes: policy,
                ..Default::default()
            },
        )
        .unwrap();
        let formula = Formula::with_metadata(
            "",
            None,
            FormulaMetadata {
                kind: FormulaType::DataTable,
                reference: Some(FormulaRange::from_xml("A1:B2").unwrap()),
                data_table: Some(Box::new(DataTableOptions {
                    two_dimensions: Some(false.into()),
                    input1: Some("".into()),
                    ..Default::default()
                })),
                ..Default::default()
            },
        )
        .unwrap();
        editor
            .set_value(
                "Sheet",
                Address::new(0, 0).unwrap(),
                Value::Formula(Box::new(formula)),
            )
            .unwrap();
        for _ in 0..2 {
            let (output, _) = editor
                .save(Cursor::new(Vec::new()), SaveOptions::default())
                .unwrap();
            let entries = parts(output.get_ref());
            let xml = std::str::from_utf8(&entries["xl/worksheets/sheet1.xml"]).unwrap();
            assert_eq!(
                xml.contains("dt2D=\"0\""),
                policy == FormulaWritePolicy::RetainExplicit
            );
            assert_eq!(
                xml.contains("r1=\"\""),
                policy == FormulaWritePolicy::RetainExplicit
            );
        }
    }
}

#[test]
fn known_structured_literal_flags_can_be_replaced_without_relaxing_graph_guards() {
    use crabxl_core::{FormulaFlag, FormulaFlags, FormulaMetadata, FormulaReference, FormulaType};
    for (kind, hints, allowed) in [
        ("dataTable", "ca=\"opaque\"", true),
        ("dataTable", "ca=\"quoted &amp; value\"", true),
        ("array", "aca=\"opaque\"", true),
        // Unknown attributes are dropped, as in openpyxl.
        ("dataTable", "ca=\"opaque\" custom=\"unknown\"", true),
        ("future", "", false),
        // A replaced shared master expands its followers, as in openpyxl.
        ("shared", "si=\"1\"", true),
    ] {
        let mut data = parts(&source());
        data.insert("xl/worksheets/sheet1.xml".into(), format!("<worksheet xmlns=\"{MAIN}\"><sheetData><row r=\"1\"><c r=\"A1\"><f t=\"{kind}\" ref=\"A1:B2\" {hints}>1</f></c><c r=\"B1\"><v>7</v></c></row></sheetData></worksheet>").into_bytes());
        data.insert("xl/worksheets/sheet2.xml".into(), format!("<worksheet xmlns=\"{MAIN}\"><sheetData><row r=\"1\"><c r=\"A1\"><v>19</v></c></row></sheetData></worksheet>").into_bytes());
        let untouched = data["xl/worksheets/sheet2.xml"].clone();
        let mut editor = WorkbookEditor::new(Cursor::new(packed(&data))).unwrap();
        let formula = Formula::with_optional_expression(
            None,
            None,
            FormulaMetadata {
                kind: FormulaType::DataTable,
                reference: Some(FormulaReference::from_literal("A1:B3")),
                flags: FormulaFlags {
                    calculate_cell: Some(FormulaFlag::from_literal("updated flag")),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap();
        editor
            .set_value(
                "Sheet",
                Address::new(0, 0).unwrap(),
                Value::Formula(Box::new(formula)),
            )
            .unwrap();
        for _ in 0..2 {
            let output = editor.save(Cursor::new(Vec::new()), SaveOptions::default());
            if !allowed {
                assert!(output.is_err());
                continue;
            }
            let (output, _) = output.unwrap();
            assert_eq!(
                parts(output.get_ref())["xl/worksheets/sheet2.xml"],
                untouched
            );
            let mut reader = WorkbookReader::new(output).unwrap();
            let loaded = reader.read_sheet("Sheet").unwrap();
            let Value::Formula(formula) = &loaded.rows[0].cells[0].value else {
                panic!("Lost table")
            };
            assert_eq!(
                formula
                    .metadata()
                    .unwrap()
                    .flags
                    .calculate_cell
                    .as_ref()
                    .unwrap()
                    .source(),
                Some("updated flag")
            );
            assert_eq!(loaded.rows[0].cells[1].value, Value::Integer(7));
        }
    }
}

#[test]
fn replacing_a_shared_master_expands_its_followers() {
    let mut data = parts(&source());
    data.insert("xl/worksheets/sheet1.xml".into(), format!("<worksheet xmlns=\"{MAIN}\"><sheetData><row r=\"1\"><c r=\"A1\"><f t=\"shared\" ref=\"A1:A3\" si=\"0\">B1*2</f><v>2</v></c></row><row r=\"2\"><c r=\"A2\"><f t=\"shared\" si=\"0\"/><v>4</v></c></row><row r=\"3\"><c r=\"A3\"><f t=\"shared\" si=\"0\"/><v>6</v></c></row></sheetData></worksheet>").into_bytes());
    let mut editor = WorkbookEditor::new(Cursor::new(packed(&data))).unwrap();
    editor
        .set_value("Sheet", Address::new(0, 0).unwrap(), Value::Integer(5))
        .unwrap();
    let (saved, _) = editor
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    let xml =
        String::from_utf8(parts(saved.get_ref())["xl/worksheets/sheet1.xml"].clone()).unwrap();
    assert!(!xml.contains("t=\"shared\""), "{xml}");
    let sheet = WorkbookReader::new(saved)
        .unwrap()
        .read_sheet("Sheet")
        .unwrap();
    assert_eq!(sheet.rows[0].cells[0].value, Value::Integer(5));
    for (row, expected) in [(1, "B2*2"), (2, "B3*2")] {
        let Value::Formula(formula) = &sheet.rows[row].cells[0].value else {
            panic!("follower lost its formula");
        };
        assert_eq!(formula.expression(), expected);
    }
}

#[test]
fn rewriting_features_with_unmodeled_source_content_needs_consent() {
    let mut data = parts(&source());
    data.insert(
        "xl/worksheets/sheet1.xml".into(),
        format!(
            "<worksheet xmlns=\"{MAIN}\"><sheetData><row r=\"1\"><c r=\"A1\"><v>1</v></c></row></sheetData><sheetProtection sheet=\"1\" futureFlag=\"1\"/></worksheet>"
        )
        .into_bytes(),
    );
    let input = packed(&data);
    let change = |editor: &mut WorkbookEditor<Cursor<Vec<u8>>>| {
        let mut features = editor.sheet_features("Sheet").unwrap();
        let protection = features.protection.as_mut().unwrap();
        assert!(protection.sheet);
        protection.sheet = false;
        editor.set_sheet_features("Sheet", features).unwrap();
    };

    // Unchanged features keep the source bytes, so saving needs no consent.
    let mut unchanged = WorkbookEditor::new(Cursor::new(input.clone())).unwrap();
    unchanged
        .set_value("Sheet", Address::new(0, 0).unwrap(), Value::Integer(2))
        .unwrap();
    unchanged
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();

    let mut strict = WorkbookEditor::new(Cursor::new(input.clone())).unwrap();
    change(&mut strict);
    let error = strict
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Unsupported);
    assert!(
        error.message().contains("sheet 'Sheet'"),
        "{}",
        error.message()
    );

    let mut allowing = WorkbookEditor::with_options(
        Cursor::new(input),
        EditorOptions {
            data_loss: crabxl_xlsx::DataLossPolicy::Allow,
            ..EditorOptions::default()
        },
    )
    .unwrap();
    change(&mut allowing);
    let (output, _) = allowing
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    let xml =
        String::from_utf8(parts(output.get_ref())["xl/worksheets/sheet1.xml"].clone()).unwrap();
    assert!(!xml.contains("futureFlag"));
}

#[test]
fn preserves_safe_modern_alternate_content_in_workbook_and_worksheet() {
    let mut data = parts(&source());
    let wb_alt = concat!(
        "<mc:AlternateContent xmlns:mc=\"http://schemas.openxmlformats.org/markup-compatibility/2006\">",
        "<mc:Choice Requires=\"xcalcf\" xmlns:xcalcf=\"http://schemas.microsoft.com/office/spreadsheetml/2018/calcfeatures\">",
        "<xcalcf:calcFeatures><xcalcf:feature name=\"microsoft.com:RD\"/></xcalcf:calcFeatures>",
        "</mc:Choice></mc:AlternateContent>",
    );
    let ws_alt = concat!(
        "<mc:AlternateContent xmlns:mc=\"http://schemas.openxmlformats.org/markup-compatibility/2006\">",
        "<mc:Choice Requires=\"x14\" xmlns:x14=\"http://schemas.microsoft.com/office/spreadsheetml/2009/9/main\">",
        "<x14:sparklineGroups/>",
        "</mc:Choice></mc:AlternateContent>",
    );
    let wb = String::from_utf8(data["xl/workbook.xml"].clone())
        .unwrap()
        .replace("</workbook>", &format!("{wb_alt}</workbook>"));
    let ws = String::from_utf8(data["xl/worksheets/sheet1.xml"].clone())
        .unwrap()
        .replace("</worksheet>", &format!("{ws_alt}</worksheet>"));
    data.insert("xl/workbook.xml".into(), wb.into_bytes());
    data.insert("xl/worksheets/sheet1.xml".into(), ws.into_bytes());

    let mut editor = WorkbookEditor::new(Cursor::new(packed(&data))).unwrap();
    editor
        .upsert_value("Sheet", "C3".parse().unwrap(), Value::Integer(99))
        .unwrap();
    let mut views = editor.sheet_views("Sheet").unwrap();
    views.views[0].zoom_scale = Some(150);
    editor.set_sheet_views("Sheet", views.clone()).unwrap();
    let (output, _) = editor
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    let out = parts(output.get_ref());
    assert!(String::from_utf8_lossy(&out["xl/workbook.xml"]).contains("xcalcf:calcFeatures"));
    assert!(
        String::from_utf8_lossy(&out["xl/worksheets/sheet1.xml"]).contains("x14:sparklineGroups")
    );

    // An alternative wrapping a rewritten element (sheetViews) still rejects under default policy.
    let mut bad = parts(&source());
    let ws_bad = String::from_utf8(bad["xl/worksheets/sheet1.xml"].clone())
        .unwrap()
        .replace(
            "</worksheet>",
            "<mc:AlternateContent xmlns:mc=\"http://schemas.openxmlformats.org/markup-compatibility/2006\"><mc:Fallback><sheetViews/></mc:Fallback></mc:AlternateContent></worksheet>",
        );
    bad.insert("xl/worksheets/sheet1.xml".into(), ws_bad.into_bytes());
    let mut editor = WorkbookEditor::new(Cursor::new(packed(&bad))).unwrap();
    editor.set_sheet_views("Sheet", views).unwrap();
    let err = editor
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Unsupported);
}
