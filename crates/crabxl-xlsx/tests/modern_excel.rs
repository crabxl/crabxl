//! Lossless preservation corpus tests for modern Excel 365 OOXML packages.
#![allow(clippy::unwrap_used)]

use crabxl_core::features::{Comment, ConditionalFormatting, ConditionalRule, ConditionalRuleType};
use crabxl_core::{CellRange, CellStyle, CellValue, Font};
use crabxl_xlsx::{LoadedWorkbook, SaveOptions, WorkbookEditor, WorkbookReader};
use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const PNG_1X1: &[u8] = &[
    0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D', b'R',
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, b'I', b'D', b'A', b'T', 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', 0xAE,
    0x42, 0x60, 0x82,
];

fn pack(entries: &BTreeMap<String, Vec<u8>>) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for (name, body) in entries {
        zip.start_file(name, options).unwrap();
        zip.write_all(body).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn unpack(bytes: &[u8]) -> BTreeMap<String, Vec<u8>> {
    let mut archive = ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut out = BTreeMap::new();
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).unwrap();
        let mut body = Vec::new();
        file.read_to_end(&mut body).unwrap();
        out.insert(file.name().unwrap().into_owned(), body);
    }
    out
}

fn text_part(parts: &BTreeMap<String, Vec<u8>>, name: &str) -> String {
    String::from_utf8(
        parts
            .get(name)
            .unwrap_or_else(|| panic!("missing part {name}"))
            .clone(),
    )
    .unwrap()
}

/// Build a realistic Excel 365 workbook containing:
/// - threaded comments + persons + legacy fallback comment/VML
/// - dynamic array formula + xl/metadata.xml (XLDAPR)
/// - rich data / image-in-cell (rdRichValue, rdRichValueStructure, richValueRel, media/image1.png)
/// - slicers + slicerCaches and timelines + timelineCaches
/// - worksheet x14 dataValidations, x14 conditionalFormattings, x14 sparklineGroups
/// - table + tableColumn + autoFilter + sheetViews with <extLst>
/// - workbook <mc:AlternateContent> (x15ac:absPath, xcalcf:calcFeatures)
/// - externalLinks
/// - customXml (item1.xml + itemProps1.xml)
/// - sensitivity labels (docMetadata/LabelInfo.xml)
fn excel365_corpus() -> Vec<u8> {
    let mut p = BTreeMap::<String, Vec<u8>>::new();

    p.insert(
        "[Content_Types].xml".into(),
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">"#,
            r#"<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>"#,
            r#"<Default Extension="xml" ContentType="application/xml"/>"#,
            r#"<Default Extension="vml" ContentType="application/vnd.openxmlformats-officedocument.vmlDrawing"/>"#,
            r#"<Default Extension="png" ContentType="image/png"/>"#,
            r#"<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>"#,
            r#"<Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>"#,
            r#"<Override PartName="/xl/worksheets/sheet2.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>"#,
            r#"<Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/>"#,
            r#"<Override PartName="/xl/sharedStrings.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml"/>"#,
            r#"<Override PartName="/xl/tables/table1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.table+xml"/>"#,
            r#"<Override PartName="/xl/comments1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.comments+xml"/>"#,
            r#"<Override PartName="/xl/threadedComments/threadedComment1.xml" ContentType="application/vnd.ms-excel.threadedcomments+xml"/>"#,
            r#"<Override PartName="/xl/persons/person.xml" ContentType="application/vnd.ms-excel.person+xml"/>"#,
            r#"<Override PartName="/xl/metadata.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheetMetadata+xml"/>"#,
            r#"<Override PartName="/xl/richData/rdrichvalue.xml" ContentType="application/vnd.ms-excel.rdrichvalue+xml"/>"#,
            r#"<Override PartName="/xl/richData/rdrichvaluestructure.xml" ContentType="application/vnd.ms-excel.rdrichvaluestructure+xml"/>"#,
            r#"<Override PartName="/xl/richData/richValueRel.xml" ContentType="application/vnd.ms-excel.richvaluerel+xml"/>"#,
            r#"<Override PartName="/xl/slicers/slicer1.xml" ContentType="application/vnd.ms-excel.slicer+xml"/>"#,
            r#"<Override PartName="/xl/slicerCaches/slicerCache1.xml" ContentType="application/vnd.ms-excel.slicerCache+xml"/>"#,
            r#"<Override PartName="/xl/timelines/timeline1.xml" ContentType="application/vnd.ms-excel.timeline+xml"/>"#,
            r#"<Override PartName="/xl/timelineCaches/timelineCache1.xml" ContentType="application/vnd.ms-excel.timelineCache+xml"/>"#,
            r#"<Override PartName="/xl/externalLinks/externalLink1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.externalLink+xml"/>"#,
            r#"<Override PartName="/customXml/itemProps1.xml" ContentType="application/vnd.openxmlformats-officedocument.customXmlProperties+xml"/>"#,
            r#"<Override PartName="/docMetadata/LabelInfo.xml" ContentType="application/vnd.ms-office.classificationlabels+xml"/>"#,
            r#"</Types>"#,
        )
        .as_bytes()
        .to_vec(),
    );

    p.insert(
        "_rels/.rels".into(),
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
            r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>"#,
            r#"<Relationship Id="rId2" Type="http://schemas.microsoft.com/office/2020/02/relationships/classificationlabels" Target="docMetadata/LabelInfo.xml"/>"#,
            r#"</Relationships>"#,
        )
        .as_bytes()
        .to_vec(),
    );

    p.insert(
        "docMetadata/LabelInfo.xml".into(),
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><clbl:labelList xmlns:clbl="http://schemas.microsoft.com/office/2020/mipLabelMetadata"><clbl:label id="{11111111-1111-1111-1111-111111111111}" enabled="1" method="Standard" siteId="{22222222-2222-2222-2222-222222222222}" contentBits="0" removed="0"/></clbl:labelList>"#.as_bytes().to_vec(),
    );

    p.insert(
        "xl/workbook.xml".into(),
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="x15 xr xr6 xr10 xr2" xmlns:x15="http://schemas.microsoft.com/office/spreadsheetml/2010/11/main" xmlns:xr="http://schemas.microsoft.com/office/spreadsheetml/2014/revision" xmlns:xr6="http://schemas.microsoft.com/office/spreadsheetml/2016/revision6" xmlns:xr10="http://schemas.microsoft.com/office/spreadsheetml/2016/revision10" xmlns:xr2="http://schemas.microsoft.com/office/spreadsheetml/2015/revision2">"#,
            r#"<workbookPr defaultThemeVersion="166925"/>"#,
            r#"<mc:AlternateContent><mc:Choice Requires="x15"><x15ac:absPath url="C:\Reports\" xmlns:x15ac="http://schemas.microsoft.com/office/spreadsheetml/2010/11/ac"/></mc:Choice></mc:AlternateContent>"#,
            r#"<bookViews><workbookView activeTab="0"/></bookViews>"#,
            r#"<sheets>"#,
            r#"<sheet name="Dashboard" sheetId="1" r:id="rId1"/>"#,
            r#"<sheet name="Scratch" sheetId="2" r:id="rId2"/>"#,
            r#"</sheets>"#,
            r#"<externalReferences><externalReference r:id="rId12"/></externalReferences>"#,
            r#"<calcPr calcId="191029"/>"#,
            r#"<extLst>"#,
            r#"<ext uri="{B58B0392-4F1F-4190-BB64-5DF3571DCE5F}" xmlns:xcalcf="http://schemas.microsoft.com/office/spreadsheetml/2018/calcfeatures"><xcalcf:calcFeatures><xcalcf:feature name="microsoft.com:RD"/><xcalcf:feature name="microsoft.com:Single"/></xcalcf:calcFeatures></ext>"#,
            r#"<ext uri="{2F2917AC-EB37-4324-AD4E-5DD8C200BD13}" xmlns:x14="http://schemas.microsoft.com/office/spreadsheetml/2009/9/main"><x14:slicerCaches><x14:slicerCache r:id="rId10"/></x14:slicerCaches></ext>"#,
            r#"<ext uri="{70FC3804-8629-4243-B1F2-C7821A403874}" xmlns:x15="http://schemas.microsoft.com/office/spreadsheetml/2010/11/main"><x15:timelineCacheRefs><x15:timelineCacheRef r:id="rId11"/></x15:timelineCacheRefs></ext>"#,
            r#"</extLst>"#,
            r#"</workbook>"#,
        )
        .as_bytes()
        .to_vec(),
    );

    p.insert(
        "xl/_rels/workbook.xml.rels".into(),
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
            r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>"#,
            r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/>"#,
            r#"<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>"#,
            r#"<Relationship Id="rId4" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings" Target="sharedStrings.xml"/>"#,
            r#"<Relationship Id="rId5" Type="http://schemas.microsoft.com/office/2017/10/relationships/person" Target="persons/person.xml"/>"#,
            r#"<Relationship Id="rId6" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/sheetMetadata" Target="metadata.xml"/>"#,
            r#"<Relationship Id="rId7" Type="http://schemas.microsoft.com/office/2017/06/relationships/rdRichValue" Target="richData/rdrichvalue.xml"/>"#,
            r#"<Relationship Id="rId8" Type="http://schemas.microsoft.com/office/2017/06/relationships/rdRichValueStructure" Target="richData/rdrichvaluestructure.xml"/>"#,
            r#"<Relationship Id="rId9" Type="http://schemas.microsoft.com/office/2022/10/relationships/richValueRel" Target="richData/richValueRel.xml"/>"#,
            r#"<Relationship Id="rId10" Type="http://schemas.microsoft.com/office/2007/relationships/slicerCache" Target="slicerCaches/slicerCache1.xml"/>"#,
            r#"<Relationship Id="rId11" Type="http://schemas.microsoft.com/office/2011/relationships/timelineCache" Target="timelineCaches/timelineCache1.xml"/>"#,
            r#"<Relationship Id="rId12" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/externalLink" Target="externalLinks/externalLink1.xml"/>"#,
            r#"<Relationship Id="rId13" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/customXml" Target="../customXml/item1.xml"/>"#,
            r#"</Relationships>"#,
        )
        .as_bytes()
        .to_vec(),
    );

    p.insert(
        "xl/styles.xml".into(),
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">"#,
            r#"<fonts count="1"><font><sz val="11"/><name val="Calibri"/></font></fonts>"#,
            r#"<fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills>"#,
            r#"<borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders>"#,
            r#"<cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>"#,
            r#"<cellXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/></cellXfs>"#,
            r#"<extLst><ext uri="{EB79DEF2-80B8-43e5-95BD-54CBDDF9020C}" xmlns:x14="http://schemas.microsoft.com/office/spreadsheetml/2009/9/main"><x14:slicerStyles defaultSlicerStyle="SlicerStyleLight1"/></ext></extLst>"#,
            r#"</styleSheet>"#,
        )
        .as_bytes()
        .to_vec(),
    );

    p.insert(
        "xl/sharedStrings.xml".into(),
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="4" uniqueCount="4">"#,
            r#"<si><t>Category</t></si><si><t>Value</t></si><si><t>Alpha</t></si><si><t>Beta</t></si>"#,
            r#"</sst>"#,
        )
        .as_bytes()
        .to_vec(),
    );

    p.insert(
        "xl/worksheets/sheet1.xml".into(),
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="x14ac xr" xmlns:x14ac="http://schemas.microsoft.com/office/spreadsheetml/2009/9/ac" xmlns:xr="http://schemas.microsoft.com/office/spreadsheetml/2014/revision">"#,
            r#"<dimension ref="A1:D4"/>"#,
            r#"<sheetViews><sheetView tabSelected="1" workbookViewId="0"><selection activeCell="A1" sqref="A1"/><extLst><ext uri="{1}" xmlns:x14="http://schemas.microsoft.com/office/spreadsheetml/2009/9/main"><x14:viewProp/></ext></extLst></sheetView></sheetViews>"#,
            r#"<sheetFormatPr defaultRowHeight="15" x14ac:dyDescent="0.25"/>"#,
            r#"<sheetData>"#,
            r#"<row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row>"#,
            r#"<row r="2"><c r="A2" t="s"><v>2</v></c><c r="B2"><v>10</v></c><c r="C2" t="str" cm="1"><f t="array" ref="C2:C3">_xlfn.UNIQUE(A2:A3)</f><v>Alpha</v></c><c r="D2" t="e" vm="1"><v>#VALUE!</v></c></row>"#,
            r#"<row r="3"><c r="A3" t="s"><v>3</v></c><c r="B3"><v>20</v></c><c r="C3" t="str"><v>Beta</v></c></row>"#,
            r#"</sheetData>"#,
            r#"<legacyDrawing r:id="rId2"/>"#,
            r#"<tableParts count="1"><tablePart r:id="rId1"/></tableParts>"#,
            r#"<extLst>"#,
            r#"<ext uri="{05C60535-1F16-4fd2-B633-F4F36F0B64E0}" xmlns:x14="http://schemas.microsoft.com/office/spreadsheetml/2009/9/main"><x14:sparklineGroups xmlns:xm="http://schemas.microsoft.com/office/excel/2006/main"><x14:sparklineGroup><x14:sparklines><x14:sparkline><xm:f>Dashboard!B2:B3</xm:f><xm:sqref>E2</xm:sqref></x14:sparkline></x14:sparklines></x14:sparklineGroup></x14:sparklineGroups></ext>"#,
            r#"<ext uri="{78C0D931-6437-407d-A8EE-F3AAD75D9E65}" xmlns:x14="http://schemas.microsoft.com/office/spreadsheetml/2009/9/main"><x14:conditionalFormattings xmlns:xm="http://schemas.microsoft.com/office/excel/2006/main"><x14:conditionalFormatting><x14:cfRule type="dataBar" id="{AAAAAAAA-0000-0000-0000-000000000001}"><x14:dataBar minLength="0" maxLength="100"/></x14:cfRule><xm:sqref>B2:B3</xm:sqref></x14:conditionalFormatting></x14:conditionalFormattings></ext>"#,
            r#"<ext uri="{CCE6A557-97BC-4b89-ADB6-D9C93CAAB3DF}" xmlns:x14="http://schemas.microsoft.com/office/spreadsheetml/2009/9/main"><x14:dataValidations count="1" xmlns:xm="http://schemas.microsoft.com/office/excel/2006/main"><x14:dataValidation type="list"><x14:formula1><xm:f>Scratch!$A$1:$A$2</xm:f></x14:formula1><xm:sqref>A2:A3</xm:sqref></x14:dataValidation></x14:dataValidations></ext>"#,
            r#"<ext uri="{A8765BA9-456A-4dab-B4F3-BAF838C121DE}" xmlns:x14="http://schemas.microsoft.com/office/spreadsheetml/2009/9/main"><x14:slicerList><x14:slicer r:id="rId5"/></x14:slicerList></ext>"#,
            r#"<ext uri="{7E03D99C-DC04-49d9-9315-930204A7B6E9}" xmlns:x15="http://schemas.microsoft.com/office/spreadsheetml/2010/11/main"><x15:timelineRefs><x15:timelineRef r:id="rId6"/></x15:timelineRefs></ext>"#,
            r#"</extLst>"#,
            r#"</worksheet>"#,
        )
        .as_bytes()
        .to_vec(),
    );

    p.insert(
        "xl/worksheets/_rels/sheet1.xml.rels".into(),
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
            r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/table" Target="../tables/table1.xml"/>"#,
            r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/vmlDrawing" Target="../drawings/vmlDrawing1.vml"/>"#,
            r#"<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments" Target="../comments1.xml"/>"#,
            r#"<Relationship Id="rId4" Type="http://schemas.microsoft.com/office/2017/10/relationships/threadedComment" Target="../threadedComments/threadedComment1.xml"/>"#,
            r#"<Relationship Id="rId5" Type="http://schemas.microsoft.com/office/2007/relationships/slicer" Target="../slicers/slicer1.xml"/>"#,
            r#"<Relationship Id="rId6" Type="http://schemas.microsoft.com/office/2011/relationships/timeline" Target="../timelines/timeline1.xml"/>"#,
            r#"</Relationships>"#,
        )
        .as_bytes()
        .to_vec(),
    );

    p.insert(
        "xl/worksheets/sheet2.xml".into(),
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">"#,
            r#"<sheetData><row r="1"><c r="A1" t="s"><v>2</v></c></row><row r="2"><c r="A2" t="s"><v>3</v></c></row></sheetData>"#,
            r#"</worksheet>"#,
        )
        .as_bytes()
        .to_vec(),
    );

    p.insert(
        "xl/tables/table1.xml".into(),
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<table xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" id="1" name="Sales" displayName="Sales" ref="A1:B3">"#,
            r#"<autoFilter ref="A1:B3"><extLst><ext uri="{1}" xmlns:x14="http://schemas.microsoft.com/office/spreadsheetml/2009/9/main"><x14:filter/></ext></extLst></autoFilter>"#,
            r#"<tableColumns count="2">"#,
            r#"<tableColumn id="1" name="Category"><extLst><ext uri="{2}" xmlns:xr3="http://schemas.microsoft.com/office/spreadsheetml/2016/revision3"><xr3:dataField/></ext></extLst></tableColumn>"#,
            r#"<tableColumn id="2" name="Value"/>"#,
            r#"</tableColumns>"#,
            r#"<tableStyleInfo name="TableStyleMedium9" showRowStripes="1"/>"#,
            r#"<extLst><ext uri="{3}" xmlns:x14="http://schemas.microsoft.com/office/spreadsheetml/2009/9/main"><x14:table/></ext></extLst>"#,
            r#"</table>"#,
        )
        .as_bytes()
        .to_vec(),
    );

    p.insert(
        "xl/comments1.xml".into(),
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<comments xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">"#,
            r#"<authors><author>tc={33333333-3333-3333-3333-333333333333}</author></authors>"#,
            r#"<commentList><comment ref="A1" authorId="0"><text><t>[Threaded comment]</t></text></comment></commentList>"#,
            r#"</comments>"#,
        )
        .as_bytes()
        .to_vec(),
    );

    p.insert(
        "xl/drawings/vmlDrawing1.vml".into(),
        r##"<xml xmlns:v="urn:schemas-microsoft-com:vml" xmlns:o="urn:schemas-microsoft-com:office:office" xmlns:x="urn:schemas-microsoft-com:office:excel"><v:shape id="_x0000_s1025" type="#_x0000_t202"><x:ClientData ObjectType="Note"><x:Row>0</x:Row><x:Column>0</x:Column></x:ClientData></v:shape></xml>"##.as_bytes().to_vec(),
    );

    p.insert(
        "xl/persons/person.xml".into(),
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><personList xmlns="http://schemas.microsoft.com/office/spreadsheetml/2018/threadedcomments"><person displayName="Alice" id="{33333333-3333-3333-3333-333333333333}" userId="alice@example.com" providerId="None"/></personList>"#.as_bytes().to_vec(),
    );

    p.insert(
        "xl/threadedComments/threadedComment1.xml".into(),
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><ThreadedComments xmlns="http://schemas.microsoft.com/office/spreadsheetml/2018/threadedcomments"><threadedComment ref="A1" dT="2026-01-01T00:00:00.00" personId="{33333333-3333-3333-3333-333333333333}" id="{44444444-4444-4444-4444-444444444444}"><text>Check Q1 numbers</text></threadedComment></ThreadedComments>"#.as_bytes().to_vec(),
    );

    p.insert(
        "xl/metadata.xml".into(),
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<metadata xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:xda="http://schemas.microsoft.com/office/spreadsheetml/2017/dynamicarray" xmlns:xlrd="http://schemas.microsoft.com/office/spreadsheetml/2017/richdata">"#,
            r#"<metadataTypes count="2">"#,
            r#"<metadataType name="XLDAPR" minSupportedVersion="120000" copy="1" pasteAll="1" pasteValues="1" merge="1" splitFirst="1" rowColShift="1" clearFormats="1" clearComments="1" assign="1" coerce="1"/>"#,
            r#"<metadataType name="XLRICHVALUE" minSupportedVersion="120000" copy="1" pasteAll="1" pasteValues="1" merge="1" splitFirst="1" rowColShift="1" clearFormats="1" clearComments="1" assign="1" coerce="1"/>"#,
            r#"</metadataTypes>"#,
            r#"<futureMetadata name="XLDAPR" count="1"><bk><extLst><ext uri="{BDBED569-4797-4DF1-A0F4-644CD9F746C4}"><xda:dynamicArrayProperties fDynamic="1" fCollapsed="0"/></ext></extLst></bk></futureMetadata>"#,
            r#"<futureMetadata name="XLRICHVALUE" count="1"><bk><extLst><ext uri="{3E2802C4-A4D2-4D8B-9148-E3BE6C30E623}"><xlrd:rvb i="0"/></ext></extLst></bk></futureMetadata>"#,
            r#"<cellMetadata count="1"><bk><rc t="1" v="0"/></bk></cellMetadata>"#,
            r#"<valueMetadata count="1"><bk><rc t="2" v="0"/></bk></valueMetadata>"#,
            r#"</metadata>"#,
        )
        .as_bytes()
        .to_vec(),
    );

    p.insert(
        "xl/richData/rdrichvalue.xml".into(),
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><rvData xmlns="http://schemas.microsoft.com/office/spreadsheetml/2017/richdata" count="1"><rv s="0"><v>0</v><v>5</v></rv></rvData>"#.as_bytes().to_vec(),
    );
    p.insert(
        "xl/richData/rdrichvaluestructure.xml".into(),
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><rvStructures xmlns="http://schemas.microsoft.com/office/spreadsheetml/2017/richdata" count="1"><s t="_localImage"><k n="_rvRel:LocalImageIdentifier" t="i"/><k n="CalcOrigin" t="i"/></s></rvStructures>"#.as_bytes().to_vec(),
    );
    p.insert(
        "xl/richData/richValueRel.xml".into(),
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><richValueRels xmlns="http://schemas.microsoft.com/office/spreadsheetml/2022/richvaluerel" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><rel r:id="rId1"/></richValueRels>"#.as_bytes().to_vec(),
    );
    p.insert(
        "xl/richData/_rels/richValueRel.xml.rels".into(),
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="../media/image1.png"/></Relationships>"#.as_bytes().to_vec(),
    );
    p.insert("xl/media/image1.png".into(), PNG_1X1.to_vec());

    p.insert(
        "xl/slicers/slicer1.xml".into(),
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><slicers xmlns="http://schemas.microsoft.com/office/spreadsheetml/2009/9/main"><slicer name="Category" cache="Slicer_Category"/></slicers>"#.as_bytes().to_vec(),
    );
    p.insert(
        "xl/slicerCaches/slicerCache1.xml".into(),
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><slicerCacheDefinition xmlns="http://schemas.microsoft.com/office/spreadsheetml/2009/9/main" name="Slicer_Category" sourceName="Category"/>"#.as_bytes().to_vec(),
    );

    p.insert(
        "xl/timelines/timeline1.xml".into(),
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><timelines xmlns="http://schemas.microsoft.com/office/spreadsheetml/2010/11/main"><timeline name="Date" cache="NativeTimeline_Date"/></timelines>"#.as_bytes().to_vec(),
    );
    p.insert(
        "xl/timelineCaches/timelineCache1.xml".into(),
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><timelineCacheDefinition xmlns="http://schemas.microsoft.com/office/spreadsheetml/2010/11/main" name="NativeTimeline_Date" sourceName="Date"/>"#.as_bytes().to_vec(),
    );

    p.insert(
        "xl/externalLinks/externalLink1.xml".into(),
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><externalLink xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><externalBook xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" r:id="rId1"/></externalLink>"#.as_bytes().to_vec(),
    );
    p.insert(
        "xl/externalLinks/_rels/externalLink1.xml.rels".into(),
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/externalLinkPath" Target="source.xlsx" TargetMode="External"/></Relationships>"#.as_bytes().to_vec(),
    );

    p.insert(
        "customXml/item1.xml".into(),
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><appConfig xmlns="urn:example:config"><env>prod</env></appConfig>"#.as_bytes().to_vec(),
    );
    p.insert(
        "customXml/itemProps1.xml".into(),
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><ds:datastoreItem ds:itemID="{55555555-5555-5555-5555-555555555555}" xmlns:ds="http://schemas.openxmlformats.org/officeDocument/2006/customXml"/>"#.as_bytes().to_vec(),
    );
    p.insert(
        "customXml/_rels/item1.xml.rels".into(),
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/customXmlProps" Target="itemProps1.xml"/></Relationships>"#.as_bytes().to_vec(),
    );

    pack(&p)
}

const MODERN_PARTS: &[&str] = &[
    "docMetadata/LabelInfo.xml",
    "xl/persons/person.xml",
    "xl/threadedComments/threadedComment1.xml",
    "xl/metadata.xml",
    "xl/richData/rdrichvalue.xml",
    "xl/richData/rdrichvaluestructure.xml",
    "xl/richData/richValueRel.xml",
    "xl/richData/_rels/richValueRel.xml.rels",
    "xl/media/image1.png",
    "xl/slicers/slicer1.xml",
    "xl/slicerCaches/slicerCache1.xml",
    "xl/timelines/timeline1.xml",
    "xl/timelineCaches/timelineCache1.xml",
    "xl/externalLinks/externalLink1.xml",
    "xl/externalLinks/_rels/externalLink1.xml.rels",
    "customXml/item1.xml",
    "customXml/itemProps1.xml",
    "customXml/_rels/item1.xml.rels",
];

fn assert_modern_parts_preserved(
    original: &BTreeMap<String, Vec<u8>>,
    saved: &BTreeMap<String, Vec<u8>>,
) {
    for &part in MODERN_PARTS {
        assert_eq!(
            saved.get(part),
            original.get(part),
            "modern part {part} was dropped or altered"
        );
    }
    let root_rels = text_part(saved, "_rels/.rels");
    assert!(root_rels.contains("docMetadata/LabelInfo.xml"));
    let wb = text_part(saved, "xl/workbook.xml");
    assert!(wb.contains("x15ac:absPath"));
    assert!(wb.contains("xcalcf:calcFeatures"));
    assert!(wb.contains("x14:slicerCaches"));
    assert!(wb.contains("x15:timelineCacheRefs"));
    assert!(wb.contains("externalReferences"));
    let wb_rels = text_part(saved, "xl/_rels/workbook.xml.rels");
    assert!(wb_rels.contains("persons/person.xml"));
    assert!(wb_rels.contains("metadata.xml"));
    assert!(wb_rels.contains("richData/rdrichvalue.xml"));
    assert!(wb_rels.contains("slicerCaches/slicerCache1.xml"));
    assert!(wb_rels.contains("timelineCaches/timelineCache1.xml"));
    assert!(wb_rels.contains("externalLinks/externalLink1.xml"));
    assert!(wb_rels.contains("../customXml/item1.xml"));
    let sheet1 = text_part(saved, "xl/worksheets/sheet1.xml");
    assert!(sheet1.contains("x14:sparklineGroups"));
    assert!(sheet1.contains("x14:conditionalFormattings"));
    assert!(sheet1.contains("x14:dataValidations"));
    assert!(sheet1.contains("x14:slicerList"));
    assert!(sheet1.contains("x15:timelineRefs"));
    assert!(sheet1.contains("x14:viewProp"));
    let sheet1_rels = text_part(saved, "xl/worksheets/_rels/sheet1.xml.rels");
    assert!(sheet1_rels.contains("threadedComments/threadedComment1.xml"));
    assert!(sheet1_rels.contains("slicers/slicer1.xml"));
    assert!(sheet1_rels.contains("timelines/timeline1.xml"));
    let types = text_part(saved, "[Content_Types].xml");
    assert!(types.contains("/docMetadata/LabelInfo.xml"));
    assert!(types.contains("/xl/persons/person.xml"));
    assert!(types.contains("/xl/threadedComments/threadedComment1.xml"));
    assert!(types.contains("/xl/metadata.xml"));
    assert!(types.contains("/xl/slicers/slicer1.xml"));
    assert!(types.contains("/xl/timelines/timeline1.xml"));
}

#[test]
fn excel365_cell_and_view_edits_are_lossless() {
    let bytes = excel365_corpus();
    let original = unpack(&bytes);

    let mut editor = WorkbookEditor::new(Cursor::new(&bytes)).unwrap();
    editor
        .upsert_value("Dashboard", "B4".parse().unwrap(), CellValue::Integer(42))
        .unwrap();
    let mut views = editor.sheet_views("Dashboard").unwrap();
    views.views[0]
        .freeze_at(Some("A2".parse().unwrap()))
        .unwrap();
    editor.set_sheet_views("Dashboard", views).unwrap();
    let (out, _) = editor
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    let saved_bytes = out.into_inner();
    let saved = unpack(&saved_bytes);

    assert_modern_parts_preserved(&original, &saved);
    let mut reader = WorkbookReader::new(Cursor::new(&saved_bytes)).unwrap();
    assert!(
        reader.sheet_views("Dashboard").unwrap().views[0]
            .pane
            .is_some()
    );
    assert!(
        reader.sheet_views("Dashboard").unwrap().views[0]
            .ext_list
            .as_deref()
            .unwrap()
            .contains("x14:viewProp")
    );
    // Untouched dynamic-array & rich-data cells keep their cm/vm attributes.
    let sheet1 = text_part(&saved, "xl/worksheets/sheet1.xml");
    assert!(sheet1.contains("cm=\"1\""));
    assert!(sheet1.contains("vm=\"1\""));
}

#[test]
fn excel365_feature_edits_preserve_table_extlst_and_modern_relationships() {
    let bytes = excel365_corpus();
    let original = unpack(&bytes);

    let mut book = LoadedWorkbook::with_options(Cursor::new(&bytes), Default::default()).unwrap();
    let id = book.sheet_id("Dashboard").unwrap();
    let mut features = book.sheet_features(id).unwrap().clone();
    assert!(
        features.tables[0]
            .ext_list
            .as_deref()
            .unwrap()
            .contains("x14:table")
    );
    assert!(
        features.tables[0].table_columns[0]
            .ext_list
            .as_deref()
            .unwrap()
            .contains("xr3:dataField")
    );
    features.conditional_formats.push(ConditionalFormatting {
        ranges: vec!["B2:B3".parse::<CellRange>().unwrap()],
        pivot: None,
        rules: vec![ConditionalRule {
            rule_type: Some(ConditionalRuleType::Expression),
            priority: Some(1),
            formulas: vec!["B2>15".into()],
            ..Default::default()
        }],
        ext_list: None,
    });
    features.tables[0].comment = Some("Updated".into());
    book.set_sheet_features(id, features).unwrap();

    let (out, _) = book
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    let saved_bytes = out.into_inner();
    let saved = unpack(&saved_bytes);

    assert_modern_parts_preserved(&original, &saved);
    let table_path = saved
        .keys()
        .find(|k| k.starts_with("xl/tables/") && k.ends_with(".xml"))
        .unwrap()
        .clone();
    let table_xml = text_part(&saved, &table_path);
    assert!(table_xml.contains("x14:table"));
    assert!(table_xml.contains("xr3:dataField"));
    assert!(table_xml.contains("x14:filter"));
    assert!(table_xml.contains("comment=\"Updated\""));
}

#[test]
fn excel365_style_edits_preserve_stylesheet_extlst() {
    let bytes = excel365_corpus();
    let original = unpack(&bytes);

    let mut book = LoadedWorkbook::with_options(Cursor::new(&bytes), Default::default()).unwrap();
    let dash = book.sheet_id("Dashboard").unwrap();
    let font = Font {
        bold: Some(true),
        ..Default::default()
    };
    let style = book
        .register_style(CellStyle {
            font,
            ..Default::default()
        })
        .unwrap();
    book.set_style(dash, "B2".parse().unwrap(), style).unwrap();

    let (out, _) = book
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    let saved = unpack(&out.into_inner());
    assert_modern_parts_preserved(&original, &saved);
    let styles_xml = text_part(&saved, "xl/styles.xml");
    assert!(
        styles_xml.contains("x14:slicerStyles"),
        "xl/styles.xml dropped <extLst>:\n{styles_xml}"
    );
}

#[test]
fn excel365_comment_edits_preserve_threaded_comments_relationship() {
    let bytes = excel365_corpus();
    let original = unpack(&bytes);

    let mut book = LoadedWorkbook::with_options(Cursor::new(&bytes), Default::default()).unwrap();
    let dash = book.sheet_id("Dashboard").unwrap();
    let mut features = book.sheet_features(dash).unwrap().clone();
    features
        .comments
        .push(Comment::new("B1".parse().unwrap(), "Note on B1", "Bob"));
    book.set_sheet_features(dash, features).unwrap();

    let (out, _) = book
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    let saved = unpack(&out.into_inner());
    assert_modern_parts_preserved(&original, &saved);
}

#[test]
fn excel365_sheet_catalog_edits_and_repeat_saves_stay_valid() {
    let bytes = excel365_corpus();
    let original = unpack(&bytes);

    // Cycle 1: create sheet, rename Scratch, remove Scratch, edit cell on Dashboard.
    let mut book = LoadedWorkbook::with_options(Cursor::new(&bytes), Default::default()).unwrap();
    let scratch = book.sheet_id("Scratch").unwrap();
    book.rename_sheet(scratch, "Temp").unwrap();
    let added = book.create_sheet("Summary").unwrap();
    book.upsert_value(added, "A1".parse().unwrap(), CellValue::text("ok"))
        .unwrap();
    book.remove_sheet(scratch).unwrap();
    let (out1, _) = book
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    let bytes1 = out1.into_inner();
    let saved1 = unpack(&bytes1);
    assert_modern_parts_preserved(&original, &saved1);

    // Cycle 2: reopen and edit again to verify repeat-save stability.
    let mut book2 = LoadedWorkbook::with_options(Cursor::new(&bytes1), Default::default()).unwrap();
    let dash = book2.sheet_id("Dashboard").unwrap();
    book2
        .upsert_value(dash, "B2".parse().unwrap(), CellValue::Integer(11))
        .unwrap();
    let (out2, _) = book2
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    let bytes2 = out2.into_inner();
    let saved2 = unpack(&bytes2);
    assert_modern_parts_preserved(&original, &saved2);
    let reader = WorkbookReader::new(Cursor::new(&bytes2)).unwrap();
    let sheets: Vec<_> = reader.sheets().iter().map(|s| s.name()).collect();
    assert_eq!(sheets, vec!["Dashboard", "Summary"]);
}

#[test]
fn excel365_threaded_comments_and_persons_read_edit_and_round_trip() {
    use crabxl_core::features::{CommentMention, Person, ThreadedComment};

    let bytes = excel365_corpus();
    let mut book = LoadedWorkbook::with_options(Cursor::new(&bytes), Default::default()).unwrap();

    // Read existing person directory and threaded comments.
    let mut persons = book.persons().unwrap().to_vec();
    assert_eq!(persons.len(), 1);
    assert_eq!(persons[0].display_name.as_ref(), "Alice");
    let dash = book.sheet_id("Dashboard").unwrap();
    let mut features = book.sheet_features(dash).unwrap().clone();
    assert_eq!(features.threaded_comments.len(), 1);
    assert_eq!(
        features.threaded_comments[0].text.as_ref(),
        "Check Q1 numbers"
    );

    // Add a second person and a reply with an @mention.
    let bob = Person {
        user_id: Some("bob@example.com".into()),
        provider_id: Some("None".into()),
        ..Person::new("{77777777-7777-7777-7777-777777777777}", "Bob")
    };
    persons.push(bob.clone());
    book.set_persons(persons).unwrap();

    let mut reply = ThreadedComment::new(
        "A1".parse().unwrap(),
        "{88888888-8888-8888-8888-888888888888}",
        bob.id.clone(),
        "@Alice confirmed",
    );
    reply.parent_id = Some(features.threaded_comments[0].id.clone());
    reply.timestamp = Some("2026-01-02T12:00:00.00".into());
    reply.mentions.push(CommentMention {
        mention_person_id: "{33333333-3333-3333-3333-333333333333}".into(),
        mention_id: "{99999999-9999-9999-9999-999999999999}".into(),
        start_index: 0,
        length: 6,
    });
    features.threaded_comments[0].done = Some(true);
    features.threaded_comments.push(reply);
    book.set_sheet_features(dash, features.clone()).unwrap();

    let (out, _) = book
        .save(Cursor::new(Vec::new()), SaveOptions::default())
        .unwrap();
    let saved_bytes = out.into_inner();
    let mut reader = WorkbookReader::new(Cursor::new(&saved_bytes)).unwrap();
    let reread_persons = reader.persons().unwrap();
    assert_eq!(reread_persons.len(), 2);
    assert_eq!(reread_persons[1], bob);
    let reread_features = reader.sheet_features("Dashboard").unwrap();
    assert_eq!(
        reread_features.threaded_comments,
        features.threaded_comments
    );
}
