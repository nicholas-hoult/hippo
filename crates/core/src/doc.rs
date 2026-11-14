//! 文档解析：把 PDF 与 Office（docx / pptx / xlsx）转成纯文本，供导入后分层、建索引。
//!
//! Office 文件本质是 zip 包里的 XML，这里用正则取文字，不引入 XML 库；
//! PDF 走 `pdf-extract`。不做 OCR：扫描件没有文字层时返回错误，由调用方跳过。

use crate::error::{Error, Result};
use regex::Regex;
use std::io::{Cursor, Read};
use std::sync::LazyLock;

/// 需要走文档解析的扩展名（小写、不带点）
pub fn is_doc_ext(ext: &str) -> bool {
    matches!(ext.to_ascii_lowercase().as_str(), "pdf" | "docx" | "pptx" | "xlsx")
}

/// 按扩展名解析。失败（损坏、加密、无文字层的扫描件）返回错误，调用方应当跳过该文件。
pub fn extract(ext: &str, bytes: &[u8]) -> Result<String> {
    let text = match ext.to_ascii_lowercase().as_str() {
        "pdf" => pdf_text(bytes)?,
        "docx" => docx_text(bytes)?,
        "pptx" => pptx_text(bytes)?,
        "xlsx" => xlsx_text(bytes)?,
        e => return Err(Error::invalid(format!("不支持的文档格式: {e}"))),
    };
    if text.trim().is_empty() {
        return Err(Error::invalid("文档里没有可提取的文字（可能是扫描件或空文件）"));
    }
    Ok(text)
}

fn re(p: &str) -> Regex {
    Regex::new(p).expect("内置正则")
}

static DOCX_TOKEN: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)<w:t(?:\s[^>]*)?>(.*?)</w:t>|<w:tab\s*/>|<w:br\s*/?>|<w:cr\s*/>|</w:p>|</w:tc>"));
static PPTX_TOKEN: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)<a:t(?:\s[^>]*)?>(.*?)</a:t>|<a:br\s*/?>|</a:p>"));
static SLIDE_NAME: LazyLock<Regex> = LazyLock::new(|| re(r"^ppt/slides/slide(\d+)\.xml$"));
static SHEET_NAME: LazyLock<Regex> = LazyLock::new(|| re(r"^xl/worksheets/sheet(\d+)\.xml$"));
static WB_SHEET: LazyLock<Regex> = LazyLock::new(|| re(r#"<sheet\s[^>]*?name="([^"]*)""#));
static SST_ITEM: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)<si>(.*?)</si>"));
static PHONETIC: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)<rPh\b.*?</rPh>"));
static T_TAG: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)<t(?:\s[^>]*)?>(.*?)</t>"));
static ROW: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)<row\b[^>]*>(.*?)</row>"));
static CELL: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)<c\b([^>]*?)(?:/>|>(.*?)</c>)"));
static ATTR_R: LazyLock<Regex> = LazyLock::new(|| re(r#"\br="([A-Z]+)\d+""#));
static ATTR_T: LazyLock<Regex> = LazyLock::new(|| re(r#"\bt="([^"]*)""#));
static V_TAG: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)<v>(.*?)</v>"));

fn unescape(s: &str) -> String {
    static ENT: LazyLock<Regex> = LazyLock::new(|| re(r"&(#x[0-9a-fA-F]+|#[0-9]+|lt|gt|quot|apos|amp);"));
    ENT.replace_all(s, |c: &regex::Captures| {
        let e = &c[1];
        match e {
            "lt" => "<".to_string(),
            "gt" => ">".to_string(),
            "quot" => "\"".to_string(),
            "apos" => "'".to_string(),
            "amp" => "&".to_string(),
            _ => {
                let n = if let Some(h) = e.strip_prefix("#x") { u32::from_str_radix(h, 16).ok() } else { e[1..].parse().ok() };
                n.and_then(char::from_u32).map(String::from).unwrap_or_default()
            }
        }
    })
    .into_owned()
}

fn open_zip(bytes: &[u8]) -> Result<zip::ZipArchive<Cursor<&[u8]>>> {
    zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| Error::invalid(format!("不是有效的 Office 文件: {e}")))
}

fn zip_text(z: &mut zip::ZipArchive<Cursor<&[u8]>>, name: &str) -> Result<String> {
    let mut f = z.by_name(name).map_err(|_| Error::invalid(format!("文件里没有 {name}")))?;
    let mut s = String::new();
    f.read_to_string(&mut s).map_err(|e| Error::invalid(format!("读取 {name} 失败: {e}")))?;
    Ok(s)
}

/// 编号文件（slide1.xml / sheet2.xml ...）按数字排序，返回 (编号, 文件名)
fn numbered(z: &zip::ZipArchive<Cursor<&[u8]>>, pat: &Regex) -> Vec<(u32, String)> {
    let mut v: Vec<(u32, String)> = z.file_names().filter_map(|n| n.ok()).filter_map(|n| pat.captures(&n).and_then(|c| c[1].parse().ok()).map(|i| (i, n.to_string()))).collect();
    v.sort();
    v
}

fn tidy(s: &str) -> String {
    s.lines().map(|l| l.trim_end()).collect::<Vec<_>>().join("\n").trim().to_string()
}

fn docx_text(bytes: &[u8]) -> Result<String> {
    let mut z = open_zip(bytes)?;
    let xml = zip_text(&mut z, "word/document.xml")?;
    let mut out = String::new();
    for m in DOCX_TOKEN.captures_iter(&xml) {
        let tok = m.get(0).unwrap().as_str();
        match tok {
            "</w:p>" => out.push('\n'),
            "</w:tc>" => out.push('\t'),
            t if t.starts_with("<w:tab") => out.push('\t'),
            t if t.starts_with("<w:br") || t.starts_with("<w:cr") => out.push('\n'),
            _ => out.push_str(&unescape(&m[1])),
        }
    }
    Ok(tidy(&out))
}

fn pptx_text(bytes: &[u8]) -> Result<String> {
    let mut z = open_zip(bytes)?;
    let slides = numbered(&z, &SLIDE_NAME);
    if slides.is_empty() {
        return Err(Error::invalid("pptx 里没有幻灯片"));
    }
    let mut out = String::new();
    for (n, name) in slides {
        let xml = zip_text(&mut z, &name)?;
        let mut body = String::new();
        for m in PPTX_TOKEN.captures_iter(&xml) {
            match m.get(0).unwrap().as_str() {
                "</w:p>" | "</a:p>" => body.push('\n'),
                t if t.starts_with("<a:br") => body.push('\n'),
                _ => body.push_str(&unescape(&m[1])),
            }
        }
        out.push_str(&format!("## 幻灯片 {n}\n{}\n\n", tidy(&body)));
    }
    Ok(tidy(&out))
}

/// 列字母转 0 起的列号：A→0，Z→25，AA→26
fn col_index(letters: &str) -> usize {
    letters.bytes().fold(0, |acc, b| acc * 26 + (b - b'A') as usize + 1) - 1
}

fn xlsx_text(bytes: &[u8]) -> Result<String> {
    let mut z = open_zip(bytes)?;
    let wb = zip_text(&mut z, "xl/workbook.xml")?;
    let names: Vec<String> = WB_SHEET.captures_iter(&wb).map(|c| unescape(&c[1])).collect();
    let shared: Vec<String> = match zip_text(&mut z, "xl/sharedStrings.xml") {
        Ok(x) => SST_ITEM.captures_iter(&x).map(|c| T_TAG.captures_iter(&PHONETIC.replace_all(&c[1], "")).map(|t| unescape(&t[1])).collect::<String>()).collect(),
        Err(_) => Vec::new(),
    };
    let sheets = numbered(&z, &SHEET_NAME);
    if sheets.is_empty() {
        return Err(Error::invalid("xlsx 里没有工作表"));
    }
    let mut out = String::new();
    for (i, (n, file)) in sheets.into_iter().enumerate() {
        let xml = zip_text(&mut z, &file)?;
        let title = names.get(i).cloned().unwrap_or_else(|| format!("Sheet{n}"));
        let mut lines = Vec::new();
        for row in ROW.captures_iter(&xml) {
            let mut cells: Vec<String> = Vec::new();
            for c in CELL.captures_iter(&row[1]) {
                let attrs = &c[1];
                let body = c.get(2).map_or("", |m| m.as_str());
                let value = match ATTR_T.captures(attrs).map(|t| t[1].to_string()).as_deref() {
                    Some("s") => V_TAG.captures(body).and_then(|v| v[1].trim().parse::<usize>().ok()).and_then(|i| shared.get(i).cloned()).unwrap_or_default(),
                    Some("inlineStr") => T_TAG.captures_iter(body).map(|t| unescape(&t[1])).collect(),
                    Some("b") => if V_TAG.captures(body).is_some_and(|v| v[1].trim() == "1") { "TRUE".into() } else { "FALSE".into() },
                    _ => V_TAG.captures(body).map(|v| unescape(&v[1])).unwrap_or_default(),
                };
                let col = ATTR_R.captures(attrs).map(|r| col_index(&r[1])).unwrap_or(cells.len());
                if cells.len() <= col {
                    cells.resize(col + 1, String::new());
                }
                cells[col] = value;
            }
            if cells.iter().any(|c| !c.is_empty()) {
                lines.push(cells.join(" | "));
            }
        }
        if !lines.is_empty() {
            out.push_str(&format!("## {title}\n{}\n\n", lines.join("\n")));
        }
    }
    Ok(tidy(&out))
}

fn pdf_text(bytes: &[u8]) -> Result<String> {
    // pdf-extract 遇到少数损坏文件会 panic，不能让一个坏 PDF 拖垮整批导入
    match std::panic::catch_unwind(|| pdf_extract::extract_text_from_mem(bytes)) {
        Ok(Ok(t)) => Ok(tidy(&t)),
        Ok(Err(e)) => Err(Error::invalid(format!("PDF 解析失败: {e}"))),
        Err(_) => Err(Error::invalid("PDF 解析失败（文件损坏或格式不支持）")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};

    /// 为什么单独测：Office / PDF 是二进制格式，真实文件在 CI 里不好带，
    /// 所以测试里现造最小合法文件。错了在 UI 上的样子：导入 docx / pdf 后正文是乱码或空，搜不到。
    fn zip_of(files: &[(&str, &str)]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, body) in files {
            w.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(body.as_bytes()).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    /// 带正确 xref 偏移的最小单页 PDF（Helvetica，一行英文）
    fn tiny_pdf(text: &str) -> Vec<u8> {
        let stream = format!("BT /F1 18 Tf 20 100 Td ({text}) Tj ET");
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_string(),
            format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
        out
    }

    #[test]
    fn ext_detection_is_case_insensitive() {
        assert!(is_doc_ext("PDF") && is_doc_ext("docx") && is_doc_ext("Pptx") && is_doc_ext("xlsx"));
        assert!(!is_doc_ext("md") && !is_doc_ext("doc") && !is_doc_ext(""));
    }

    #[test]
    fn docx_keeps_paragraphs_tabs_and_entities() {
        let xml = r#"<w:document><w:body>
            <w:p><w:r><w:t>第一段 </w:t></w:r><w:r><w:t xml:space="preserve">A &amp; B</w:t></w:r></w:p>
            <w:p><w:r><w:t>列1</w:t></w:r><w:r><w:tab/></w:r><w:r><w:t>列2 &lt;x&gt;</w:t></w:r></w:p>
            <w:p/></w:body></w:document>"#;
        let z = zip_of(&[("word/document.xml", xml)]);
        assert_eq!(extract("docx", &z).unwrap(), "第一段 A & B\n列1\t列2 <x>");
    }

    #[test]
    fn pptx_orders_slides_numerically() {
        let s = |t: &str| format!("<p:sld><a:p><a:r><a:t>{t}</a:t></a:r></a:p></p:sld>");
        let z = zip_of(&[("ppt/slides/slide10.xml", &s("十")), ("ppt/slides/slide2.xml", &s("二")), ("ppt/slides/slide1.xml", &s("一"))]);
        let out = extract("pptx", &z).unwrap();
        let (a, b, c) = (out.find('一').unwrap(), out.find('二').unwrap(), out.find('十').unwrap());
        assert!(a < b && b < c, "幻灯片顺序错: {out}");
        assert!(out.contains("## 幻灯片 1") && out.contains("## 幻灯片 10"));
    }

    #[test]
    fn xlsx_resolves_shared_inline_and_numeric_cells() {
        let wb = r#"<workbook><sheets><sheet name="销量" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
        let shared = r#"<sst><si><t>产品</t></si><si><t>数量</t></si><si><r><t>苹</t></r><r><t>果</t></r></si></sst>"#;
        let sheet = r#"<worksheet><sheetData>
            <row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row>
            <row r="2"><c r="A2" t="s"><v>2</v></c><c r="B2"><v>42</v></c></row>
            <row r="3"><c r="A3" t="inlineStr"><is><t>香蕉</t></is></c><c r="C3"><v>3.5</v></c></row>
            </sheetData></worksheet>"#;
        let z = zip_of(&[("xl/workbook.xml", wb), ("xl/sharedStrings.xml", shared), ("xl/worksheets/sheet1.xml", sheet)]);
        let out = extract("xlsx", &z).unwrap();
        assert!(out.contains("## 销量"), "{out}");
        assert!(out.contains("产品 | 数量"), "{out}");
        assert!(out.contains("苹果 | 42"), "{out}");
        assert!(out.contains("香蕉 |  | 3.5"), "空单元格要保留列位置: {out}");
    }

    #[test]
    fn pdf_text_is_extracted() {
        let out = extract("pdf", &tiny_pdf("Hello Hippo PDF")).unwrap();
        assert!(out.contains("Hello Hippo PDF"), "{out:?}");
    }

    #[test]
    fn broken_files_return_errors_instead_of_panicking() {
        assert!(extract("pdf", b"not a pdf").is_err());
        assert!(extract("docx", b"not a zip").is_err());
        assert!(extract("docx", &zip_of(&[("other.txt", "x")])).is_err());
        assert!(extract("xlsx", &zip_of(&[("xl/workbook.xml", "<workbook/>")])).is_err());
        assert!(extract("txt", b"x").is_err());
    }
}
