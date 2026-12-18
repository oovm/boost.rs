//! 渲染器验收：真实生成的 PDF 与手写最小 PDF 双路验证。

use std::path::PathBuf;

use document_pdf::{CreateRequest, create};
use document_reader_pdf::{RenderOptions, render_page_bytes};

fn temp_path(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!("document-reader-pdf-{label}-{}.pdf", std::process::id()))
}

#[test]
fn renders_created_document_with_text_geometry() {
    let path = temp_path("create");
    let request = CreateRequest {
        out: path.clone(),
        title: Some("渲染验收".to_string()),
        pages: vec!["Hello Reader\nSecond line of body text.".to_string()],
        overwrite: true,
        font_size: Some(18.0),
        ..Default::default()
    };
    create(&request).expect("create a sample PDF");
    let bytes = std::fs::read(&path).expect("read the sample PDF");
    let options = RenderOptions::default();
    let page = render_page_bytes(&bytes, 1, &options).expect("render page 1");

    assert!(page.svg.starts_with("<svg"), "SVG must be a full document");
    assert!(page.width_pt > 500.0 && page.height_pt > 700.0, "letter page in points");
    let visible: Vec<&str> = page.runs.iter().filter(|run| !run.invisible).map(|run| run.text.as_str()).collect();
    assert!(visible.iter().any(|text| text.contains("Hello")), "runs carry the extracted text: {visible:?}");
    for run in &page.runs {
        let [x0, y0, x1, y1] = run.bbox;
        assert!(x0.is_finite() && y0.is_finite() && x1 >= x0 && y1 >= y0, "run bbox is finite and ordered: {:?}", run.bbox);
        assert!(!run.chars.is_empty(), "every run carries character geometry");
    }
    // create() 现在随文档发布 /Widths，宽度不应再走近似回退。
    assert!(
        !page.losses.iter().any(|loss| loss.code.starts_with("font/widths-missing")),
        "created PDF ships /Widths: {:?}",
        page.losses
    );
    let _ = std::fs::remove_file(&path);
}

/// 手写最小 PDF：Type0 Identity-H + ToUnicode + 旋转页 + 隐形文字层。
fn assemble(body: &[(u32, String)]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets: Vec<(u32, usize)> = Vec::new();
    for (number, content) in body {
        offsets.push((*number, out.len()));
        out.extend(format!("{number} 0 obj\n{content}\nendobj\n").bytes());
    }
    let highest = body.iter().map(|(number, _)| *number).max().unwrap_or(0) as usize;
    let xref_start = out.len();
    out.extend(format!("xref\n0 {}\n", highest + 1).bytes());
    out.extend(b"0000000000 65535 f \n");
    for number in 1..=highest as u32 {
        let offset = offsets.iter().find(|(stored, _)| *stored == number).map(|(_, offset)| *offset).unwrap_or(0);
        out.extend(format!("{offset:010} 00000 n \n").bytes());
    }
    out.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_start}\n%%EOF\n", highest + 1).bytes());
    out
}

fn stream_object(number: u32, payload: &str) -> (u32, String) {
    (number, format!("<< /Length {} >>\nstream\n{payload}\nendstream", payload.len()))
}

fn identity_h_page(rotate: &str, content: &str) -> Vec<u8> {
    assemble(&[
        (1, "<< /Type /Catalog /Pages 2 0 R >>".to_string()),
        (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string()),
        (
            3,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] {rotate}/Resources << /Font << /F1 4 0 R >> >> /Contents 6 0 R >>"
            ),
        ),
        (
            4,
            "<< /Type /Font /Subtype /Type0 /BaseFont /TestCJK /Encoding /Identity-H /DescendantFonts [5 0 R] /ToUnicode 7 0 R >>".to_string(),
        ),
        (
            5,
            "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /TestCJK /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor 8 0 R /DW 1000 /W [1 [500 1000]] >>".to_string(),
        ),
        stream_object(6, content),
        stream_object(
            7,
            "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n1 beginbfchar\n<0001> <4E2D>\n<0002> <6587>\nendbfchar\nendcmap\nCMapName currentdict /CMap defineresource pop\nend\nend",
        ),
        (
            8,
            "<< /Type /FontDescriptor /FontName /TestCJK /Flags 4 /FontBBox [0 -200 1000 900] /Ascent 900 /Descent -200 >>".to_string(),
        ),
    ])
}

#[test]
fn identity_h_text_uses_tounicode_and_rotation_swaps_the_canvas() {
    let bytes = identity_h_page("/Rotate 90 ", "BT /F1 24 Tf 100 700 Td [<0001> <0002>] TJ ET\n");
    let page = render_page_bytes(&bytes, 1, &RenderOptions::default()).expect("render the hand-built page");
    assert_eq!(page.width_pt, 792.0, "rotated canvas swaps extent");
    assert_eq!(page.height_pt, 612.0);
    let text: String = page.runs.iter().map(|run| run.text.as_str()).collect();
    assert_eq!(text, "中文", "Identity-H codes decode through /ToUnicode");
    assert_eq!(page.runs[0].chars.len(), 2);
    assert_eq!(page.svg.matches("<text").count(), 2, "one node per visible glyph");
}

#[test]
fn invisible_render_mode_keeps_geometry_without_nodes() {
    let content = "BT /F1 24 Tf 100 700 Td <00010002> Tj ET\nBT /F1 12 Tf 1 0 0 1 100 500 Tm 3 Tr <0001> Tj ET\n";
    let bytes = identity_h_page("", content);
    let page = render_page_bytes(&bytes, 1, &RenderOptions::default()).expect("render with an invisible layer");
    assert_eq!(page.runs.len(), 2, "both shows produce runs");
    assert!(!page.runs[0].invisible);
    assert!(page.runs[1].invisible, "Tr 3 marks the run invisible");
    assert_eq!(page.svg.matches("<text").count(), 2, "the invisible run paints nothing");
    // 设备 y 向下增长：文本空间 500 的行排在 700 的行下方。
    assert!(page.runs[1].chars[0].bbox[1] > page.runs[0].chars[0].bbox[1], "device y grows down");
}

#[test]
fn missing_tounicode_skips_text_and_reports_the_loss() {
    let bytes = assemble(&[
        (1, "<< /Type /Catalog /Pages 2 0 R >>".to_string()),
        (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string()),
        (3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 6 0 R >>".to_string()),
        (4, "<< /Type /Font /Subtype /Type0 /BaseFont /NoMap /Encoding /Identity-H /DescendantFonts [5 0 R] >>".to_string()),
        (5, "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /NoMap /DW 1000 >>".to_string()),
        stream_object(6, "BT /F1 24 Tf 100 700 Td <0001> Tj ET\n"),
    ]);
    let page = render_page_bytes(&bytes, 1, &RenderOptions::default()).expect("render without ToUnicode");
    assert!(page.runs.is_empty(), "no Unicode may be invented for unmapped codes");
    assert!(page.losses.iter().any(|loss| loss.code == "font/tounicode-missing"), "{:?}", page.losses);
}
