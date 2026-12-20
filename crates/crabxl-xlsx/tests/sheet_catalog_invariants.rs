//! Lossless-edit invariants for sheet rename, delete, and reorder.
#![allow(clippy::unwrap_used)]
use crabxl_core::drawing::{
    Chart, ChartKind, DrawingAnchor, DrawingMarker, XmlContent, XmlElement,
};
use crabxl_core::features::{
    ConditionalFormatting, ConditionalRule, ConditionalRuleType, DataValidation, DefinedName,
    PivotCache, PivotTable, ValidationType,
};
use crabxl_core::{CellAddress, CellRange, CellValue, ErrorKind, Formula, Hyperlink};
use crabxl_xlsx::{LoadOptions, LoadedWorkbook, SaveOptions};
use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};
use std::sync::Arc;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

fn package(entries: BTreeMap<String, Vec<u8>>) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for (name, data) in entries {
        writer.start_file(name, opts).unwrap();
        writer.write_all(&data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn parts(bytes: Vec<u8>) -> BTreeMap<String, Vec<u8>> {
    let mut archive = ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut out = BTreeMap::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).unwrap();
        let mut data = Vec::new();
        entry.read_to_end(&mut data).unwrap();
        out.insert(entry.name().unwrap().into_owned(), data);
    }
    out
}

fn base_workbook_with_slicers() -> BTreeMap<String, Vec<u8>> {
    let mut map = BTreeMap::new();
    map.insert(
        "[Content_Types].xml".into(),
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
  <Override PartName="/xl/worksheets/sheet2.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
  <Override PartName="/xl/worksheets/sheet3.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
  <Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/>
  <Override PartName="/xl/slicers/slicer1.xml" ContentType="application/vnd.ms-excel.slicer+xml"/>
  <Override PartName="/xl/timelines/timeline1.xml" ContentType="application/vnd.ms-excel.timeline+xml"/>
  <Override PartName="/xl/slicers/slicer2.xml" ContentType="application/vnd.ms-excel.slicer+xml"/>
</Types>"#
            .to_vec(),
    );
    map.insert(
        "_rels/.rels".into(),
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#
            .to_vec(),
    );
    map.insert(
        "xl/workbook.xml".into(),
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets>
    <sheet name="Data" sheetId="1" r:id="rId1"/>
    <sheet name="Summary" sheetId="2" r:id="rId2"/>
    <sheet name="Notes" sheetId="3" r:id="rId3"/>
  </sheets>
</workbook>"#
            .to_vec(),
    );
    map.insert(
        "xl/_rels/workbook.xml.rels".into(),
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet3.xml"/>
  <Relationship Id="rId4" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
</Relationships>"#
            .to_vec(),
    );
    map.insert(
        "xl/styles.xml".into(),
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <fonts count="1"><font><sz val="11"/><name val="Calibri"/></font></fonts>
  <fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills>
  <borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders>
  <cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>
  <cellXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/></cellXfs>
</styleSheet>"#
            .to_vec(),
    );
    map.insert(
        "xl/worksheets/sheet1.xml".into(),
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheetData>
    <row r="1"><c r="A1"><v>10</v></c></row>
    <row r="2"><c r="A2"><v>20</v></c></row>
  </sheetData>
  <extLst>
    <ext uri="{A8765BA9-456A-4DAB-B4F3-ACF838C121DE}" xmlns:x14="http://schemas.microsoft.com/office/spreadsheetml/2009/9/main">
      <x14:slicerList><x14:slicer r:id="rIdSlicer1"/></x14:slicerList>
    </ext>
    <ext uri="{7E03D99C-DC04-49d9-9315-930204A7B6E9}" xmlns:x15="http://schemas.microsoft.com/office/spreadsheetml/2010/11/main">
      <x15:timelineRefs><x15:timelineRef r:id="rIdTimeline1"/></x15:timelineRefs>
    </ext>
  </extLst>
</worksheet>"#
            .to_vec(),
    );
    map.insert(
        "xl/worksheets/_rels/sheet1.xml.rels".into(),
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdSlicer1" Type="http://schemas.microsoft.com/office/2007/relationships/slicer" Target="../slicers/slicer1.xml"/>
  <Relationship Id="rIdTimeline1" Type="http://schemas.microsoft.com/office/2011/relationships/timeline" Target="../timelines/timeline1.xml"/>
</Relationships>"#
            .to_vec(),
    );
    map.insert(
        "xl/worksheets/sheet2.xml".into(),
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheetData>
    <row r="1"><c r="A1"><f>Data!A1+[1]Data!A1</f><v>10</v></c></row>
  </sheetData>
  <extLst>
    <ext uri="{A8765BA9-456A-4DAB-B4F3-ACF838C121DE}" xmlns:x14="http://schemas.microsoft.com/office/spreadsheetml/2009/9/main">
      <x14:slicerList><x14:slicer r:id="rIdSlicer2"/></x14:slicerList>
    </ext>
  </extLst>
</worksheet>"#
            .to_vec(),
    );
    map.insert(
        "xl/worksheets/_rels/sheet2.xml.rels".into(),
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdSlicer2" Type="http://schemas.microsoft.com/office/2007/relationships/slicer" Target="../slicers/slicer2.xml"/>
</Relationships>"#
            .to_vec(),
    );
    map.insert(
        "xl/worksheets/sheet3.xml".into(),
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData><row r="1"><c r="A1"><v>99</v></c></row></sheetData>
</worksheet>"#
            .to_vec(),
    );
    map.insert(
        "xl/slicers/slicer1.xml".into(),
        b"<slicers xmlns=\"http://schemas.microsoft.com/office/spreadsheetml/2009/9/main\"><slicer name=\"S1\" cache=\"C1\"/></slicers>".to_vec(),
    );
    map.insert(
        "xl/timelines/timeline1.xml".into(),
        b"<timelines xmlns=\"http://schemas.microsoft.com/office/spreadsheetml/2010/11/main\"><timeline name=\"T1\" cache=\"TC1\"/></timelines>".to_vec(),
    );
    map.insert(
        "xl/slicers/slicer2.xml".into(),
        b"<slicers xmlns=\"http://schemas.microsoft.com/office/spreadsheetml/2009/9/main\"><slicer name=\"S2\" cache=\"C2\"/></slicers>".to_vec(),
    );
    map
}

fn make_chart_referencing(formula: &str) -> Chart {
    let mut f = XmlElement::new("c:f");
    f.children.push(XmlContent::Text(formula.into()));
    let mut num_ref = XmlElement::new("c:numRef");
    num_ref.children.push(XmlContent::Element(f));
    let mut val = XmlElement::new("c:val");
    val.children.push(XmlContent::Element(num_ref));
    let mut ser = XmlElement::new("c:ser");
    ser.children.push(XmlContent::Element(val));
    let mut bar = XmlElement::new("c:barChart");
    bar.children.push(XmlContent::Element(ser));
    let mut plot = XmlElement::new("c:plotArea");
    plot.children.push(XmlContent::Element(bar));
    let mut chart = XmlElement::new("c:chart");
    chart.children.push(XmlContent::Element(plot));
    let mut space = XmlElement::new("c:chartSpace");
    space.attributes.push((
        "xmlns:c".into(),
        "http://schemas.openxmlformats.org/drawingml/2006/chart".into(),
    ));
    space.children.push(XmlContent::Element(chart));
    let mut c = Chart::new(
        ChartKind::Bar,
        DrawingAnchor::TwoCell {
            from: DrawingMarker::new(0, 3).unwrap(),
            to: DrawingMarker::new(10, 8).unwrap(),
            edit_as: None,
        },
    )
    .unwrap();
    c.space = space;
    c
}

fn make_pivot_referencing(sheet_name: &str) -> PivotTable {
    let cache = PivotCache::worksheet(1, sheet_name, "A1:A2".parse().unwrap(), &["Val"]).unwrap();
    PivotTable::new("Pivot1", "D1:E5".parse().unwrap(), Arc::new(cache)).unwrap()
}

#[test]
fn sheet_rename_and_reorder_rewrite_all_references_and_preserve_slicers() {
    let input = base_workbook_with_slicers();
    let orig_slicer1 = input["xl/slicers/slicer1.xml"].clone();
    let orig_timeline1 = input["xl/timelines/timeline1.xml"].clone();

    let mut book =
        LoadedWorkbook::with_options(Cursor::new(package(input)), LoadOptions::default()).unwrap();
    let data = book.sheet_id("Data").unwrap();
    let summary = book.sheet_id("Summary").unwrap();
    let notes = book.sheet_id("Notes").unwrap();

    // Seed defined names (global + local), chart, pivot, CF, DV, and hyperlink on Summary.
    let mut wb_features = book.workbook_features().unwrap().clone();
    wb_features.defined_names = vec![
        DefinedName {
            name: "TotalData".into(),
            value: "Data!$A$1:$A$2".into(),
            ..Default::default()
        },
        DefinedName {
            name: "LocalData".into(),
            local_sheet_id: Some(0),
            value: "Data!$A$1".into(),
            ..Default::default()
        },
        DefinedName {
            name: "LocalNotes".into(),
            local_sheet_id: Some(2),
            value: "Notes!$A$1".into(),
            ..Default::default()
        },
    ];
    book.set_workbook_features(wb_features).unwrap();

    book.set_sheet_charts(summary, vec![make_chart_referencing("Data!$A$1:$A$2")])
        .unwrap();
    book.set_sheet_pivots(summary, vec![make_pivot_referencing("Data")])
        .unwrap();

    let mut sf = book.sheet_features(summary).unwrap().clone();
    sf.conditional_formats.push(ConditionalFormatting {
        ranges: vec!["A1:A5".parse::<CellRange>().unwrap()],
        rules: vec![ConditionalRule {
            rule_type: Some(ConditionalRuleType::Expression),
            priority: Some(1),
            formulas: vec!["Data!$A$1>0".into()],
            ..Default::default()
        }],
        ..Default::default()
    });
    sf.data_validations.validations.push(DataValidation {
        validation_type: Some(ValidationType::List),
        ranges: vec!["B1".parse::<CellRange>().unwrap()],
        formula1: Some("=Data!$A$1:$A$2".into()),
        ..Default::default()
    });
    book.set_sheet_features(summary, sf).unwrap();

    book.set_hyperlink(
        summary,
        CellAddress::new(1, 0).unwrap(),
        Some(Hyperlink {
            location: Some("Data!A1".into()),
            ..Default::default()
        }),
    )
    .unwrap();

    // Rename "Data" -> "Q1 Sales" (needs quoting!) and reorder "Notes" to position 0.
    book.rename_sheet(data, "Q1 Sales").unwrap();
    book.move_sheet(notes, 0).unwrap();

    let (saved_cursor, _) = book
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    let saved_bytes = saved_cursor.into_inner();
    let saved_parts = parts(saved_bytes.clone());

    // Untouched slicer/timeline parts survive byte-identical.
    assert_eq!(saved_parts["xl/slicers/slicer1.xml"], orig_slicer1);
    assert_eq!(saved_parts["xl/timelines/timeline1.xml"], orig_timeline1);

    // Reopen and verify every rewritten reference.
    let mut reopened =
        LoadedWorkbook::with_options(Cursor::new(saved_bytes), LoadOptions::default()).unwrap();
    let summary_id = reopened.sheet_id("Summary").unwrap();

    // Cell formula rewrote local ref and left external [1]Data!A1 untouched.
    let a1 = reopened
        .sheet(summary_id)
        .unwrap()
        .get(CellAddress::new(0, 0).unwrap())
        .unwrap();
    let CellValue::Formula(f) = &a1.value else {
        panic!("expected formula in Summary!A1");
    };
    assert_eq!(f.expression(), "'Q1 Sales'!A1+[1]Data!A1");

    // Defined names: formulas rewritten AND localSheetIds updated after reorder (Notes=0, Q1 Sales=1, Summary=2).
    let names = &reopened.workbook_features().unwrap().defined_names;
    assert_eq!(names[0].value.as_ref(), "'Q1 Sales'!$A$1:$A$2");
    assert_eq!(names[1].value.as_ref(), "'Q1 Sales'!$A$1");
    assert_eq!(names[1].local_sheet_id, Some(1));
    assert_eq!(names[2].value.as_ref(), "Notes!$A$1");
    assert_eq!(names[2].local_sheet_id, Some(0));

    // Chart series rewritten (join split XML text/entity nodes).
    fn chart_formula_text(el: &XmlElement) -> Option<String> {
        if el.local_name() == "f" {
            let mut out = String::new();
            for child in &el.children {
                if let XmlContent::Text(t) = child {
                    out.push_str(t);
                }
            }
            return Some(out);
        }
        for child in &el.children {
            if let XmlContent::Element(c) = child
                && let Some(found) = chart_formula_text(c)
            {
                return Some(found);
            }
        }
        None
    }
    assert_eq!(
        chart_formula_text(&reopened.sheet_charts(summary_id).unwrap()[0].space).as_deref(),
        Some("'Q1 Sales'!$A$1:$A$2")
    );

    // Pivot cache worksheetSource rewritten.
    let pivot_def = &reopened.sheet_pivots(summary_id).unwrap()[0]
        .cache
        .definition;
    let ws_src = pivot_def
        .child("cacheSource")
        .unwrap()
        .child("worksheetSource")
        .unwrap();
    assert_eq!(ws_src.attribute("sheet"), Some("Q1 Sales"));

    // CF and DV formulas rewritten.
    let sf_reopened = reopened.sheet_features(summary_id).unwrap();
    assert_eq!(
        sf_reopened.conditional_formats[0].rules[0].formulas[0].as_ref(),
        "'Q1 Sales'!$A$1>0"
    );
    assert_eq!(
        sf_reopened.data_validations.validations[0]
            .formula1
            .as_deref(),
        Some("='Q1 Sales'!$A$1:$A$2")
    );

    // Hyperlink internal location rewritten.
    let link = reopened
        .hyperlinks(summary_id)
        .unwrap()
        .get(CellAddress::new(1, 0).unwrap())
        .unwrap();
    assert_eq!(link.location.as_deref(), Some("'Q1 Sales'!A1"));
}

#[test]
fn sheet_delete_rewrites_refs_prunes_exclusive_slicers_and_guards_pivots() {
    let input = base_workbook_with_slicers();
    let orig_slicer2 = input["xl/slicers/slicer2.xml"].clone();

    let mut book =
        LoadedWorkbook::with_options(Cursor::new(package(input)), LoadOptions::default()).unwrap();
    let data = book.sheet_id("Data").unwrap();
    let summary = book.sheet_id("Summary").unwrap();

    // Seed defined names, chart, CF, DV, and a pivot reading from Data.
    let mut wb_features = book.workbook_features().unwrap().clone();
    wb_features.defined_names = vec![
        DefinedName {
            name: "GlobalData".into(),
            value: "Data!$A$1".into(),
            ..Default::default()
        },
        DefinedName {
            name: "LocalOnData".into(),
            local_sheet_id: Some(0),
            value: "Data!$A$1".into(),
            ..Default::default()
        },
        DefinedName {
            name: "LocalOnNotes".into(),
            local_sheet_id: Some(2),
            value: "Notes!$A$1".into(),
            ..Default::default()
        },
    ];
    book.set_workbook_features(wb_features).unwrap();
    book.set_sheet_charts(summary, vec![make_chart_referencing("Data!$A$1:$A$2")])
        .unwrap();
    book.set_sheet_pivots(summary, vec![make_pivot_referencing("Data")])
        .unwrap();

    let mut sf = book.sheet_features(summary).unwrap().clone();
    sf.conditional_formats.push(ConditionalFormatting {
        ranges: vec!["A1".parse::<CellRange>().unwrap()],
        rules: vec![ConditionalRule {
            rule_type: Some(ConditionalRuleType::Expression),
            priority: Some(1),
            formulas: vec!["Data!$A$1>0".into()],
            ..Default::default()
        }],
        ..Default::default()
    });
    sf.data_validations.validations.push(DataValidation {
        validation_type: Some(ValidationType::List),
        ranges: vec!["B1".parse::<CellRange>().unwrap()],
        formula1: Some("=Data!$A$1:$A$2".into()),
        ..Default::default()
    });
    book.set_sheet_features(summary, sf).unwrap();

    // Deleting Data while Summary's pivot cache still reads from Data must reject cleanly.
    let err = book.remove_sheet(data).err().unwrap();
    assert_eq!(err.kind(), ErrorKind::Unsupported);
    assert!(book.sheet_id("Data").is_some());

    // Clear the pivot dependency and delete Data.
    book.set_sheet_pivots(summary, Vec::new()).unwrap();
    book.remove_sheet(data).unwrap();

    let (saved_cursor, _) = book
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    let saved_bytes = saved_cursor.into_inner();
    let saved_parts = parts(saved_bytes.clone());

    // Exclusive slicer1 and timeline1 from deleted sheet1 are pruned (no orphans),
    // while surviving sheet2's slicer2 remains byte-identical!
    assert!(!saved_parts.contains_key("xl/slicers/slicer1.xml"));
    assert!(!saved_parts.contains_key("xl/timelines/timeline1.xml"));
    let ct = String::from_utf8(saved_parts["[Content_Types].xml"].clone()).unwrap();
    assert!(!ct.contains("/xl/slicers/slicer1.xml"));
    assert!(!ct.contains("/xl/timelines/timeline1.xml"));
    assert_eq!(saved_parts["xl/slicers/slicer2.xml"], orig_slicer2);

    // Reopen and verify #REF! rewrites, external ref preservation, and localSheetId shift.
    let mut reopened =
        LoadedWorkbook::with_options(Cursor::new(saved_bytes), LoadOptions::default()).unwrap();
    let summary_id = reopened.sheet_id("Summary").unwrap();

    let a1 = reopened
        .sheet(summary_id)
        .unwrap()
        .get(CellAddress::new(0, 0).unwrap())
        .unwrap();
    let CellValue::Formula(f) = &a1.value else {
        panic!("expected formula in Summary!A1");
    };
    assert_eq!(f.expression(), "#REF!+[1]Data!A1");

    let names = &reopened.workbook_features().unwrap().defined_names;
    assert_eq!(names.len(), 2);
    assert_eq!(names[0].name.as_ref(), "GlobalData");
    assert_eq!(names[0].value.as_ref(), "#REF!");
    assert_eq!(names[1].name.as_ref(), "LocalOnNotes");
    assert_eq!(names[1].local_sheet_id, Some(1));

    let chart_xml = format!("{:?}", reopened.sheet_charts(summary_id).unwrap()[0].space);
    assert!(chart_xml.contains("#REF!"), "{chart_xml}");

    let sf_reopened = reopened.sheet_features(summary_id).unwrap();
    assert_eq!(
        sf_reopened.conditional_formats[0].rules[0].formulas[0].as_ref(),
        "#REF!>0"
    );
    assert_eq!(
        sf_reopened.data_validations.validations[0]
            .formula1
            .as_deref(),
        Some("=#REF!")
    );

    // Also verify Formula construction works on the reopened workbook.
    reopened
        .upsert_value(
            summary_id,
            CellAddress::new(0, 1).unwrap(),
            CellValue::Formula(Box::new(Formula::new("=1+1", None).unwrap())),
        )
        .unwrap();
}

#[test]
fn rename_sheet_without_rewriting_leaves_formulas_and_defined_names_untouched() {
    let source = package(base_workbook_with_slicers());
    let mut wb = LoadedWorkbook::with_options(Cursor::new(source), LoadOptions::default()).unwrap();
    let data_id = wb.sheet_id("Data").unwrap();
    let mut wf = wb.workbook_features().unwrap().clone();
    wf.defined_names.push(DefinedName {
        name: "DataRange".into(),
        value: "Data!$A$1:$A$2".into(),
        ..Default::default()
    });
    wb.set_workbook_features(wf).unwrap();

    wb.rename_sheet_without_rewriting(data_id, "Q1 Sales")
        .unwrap();

    let (saved, _) = wb
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    let mut reopened =
        LoadedWorkbook::with_options(Cursor::new(saved.into_inner()), LoadOptions::default())
            .unwrap();

    assert!(reopened.sheet_id("Q1 Sales").is_some());
    let summary_id = reopened.sheet_id("Summary").unwrap();
    let a1 = reopened
        .sheet(summary_id)
        .unwrap()
        .get(CellAddress::new(0, 0).unwrap())
        .unwrap();
    let CellValue::Formula(f) = &a1.value else {
        panic!("expected formula in Summary!A1");
    };
    assert_eq!(f.expression(), "Data!A1+[1]Data!A1");
    let names = &reopened.workbook_features().unwrap().defined_names;
    assert_eq!(names[0].value.as_ref(), "Data!$A$1:$A$2");
}
