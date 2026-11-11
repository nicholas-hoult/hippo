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
            Some(p) => std::fs::read_to_string(p).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default(),
            None => Data::default(),
        };
        Ok(Self { path, data: Mutex::new(data) })
    }

    fn save(&self, d: &Data) -> Result<()> {
        if let Some(p) = &self.path {
            if let Some(dir) = p.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(p, serde_json::to_string_pretty(d)?)?;
        }
        Ok(())
    }

    fn new_key() -> String {
        format!("ovk_{}", random_hex(24))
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
}
