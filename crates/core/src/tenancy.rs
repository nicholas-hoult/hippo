//! 多租户：account → user（角色 admin/user）+ API Key（只存 sha256）。
//! 请求上下文 `Ctx` 决定可见的 URI 根。root key 来自配置，可冒充任意 account/user。

use crate::error::{Error, Result};
use crate::uri;
use crate::util::random_hex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Root,
    Admin,
    User,
}

impl Role {
    pub fn as_str(&self) -> &'static str {
        match self {
            Role::Root => "root",
            Role::Admin => "admin",
            Role::User => "user",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Ctx {
    pub account: String,
    pub user: String,
    pub agent: String,
    pub role: Role,
}

impl Ctx {
    /// 本地直连（无鉴权）：等同 root
    pub fn local() -> Ctx {
        Ctx { account: "default".into(), user: "default".into(), agent: "default".into(), role: Role::Root }
    }

    /// agent / user 名会被拼进 URI（`hippo://agent/<名>`），请求头又是客户端自己声明的，
    /// 所以必须是单个安全路径段：不能为空、不能是 `.` `..`，不能含 `/` `\\` 和控制字符。
    pub fn validate(&self) -> Result<()> {
        for (what, v) in [("agent", &self.agent), ("user", &self.user)] {
            if v.is_empty() || v == "." || v == ".." || v.chars().any(|c| c == '/' || c == '\\' || c.is_control()) {
                return Err(Error::invalid(format!("非法 {what} 名: {v:?}")));
            }
        }
        Ok(())
    }

    pub fn user_space(&self) -> String {
        format!("hippo://user/{}", self.user)
    }
    pub fn agent_space(&self) -> String {
        format!("hippo://agent/{}", self.agent)
    }

    /// 可读写的根
    pub fn roots(&self) -> Vec<String> {
        match self.role {
            Role::Root | Role::Admin => vec!["hippo://".into()],
            Role::User => vec!["hippo://resources".into(), self.user_space(), self.agent_space(), "hippo://session".into(), "hippo://temp".into()],
        }
    }

    /// find 默认范围：不含 session / temp
    pub fn search_roots(&self) -> Vec<String> {
        match self.role {
            Role::Root | Role::Admin => vec!["hippo://resources".into(), "hippo://user".into(), "hippo://agent".into()],
            Role::User => vec!["hippo://resources".into(), self.user_space(), self.agent_space()],
        }
    }

    pub fn can_access(&self, u: &str) -> bool {
        self.roots().iter().any(|r| uri::is_under(u, r))
    }

    /// 能不能在目录列表里看到它（祖先目录也要能看见）
    pub fn can_see(&self, u: &str) -> bool {
        self.can_access(u) || self.roots().iter().any(|r| uri::is_under(r, u))
    }

    pub fn check(&self, u: &str) -> Result<()> {
        if self.can_access(u) { Ok(()) } else { Err(Error::denied(format!("无权访问 {u}"))) }
    }

    pub fn require_admin(&self) -> Result<()> {
        if self.role == Role::User { Err(Error::denied("需要 admin 权限")) } else { Ok(()) }
    }
    pub fn require_root(&self) -> Result<()> {
        if self.role != Role::Root { Err(Error::denied("需要 root 权限")) } else { Ok(()) }
    }
}

#[derive(Serialize, Deserialize, Default, Clone)]
struct UserRec {
    role: String,
    key_hash: String,
}
#[derive(Serialize, Deserialize, Default, Clone)]
struct AccountRec {
    users: BTreeMap<String, UserRec>,
}
#[derive(Serialize, Deserialize, Default)]
struct Data {
    accounts: BTreeMap<String, AccountRec>,
}

pub struct Tenants {
    path: Option<PathBuf>,
    data: Mutex<Data>,
}

fn hash_key(k: &str) -> String {
    Sha256::digest(k.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

fn valid_name(s: &str) -> Result<()> {
    if s.is_empty() || !s.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-') {
        return Err(Error::invalid(format!("名字只能含字母数字 _ -: {s:?}")));
    }
    Ok(())
}

impl Tenants {
    pub fn open(path: Option<PathBuf>) -> Result<Self> {
        let data = match &path {
            Some(p) => match std::fs::read_to_string(p) {
                Ok(s) if s.trim().is_empty() => Data::default(),
                // 损坏的文件不能当成空库：否则下一次保存会把所有账号和 key 覆盖掉，无法找回
                Ok(s) => serde_json::from_str(&s).map_err(|e| Error::internal(format!("账号文件 {} 损坏，拒绝启动以免覆盖：{e}。请修复或移走该文件后重试", p.display())))?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Data::default(),
                Err(e) => return Err(Error::internal(format!("读取账号文件 {} 失败：{e}", p.display()))),
            },
            None => Data::default(),
        };
        Ok(Self { path, data: Mutex::new(data) })
    }

    fn save(&self, d: &Data) -> Result<()> {
        if let Some(p) = &self.path {
            if let Some(dir) = p.parent() {
                std::fs::create_dir_all(dir)?;
            }
            // 先写临时文件再改名：中途崩溃时原文件完好，不会留下半截 JSON
            let tmp = p.with_extension("json.tmp");
            std::fs::write(&tmp, serde_json::to_string_pretty(d)?)?;
            std::fs::rename(&tmp, p)?;
        }
        Ok(())
    }

    fn new_key() -> String {
        format!("hpk_{}", random_hex(24))
    }

    pub fn authenticate(&self, key: &str) -> Option<Ctx> {
        let h = hash_key(key);
        let d = self.data.lock().unwrap();
        for (acc, a) in &d.accounts {
            for (u, rec) in &a.users {
                if rec.key_hash == h {
                    let role = if rec.role == "admin" { Role::Admin } else { Role::User };
                    return Some(Ctx { account: acc.clone(), user: u.clone(), agent: "default".into(), role });
                }
            }
        }
        None
    }

    pub fn create_account(&self, account: &str, admin: &str) -> Result<Value> {
        valid_name(account)?;
        valid_name(admin)?;
        let mut d = self.data.lock().unwrap();
        if d.accounts.contains_key(account) {
            return Err(Error::exists(format!("account 已存在: {account}")));
        }
        let key = Self::new_key();
        let mut a = AccountRec::default();
        a.users.insert(admin.into(), UserRec { role: "admin".into(), key_hash: hash_key(&key) });
        d.accounts.insert(account.into(), a);
        self.save(&d)?;
        Ok(json!({"account": account, "admin_user": admin, "user_key": key}))
    }

    pub fn delete_account(&self, account: &str) -> Result<()> {
        let mut d = self.data.lock().unwrap();
        d.accounts.remove(account).ok_or_else(|| Error::not_found(format!("account 不存在: {account}")))?;
        self.save(&d)
    }

    pub fn register_user(&self, account: &str, user: &str, role: &str) -> Result<Value> {
        valid_name(user)?;
        if !matches!(role, "admin" | "user") {
            return Err(Error::invalid("role 只能是 admin / user"));
        }
        let mut d = self.data.lock().unwrap();
        let a = d.accounts.get_mut(account).ok_or_else(|| Error::not_found(format!("account 不存在: {account}")))?;
        if a.users.contains_key(user) {
            return Err(Error::exists(format!("user 已存在: {user}")));
        }
        let key = Self::new_key();
        a.users.insert(user.into(), UserRec { role: role.into(), key_hash: hash_key(&key) });
        self.save(&d)?;
        Ok(json!({"account": account, "user": user, "role": role, "user_key": key}))
    }

    pub fn remove_user(&self, account: &str, user: &str) -> Result<()> {
        let mut d = self.data.lock().unwrap();
        let a = d.accounts.get_mut(account).ok_or_else(|| Error::not_found(format!("account 不存在: {account}")))?;
        a.users.remove(user).ok_or_else(|| Error::not_found(format!("user 不存在: {user}")))?;
        self.save(&d)
    }

    pub fn set_role(&self, account: &str, user: &str, role: &str) -> Result<()> {
        if !matches!(role, "admin" | "user") {
            return Err(Error::invalid("role 只能是 admin / user"));
        }
        let mut d = self.data.lock().unwrap();
        let u = d.accounts.get_mut(account).and_then(|a| a.users.get_mut(user)).ok_or_else(|| Error::not_found("user 不存在"))?;
        u.role = role.into();
        self.save(&d)
    }

    pub fn regenerate_key(&self, account: &str, user: &str) -> Result<Value> {
        let mut d = self.data.lock().unwrap();
        let u = d.accounts.get_mut(account).and_then(|a| a.users.get_mut(user)).ok_or_else(|| Error::not_found("user 不存在"))?;
        let key = Self::new_key();
        u.key_hash = hash_key(&key);
        self.save(&d)?;
        Ok(json!({"account": account, "user": user, "user_key": key}))
    }

    pub fn list_accounts(&self) -> Vec<Value> {
        self.data.lock().unwrap().accounts.iter().map(|(k, a)| json!({"account": k, "users": a.users.len()})).collect()
    }

    pub fn list_users(&self, account: &str) -> Result<Vec<Value>> {
        let d = self.data.lock().unwrap();
        let a = d.accounts.get(account).ok_or_else(|| Error::not_found(format!("account 不存在: {account}")))?;
        Ok(a.users.iter().map(|(u, r)| json!({"user": u, "role": r.role})).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_and_scopes() {
        let t = Tenants::open(None).unwrap();
        let k = t.create_account("acme", "alice").unwrap()["user_key"].as_str().unwrap().to_string();
        let bob = t.register_user("acme", "bob", "user").unwrap()["user_key"].as_str().unwrap().to_string();
        assert_eq!(t.authenticate(&k).unwrap().role, Role::Admin);
        let b = t.authenticate(&bob).unwrap();
        assert!(b.can_access("hippo://user/bob/memories/x.md"));
        assert!(!b.can_access("hippo://user/alice/memories/x.md"));
        assert!(b.can_see("hippo://user") && b.can_see("hippo://"));
        assert!(t.authenticate("bad").is_none());
        t.remove_user("acme", "bob").unwrap();
        assert!(t.authenticate(&bob).is_none());
    }

    // 为什么补这些：租户文件存着所有账号和 API Key 的哈希，越权判断也在这里。
    // 错了在使用上表现为：用户读到别人目录、key 重置后旧 key 仍可用、账号文件损坏后
    // 所有账号被悄悄清空（下一次保存就覆盖原文件，无法找回）。

    fn tmp_dir(name: &str) -> PathBuf {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let d = std::env::temp_dir().join(format!("hippo-tenancy-test-{}-{n}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn user_ctx(user: &str) -> Ctx {
        Ctx { account: "acme".into(), user: user.into(), agent: "bot".into(), role: Role::User }
    }

    #[test]
    fn user_scope_has_exact_path_boundaries() {
        let bob = user_ctx("bob");
        assert!(bob.can_access("hippo://resources/a/b.md"));
        assert!(bob.can_access("hippo://user/bob"));
        assert!(bob.can_access("hippo://agent/bot/skills/x"));
        assert!(!bob.can_access("hippo://user/bobby/x.md"), "bob 不是 bobby 的前缀授权");
        assert!(!bob.can_access("hippo://user/alice"));
        assert!(!bob.can_access("hippo://agent/other"));
        assert!(!bob.can_access("hippo://"), "根目录本身不可写，只能看见");
        assert!(bob.can_see("hippo://") && bob.can_see("hippo://user") && bob.can_see("hippo://agent"), "祖先目录要能列出来");
        assert!(!bob.can_see("hippo://user/alice"), "别人的目录连名字都不能列出");
        let e = bob.check("hippo://user/alice/x.md").unwrap_err();
        assert!(e.to_string().contains("无权访问"), "{e}");
        assert!(bob.check("hippo://resources/x").is_ok());
    }

    #[test]
    fn roles_gate_admin_and_root_operations() {
        let local = Ctx::local();
        assert!(local.require_root().is_ok() && local.require_admin().is_ok());
        assert!(local.can_access("hippo://user/anyone/x"), "本地直连等同 root");
        let admin = Ctx { role: Role::Admin, ..user_ctx("alice") };
        assert!(admin.require_admin().is_ok());
        assert!(admin.require_root().is_err(), "admin 不能做 root 才能做的事");
        assert!(admin.can_access("hippo://user/bob/x"), "admin 能看本 account 全部");
        let bob = user_ctx("bob");
        assert!(bob.require_admin().is_err() && bob.require_root().is_err());
    }

    #[test]
    fn default_search_scope_excludes_session_and_temp() {
        let bob = user_ctx("bob");
        assert_eq!(bob.search_roots(), ["hippo://resources", "hippo://user/bob", "hippo://agent/bot"]);
        assert!(bob.roots().contains(&"hippo://session".to_string()) && bob.roots().contains(&"hippo://temp".to_string()));
        let admin = Ctx { role: Role::Admin, ..bob };
        assert!(!admin.search_roots().iter().any(|r| r.contains("session") || r.contains("temp")));
    }

    #[test]
    fn regenerated_and_removed_keys_stop_working() {
        let t = Tenants::open(None).unwrap();
        let old = t.create_account("acme", "alice").unwrap()["user_key"].as_str().unwrap().to_string();
        let new = t.regenerate_key("acme", "alice").unwrap()["user_key"].as_str().unwrap().to_string();
        assert_ne!(old, new);
        assert!(t.authenticate(&old).is_none(), "重置后旧 key 立刻失效");
        assert_eq!(t.authenticate(&new).unwrap().user, "alice");
        t.delete_account("acme").unwrap();
        assert!(t.authenticate(&new).is_none(), "删除 account 后其 key 全部失效");
        assert!(t.delete_account("acme").is_err());
        assert!(t.regenerate_key("acme", "alice").is_err());
    }

    #[test]
    fn set_role_changes_scope_and_rejects_bad_input() {
        let t = Tenants::open(None).unwrap();
        t.create_account("acme", "alice").unwrap();
        let bob = t.register_user("acme", "bob", "user").unwrap()["user_key"].as_str().unwrap().to_string();
        t.set_role("acme", "bob", "admin").unwrap();
        assert_eq!(t.authenticate(&bob).unwrap().role, Role::Admin);
        assert!(t.set_role("acme", "bob", "root").is_err(), "不能通过接口提升到 root");
        assert!(t.set_role("acme", "nobody", "user").is_err());
        assert!(t.register_user("acme", "carol", "superuser").is_err());
        assert!(t.register_user("nope", "carol", "user").is_err(), "account 不存在");
        assert!(t.register_user("acme", "bob", "user").is_err(), "重名用户");
        assert!(t.create_account("acme", "zed").is_err(), "重名 account");
    }

    #[test]
    fn names_must_be_safe_uri_segments() {
        let t = Tenants::open(None).unwrap();
        for bad in ["", "a b", "../x", "a/b", ".", "x:y", "a\nb"] {
            assert!(t.create_account(bad, "admin").is_err(), "account 名 {bad:?} 应被拒绝");
            assert!(t.create_account("ok", bad).is_err(), "用户名 {bad:?} 应被拒绝：用户名会拼进 hippo://user/<名>");
        }
        assert!(t.create_account("团队-1_a", "管理员").is_ok(), "中文、- 和 _ 允许");
    }

    #[test]
    fn listing_reports_accounts_and_users() {
        let t = Tenants::open(None).unwrap();
        t.create_account("acme", "alice").unwrap();
        t.register_user("acme", "bob", "user").unwrap();
        t.create_account("zeta", "zed").unwrap();
        let accs = t.list_accounts();
        assert_eq!(accs.len(), 2);
        assert_eq!(accs[0]["account"], "acme");
        assert_eq!(accs[0]["users"], 2);
        let users = t.list_users("acme").unwrap();
        assert_eq!(users.iter().map(|u| u["user"].as_str().unwrap()).collect::<Vec<_>>(), ["alice", "bob"]);
        assert_eq!(users[0]["role"], "admin");
        assert!(t.list_users("nope").is_err());
    }

    #[test]
    fn persistence_round_trips_and_never_stores_plaintext_keys() {
        let dir = tmp_dir("persist");
        let path = dir.join("tenants.json");
        let key = {
            let t = Tenants::open(Some(path.clone())).unwrap();
            t.create_account("acme", "alice").unwrap()["user_key"].as_str().unwrap().to_string()
        };
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains(&key), "文件里只能有 key 的哈希，不能有明文");
        let t = Tenants::open(Some(path.clone())).unwrap();
        assert_eq!(t.authenticate(&key).unwrap().user, "alice", "重新打开后 key 仍有效");
        let leftovers: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(leftovers, ["tenants.json"], "保存不留临时文件：{leftovers:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_tenant_file_is_refused_not_silently_reset() {
        let dir = tmp_dir("corrupt");
        let path = dir.join("tenants.json");
        let good = {
            let t = Tenants::open(Some(path.clone())).unwrap();
            t.create_account("acme", "alice").unwrap();
            std::fs::read_to_string(&path).unwrap()
        };
        // 模拟写到一半崩溃留下的半截文件
        let torn = &good[..good.len() / 2];
        std::fs::write(&path, torn).unwrap();
        let err = Tenants::open(Some(path.clone())).err().expect("损坏的账号文件必须拒绝打开，否则下次保存会把所有账号覆盖掉");
        assert!(err.to_string().contains("tenants.json"), "错误里要指出是哪个文件：{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), torn, "拒绝时不能动原文件，留给人修复");
        // 不存在、或是空文件：正常当作还没有账号
        assert!(Tenants::open(Some(dir.join("none.json"))).is_ok());
        std::fs::write(&path, "  \n").unwrap();
        assert!(Tenants::open(Some(path)).is_ok());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_hand_edited_root_role_never_authenticates_as_root() {
        let dir = tmp_dir("rootrole");
        let path = dir.join("tenants.json");
        let key = "hpk_manual";
        let data = json!({"accounts": {"acme": {"users": {"eve": {"role": "root", "key_hash": hash_key(key)}}}}});
        std::fs::write(&path, data.to_string()).unwrap();
        let t = Tenants::open(Some(path)).unwrap();
        assert_eq!(t.authenticate(key).unwrap().role, Role::User, "文件里写 root 也只当普通用户，root 只来自配置里的 root key");
        let _ = std::fs::remove_dir_all(dir);
    }
}
