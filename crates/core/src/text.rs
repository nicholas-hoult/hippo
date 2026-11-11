//! 文本工具：分词、分块、抽取式摘要（L0/L1）、HTML 转文本、glob 转正则。
//! 分词同时服务 hash embedding 与 BM25，保证两者口径一致。

use regex::Regex;

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF)
}

/// 分词：ASCII 字母数字按词（小写），CJK 按单字 + 相邻双字。
pub fn tokenize(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut prev_cjk: Option<char> = None;
    for c in text.chars() {
        if is_cjk(c) {
            if !word.is_empty() {
                out.push(std::mem::take(&mut word));
            }
            out.push(c.to_string());
            if let Some(p) = prev_cjk {
                out.push(format!("{p}{c}"));
            }
            prev_cjk = Some(c);
        } else {
            prev_cjk = None;
            if c.is_alphanumeric() {
                word.extend(c.to_lowercase());
            } else if !word.is_empty() {
                out.push(std::mem::take(&mut word));
            }
        }
    }
    if !word.is_empty() {
        out.push(word);
    }
    out
}

fn char_len(s: &str) -> usize {
    s.chars().count()
}

pub fn truncate_chars(s: &str, max: usize) -> String {
    if char_len(s) <= max {
        return s.to_string();
    }
    let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
    t.push('…');
    t
}

/// 去掉 markdown 标记后的一行文本
fn plain_line(l: &str) -> String {
    let t = l.trim().trim_start_matches('#').trim().trim_start_matches(['-', '*', '>', '`']).trim();
    t.replace("**", "").replace('`', "")
}

fn first_sentence(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        out.push(c);
        if matches!(c, '。' | '！' | '？' | '.' | '!' | '?' | ';' | '；') && char_len(&out) >= 6 {
            break;
        }
    }
    out
}

/// L0：一句话摘要（≤ max 字符）。优先「标题：首句」。
pub fn abstract_of(text: &str, max: usize) -> String {
    let mut title = String::new();
    let mut body = String::new();
    let mut in_code = false;
    for l in text.lines() {
        let t = l.trim();
        if t.starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if in_code || t.is_empty() || t == "---" || t.starts_with("<!--") {
            continue;
        }
        if t.starts_with('#') {
            if title.is_empty() {
                title = plain_line(t);
            }
            continue;
        }
        body = plain_line(t);
        if char_len(&body) >= 6 {
            break;
        }
    }
    let s = match (title.is_empty(), body.is_empty()) {
        (false, false) => format!("{title}：{}", first_sentence(&body)),
        (false, true) => title,
        (true, false) => first_sentence(&body),
        (true, true) => String::new(),
    };
    truncate_chars(s.trim(), max)
}

/// L1：概览（≤ max 字符）。每个标题段落取标题 + 首句；无标题时取前几个段落首句。
pub fn overview_of(text: &str, max: usize) -> String {
    let mut out = String::new();
    let mut cur_title: Option<String> = None;
    let mut got_first = false;
    let mut in_code = false;
    let mut plain_paras = 0;
    for l in text.lines() {
        let t = l.trim();
        if t.starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if in_code || t.is_empty() {
            got_first = got_first && cur_title.is_none();
            continue;
        }
        if t.starts_with('#') {
            let level = t.chars().take_while(|c| *c == '#').count();
            let title = plain_line(t);
            out.push_str(&format!("{}- {}\n", "  ".repeat(level.saturating_sub(1).min(3)), title));
            cur_title = Some(title);
            got_first = false;
        } else if !got_first && char_len(&plain_line(t)) >= 6 {
            let s = first_sentence(&plain_line(t));
            if cur_title.is_some() {
                out.push_str(&format!("    {}\n", truncate_chars(&s, 120)));
            } else if plain_paras < 6 {
                out.push_str(&format!("- {}\n", truncate_chars(&s, 120)));
                plain_paras += 1;
            }
            got_first = true;
        }
        if char_len(&out) >= max {
            break;
        }
    }
    if out.trim().is_empty() {
        return truncate_chars(text.trim(), max);
    }
    truncate_chars(out.trim_end(), max)
}

/// 目录 L0：由子项 L0 拼接
pub fn dir_abstract(name: &str, children: &[(String, String)], max: usize) -> String {
    if children.is_empty() {
        return format!("{name}（空目录）");
    }
    let parts: Vec<String> = children
        .iter()
        .take(4)
        .map(|(n, a)| {
            let a = truncate_chars(a, 40);
            if a.is_empty() { n.clone() } else { format!("{n}（{a}）") }
        })
        .collect();
    let more = if children.len() > 4 { format!(" 等 {} 项", children.len()) } else { String::new() };
    truncate_chars(&format!("{name}：{}{more}", parts.join("；")), max)
}

/// 目录 L1：子项清单
pub fn dir_overview(name: &str, own_abstract: &str, children: &[(String, bool, String)], max_items: usize) -> String {
    let mut s = format!("# {name}\n\n{own_abstract}\n\n## 内容\n");
    for (n, is_dir, a) in children.iter().take(max_items) {
        let mark = if *is_dir { "/" } else { "" };
        s.push_str(&format!("- {n}{mark}: {}\n", truncate_chars(a, 100)));
    }
    if children.len() > max_items {
        s.push_str(&format!("- …（另有 {} 项）\n", children.len() - max_items));
    }
    s
}

/// 分块：Markdown 按标题切段，过长再按段落合并到 ~target 字符；返回 (小节标题, 文本)
pub fn chunk(text: &str, target: usize) -> Vec<(String, String)> {
    let mut sections: Vec<(String, String)> = Vec::new();
    let mut title = String::new();
    let mut buf = String::new();
    let mut in_code = false;
    for l in text.lines() {
        if l.trim_start().starts_with("```") {
            in_code = !in_code;
        }
        if !in_code && l.starts_with('#') && l.trim_start_matches('#').starts_with(' ') {
            if !buf.trim().is_empty() {
                sections.push((title.clone(), std::mem::take(&mut buf)));
            }
            buf.clear();
            title = plain_line(l);
        }
        buf.push_str(l);
        buf.push('\n');
    }
    if !buf.trim().is_empty() {
        sections.push((title, buf));
    }
    let mut out = Vec::new();
    for (t, s) in sections {
        if char_len(&s) <= target * 3 / 2 {
            out.push((t, s.trim().to_string()));
            continue;
        }
        let mut cur = String::new();
        for para in s.split("\n\n") {
            if char_len(&cur) + char_len(para) > target && !cur.trim().is_empty() {
                out.push((t.clone(), cur.trim().to_string()));
                cur.clear();
            }
            // 单段落过长：硬切
            if char_len(para) > target * 2 {
                let chars: Vec<char> = para.chars().collect();
                for piece in chars.chunks(target) {
                    out.push((t.clone(), piece.iter().collect::<String>()));
                }
                continue;
            }
            cur.push_str(para);
            cur.push_str("\n\n");
        }
        if !cur.trim().is_empty() {
            out.push((t.clone(), cur.trim().to_string()));
        }
    }
    out
}

/// 粗略 HTML → 文本（去 script/style/标签，解码常见实体）
pub fn html_to_text(html: &str) -> String {
    let blocks = Regex::new(r"(?is)<(script|style|noscript|svg)[^>]*>.*?</\s*(script|style|noscript|svg)\s*>").unwrap();
    let s = blocks.replace_all(html, " ");
    let title = Regex::new(r"(?is)<title[^>]*>(.*?)</title>").unwrap().captures(&s).map(|c| c[1].trim().to_string());
    let br = Regex::new(r"(?i)</?(p|div|br|li|h[1-6]|tr|section|article)[^>]*>").unwrap();
    let s = br.replace_all(&s, "\n");
    let tags = Regex::new(r"(?s)<[^>]+>").unwrap();
    let s = tags.replace_all(&s, "");
    let s = s.replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&amp;", "&");
    let blank = Regex::new(r"\n[ \t]*\n(\s*\n)+").unwrap();
    let body = blank.replace_all(s.trim(), "\n\n").to_string();
    match title {
        Some(t) if !t.is_empty() => format!("# {t}\n\n{body}"),
        _ => body,
    }
}

/// glob → 正则。支持 `*`（不跨目录）、`**`（跨目录）、`?`、`{a,b}`。
pub fn glob_to_regex(pat: &str) -> Result<Regex, regex::Error> {
    let mut re = String::from("^");
    let cs: Vec<char> = pat.chars().collect();
    let mut i = 0;
    let mut brace = 0;
    while i < cs.len() {
        match cs[i] {
            '*' => {
                if cs.get(i + 1) == Some(&'*') {
                    re.push_str(".*");
                    i += 1;
                    if cs.get(i + 1) == Some(&'/') {
                        i += 1;
                        // `**/` 也匹配零层目录
                        re.pop();
                        re.pop();
                        re.push_str("(?:.*/)?");
                    }
                } else {
                    re.push_str("[^/]*");
                }
            }
            '?' => re.push_str("[^/]"),
            '{' => {
                brace += 1;
                re.push_str("(?:");
            }
            '}' if brace > 0 => {
                brace -= 1;
                re.push(')');
            }
            ',' if brace > 0 => re.push('|'),
            c => re.push_str(&regex::escape(&c.to_string())),
        }
        i += 1;
    }
    re.push('$');
    Regex::new(&re)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenize_mixed() {
        let t = tokenize("Rust 向量数据库 v2");
        assert!(t.contains(&"rust".to_string()));
        assert!(t.contains(&"向量".to_string()));
        assert!(t.contains(&"据".to_string()));
        assert!(t.contains(&"v2".to_string()));
    }

    #[test]
    fn abstract_prefers_title_and_first_sentence() {
        let a = abstract_of("# 部署指南\n\n本文介绍如何部署服务。第二句不应出现。\n", 100);
        assert_eq!(a, "部署指南：本文介绍如何部署服务。");
    }

    #[test]
    fn overview_has_outline() {
        let o = overview_of("# A\n\n第一段内容在这里。\n\n## B\n\n第二段内容在这里。\n", 500);
        assert!(o.contains("- A") && o.contains("B") && o.contains("第二段内容在这里。"));
    }

    #[test]
    fn chunk_splits_by_heading_and_size() {
        let c = chunk("# 一\n内容一\n# 二\n内容二\n", 800);
        assert_eq!(c.len(), 2);
        let long = "段落。".repeat(2000);
        assert!(chunk(&long, 500).len() > 3);
    }

    #[test]
    fn glob_cases() {
        let r = glob_to_regex("**/*.md").unwrap();
        assert!(r.is_match("a/b/c.md") && r.is_match("c.md") && !r.is_match("c.txt"));
        let r = glob_to_regex("*.{md,txt}").unwrap();
        assert!(r.is_match("x.txt") && !r.is_match("a/x.txt"));
    }

    #[test]
    fn html_strip() {
        let t = html_to_text("<html><title>T</title><script>x()</script><p>你好 &amp; hi</p></html>");
        assert!(t.contains("# T") && t.contains("你好 & hi") && !t.contains("x()"));
    }
}
