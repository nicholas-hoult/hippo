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

        let pick = |this: &Space, default_name: String| -> Result<String> {
            match &a.to {
                Some(t) => {
                    let t = uri::normalize(t)?;
                    if this.exists(&t) {
                        return Err(Error::exists(format!("目标已存在: {t}")));
                    }
                    Ok(t)
                }
                None => Ok(this.unique_child(&parent, &uri::slug(a.name.as_deref().unwrap_or(&default_name)))),
            }
        };

        if let Some(t) = &a.text {
            if t.trim().is_empty() {
                return Err(Error::invalid("文本为空"));
            }
            let default = format!("{}.md", uri::slug(&text::truncate_chars(&text::abstract_of(t, 30), 30)));
            let mut u = pick(self, default)?;
            if a.to.is_none() && !uri::name(&u).contains('.') {
                u.push_str(".md");
            }
            self.write_file(&u, t, &wo)?;
            touched.insert(uri::parent(&u).unwrap());
            files = 1;
            root_uri = u;
        } else if let Some(p) = &a.path {
            if p.starts_with("http://") || p.starts_with("https://") {
                let (name, content) = fetch_url(p)?;
                let u = pick(self, name)?;
                self.write_file(&u, &content, &wo)?;
                touched.insert(uri::parent(&u).unwrap());
                files = 1;
                root_uri = u;
            } else {
                let src = crate::config::expand(p);
                let src = src.canonicalize().map_err(|_| Error::not_found(format!("路径不存在: {p}")))?;
                let base = src.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "resource".into());
                if src.is_dir() {
                    let u = pick(self, base)?;
                    self.mkdir(&u)?;
                    touched.insert(u.clone());
                    self.import_dir(&src, &u, &wo, &mut touched, &mut files)?;
                    root_uri = u;
                } else {
                    let content = read_text_file(&src)?;
                    let u = pick(self, base)?;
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
        }
        let dirs: Vec<String> = touched.into_iter().collect();
        self.refresh_dirs(&dirs)?;
        Ok(json!({"root_uri": root, "files": files.len(), "status": "done"}))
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
}
