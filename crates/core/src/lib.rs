//! hippo 内核：Agent 上下文数据库。
pub mod api;
pub mod bot;
pub mod config;
pub mod doc;
pub mod embed;
pub mod engine;
pub mod error;
pub mod index;
pub mod memory;
pub mod pack;
pub mod resource;
pub mod retrieve;
pub mod session;
pub mod space;
pub mod tenancy;
pub mod text;
pub mod uri;
pub mod util;

pub use engine::Engine;
pub use error::{Error, Result};
pub use tenancy::{Ctx, Role};
