//! Space = 一个 account 的完整数据空间：SQLite 节点表（上下文文件系统）+ 内存向量索引。
//!
//! 节点分文件和目录。每个节点带 L0（abstract）/ L1（overview），L2 是文件正文。
//! 向量表保存 L0/L1/L2 的向量，启动时整体载入 `VecIndex`。
//! 写入顺序：先算摘要与向量（不持锁）→ 写 SQLite → 更新内存索引。

use crate::config::Config;
use crate::embed::{Embedder, Llm};
use crate::error::{Error, Result};
use crate::index::VecIndex;
use crate::text;
use crate::uri;
use crate::util::now;
use regex::RegexBuilder;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};

pub const ROOT_DIRS: [&str; 5] = ["resources", "user", "agent", "session", "temp"];

#[derive(Debug, Clone, Serialize)]
pub struct Node {
    pub uri: String,
    pub name: String,
    pub is_dir: bool,
    pub content: String,
    #[serde(rename = "abstract")]
    pub abstract_: String,
    pub overview: String,
    pub meta: Value,
    pub size: i64,
    pub created: i64,
    pub updated: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct NodeInfo {
    pub uri: String,
    pub name: String,
    pub is_dir: bool,
    pub size: i64,
    pub created: i64,
    pub updated: i64,
    #[serde(rename = "abstract")]
    pub abstract_: String,
}

#[derive(Default, Clone)]
pub struct WriteOpts {
    /// false = 不生成摘要和向量（会话原始消息等）
    pub no_index: bool,
    pub meta: Option<Value>,
}

pub struct Space {
    pub(crate) conn: Mutex<Connection>,
    pub(crate) index: RwLock<VecIndex>,
    pub(crate) emb: Arc<dyn Embedder>,
    pub(crate) llm: Option<Arc<dyn Llm>>,
    pub(crate) cfg: Arc<Config>,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS nodes(uri TEXT PRIMARY KEY, parent TEXT NOT NULL, name TEXT NOT NULL, is_dir INTEGER NOT NULL,
  content TEXT NOT NULL DEFAULT '', abstract TEXT NOT NULL DEFAULT '', overview TEXT NOT NULL DEFAULT '',
  meta TEXT NOT NULL DEFAULT '{}', size INTEGER NOT NULL DEFAULT 0, created INTEGER NOT NULL, updated INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS nodes_parent ON nodes(parent);
CREATE TABLE IF NOT EXISTS vectors(id INTEGER PRIMARY KEY AUTOINCREMENT, uri TEXT NOT NULL, level INTEGER NOT NULL,
  chunk INTEGER NOT NULL, text TEXT NOT NULL, vec BLOB NOT NULL);
CREATE INDEX IF NOT EXISTS vectors_uri ON vectors(uri);
CREATE TABLE IF NOT EXISTS relations(from_uri TEXT NOT NULL, to_uri TEXT NOT NULL, reason TEXT NOT NULL DEFAULT '',
  created INTEGER NOT NULL, PRIMARY KEY(from_uri, to_uri));
CREATE TABLE IF NOT EXISTS kv(k TEXT PRIMARY KEY, v TEXT NOT NULL);
";

pub(crate) fn vec_to_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}
pub(crate) fn blob_to_vec(b: &[u8]) -> Vec<f32> {
    b.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
}

/// 一个文件要建的向量条目：L0 摘要、L1 概览、L2 分块
fn file_items(content: &str, abs: &str, ov: &str) -> Vec<(u8, u32, String)> {
    let mut items: Vec<(u8, u32, String)> = Vec::new();
    if !abs.trim().is_empty() {
        items.push((0, 0, abs.to_string()));
    }
    if !ov.trim().is_empty() && ov != abs {
        items.push((1, 0, ov.to_string()));
    }
    for (i, (title, ch)) in text::chunk(content, 800).into_iter().enumerate().take(400) {
        let t = if title.is_empty() || ch.contains(&title) { ch } else { format!("{title}\n{ch}") };
        items.push((2, i as u32, t));
    }
    items
}

/// 在调用方给的连接（通常是事务）里：删掉满足条件的旧向量，写入新向量
fn store_vectors(c: &Connection, u: &str, level_pred: &dyn Fn(u8) -> bool, items: &[(u8, u32, String)], vecs: &[Vec<f32>]) -> Result<()> {
    for l in (0..=2u8).filter(|l| level_pred(*l)) {
        c.execute("DELETE FROM vectors WHERE uri=?1 AND level=?2", params![u, l as i64])?;
    }
    for ((lvl, ch, t), v) in items.iter().zip(vecs) {
        c.execute("INSERT INTO vectors(uri,level,chunk,text,vec) VALUES(?1,?2,?3,?4,?5)", params![u, *lvl as i64, *ch as i64, t, vec_to_blob(v)])?;
    }
    Ok(())
}

fn row_node(r: &rusqlite::Row) -> rusqlite::Result<Node> {
    let uri: String = r.get(0)?;
    let meta: String = r.get(8)?;
    Ok(Node {
        name: r.get(1)?,
        is_dir: r.get::<_, i64>(2)? != 0,
        content: r.get(3)?,
        abstract_: r.get(4)?,
        overview: r.get(5)?,
        size: r.get(6)?,
        created: r.get(7)?,
        meta: serde_json::from_str(&meta).unwrap_or(Value::Null),
        updated: r.get(9)?,
        uri,
    })
}
const NODE_COLS: &str = "uri,name,is_dir,content,abstract,overview,size,created,meta,updated";

fn row_info(r: &rusqlite::Row) -> rusqlite::Result<NodeInfo> {
    Ok(NodeInfo { uri: r.get(0)?, name: r.get(1)?, is_dir: r.get::<_, i64>(2)? != 0, size: r.get(3)?, created: r.get(4)?, updated: r.get(5)?, abstract_: r.get(6)? })
}
const INFO_COLS: &str = "uri,name,is_dir,size,created,updated,abstract";

/// SQL 前缀匹配条件（避开 LIKE 对 `_` `%` 的通配）
const UNDER: &str = "(uri = ?1 OR substr(uri,1,length(?1)+1) = ?1 || '/')";

impl Space {
    pub fn open(path: &Path, emb: Arc<dyn Embedder>, llm: Option<Arc<dyn Llm>>, cfg: Arc<Config>) -> Result<Space> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let conn = Connection::open(path)?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;
        Self::from_conn(conn, emb, llm, cfg)
    }

    pub fn open_memory(emb: Arc<dyn Embedder>, llm: Option<Arc<dyn Llm>>, cfg: Arc<Config>) -> Result<Space> {
        Self::from_conn(Connection::open_in_memory()?, emb, llm, cfg)
    }

    fn from_conn(conn: Connection, emb: Arc<dyn Embedder>, llm: Option<Arc<dyn Llm>>, cfg: Arc<Config>) -> Result<Space> {
        conn.execute_batch(SCHEMA)?;
        let sig: Option<String> = conn.query_row("SELECT v FROM kv WHERE k='embedding_sig'", [], |r| r.get(0)).optional()?;
        let space = Space { conn: Mutex::new(conn), index: RwLock::new(VecIndex::new(emb.dim())), emb: emb.clone(), llm, cfg };
        let t = now();
        {
            let c = space.conn.lock().unwrap();
            c.execute("INSERT OR IGNORE INTO nodes(uri,parent,name,is_dir,created,updated) VALUES('hippo://','','',1,?1,?1)", params![t])?;
            for d in ROOT_DIRS {
                c.execute("INSERT OR IGNORE INTO nodes(uri,parent,name,is_dir,created,updated) VALUES(?1,'hippo://',?2,1,?3,?3)", params![format!("hippo://{d}"), d, t])?;
            }
        }
        if sig.as_deref().is_some_and(|s| s != emb.signature()) {
            // 换了 embedding 模型：旧向量不可用，整体重建
            space.reindex_all()?;
        } else {
            space.load_index()?;
        }
        space.conn.lock().unwrap().execute("INSERT OR REPLACE INTO kv(k,v) VALUES('embedding_sig',?1)", params![emb.signature()])?;
        Ok(space)
    }

    fn load_index(&self) -> Result<()> {
        let c = self.conn.lock().unwrap();
        let mut idx = self.index.write().unwrap();
        let mut st = c.prepare("SELECT uri,level,chunk,text,vec FROM vectors ORDER BY id")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?, r.get::<_, Vec<u8>>(4)?)))?;
        for row in rows {
            let (u, l, ch, t, b) = row?;
            let v = blob_to_vec(&b);
            if v.len() == idx.dim() {
                idx.add(v, &u, l as u8, ch as u32, &t);
            }
        }
        Ok(())
    }

    /// 丢弃全部向量并按当前 embedding 重算（换模型 / 手动 reindex）
    pub fn reindex_all(&self) -> Result<usize> {
        {
            self.conn.lock().unwrap().execute("DELETE FROM vectors", [])?;
            *self.index.write().unwrap() = VecIndex::new(self.emb.dim());
        }
        let files: Vec<(String, bool)> = {
            let c = self.conn.lock().unwrap();
            let mut st = c.prepare("SELECT uri,is_dir FROM nodes WHERE uri != 'hippo://' ORDER BY length(uri) DESC")?;
            st.query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)))?.collect::<std::result::Result<_, _>>()?
        };
        let mut n = 0;
        for (u, is_dir) in files {
            if is_dir {
                self.refresh_dir(&u)?;
            } else {
                let node = self.get(&u)?.ok_or_else(|| Error::internal("节点消失"))?;
                if node.meta.get("no_index").and_then(|v| v.as_bool()) == Some(true) {
                    continue;
                }
                self.index_file(&u, &node.content, &node.abstract_, &node.overview)?;
            }
            n += 1;
        }
        Ok(n)
    }

    // ───────── 读 ─────────

    pub fn get(&self, u: &str) -> Result<Option<Node>> {
        let c = self.conn.lock().unwrap();
        Ok(c.query_row(&format!("SELECT {NODE_COLS} FROM nodes WHERE uri=?1"), params![u], row_node).optional()?)
    }

    pub fn require(&self, u: &str) -> Result<Node> {
        self.get(u)?.ok_or_else(|| Error::not_found(format!("不存在: {u}")))
    }

    pub fn exists(&self, u: &str) -> bool {
        self.conn.lock().unwrap().query_row("SELECT 1 FROM nodes WHERE uri=?1", params![u], |_| Ok(())).optional().ok().flatten().is_some()
    }

    pub fn info(&self, u: &str) -> Result<NodeInfo> {
        let c = self.conn.lock().unwrap();
        c.query_row(&format!("SELECT {INFO_COLS} FROM nodes WHERE uri=?1"), params![u], row_info).optional()?.ok_or_else(|| Error::not_found(format!("不存在: {u}")))
    }

    /// 直接子节点：目录在前，按名字排序
    pub fn children(&self, dir: &str) -> Result<Vec<NodeInfo>> {
        let c = self.conn.lock().unwrap();
        let mut st = c.prepare(&format!("SELECT {INFO_COLS} FROM nodes WHERE parent=?1 AND uri != 'hippo://' ORDER BY is_dir DESC, name"))?;
        Ok(st.query_map(params![dir], row_info)?.collect::<std::result::Result<_, _>>()?)
    }

    /// 子树全部节点（含自身），按 URI 排序
    pub fn subtree(&self, root: &str) -> Result<Vec<NodeInfo>> {
        let c = self.conn.lock().unwrap();
        let mut st = c.prepare(&format!("SELECT {INFO_COLS} FROM nodes WHERE {UNDER} AND uri != 'hippo://' ORDER BY uri"))?;
        Ok(st.query_map(params![root], row_info)?.collect::<std::result::Result<_, _>>()?)
    }

    /// 递归列出（`depth` 层，None 不限）。返回 (info, 深度)
    pub fn walk(&self, root: &str, depth: Option<usize>) -> Result<Vec<(NodeInfo, usize)>> {
        let mut out = Vec::new();
        let mut stack = vec![(root.to_string(), 1usize)];
        while let Some((d, lvl)) = stack.pop() {
            if depth.is_some_and(|m| lvl > m) {
                continue;
            }
            let kids = self.children(&d)?;
            let mut dirs = Vec::new();
            for k in kids {
                if k.is_dir {
                    dirs.push((k.uri.clone(), lvl + 1));
                }
                out.push((k, lvl));
            }
            for x in dirs.into_iter().rev() {
                stack.push(x);
            }
        }
        // 先序：按 uri 排序即可得到树序
        out.sort_by(|a, b| a.0.uri.cmp(&b.0.uri));
        Ok(out)
    }

    pub fn stats(&self) -> Result<Value> {
        let c = self.conn.lock().unwrap();
        let files: i64 = c.query_row("SELECT count(*) FROM nodes WHERE is_dir=0", [], |r| r.get(0))?;
        let dirs: i64 = c.query_row("SELECT count(*) FROM nodes WHERE is_dir=1", [], |r| r.get(0))?;
        let bytes: i64 = c.query_row("SELECT coalesce(sum(size),0) FROM nodes", [], |r| r.get(0))?;
        let mem: i64 = c.query_row("SELECT count(*) FROM nodes WHERE is_dir=0 AND uri LIKE '%/memories/%'", [], |r| r.get(0))?;
        let rel: i64 = c.query_row("SELECT count(*) FROM relations", [], |r| r.get(0))?;
        drop(c);
        let idx = self.index.read().unwrap();
        Ok(json!({"files": files, "dirs": dirs, "bytes": bytes, "memories": mem, "relations": rel,
            "vectors": idx.len(), "embedding": self.emb.signature(), "embedding_state": self.emb.status().0, "embedding_error": self.emb.status().1, "vlm": self.llm.is_some()}))
    }

    // ───────── 写 ─────────

    pub fn mkdir(&self, u: &str) -> Result<()> {
        let u = uri::normalize(u)?;
        if uri::is_root(&u) {
            return Ok(());
        }
        let mut chain = Vec::new();
        let mut cur = u.clone();
        while !uri::is_root(&cur) {
            chain.push(cur.clone());
            cur = uri::parent(&cur).unwrap();
        }
        chain.reverse();
        let c = self.conn.lock().unwrap();
        let t = now();
        for d in chain {
            let ex: Option<i64> = c.query_row("SELECT is_dir FROM nodes WHERE uri=?1", params![d], |r| r.get(0)).optional()?;
            match ex {
                Some(0) => return Err(Error::exists(format!("{d} 已是文件，不能当目录"))),
                Some(_) => {}
                None => {
                    c.execute("INSERT INTO nodes(uri,parent,name,is_dir,created,updated) VALUES(?1,?2,?3,1,?4,?4)", params![d, uri::parent(&d).unwrap(), uri::name(&d), t])?;
                }
            }
        }
        Ok(())
    }

    /// 写文件（覆盖）。父目录自动创建，除非 no_index 否则重算 L0/L1 与向量。
    pub fn write_file(&self, u: &str, content: &str, opts: &WriteOpts) -> Result<()> {
        let u = uri::normalize(u)?;
        if uri::is_root(&u) {
            return Err(Error::invalid("不能写根"));
        }
        let parent = uri::parent(&u).unwrap();
        self.mkdir(&parent)?;
        if let Some(n) = self.get(&u)?
            && n.is_dir
        {
            return Err(Error::invalid(format!("{u} 是目录")));
        }
        let (abs, ov) = if opts.no_index { (String::new(), String::new()) } else { self.summarize_file(&uri::name(&u), content) };
        let mut meta = opts.meta.clone().unwrap_or_else(|| json!({}));
        if opts.no_index {
            meta["no_index"] = json!(true);
        }
        // 先算向量（不持锁、不写库）：embedding 失败时库里什么都没变
        let items = if opts.no_index { Vec::new() } else { file_items(content, &abs, &ov) };
        let vecs = self.embed_items(&items)?;
        let t = now();
        {
            // 节点 + 向量同一个事务：要么都是新的，要么都是旧的
            let mut c = self.conn.lock().unwrap();
            let tx = c.transaction()?;
            tx.execute(
                "INSERT INTO nodes(uri,parent,name,is_dir,content,abstract,overview,meta,size,created,updated) VALUES(?1,?2,?3,0,?4,?5,?6,?7,?8,?9,?9)
                 ON CONFLICT(uri) DO UPDATE SET content=?4,abstract=?5,overview=?6,meta=?7,size=?8,updated=?9",
                params![u, parent, uri::name(&u), content, abs, ov, meta.to_string(), content.len() as i64, t],
            )?;
            if !opts.no_index {
                store_vectors(&tx, &u, &|l| l <= 2, &items, &vecs)?;
            }
            tx.commit()?;
        }
        // 提交成功后才动内存索引，内存永远不会领先于库
        if !opts.no_index {
            self.apply_to_index(&u, &|l| l <= 2, items, vecs);
        }
        Ok(())
    }

    pub fn append_file(&self, u: &str, extra: &str, opts: &WriteOpts) -> Result<()> {
        let u = uri::normalize(u)?;
        let old = self.get(&u)?.map(|n| n.content).unwrap_or_default();
        self.write_file(&u, &format!("{old}{extra}"), opts)
    }

    /// L0 / L1：优先 VLM，失败或未配置则抽取式
    pub(crate) fn summarize_file(&self, name: &str, content: &str) -> (String, String) {
        if content.trim().is_empty() {
            return (name.to_string(), String::new());
        }
        if let Some(llm) = &self.llm
            && content.chars().count() > 300
        {
            let sys = "你为 AI Agent 的上下文数据库写摘要。只输出 JSON：{\"abstract\":\"一句话摘要(<=100字)\",\"overview\":\"要点概览(<=800字,markdown)\"}";
            let body = text::truncate_chars(content, 12000);
            if let Ok(r) = llm.chat(sys, &format!("文件名: {name}\n\n{body}"))
                && let Some(v) = crate::embed::extract_json(&r)
                && let (Some(a), Some(o)) = (v["abstract"].as_str(), v["overview"].as_str())
            {
                return (a.to_string(), o.to_string());
            }
        }
        if content.chars().count() <= 200 {
            return (text::abstract_of(content, 100), content.trim().to_string());
        }
        (text::abstract_of(content, 100), text::overview_of(content, 1200))
    }

    /// 重建某文件的全部向量
    pub(crate) fn index_file(&self, u: &str, content: &str, abs: &str, ov: &str) -> Result<()> {
        self.replace_vectors(u, &|lvl| lvl <= 2, file_items(content, abs, ov))
    }

    fn embed_items(&self, items: &[(u8, u32, String)]) -> Result<Vec<Vec<f32>>> {
        if items.is_empty() {
            return Ok(vec![]);
        }
        self.emb.embed(&items.iter().map(|i| i.2.clone()).collect::<Vec<_>>())
    }

    /// 内存索引：删掉旧的、加入新的（只在库提交成功之后调用）
    fn apply_to_index(&self, u: &str, level_pred: &dyn Fn(u8) -> bool, items: Vec<(u8, u32, String)>, vecs: Vec<Vec<f32>>) {
        let mut idx = self.index.write().unwrap();
        idx.remove_where(&|e| e.uri == u && level_pred(e.level));
        for ((lvl, ch, t), v) in items.into_iter().zip(vecs) {
            idx.add(v, u, lvl, ch, &t);
        }
    }

    /// 替换某 uri 下满足 level 条件的向量：先算向量，再单事务写库，最后更新内存索引
    fn replace_vectors(&self, u: &str, level_pred: &dyn Fn(u8) -> bool, items: Vec<(u8, u32, String)>) -> Result<()> {
        let vecs = self.embed_items(&items)?;
        {
            let mut c = self.conn.lock().unwrap();
            let tx = c.transaction()?;
            store_vectors(&tx, u, level_pred, &items, &vecs)?;
            tx.commit()?;
        }
        self.apply_to_index(u, level_pred, items, vecs);
        Ok(())
    }

    /// 重新生成子树里所有文件的 L0/L1 与向量，再自底向上刷新目录摘要。
    /// 用途：后来才配置了 VLM、或摘要/向量被损坏时一键重建。返回 {files, dirs}。
    pub fn compile(&self, root: &str) -> Result<Value> {
        let root = uri::normalize(root)?;
        self.require(&root)?;
        let mut files = 0usize;
        let mut failed: Vec<String> = Vec::new();
        let mut dirs: Vec<String> = Vec::new();
        for info in self.subtree(&root)? {
            if info.is_dir {
                dirs.push(info.uri);
                continue;
            }
            let node = self.require(&info.uri)?;
            if node.meta.get("no_index").and_then(|v| v.as_bool()) == Some(true) {
                continue;
            }
            // 单个文件失败（如 embedding 服务抖动）不拖垮整批，记下来让用户重试
            match self.compile_file(&node) {
                Ok(()) => files += 1,
                Err(_) => failed.push(info.uri),
            }
        }
        if dirs.is_empty() {
            dirs.push(uri::parent(&root).unwrap_or_default());
        }
        let n_dirs = dirs.len();
        self.refresh_dirs(&dirs)?;
        Ok(json!({"files": files, "dirs": n_dirs, "failed": failed}))
    }

    /// 重新生成一个文件的 L0/L1 与向量：先算好，再单事务写库
    fn compile_file(&self, node: &Node) -> Result<()> {
        let (abs, ov) = self.summarize_file(&node.name, &node.content);
        let items = file_items(&node.content, &abs, &ov);
        let vecs = self.embed_items(&items)?;
        {
            let mut c = self.conn.lock().unwrap();
            let tx = c.transaction()?;
            tx.execute("UPDATE nodes SET abstract=?2, overview=?3 WHERE uri=?1", params![node.uri, abs, ov])?;
            store_vectors(&tx, &node.uri, &|l| l <= 2, &items, &vecs)?;
            tx.commit()?;
        }
        self.apply_to_index(&node.uri, &|l| l <= 2, items, vecs);
        Ok(())
    }

    /// 重算一个目录的 L0/L1 及其向量
    pub fn refresh_dir(&self, dir: &str) -> Result<()> {
        if uri::is_root(dir) {
            return Ok(());
        }
        let kids = self.children(dir)?;
        let name = uri::name(dir);
        let pairs: Vec<(String, String)> = kids.iter().map(|k| (k.name.clone(), k.abstract_.clone())).collect();
        let abs = text::dir_abstract(&name, &pairs, 160);
        let triples: Vec<(String, bool, String)> = kids.iter().map(|k| (k.name.clone(), k.is_dir, k.abstract_.clone())).collect();
        let ov = text::dir_overview(&name, &abs, &triples, 60);
        {
            let c = self.conn.lock().unwrap();
            c.execute("UPDATE nodes SET abstract=?2, overview=?3, updated=?4 WHERE uri=?1", params![dir, abs, ov, now()])?;
        }
        self.replace_vectors(dir, &|l| l <= 1, vec![(0, 0, abs), (1, 0, ov)])
    }

    /// 刷新给定目录及其全部祖先（深的先）
    pub fn refresh_dirs(&self, dirs: &[String]) -> Result<()> {
        let mut all = std::collections::BTreeSet::new();
        for d in dirs {
            let mut cur = d.clone();
            while !uri::is_root(&cur) {
                all.insert(cur.clone());
                cur = uri::parent(&cur).unwrap();
            }
        }
        let mut v: Vec<String> = all.into_iter().collect();
        v.sort_by_key(|u| std::cmp::Reverse(uri::depth(u)));
        for d in v {
            if self.get(&d)?.is_some_and(|n| n.is_dir) {
                self.refresh_dir(&d)?;
            }
        }
        Ok(())
    }

    /// 写文件后的收尾：刷新祖先目录摘要
    pub fn write_and_refresh(&self, u: &str, content: &str, opts: &WriteOpts) -> Result<()> {
        self.write_file(u, content, opts)?;
        self.refresh_dirs(&[uri::parent(u).unwrap_or_default()])
    }

    pub fn remove(&self, u: &str, recursive: bool) -> Result<usize> {
        let u = uri::normalize(u)?;
        if uri::is_root(&u) || (uri::depth(&u) == 1 && ROOT_DIRS.contains(&uri::name(&u).as_str())) {
            return Err(Error::denied("不能删除根目录"));
        }
        let node = self.require(&u)?;
        if node.is_dir && !recursive && !self.children(&u)?.is_empty() {
            return Err(Error::invalid(format!("{u} 非空，需要 recursive")));
        }
        let n = {
            let c = self.conn.lock().unwrap();
            let sql = format!("DELETE FROM nodes WHERE {UNDER}");
            let n = c.execute(&sql, params![u])?;
            c.execute(&format!("DELETE FROM vectors WHERE {UNDER}"), params![u])?;
            c.execute("DELETE FROM relations WHERE substr(from_uri,1,length(?1)+1)=?1||'/' OR from_uri=?1 OR substr(to_uri,1,length(?1)+1)=?1||'/' OR to_uri=?1", params![u])?;
            n
        };
        self.index.write().unwrap().remove_uri_tree(&u);
        self.refresh_dirs(&[uri::parent(&u).unwrap()])?;
        Ok(n)
    }

    pub fn rename(&self, from: &str, to: &str) -> Result<()> {
        let from = uri::normalize(from)?;
        let to = uri::normalize(to)?;
        if uri::is_root(&from) || (uri::depth(&from) == 1 && ROOT_DIRS.contains(&uri::name(&from).as_str())) {
            return Err(Error::denied("不能移动根目录"));
        }
        if uri::is_under(&to, &from) {
            return Err(Error::invalid("不能把目录移进自己"));
        }
        self.require(&from)?;
        if self.exists(&to) {
            return Err(Error::exists(format!("目标已存在: {to}")));
        }
        self.mkdir(&uri::parent(&to).unwrap())?;
        {
            let mut c = self.conn.lock().unwrap();
            let tx = c.transaction()?;
            let uris: Vec<String> = {
                let mut st = tx.prepare(&format!("SELECT uri FROM nodes WHERE {UNDER}"))?;
                st.query_map(params![from], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?
            };
            let rewrite = |u: &str| format!("{to}{}", &u[from.len()..]);
            for u in &uris {
                let nu = rewrite(u);
                tx.execute("UPDATE nodes SET uri=?2, parent=?3, name=?4 WHERE uri=?1", params![u, nu, uri::parent(&nu).unwrap(), uri::name(&nu)])?;
                tx.execute("UPDATE vectors SET uri=?2 WHERE uri=?1", params![u, nu])?;
                tx.execute("UPDATE relations SET from_uri=?2 WHERE from_uri=?1", params![u, nu])?;
                tx.execute("UPDATE relations SET to_uri=?2 WHERE to_uri=?1", params![u, nu])?;
            }
            tx.commit()?;
        }
        self.index.write().unwrap().retarget(&from, &to);
        self.refresh_dirs(&[uri::parent(&from).unwrap(), uri::parent(&to).unwrap()])?;
        Ok(())
    }

    // ───────── 内容扫描 ─────────

    /// 在子树文件正文里按正则找行。返回 [{uri, line, content}]
    pub fn grep(&self, root: &str, pattern: &str, case_insensitive: bool, limit: usize) -> Result<Vec<Value>> {
        let re = RegexBuilder::new(pattern).case_insensitive(case_insensitive).build()?;
        let c = self.conn.lock().unwrap();
        let mut st = c.prepare(&format!("SELECT uri, content FROM nodes WHERE {UNDER} AND is_dir=0 ORDER BY uri"))?;
        let mut rows = st.query(params![root])?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let (u, body): (String, String) = (r.get(0)?, r.get(1)?);
            for (i, line) in body.lines().enumerate() {
                if re.is_match(line) {
                    out.push(json!({"uri": u, "line": i + 1, "content": text::truncate_chars(line.trim(), 300)}));
                    if out.len() >= limit {
                        return Ok(out);
                    }
                }
            }
        }
        Ok(out)
    }

    /// glob 匹配相对 root 的路径；返回匹配的节点
    pub fn glob(&self, root: &str, pattern: &str, limit: usize) -> Result<Vec<NodeInfo>> {
        let re = text::glob_to_regex(pattern)?;
        let prefix_len = if uri::is_root(root) { root.len() } else { root.len() + 1 };
        let mut out = Vec::new();
        for n in self.subtree(root)? {
            if n.uri.len() <= prefix_len.saturating_sub(1) || n.uri == root {
                continue;
            }
            let rel = &n.uri[prefix_len.min(n.uri.len())..];
            if re.is_match(rel) {
                out.push(n);
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    // ───────── 关联 ─────────

    pub fn link(&self, from: &str, tos: &[String], reason: &str) -> Result<()> {
        self.require(from)?;
        let c = self.conn.lock().unwrap();
        for t in tos {
            if c.query_row("SELECT 1 FROM nodes WHERE uri=?1", params![t], |_| Ok(())).optional()?.is_none() {
                return Err(Error::not_found(format!("不存在: {t}")));
            }
            c.execute("INSERT OR REPLACE INTO relations(from_uri,to_uri,reason,created) VALUES(?1,?2,?3,?4)", params![from, t, reason, now()])?;
        }
        Ok(())
    }

    pub fn unlink(&self, from: &str, to: &str) -> Result<usize> {
        Ok(self.conn.lock().unwrap().execute("DELETE FROM relations WHERE from_uri=?1 AND to_uri=?2", params![from, to])?)
    }

    pub fn relations(&self, u: &str) -> Result<Vec<Value>> {
        let c = self.conn.lock().unwrap();
        let mut st = c.prepare("SELECT to_uri, reason FROM relations WHERE from_uri=?1 ORDER BY created")?;
        let rows = st.query_map(params![u], |r| Ok(json!({"uri": r.get::<_, String>(0)?, "reason": r.get::<_, String>(1)?})))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn all_relations_in(&self, root: &str) -> Result<Vec<(String, String, String)>> {
        let c = self.conn.lock().unwrap();
        let mut st = c.prepare("SELECT from_uri,to_uri,reason FROM relations WHERE from_uri=?1 OR substr(from_uri,1,length(?1)+1)=?1||'/'")?;
        Ok(st.query_map(params![root], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<std::result::Result<_, _>>()?)
    }

    pub fn kv_get(&self, k: &str) -> Option<String> {
        self.conn.lock().unwrap().query_row("SELECT v FROM kv WHERE k=?1", params![k], |r| r.get(0)).optional().ok().flatten()
    }
    pub fn kv_set(&self, k: &str, v: &str) -> Result<()> {
        self.conn.lock().unwrap().execute("INSERT OR REPLACE INTO kv(k,v) VALUES(?1,?2)", params![k, v])?;
        Ok(())
    }
}

/// 为什么单独测：`write_file` 要保证「节点 + 向量」要么一起成功、要么一起不变。
/// 错了在 UI 上的样子：embedding 服务临时不可用（或写向量中途出错）后，文件内容已经是新的，
/// 但检索仍指向旧内容甚至完全搜不到，只能手动 `reindex` 修复。
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// 可以随时切换成「embedding 服务不可用」的假 embedder
    struct Flaky(Arc<AtomicBool>);
    impl Embedder for Flaky {
        fn dim(&self) -> usize {
            4
        }
        fn signature(&self) -> String {
            "flaky:4".into()
        }
        fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
            if self.0.load(Ordering::SeqCst) {
                return Err(Error::internal("embedding 服务不可用"));
            }
            Ok(texts.iter().map(|_| vec![1.0, 0.0, 0.0, 0.0]).collect())
        }
    }

    fn space() -> (Space, Arc<AtomicBool>) {
        let fail = Arc::new(AtomicBool::new(false));
        let s = Space::open_memory(Arc::new(Flaky(fail.clone())), None, Arc::new(Config::offline_default())).unwrap();
        (s, fail)
    }

    fn vector_rows(s: &Space, u: &str) -> i64 {
        s.conn.lock().unwrap().query_row("SELECT count(*) FROM vectors WHERE uri=?1", params![u], |r| r.get(0)).unwrap()
    }

    #[test]
    fn embed_failure_on_new_file_leaves_no_node() {
        let (s, fail) = space();
        fail.store(true, Ordering::SeqCst);
        let u = "hippo://resources/a.md";
        assert!(s.write_file(u, "第一版内容", &WriteOpts::default()).is_err());
        assert!(s.get(u).unwrap().is_none(), "embedding 失败后不应留下只有节点、没有向量的文件");
    }

    #[test]
    fn embed_failure_on_overwrite_keeps_old_content_and_vectors() {
        let (s, fail) = space();
        let u = "hippo://resources/a.md";
        s.write_file(u, "旧内容", &WriteOpts::default()).unwrap();
        let before = vector_rows(&s, u);
        assert!(before > 0);
        fail.store(true, Ordering::SeqCst);
        assert!(s.write_file(u, "新内容", &WriteOpts::default()).is_err());
        assert_eq!(s.require(u).unwrap().content, "旧内容");
        assert_eq!(vector_rows(&s, u), before);
    }

    #[test]
    fn vector_insert_failure_rolls_back_node_and_keeps_memory_index() {
        let (s, _) = space();
        let u = "hippo://resources/a.md";
        s.write_file(u, "旧内容", &WriteOpts::default()).unwrap();
        let rows = vector_rows(&s, u);
        let mem = s.index.read().unwrap().len();
        // 模拟写向量中途出错（磁盘满、库损坏等）
        s.conn.lock().unwrap().execute_batch("CREATE TRIGGER boom BEFORE INSERT ON vectors BEGIN SELECT RAISE(ABORT,'boom'); END;").unwrap();
        assert!(s.write_file(u, "新内容", &WriteOpts::default()).is_err());
        assert_eq!(s.require(u).unwrap().content, "旧内容", "写向量失败时节点必须一起回滚");
        assert_eq!(vector_rows(&s, u), rows, "旧向量不能被提前删掉");
        assert_eq!(s.index.read().unwrap().len(), mem, "内存索引不能先于库变化");
        assert!(s.write_file("hippo://resources/b.md", "另一个文件", &WriteOpts::default()).is_err());
        assert!(s.get("hippo://resources/b.md").unwrap().is_none());
    }

    // ───── compile（#5）─────

    struct FixedLlm;
    impl Llm for FixedLlm {
        fn chat(&self, _system: &str, _user: &str) -> Result<String> {
            Ok(r#"{"abstract":"LLM摘要","overview":"LLM概览"}"#.into())
        }
    }

    fn space_with_llm() -> Space {
        Space::open_memory(Arc::new(Flaky(Arc::new(AtomicBool::new(false)))), Some(Arc::new(FixedLlm)), Arc::new(Config::offline_default())).unwrap()
    }

    #[test]
    fn compile_rebuilds_layers_vectors_and_dir_summaries() {
        let s = space_with_llm();
        let a = "hippo://resources/kb/a.md";
        let long = "向量数据库的基本概念。".repeat(60); // > 300 字才会走 VLM
        s.write_and_refresh(a, &long, &WriteOpts::default()).unwrap();
        s.write_and_refresh("hippo://resources/kb/raw.md", "不建索引的原始内容", &WriteOpts { no_index: true, meta: None }).unwrap();
        assert_eq!(s.require(a).unwrap().abstract_, "LLM摘要");
        // 弄坏：摘要变陈旧、向量丢失、目录摘要变陈旧
        {
            let c = s.conn.lock().unwrap();
            c.execute("UPDATE nodes SET abstract='STALE', overview='STALE' WHERE uri=?1 OR uri='hippo://resources/kb'", params![a]).unwrap();
            c.execute("DELETE FROM vectors", []).unwrap();
        }
        *s.index.write().unwrap() = VecIndex::new(4);

        let r = s.compile("hippo://resources/kb").unwrap();
        assert_eq!(r["files"], 1, "no_index 的文件不参与: {r}");
        assert_eq!(s.require(a).unwrap().abstract_, "LLM摘要");
        assert_eq!(s.require(a).unwrap().overview, "LLM概览");
        assert!(vector_rows(&s, a) > 0, "向量应被重建");
        assert!(!s.index.read().unwrap().is_empty(), "内存索引应被重建");
        let dir = s.require("hippo://resources/kb").unwrap();
        assert_ne!(dir.abstract_, "STALE");
        assert!(dir.abstract_.contains("LLM摘要"), "目录摘要应由子节点摘要重新汇总: {}", dir.abstract_);
        assert_eq!(s.require("hippo://resources/kb/raw.md").unwrap().abstract_, "", "no_index 文件不应被生成摘要");
    }

    #[test]
    fn compile_reports_missing_root() {
        let (s, _) = space();
        assert!(s.compile("hippo://resources/none").is_err());
    }
}
