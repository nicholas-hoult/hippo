//! 统一错误类型。`code` 对应 HTTP 状态映射（见 cli 的服务端）。

use std::fmt;

#[derive(Debug, Clone)]
pub struct Error {
    pub code: &'static str,
    pub msg: String,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(code: &'static str, msg: impl Into<String>) -> Self {
        Self { code, msg: msg.into() }
    }
    pub fn not_found(msg: impl Into<String>) -> Self {
        Self::new("NOT_FOUND", msg)
    }
    pub fn invalid(msg: impl Into<String>) -> Self {
        Self::new("INVALID_ARGUMENT", msg)
    }
    pub fn exists(msg: impl Into<String>) -> Self {
        Self::new("ALREADY_EXISTS", msg)
    }
    pub fn denied(msg: impl Into<String>) -> Self {
        Self::new("PERMISSION_DENIED", msg)
    }
    pub fn unauth(msg: impl Into<String>) -> Self {
        Self::new("UNAUTHENTICATED", msg)
    }
    pub fn internal(msg: impl Into<String>) -> Self {
        Self::new("INTERNAL", msg)
    }
    pub fn http_status(&self) -> u16 {
        match self.code {
            "NOT_FOUND" => 404,
            "INVALID_ARGUMENT" => 400,
            "ALREADY_EXISTS" => 409,
            "PERMISSION_DENIED" => 403,
            "UNAUTHENTICATED" => 401,
            _ => 500,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.msg)
    }
}
impl std::error::Error for Error {}

macro_rules! from_err {
    ($($t:ty),*) => {$(impl From<$t> for Error { fn from(e: $t) -> Self { Error::internal(e.to_string()) } })*};
}
from_err!(rusqlite::Error, std::io::Error, serde_json::Error, regex::Error);

impl From<ureq::Error> for Error {
    fn from(e: ureq::Error) -> Self {
        Error::internal(format!("网络请求失败: {e}"))
    }
}
