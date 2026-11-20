//! 资源与技能导入：文件 / 目录 / 文本 / URL → 节点树，并生成 L0/L1/向量。

use crate::error::{Error, Result};
use crate::space::{Space, WriteOpts};
use crate::text;
use crate::uri;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Debug, Clone, Default)]
pub struct AddResource {
    /// 本地路径或 http(s) URL
    pub path: Option<String>,
    /// 直接给文本
    pub text: Option<String>,
    pub name: Option<String>,
    /// 精确目标 URI（已存在则报错）
    pub to: Option<String>,
    /// 放在哪个目录下（重名自动加 _1）；默认 hippo://resources
    pub parent: Option<String>,
    pub reason: String,
}

const SKIP_DIRS: [&str; 7] = ["node_modules", "target", "__pycache__", ".git", "dist", "build", ".venv"];
const MAX_FILE: u64 = 2 * 1024 * 1024;
/// PDF / Office 文件本身比抽出来的文字大得多，单独给上限
const MAX_DOC_FILE: u64 = 30 * 1024 * 1024;

fn ext_of(p: &Path) -> String {
    p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase()
}

fn size_limit(p: &Path) -> u64 {
    if crate::doc::is_doc_ext(&ext_of(p)) { MAX_DOC_FILE } else { MAX_FILE }
}
const MAX_FILES: usize = 5000;

fn read_text_file(p: &Path) -> Result<String> {
    let bytes = std::fs::read(p)?;
    let ext = ext_of(p);
    if crate::doc::is_doc_ext(&ext) {
        return crate::doc::extract(&ext, &bytes).map_err(|e| Error::invalid(format!("{}: {e}", p.display())));
    }
    if bytes.contains(&0) {
        return Err(Error::invalid(format!("二进制文件不支持: {}", p.display())));
    }
    let s = String::from_utf8(bytes).map_err(|_| Error::invalid(format!("不是 UTF-8 文本: {}", p.display())))?;
    Ok(if ext == "html" || ext == "htm" { text::html_to_text(&s) } else { s })
}

fn fetch_url(url: &str) -> Result<(String, String)> {
    let resp = ureq::get(url).timeout(std::time::Duration::from_secs(30)).set("User-Agent", "hippo/0.1").call()?;
    let ctype = resp.content_type().to_string();
    let body = resp.into_string()?;
    let is_html = ctype.contains("html") || body.trim_start().starts_with('<');
    let content = if is_html { text::html_to_text(&body) } else { body };
    let last = url.trim_end_matches('/').rsplit('/').next().unwrap_or("page");
    let mut name = uri::slug(last.split(['?', '#']).next().unwrap_or(last));
    if !name.contains('.') {
        name.push_str(".md");
    }
    Ok((name, content))
}

impl Space {
    fn unique_child(&self, parent: &str, name: &str) -> String {
        let first = uri::join(parent, name);
        if !self.exists(&first) {
            return first;
        }
        let (stem, ext) = match name.rfind('.') {
            Some(i) if i > 0 => (&name[..i], &name[i..]),
            _ => (name, ""),
        };
        for i in 1.. {
            let u = uri::join(parent, &format!("{stem}_{i}{ext}"));
            if !self.exists(&u) {
                return u;
            }
        }
        unreachable!()
    }

    pub fn add_resource(&self, a: &AddResource) -> Result<Value> {
        let parent = uri::normalize(a.parent.as_deref().unwrap_or("hippo://resources"))?;
        let meta = json!({"reason": a.reason, "source": a.path.clone().unwrap_or_default(), "imported_at": crate::util::now()});
        let wo = WriteOpts { meta: Some(meta), no_index: false };
        let mut touched: BTreeSet<String> = BTreeSet::new();
        let mut files = 0usize;
        let root_uri: String;

        // ensure_ext：文本 / URL 没有扩展名时先补 .md 再查重。
        // 不能先查重再补：查的是 "菜谱"，写的却是 "菜谱.md"，已有的 菜谱.md 就被静默覆盖了
        let pick = |this: &Space, default_name: String, ensure_ext: bool| -> Result<String> {
            match &a.to {
                Some(t) => {
                    let t = uri::normalize(t)?;
                    if this.exists(&t) {
                        return Err(Error::exists(format!("目标已存在: {t}")));
                    }
                    Ok(t)
                }
                None => {
                    let mut name = uri::slug(a.name.as_deref().unwrap_or(&default_name));
                    if ensure_ext && !name.contains('.') {
                        name.push_str(".md");
                    }
                    Ok(this.unique_child(&parent, &name))
                }
            }
        };

        if let Some(t) = &a.text {
            if t.trim().is_empty() {
                return Err(Error::invalid("文本为空"));
            }
            let default = format!("{}.md", uri::slug(&text::truncate_chars(&text::abstract_of(t, 30), 30)));
            let u = pick(self, default, true)?;
            self.write_file(&u, t, &wo)?;
            touched.insert(uri::parent(&u).unwrap());
            files = 1;
            root_uri = u;
        } else if let Some(p) = &a.path {
            if p.starts_with("http://") || p.starts_with("https://") {
                let (name, content) = fetch_url(p)?;
                let u = pick(self, name, true)?;
                self.write_file(&u, &content, &wo)?;
                touched.insert(uri::parent(&u).unwrap());
                files = 1;
                root_uri = u;
            } else {
                let src = crate::config::expand(p);
                let src = src.canonicalize().map_err(|_| Error::not_found(format!("路径不存在: {p}")))?;
                let base = src.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "resource".into());
                if src.is_dir() {
                    let u = pick(self, base, false)?;
                    self.mkdir(&u)?;
                    touched.insert(u.clone());
                    self.import_dir(&src, &u, &wo, &mut touched, &mut files)?;
                    root_uri = u;
                } else {
                    let content = read_text_file(&src)?;
                    let u = pick(self, base, false)?;
                    self.write_file(&u, &content, &wo)?;
                    touched.insert(uri::parent(&u).unwrap());
                    files = 1;
                    root_uri = u;
                }
            }
        } else {
            return Err(Error::invalid("需要 path 或 text"));
        }
        let dirs: Vec<String> = touched.into_iter().collect();
        self.refresh_dirs(&dirs)?;
        Ok(json!({"root_uri": root_uri, "files": files, "status": "done"}))
    }

    /// 先串行建目录、读文件（便宜），再并行写入（贵：摘要 + embedding + 入索引）
    fn import_dir(&self, dir: &Path, target: &str, wo: &WriteOpts, touched: &mut BTreeSet<String>, files: &mut usize) -> Result<()> {
        let mut jobs: Vec<(String, String)> = Vec::new();
        self.collect_dir(dir, target, touched, &mut jobs)?;
        *files += jobs.len();
        self.write_parallel(&jobs, wo)
    }

    fn collect_dir(&self, dir: &Path, target: &str, touched: &mut BTreeSet<String>, jobs: &mut Vec<(String, String)>) -> Result<()> {
        let mut entries: Vec<_> = std::fs::read_dir(dir)?.filter_map(|e| e.ok()).collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            let path = e.path();
            let child = uri::join(target, &uri::slug_keep_ext(&name));
            let ft = e.file_type()?;
            if ft.is_dir() {
                self.mkdir(&child)?;
                touched.insert(child.clone());
                self.collect_dir(&path, &child, touched, jobs)?;
            } else if ft.is_file() {
                if jobs.len() >= MAX_FILES {
                    return Err(Error::invalid(format!("目录文件数超过上限 {MAX_FILES}")));
                }
                if e.metadata()?.len() > size_limit(&path) {
                    continue;
                }
                let Ok(content) = read_text_file(&path) else { continue };
                if content.trim().is_empty() {
                    continue;
                }
                touched.insert(target.to_string());
                jobs.push((child, content));
            }
        }
        Ok(())
    }

    fn ingest_threads(&self) -> usize {
        match self.cfg.ingest_threads {
            0 => std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).min(4),
            n => n,
        }
    }

    /// 多线程写入；任一文件失败就停止领取新任务并返回第一个错误
    fn write_parallel(&self, jobs: &[(String, String)], wo: &WriteOpts) -> Result<()> {
        let n = self.ingest_threads().min(jobs.len());
        if n <= 1 {
            for (u, c) in jobs {
                self.write_file(u, c, wo)?;
            }
            return Ok(());
        }
        let next = std::sync::atomic::AtomicUsize::new(0);
        let first_err: std::sync::Mutex<Option<Error>> = std::sync::Mutex::new(None);
        std::thread::scope(|s| {
            for _ in 0..n {
                s.spawn(|| {
                    loop {
                        if first_err.lock().unwrap().is_some() {
                            break;
                        }
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some((u, c)) = jobs.get(i) else { break };
                        if let Err(e) = self.write_file(u, c, wo) {
                            first_err.lock().unwrap().get_or_insert(e);
                            break;
                        }
                    }
                });
            }
        });
        match first_err.into_inner().unwrap() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// 覆盖某节点的 L0（技能用 description 当摘要），同步更新向量
    pub fn set_abstract(&self, u: &str, abs: &str) -> Result<()> {
        let node = self.require(u)?;
        {
            let c = self.conn.lock().unwrap();
            c.execute("UPDATE nodes SET abstract=?2 WHERE uri=?1", rusqlite::params![u, abs])?;
        }
        if node.meta.get("no_index").and_then(|v| v.as_bool()) != Some(true) {
            self.index_file(u, &node.content, abs, &node.overview)?;
        }
        Ok(())
    }

    /// 添加技能：`data` 是 SKILL.md 文本、SKILL.md 路径或含 SKILL.md 的目录
    pub fn add_skill(&self, agent: &str, data: &str) -> Result<Value> {
        let (md, extra_dir) = if Path::new(&crate::config::expand(data)).is_dir() {
            let d = crate::config::expand(data);
            (std::fs::read_to_string(d.join("SKILL.md")).map_err(|_| Error::invalid("目录里没有 SKILL.md"))?, Some(d))
        } else if Path::new(&crate::config::expand(data)).is_file() {
            (std::fs::read_to_string(crate::config::expand(data))?, None)
        } else {
            (data.to_string(), None)
        };
        let (name, desc, _body) = parse_skill(&md);
        let name = name.ok_or_else(|| Error::invalid("SKILL.md 缺少 frontmatter name"))?;
        let dir = format!("hippo://agent/{agent}/skills/{}", uri::slug(&name));
        self.mkdir(&dir)?;
        let skill_uri = uri::join(&dir, "SKILL.md");
        self.write_file(&skill_uri, &md, &WriteOpts::default())?;
        let mut files = 1;
        if let Some(d) = extra_dir {
            let mut touched = BTreeSet::new();
            for e in std::fs::read_dir(&d)?.filter_map(|e| e.ok()) {
                let n = e.file_name().to_string_lossy().into_owned();
                if n == "SKILL.md" || n.starts_with('.') || !e.path().is_file() {
                    continue;
                }
                if let Ok(c) = read_text_file(&e.path()) {
                    self.write_file(&uri::join(&dir, &n), &c, &WriteOpts::default())?;
                    files += 1;
                }
            }
            touched.insert(dir.clone());
        }
        if !desc.is_empty() {
            self.set_abstract(&skill_uri, &desc)?;
        }
        self.refresh_dirs(std::slice::from_ref(&dir))?;
        Ok(json!({"uri": dir, "name": name, "files": files}))
    }
}

/// 解析 SKILL.md frontmatter：返回 (name, description, 正文)
pub fn parse_skill(md: &str) -> (Option<String>, String, String) {
    // Windows 编辑器保存的文件是 \r\n，先统一成 \n，否则 "---\r\n" 认不出 frontmatter
    let md = md.replace("\r\n", "\n");
    let md = md.as_str();
    let mut name = None;
    let mut desc = String::new();
    let mut body = md.to_string();
    if let Some(rest) = md.strip_prefix("---\n")
        && let Some(end) = rest.find("\n---")
    {
        for l in rest[..end].lines() {
            if let Some((k, v)) = l.split_once(':') {
                let v = v.trim().trim_matches(['"', '\'']).to_string();
                match k.trim() {
                    "name" => name = Some(v),
                    "description" => desc = v,
                    _ => {}
                }
            }
        }
        body = rest[end + 4..].trim_start().to_string();
    }
    (name, desc, body)
}

impl Space {
    /// 远程客户端上传：一组 (相对路径, 文本) 落成目录（单文件时 rel 即文件名）
    pub fn add_files(&self, parent: &str, name: &str, files: &[(String, String)], reason: &str) -> Result<Value> {
        if files.is_empty() {
            return Err(Error::invalid("files 为空"));
        }
        let parent = uri::normalize(parent)?;
        let root = self.unique_child(&parent, &uri::slug_keep_ext(name));
        let wo = WriteOpts { meta: Some(json!({"reason": reason, "imported_at": crate::util::now()})), no_index: false };
        let mut touched = BTreeSet::new();
        let mut written = 0usize;
        self.mkdir(&root)?;
        touched.insert(root.clone());
        for (rel, content) in files {
            let mut u = root.clone();
            for seg in rel.split('/').filter(|s| !s.is_empty() && *s != "." && *s != "..") {
                u = uri::join(&u, &uri::slug_keep_ext(seg));
            }
            if u == root || content.trim().is_empty() {
                continue;
            }
            self.write_file(&u, content, &wo)?;
            touched.insert(uri::parent(&u).unwrap());
            written += 1;
        }
        let dirs: Vec<String> = touched.into_iter().collect();
        self.refresh_dirs(&dirs)?;
        Ok(json!({"root_uri": root, "files": written, "status": "done"}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::embed::Embedder;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    /// 每次 embed 固定耗时 100ms，用来证明导入目录时文件是并行处理的：
    /// 串行导入 8 个文件至少 800ms，并行应明显更快；错了就是大目录导入时 CPU 只用一个核。
    struct SlowEmbedder;
    impl Embedder for SlowEmbedder {
        fn dim(&self) -> usize {
            8
        }
        fn signature(&self) -> String {
            "slow:8".into()
        }
        fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
            std::thread::sleep(Duration::from_millis(100));
            Ok(texts.iter().map(|_| vec![1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]).collect())
        }
    }

    #[test]
    fn import_dir_runs_files_in_parallel() {
        let dir = std::env::temp_dir().join(format!("hippo-par-{}", std::process::id())).join("slow");
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..8 {
            std::fs::write(dir.join(format!("f{i}.md")), format!("# 文件{i}\n这是第 {i} 个文件的正文内容。")).unwrap();
        }
        let cfg = Config { ingest_threads: 4, ..Config::offline_default() };
        let sp = Space::open_memory(Arc::new(SlowEmbedder), None, Arc::new(cfg)).unwrap();
        let t = Instant::now();
        let r = sp.add_resource(&AddResource { path: Some(dir.to_string_lossy().into_owned()), ..Default::default() }).unwrap();
        let elapsed = t.elapsed();
        assert_eq!(r["files"], 8);
        for i in 0..8 {
            assert!(sp.exists(&format!("hippo://resources/slow/f{i}.md")), "缺少 f{i}.md");
        }
        assert!(elapsed < Duration::from_millis(600), "并行导入应明显快于串行(>=800ms)，实际 {elapsed:?}");
        std::fs::remove_dir_all(dir.parent().unwrap()).ok();
    }

    #[test]
    fn skill_frontmatter() {
        let (n, d, b) = parse_skill("---\nname: pdf-tool\ndescription: \"处理 PDF\"\n---\n# 正文\n");
        assert_eq!(n.unwrap(), "pdf-tool");
        assert_eq!(d, "处理 PDF");
        assert!(b.starts_with("# 正文"));
    }

    // 为什么补这些：导入是数据进入系统的唯一入口。错了在界面上表现为：重名文件互相覆盖、
    // 隐藏目录 / 二进制 / 超大文件被塞进库、导入报告的文件数和实际不符、技能因换行符不同而导不进去。

    fn space() -> Space {
        let cfg = Config::offline_default();
        let dim = cfg.embedding.dimension;
        Space::open_memory(Arc::new(crate::embed::HashEmbedder::new(dim)), None, Arc::new(cfg)).unwrap()
    }

    fn tmp(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("hippo-res-{tag}-{}", crate::util::gen_id("")));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn add_path(s: &Space, p: &std::path::Path) -> Result<Value> {
        s.add_resource(&AddResource { path: Some(p.to_string_lossy().into_owned()), ..Default::default() })
    }

    #[test]
    fn text_import_names_files_and_avoids_collisions() {
        let s = space();
        let a = s.add_resource(&AddResource { text: Some("红烧肉的做法".into()), name: Some("菜谱".into()), ..Default::default() }).unwrap();
        assert_eq!(a["root_uri"], "hippo://resources/菜谱.md", "没有扩展名时补 .md");
        let b = s.add_resource(&AddResource { text: Some("另一份".into()), name: Some("菜谱".into()), ..Default::default() }).unwrap();
        assert_eq!(b["root_uri"], "hippo://resources/菜谱_1.md", "重名不覆盖，自动加序号");
        let c = s.add_resource(&AddResource { text: Some("第三份".into()), name: Some("菜谱".into()), ..Default::default() }).unwrap();
        assert_eq!(c["root_uri"], "hippo://resources/菜谱_2.md");
        assert_eq!(s.require("hippo://resources/菜谱.md").unwrap().content, "红烧肉的做法", "第一份没被覆盖");
        let n = s.add_resource(&AddResource { text: Some("没有名字的文本".into()), ..Default::default() }).unwrap();
        assert!(n["root_uri"].as_str().unwrap().ends_with(".md"), "{n}");
        // 带扩展名的名字：序号插在扩展名前
        s.add_resource(&AddResource { text: Some("x".into()), name: Some("a.txt".into()), ..Default::default() }).unwrap();
        let d = s.add_resource(&AddResource { text: Some("y".into()), name: Some("a.txt".into()), ..Default::default() }).unwrap();
        assert_eq!(d["root_uri"], "hippo://resources/a_1.txt");
    }

    #[test]
    fn invalid_requests_are_rejected_with_clear_errors() {
        let s = space();
        assert!(s.add_resource(&AddResource::default()).is_err(), "既没有 path 也没有 text");
        assert!(s.add_resource(&AddResource { text: Some("   \n ".into()), ..Default::default() }).is_err(), "空白文本");
        assert!(add_path(&s, std::path::Path::new("/不存在/的/路径")).is_err());
        s.add_resource(&AddResource { text: Some("a".into()), to: Some("hippo://resources/fixed.md".into()), ..Default::default() }).unwrap();
        let e = s.add_resource(&AddResource { text: Some("b".into()), to: Some("hippo://resources/fixed.md".into()), ..Default::default() }).unwrap_err();
        assert!(e.to_string().contains("已存在"), "指定 to 时不自动改名，直接报已存在：{e}");
        assert_eq!(s.require("hippo://resources/fixed.md").unwrap().content, "a");
        let e = s.add_resource(&AddResource { text: Some("b".into()), to: Some("hippo://resources/../x".into()), ..Default::default() });
        assert!(e.is_err(), "to 里不许有 ..");
    }

    #[test]
    fn dir_import_skips_hidden_build_binary_empty_and_oversize_files() {
        let root = tmp("skip");
        let d = root.join("proj");
        for sub in ["src", "node_modules/pkg", ".git", "target", "docs/deep"] {
            std::fs::create_dir_all(d.join(sub)).unwrap();
        }
        std::fs::write(d.join("README.md"), "# 项目说明\n正文").unwrap();
        std::fs::write(d.join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(d.join("docs/deep/guide.md"), "深层文档").unwrap();
        std::fs::write(d.join("node_modules/pkg/index.js"), "不该导入").unwrap();
        std::fs::write(d.join(".git/config"), "不该导入").unwrap();
        std::fs::write(d.join("target/out.txt"), "不该导入").unwrap();
        std::fs::write(d.join(".hidden.md"), "隐藏文件不该导入").unwrap();
        std::fs::write(d.join("blank.md"), "  \n\n").unwrap();
        std::fs::write(d.join("bin.dat"), [0u8, 1, 2, 255, 0]).unwrap();
        std::fs::write(d.join("latin1.txt"), [0xE9u8, 0xE8, 0xE0]).unwrap();
        std::fs::write(d.join("huge.txt"), vec![b'a'; (MAX_FILE + 1) as usize]).unwrap();
        let s = space();
        let r = add_path(&s, &d).unwrap();
        assert_eq!(r["root_uri"], "hippo://resources/proj");
        assert_eq!(r["files"], 3, "只导入 README / main.rs / guide.md：{r}");
        for ok in ["README.md", "src/main.rs", "docs/deep/guide.md"] {
            assert!(s.exists(&format!("hippo://resources/proj/{ok}")), "缺少 {ok}");
        }
        for bad in ["node_modules", ".git", "target", ".hidden.md", "blank.md", "bin.dat", "latin1.txt", "huge.txt"] {
            assert!(!s.exists(&format!("hippo://resources/proj/{bad}")), "{bad} 不应被导入");
        }
        // 目录摘要汇总了子项
        assert!(s.require("hippo://resources/proj").unwrap().abstract_.contains("docs") || s.require("hippo://resources/proj").unwrap().abstract_.contains("README"));
        // 再导一次同一个目录：自动换名，不覆盖
        let r2 = add_path(&s, &d).unwrap();
        assert_eq!(r2["root_uri"], "hippo://resources/proj_1");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn file_names_are_slugged_and_html_becomes_text() {
        let root = tmp("slug");
        std::fs::write(root.join("my file (1).md"), "内容").unwrap();
        std::fs::write(root.join("page.html"), "<html><body><h1>标题</h1><p>正文<script>alert(1)</script></p></body></html>").unwrap();
        let s = space();
        add_path(&s, &root).unwrap();
        let base = format!("hippo://resources/{}", root.file_name().unwrap().to_string_lossy());
        let names: Vec<String> = s.children(&base).unwrap().into_iter().map(|c| c.name).collect();
        assert!(names.contains(&"my_file_1_.md".to_string()) || names.iter().any(|n| n.starts_with("my_file")), "空格和括号被替换成 _：{names:?}");
        let page = s.require(&format!("{base}/page.html")).unwrap().content;
        assert!(page.contains("标题") && page.contains("正文"), "{page}");
        assert!(!page.contains("<h1>") && !page.contains("alert(1)"), "标签和脚本不应进入正文：{page}");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn single_binary_file_is_an_error_not_a_silent_skip() {
        let root = tmp("bin");
        let f = root.join("a.bin");
        std::fs::write(&f, [0u8, 1, 2]).unwrap();
        let e = add_path(&space(), &f).unwrap_err();
        assert!(e.to_string().contains("二进制"), "单文件导入失败要明确报错：{e}");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn add_files_reports_what_was_actually_written() {
        let s = space();
        let files = vec![("a.md".to_string(), "内容 a".to_string()), ("sub/b.md".to_string(), "内容 b".to_string()), ("blank.md".to_string(), "  ".to_string())];
        let r = s.add_files("hippo://resources", "upload", &files, "测试").unwrap();
        assert_eq!(r["root_uri"], "hippo://resources/upload");
        assert!(s.exists("hippo://resources/upload/sub/b.md"));
        assert!(!s.exists("hippo://resources/upload/blank.md"), "空内容不写入");
        assert_eq!(r["files"], 2, "报告的文件数要等于实际写入的数量：{r}");
        assert!(s.add_files("hippo://resources", "x", &[], "").is_err());
        // 路径穿越片段被丢弃，文件仍落在导入根之内
        let evil = vec![("../../user/pwn.md".to_string(), "x".to_string())];
        let r = s.add_files("hippo://resources", "evil", &evil, "").unwrap();
        assert!(!s.exists("hippo://user/pwn.md"));
        assert!(s.exists("hippo://resources/evil/user/pwn.md"), "{r}");
    }

    #[test]
    fn parse_skill_handles_missing_frontmatter_and_crlf() {
        let (n, d, b) = parse_skill("# 只有正文\n");
        assert!(n.is_none() && d.is_empty() && b == "# 只有正文\n");
        let (n, ..) = parse_skill("---\nname: x\n没有结束标记");
        assert!(n.is_none(), "frontmatter 没闭合时不当成元数据");
        let (n, d, _) = parse_skill("---\nname: 'quoted'\ndescription: 处理: PDF 与 Word\n---\nbody");
        assert_eq!(n.unwrap(), "quoted");
        assert_eq!(d, "处理: PDF 与 Word", "描述里带冒号也完整保留");
        // Windows 编辑器保存的 SKILL.md 是 \r\n 换行
        let (n, d, b) = parse_skill("---\r\nname: win-skill\r\ndescription: 来自 Windows\r\n---\r\n# 正文\r\n");
        assert_eq!(n.as_deref(), Some("win-skill"), "CRLF 的 SKILL.md 也要能解析出 name");
        assert_eq!(d, "来自 Windows");
        assert!(b.starts_with("# 正文"), "{b:?}");
    }

    #[test]
    fn add_skill_from_text_and_directory() {
        let s = space();
        let md = "---\nname: PDF Tool\ndescription: 处理 PDF 文件\n---\n# 用法\n先抽文字再整理\n";
        let r = s.add_skill("bot", md).unwrap();
        assert_eq!(r["uri"], "hippo://agent/bot/skills/PDF_Tool");
        assert_eq!(s.require("hippo://agent/bot/skills/PDF_Tool/SKILL.md").unwrap().abstract_, "处理 PDF 文件", "技能的 L0 是 description");
        // 重新添加同名技能是更新，不报错
        let md2 = md.replace("先抽文字再整理", "新的用法");
        s.add_skill("bot", &md2).unwrap();
        assert!(s.require("hippo://agent/bot/skills/PDF_Tool/SKILL.md").unwrap().content.contains("新的用法"));
        // 缺 name 报错，且不留下目录
        assert!(s.add_skill("bot", "---\ndescription: 没名字\n---\n正文").is_err());
        assert!(s.add_skill("bot", "随便一段没有 frontmatter 的文字").is_err());
        // 目录形式：附带的其他文本文件一起导入，隐藏文件和 SKILL.md 本身不重复
        let d = tmp("skill");
        std::fs::write(d.join("SKILL.md"), "---\nname: dir-skill\ndescription: 目录技能\n---\n正文").unwrap();
        std::fs::write(d.join("helper.py"), "print('hi')").unwrap();
        std::fs::write(d.join(".secret"), "不导入").unwrap();
        let r = s.add_skill("bot", &d.to_string_lossy()).unwrap();
        assert_eq!(r["files"], 2, "{r}");
        assert!(s.exists("hippo://agent/bot/skills/dir-skill/helper.py"));
        assert!(!s.exists("hippo://agent/bot/skills/dir-skill/.secret"));
        std::fs::remove_dir_all(&d).ok();
        let empty = tmp("noskill");
        assert!(s.add_skill("bot", &empty.to_string_lossy()).is_err(), "目录里没有 SKILL.md");
        std::fs::remove_dir_all(empty).ok();
    }

    #[test]
    fn set_abstract_updates_node_and_respects_no_index() {
        let s = space();
        s.write_file("hippo://resources/a.md", "正文", &WriteOpts::default()).unwrap();
        s.set_abstract("hippo://resources/a.md", "新的摘要").unwrap();
        assert_eq!(s.require("hippo://resources/a.md").unwrap().abstract_, "新的摘要");
        assert!(s.set_abstract("hippo://resources/none.md", "x").is_err());
        s.write_file("hippo://session/s/raw.jsonl", "消息", &WriteOpts { no_index: true, meta: Some(json!({"no_index": true})) }).unwrap();
        s.set_abstract("hippo://session/s/raw.jsonl", "摘要").unwrap();
        let n: i64 = s.conn.lock().unwrap().query_row("SELECT count(*) FROM vectors WHERE uri='hippo://session/s/raw.jsonl'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "no_index 的文件改摘要也不能偷偷建向量");
    }
}
