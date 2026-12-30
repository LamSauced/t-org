//! Plain text out of files, for the assistant to read: text formats directly,
//! PDFs, Word (.docx) and OpenDocument (.odt) documents, HTML without tags.

use std::io::Read;

/// Largest file the extractors will open.
pub const MAX_INPUT: usize = 20 * 1024 * 1024;

fn ext(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default()
}

/// Is this (by name or type) something we read as text directly?
fn is_text(name: &str, content_type: &str) -> bool {
    content_type.starts_with("text/")
        || matches!(
            content_type,
            "application/json" | "application/xml" | "application/javascript"
        )
        || matches!(
            ext(name).as_str(),
            "txt"
                | "md"
                | "markdown"
                | "csv"
                | "tsv"
                | "json"
                | "jsonl"
                | "yaml"
                | "yml"
                | "toml"
                | "ini"
                | "cfg"
                | "conf"
                | "log"
                | "ics"
                | "vcf"
                | "xml"
                | "html"
                | "htm"
                | "rs"
                | "py"
                | "js"
                | "ts"
                | "go"
                | "c"
                | "h"
                | "cpp"
                | "java"
                | "kt"
                | "swift"
                | "rb"
                | "php"
                | "sh"
                | "sql"
                | "css"
                | "svelte"
                | "tex"
        )
}

/// What a file yields: text, or images that need OCR (pictures, scanned PDFs).
pub enum Extracted {
    Text(String),
    NeedsOcr(Vec<image::RgbImage>),
}

/// Is this an image we can decode?
pub fn is_image(name: &str, content_type: &str) -> bool {
    (content_type.starts_with("image/") && content_type != "image/svg+xml")
        || matches!(
            ext(name).as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tif" | "tiff"
        )
}

/// Extract readable text (no OCR). `Err` says why a file can't be read as text.
pub fn extract_text(name: &str, content_type: &str, data: &[u8]) -> Result<String, String> {
    match extract(name, content_type, data)? {
        Extracted::Text(t) => Ok(t),
        Extracted::NeedsOcr(_) => {
            Err("this file has no text layer (an image or a scan); it needs OCR".into())
        }
    }
}

/// Extract text, or the images to OCR.
pub fn extract(name: &str, content_type: &str, data: &[u8]) -> Result<Extracted, String> {
    if data.len() > MAX_INPUT {
        return Err(format!(
            "the file is larger than {} MB",
            MAX_INPUT / (1024 * 1024)
        ));
    }
    let e = ext(name);
    let text = |r: Result<String, String>| r.map(Extracted::Text);
    match e.as_str() {
        "pdf" => return pdf(data),
        "docx" => {
            return text(office_xml(
                data,
                "word/document.xml",
                &["w:p"],
                "w:t",
                &["w:tab"],
                &["w:br", "w:cr"],
            ));
        }
        "odt" => {
            return text(office_xml(
                data,
                "content.xml",
                &["text:p", "text:h"],
                "",
                &["text:tab"],
                &["text:line-break"],
            ));
        }
        "xlsx" | "xlsm" | "xlsb" | "xls" | "ods" => return text(spreadsheet(data)),
        "pptx" => return text(pptx(data)),
        "odp" => return text(odp(data)),
        "doc" | "ppt" => {
            return Err(format!(
                "old .{e} files can't be read; save as .{e}x or PDF"
            ));
        }
        _ => {}
    }
    if content_type == "application/pdf" {
        return pdf(data);
    }
    if is_image(name, content_type) {
        let img =
            image::load_from_memory(data).map_err(|e| format!("couldn't open the image: {e}"))?;
        return Ok(Extracted::NeedsOcr(vec![img.into_rgb8()]));
    }
    if is_text(name, content_type) || std::str::from_utf8(data).is_ok() {
        let text = String::from_utf8_lossy(data).into_owned();
        let html = matches!(e.as_str(), "html" | "htm") || content_type == "text/html";
        return Ok(Extracted::Text(if html { strip_html(&text) } else { text }));
    }
    Err("this is a binary file, not readable as text".into())
}

fn pdf(data: &[u8]) -> Result<Extracted, String> {
    // The extractor can panic on malformed files; contain it.
    let owned = data.to_vec();
    match std::panic::catch_unwind(move || pdf_extract::extract_text_from_mem(&owned)) {
        Ok(Ok(t)) if t.split_whitespace().count() >= 3 => Ok(Extracted::Text(t)),
        // Little or no text: probably scanned pages.
        Ok(Ok(_)) => match pdf_page_images(data) {
            Ok(imgs) if !imgs.is_empty() => Ok(Extracted::NeedsOcr(imgs)),
            Ok(_) => Err("no text or page images found in this PDF".into()),
            Err(e) => Err(e),
        },
        Ok(Err(e)) => Err(format!("couldn't read the PDF: {e}")),
        Err(_) => Err("couldn't read the PDF (unsupported or damaged)".into()),
    }
}

/// Pages of a scanned PDF are images: the largest image on each page.
/// JPEG and Flate (raw gray/RGB) are supported; CCITT/JBIG2 (fax-style black
/// and white) aren't yet.
fn pdf_page_images(data: &[u8]) -> Result<Vec<image::RgbImage>, String> {
    const MAX_PAGES: usize = 30;
    let doc = lopdf::Document::load_mem(data).map_err(|e| format!("couldn't read the PDF: {e}"))?;
    let mut out = Vec::new();
    let mut unsupported = None;
    for (_, page) in doc.get_pages().into_iter().take(MAX_PAGES) {
        let Ok(imgs) = doc.get_page_images(page) else {
            continue;
        };
        let Some(img) = imgs.iter().max_by_key(|i| i.width * i.height) else {
            continue;
        };
        let filters = img.filters.clone().unwrap_or_default();
        let decoded = if filters.iter().any(|f| f == "DCTDecode") {
            image::load_from_memory_with_format(img.content, image::ImageFormat::Jpeg)
                .ok()
                .map(|i| i.into_rgb8())
        } else if filters.iter().all(|f| f == "FlateDecode") {
            let raw = doc
                .get_object(img.id)
                .ok()
                .and_then(|o| o.as_stream().ok())
                .and_then(|s| {
                    if filters.is_empty() {
                        Some(s.content.clone())
                    } else {
                        s.decompressed_content().ok()
                    }
                });
            raw.and_then(|raw| {
                raw_image(
                    &raw,
                    img.width as u32,
                    img.height as u32,
                    img.color_space.as_deref(),
                    img.bits_per_component,
                )
            })
        } else {
            unsupported = filters.first().cloned();
            None
        };
        if let Some(d) = decoded {
            out.push(d);
        }
    }
    if out.is_empty()
        && let Some(f) = unsupported
    {
        return Err(format!(
            "this scanned PDF stores its pages as {f} images, which can't be read yet"
        ));
    }
    Ok(out)
}

fn raw_image(
    raw: &[u8],
    w: u32,
    h: u32,
    color: Option<&str>,
    bpc: Option<i64>,
) -> Option<image::RgbImage> {
    if bpc.unwrap_or(8) != 8 || w == 0 || h == 0 {
        return None;
    }
    let (w_, h_) = (w as usize, h as usize);
    match color {
        Some("DeviceRGB") if raw.len() >= w_ * h_ * 3 => {
            image::RgbImage::from_raw(w, h, raw[..w_ * h_ * 3].to_vec())
        }
        Some("DeviceGray") | None if raw.len() >= w_ * h_ => {
            image::GrayImage::from_raw(w, h, raw[..w_ * h_].to_vec())
                .map(|g| image::DynamicImage::ImageLuma8(g).into_rgb8())
        }
        _ => None,
    }
}

/// Every sheet as CSV-like rows, with a heading per sheet.
fn spreadsheet(data: &[u8]) -> Result<String, String> {
    use calamine::{Data, Reader};
    const MAX_ROWS: usize = 5000;
    let mut wb = calamine::open_workbook_auto_from_rs(std::io::Cursor::new(data.to_vec()))
        .map_err(|e| format!("couldn't read the spreadsheet: {e}"))?;
    let mut out = String::new();
    for name in wb.sheet_names().to_vec() {
        let Ok(range) = wb.worksheet_range(&name) else {
            continue;
        };
        out.push_str(&format!("## Sheet: {name}\n"));
        for (i, row) in range.rows().enumerate() {
            if i == MAX_ROWS {
                out.push_str(&format!("… ({} more rows)\n", range.height() - MAX_ROWS));
                break;
            }
            let cells: Vec<String> = row
                .iter()
                .map(|c| {
                    let v = match c {
                        Data::Empty => String::new(),
                        Data::Float(f) if f.fract() == 0.0 && f.abs() < 1e15 => {
                            format!("{}", *f as i64)
                        }
                        other => other.to_string(),
                    };
                    if v.contains([',', '"', '\n']) {
                        format!("\"{}\"", v.replace('"', "\"\""))
                    } else {
                        v
                    }
                })
                .collect();
            let line = cells.join(",");
            if !line.trim_matches(',').is_empty() {
                out.push_str(&line);
                out.push('\n');
            }
        }
        out.push('\n');
    }
    let t = out.trim().to_owned();
    if t.is_empty() {
        Err("the spreadsheet is empty".into())
    } else {
        Ok(t)
    }
}

/// PPTX: each slide's text (and its notes), in order.
fn pptx(data: &[u8]) -> Result<String, String> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(data))
        .map_err(|_| "not a valid presentation".to_owned())?;
    let mut slides: Vec<(u32, String)> = zip
        .file_names()
        .filter_map(|n| {
            let n = n.ok()?.to_string();
            let num = n
                .strip_prefix("ppt/slides/slide")?
                .strip_suffix(".xml")?
                .parse()
                .ok()?;
            Some((num, n))
        })
        .collect();
    slides.sort();
    let mut out = String::new();
    for (num, member) in slides {
        let slide = office_xml(data, &member, &["a:p"], "a:t", &[], &["a:br"]).unwrap_or_default();
        out.push_str(&format!("## Slide {num}\n{slide}\n"));
        let notes = format!("ppt/notesSlides/notesSlide{num}.xml");
        if zip.by_name(&notes).is_ok()
            && let Ok(n) = office_xml(data, &notes, &["a:p"], "a:t", &[], &["a:br"])
        {
            // Notes repeat the slide number placeholder; keep real text only.
            let n = n
                .lines()
                .filter(|l| l.trim() != num.to_string())
                .collect::<Vec<_>>()
                .join("\n");
            if !n.trim().is_empty() {
                out.push_str(&format!("Notes: {}\n", n.trim()));
            }
        }
        out.push('\n');
    }
    let t = out.trim().to_owned();
    if t.is_empty() {
        Err("the presentation has no text".into())
    } else {
        Ok(t)
    }
}

/// ODP: each page's text.
fn odp(data: &[u8]) -> Result<String, String> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(data))
        .map_err(|_| "not a valid presentation".to_owned())?;
    let mut xml = String::new();
    zip.by_name("content.xml")
        .map_err(|_| "not a valid presentation".to_owned())?
        .take(50 * 1024 * 1024)
        .read_to_string(&mut xml)
        .map_err(|e| e.to_string())?;
    let mut out = String::new();
    for (i, page) in xml.split("<draw:page ").skip(1).enumerate() {
        // Skip the rest of the opening <draw:page …> tag.
        let body = page.split_once('>').map_or("", |(_, b)| b);
        let text = xml_text(body, &["text:p", "text:h"]);
        out.push_str(&format!("## Slide {}\n{}\n\n", i + 1, text.trim()));
    }
    let t = out.trim().to_owned();
    if t.is_empty() {
        Err("the presentation has no text".into())
    } else {
        Ok(t)
    }
}

/// Text of XML with a line break after the given closing tags.
fn xml_text(xml: &str, paragraph_tags: &[&str]) -> String {
    let mut out = String::new();
    let mut rest = xml;
    while let Some(lt) = rest.find('<') {
        out.push_str(&unescape(&rest[..lt]));
        let Some(gt) = rest[lt..].find('>') else {
            break;
        };
        let tag = &rest[lt + 1..lt + gt];
        let name = tag
            .trim_start_matches('/')
            .split([' ', '/'])
            .next()
            .unwrap_or("");
        if tag.starts_with('/') && paragraph_tags.contains(&name) {
            out.push('\n');
        }
        rest = &rest[lt + gt + 1..];
    }
    out
}

/// Text from a zipped XML document: paragraphs on new lines.
fn office_xml(
    data: &[u8],
    member: &str,
    paragraph_tags: &[&str],
    text_tag: &str,
    tab_tags: &[&str],
    break_tags: &[&str],
) -> Result<String, String> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(data))
        .map_err(|_| "not a valid document".to_owned())?;
    let mut xml = String::new();
    let f = zip
        .by_name(member)
        .map_err(|_| "not a valid document".to_owned())?;
    // Bounded read (zip bombs).
    f.take(50 * 1024 * 1024)
        .read_to_string(&mut xml)
        .map_err(|e| e.to_string())?;
    let mut out = String::new();
    let mut in_text = text_tag.is_empty();
    let mut rest = xml.as_str();
    while let Some(lt) = rest.find('<') {
        if in_text {
            out.push_str(&unescape(&rest[..lt]));
        }
        let Some(gt) = rest[lt..].find('>') else {
            break;
        };
        let tag = &rest[lt + 1..lt + gt];
        let closing = tag.starts_with('/');
        let name = tag
            .trim_start_matches('/')
            .split([' ', '/'])
            .next()
            .unwrap_or("");
        if !text_tag.is_empty() && name == text_tag {
            in_text = !closing && !tag.ends_with('/');
        }
        if closing && paragraph_tags.contains(&name) {
            out.push('\n');
        } else if !closing && tab_tags.contains(&name) {
            out.push('\t');
        } else if !closing && break_tags.contains(&name) {
            out.push('\n');
        }
        rest = &rest[lt + gt + 1..];
    }
    let t = out.trim().to_owned();
    if t.is_empty() {
        Err("the document has no text".into())
    } else {
        Ok(t)
    }
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Rough text from HTML: drop scripts/styles and tags, keep block breaks.
fn strip_html(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::new();
    let mut i = 0;
    while i < html.len() {
        if html.as_bytes()[i] == b'<' {
            let skip = ["script", "style"]
                .iter()
                .find(|t| lower[i + 1..].starts_with(*t));
            if let Some(t) = skip {
                let end = lower[i..]
                    .find(&format!("</{t}"))
                    .map(|p| i + p)
                    .unwrap_or(html.len());
                i = lower[end..]
                    .find('>')
                    .map(|p| end + p + 1)
                    .unwrap_or(html.len());
                continue;
            }
            let close = html[i..].find('>').map(|p| i + p + 1).unwrap_or(html.len());
            let tag = lower[i + 1..close.saturating_sub(1).max(i + 1)].trim_start_matches('/');
            if ["p", "br", "div", "li", "h1", "h2", "h3", "h4", "tr"]
                .iter()
                .any(|b| tag.starts_with(b))
            {
                out.push('\n');
            }
            i = close;
        } else {
            let next = html[i..].find('<').map(|p| i + p).unwrap_or(html.len());
            out.push_str(&unescape(&html[i..next]));
            i = next;
        }
    }
    out.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A page of a long text, by characters: `(page text, total chars, more after)`.
pub fn page(text: &str, offset: usize, len: usize) -> (String, usize, bool) {
    let total = text.chars().count();
    let chunk: String = text.chars().skip(offset).take(len).collect();
    let more = offset + chunk.chars().count() < total;
    (chunk, total, more)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    fn zip_with(member: &str, xml: &str) -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            z.start_file(member, zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(xml.as_bytes()).unwrap();
            z.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn text_formats() {
        assert_eq!(
            extract_text("a.csv", "text/csv", b"a,b\n1,2").unwrap(),
            "a,b\n1,2"
        );
        assert_eq!(
            extract_text("notes", "application/octet-stream", "héllo".as_bytes()).unwrap(),
            "héllo"
        );
        let h = extract_text("p.html", "text/html", b"<html><style>x{}</style><h1>Title</h1><p>One &amp; two</p><script>bad()</script></html>").unwrap();
        assert_eq!(h, "Title\nOne & two");
        assert!(
            extract_text(
                "x.bin",
                "application/octet-stream",
                &[0xff, 0xfe, 0x00, 0x81]
            )
            .is_err()
        );
        assert!(
            extract_text("x.png", "image/png", &[0x89, 0x50, 0x4e, 0x47, 0xff])
                .unwrap_err()
                .contains("image")
        );
    }

    #[test]
    fn office_documents() {
        let docx = zip_with(
            "word/document.xml",
            r#"<w:document><w:body><w:p><w:r><w:t>Hello</w:t></w:r><w:r><w:t xml:space="preserve"> world &amp; co</w:t></w:r></w:p><w:p><w:r><w:t>Second</w:t><w:tab/><w:t>para</w:t></w:r></w:p></w:body></w:document>"#,
        );
        assert_eq!(
            extract_text("r.docx", "", &docx).unwrap(),
            "Hello world & co\nSecond\tpara"
        );
        let odt = zip_with(
            "content.xml",
            r#"<office:text><text:h>Heading</text:h><text:p>Body <text:span>text</text:span></text:p></office:text>"#,
        );
        assert_eq!(
            extract_text("r.odt", "", &odt).unwrap(),
            "Heading\nBody text"
        );
        assert!(extract_text("r.docx", "", b"not a zip").is_err());
    }

    #[test]
    fn pdfs() {
        // A minimal one-page PDF with "Hello PDF" in it.
        let pdf = minimal_pdf("Hello PDF world");
        let t = extract_text("doc.pdf", "application/pdf", &pdf).unwrap();
        assert!(t.contains("Hello PDF world"), "{t:?}");
        assert!(extract_text("bad.pdf", "application/pdf", b"%PDF-1.4 garbage").is_err());
    }

    /// Builds a tiny valid PDF (with a correct xref table) showing `text`.
    pub(crate) fn minimal_pdf(text: &str) -> Vec<u8> {
        let stream = format!("BT /F1 18 Tf 72 720 Td ({text}) Tj ET");
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_owned(),
            format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes(),
        );
        for off in offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objs.len() + 1
            )
            .as_bytes(),
        );
        out
    }
}

#[cfg(test)]
pub(crate) mod office_tests {
    use std::io::Write;

    use super::*;

    fn zip_of(files: &[(&str, &str)]) -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            for (name, body) in files {
                z.start_file(*name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                z.write_all(body.as_bytes()).unwrap();
            }
            z.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn xlsx_sheets_become_rows() {
        let xlsx = zip_of(&[
            (
                "[Content_Types].xml",
                r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#,
            ),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Budget" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Item</t></is></c><c r="B1" t="inlineStr"><is><t>Cost</t></is></c></row><row r="2"><c r="A2" t="inlineStr"><is><t>Chairs, folding</t></is></c><c r="B2"><v>120</v></c></row><row r="3"><c r="A3" t="inlineStr"><is><t>Tea</t></is></c><c r="B3"><v>8.5</v></c></row></sheetData></worksheet>"#,
            ),
        ]);
        let t = extract_text("budget.xlsx", "", &xlsx).unwrap();
        assert_eq!(
            t, "## Sheet: Budget\nItem,Cost\n\"Chairs, folding\",120\nTea,8.5",
            "{t}"
        );
    }

    #[test]
    fn pptx_and_odp_slides_in_order() {
        let slide = |text: &str| {
            format!(
                r#"<p:sld><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>{text}</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#
            )
        };
        let pptx = zip_of(&[
            ("ppt/slides/slide10.xml", &slide("Questions?")),
            ("ppt/slides/slide2.xml", &slide("Budget: 4.2M")),
            ("ppt/slides/slide1.xml", &slide("Q4 Review")),
            (
                "ppt/notesSlides/notesSlide2.xml",
                r#"<p:notes><a:p><a:r><a:t>Mention the 12% rise</a:t></a:r></a:p><a:p><a:r><a:t>2</a:t></a:r></a:p></p:notes>"#,
            ),
        ]);
        let t = extract_text("deck.pptx", "", &pptx).unwrap();
        assert_eq!(
            t,
            "## Slide 1\nQ4 Review\n\n## Slide 2\nBudget: 4.2M\nNotes: Mention the 12% rise\n\n## Slide 10\nQuestions?",
            "{t}"
        );
        let odp = zip_of(&[(
            "content.xml",
            r#"<office:presentation><draw:page draw:name="p1"><draw:frame><draw:text-box><text:p>Welcome</text:p></draw:text-box></draw:frame></draw:page><draw:page draw:name="p2"><draw:frame><draw:text-box><text:p>Agenda</text:p><text:p>Budget</text:p></draw:text-box></draw:frame></draw:page></office:presentation>"#,
        )]);
        assert_eq!(
            extract_text("deck.odp", "", &odp).unwrap(),
            "## Slide 1\nWelcome\n\n## Slide 2\nAgenda\nBudget"
        );
    }

    #[test]
    fn images_and_scans_ask_for_ocr() {
        let png = std::fs::read(format!(
            "{}/tests/fixtures/scanned-invoice.png",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        assert!(
            matches!(extract("scan.png", "image/png", &png).unwrap(), Extracted::NeedsOcr(v) if v.len() == 1)
        );
        let pdf = scanned_pdf(&png);
        match extract("scan.pdf", "application/pdf", &pdf).unwrap() {
            Extracted::NeedsOcr(v) => assert_eq!(v.len(), 1),
            Extracted::Text(t) => panic!("expected OCR, got text {t:?}"),
        }
        assert!(
            extract_text("scan.png", "image/png", &png)
                .unwrap_err()
                .contains("needs OCR")
        );
    }

    /// A one-page PDF whose page is just a JPEG (like a scanner makes).
    pub(crate) fn scanned_pdf(png: &[u8]) -> Vec<u8> {
        let img = image::load_from_memory(png).unwrap().into_rgb8();
        let (w, h) = img.dimensions();
        let mut jpeg = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(
                &mut std::io::Cursor::new(&mut jpeg),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        let content = format!("q {w} 0 0 {h} 0 0 cm /Im1 Do Q");
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        let mut obj = |out: &mut Vec<u8>, body: Vec<u8>| {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", offsets.len()).as_bytes());
            out.extend_from_slice(&body);
            out.extend_from_slice(b"\nendobj\n");
        };
        obj(&mut out, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
        obj(
            &mut out,
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        );
        obj(&mut out, format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Contents 4 0 R /Resources << /XObject << /Im1 5 0 R >> >> >>").into_bytes());
        obj(
            &mut out,
            format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            )
            .into_bytes(),
        );
        let mut img_obj = format!(
            "<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
            jpeg.len()
        )
        .into_bytes();
        img_obj.extend_from_slice(&jpeg);
        img_obj.extend_from_slice(b"\nendstream");
        obj(&mut out, img_obj);
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes(),
        );
        for off in &offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                offsets.len() + 1
            )
            .as_bytes(),
        );
        out
    }
}
