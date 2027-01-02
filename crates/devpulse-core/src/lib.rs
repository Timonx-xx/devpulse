//! DevPulse v2 核心领域库。
//!
//! - [`model`]：任务 / 会话 / 回合 / 步骤条目等领域模型（按“可同步”设计：全局唯一 ID、
//!   会话内单调序号、行级 `rev` 与本地增量变更日志游标）。
//! - [`store`]：嵌入式 SQLite（WAL）数据层与版本化迁移。
//! - [`sync`]：多设备同步的状态导出、增量游标与冲突合并（与传输无关）。
//! - [`ids`]：ID 与毫秒时间戳工具（全库统一 `i64` UnixMilli）。
//!
//! 本 crate 不依赖任何 UI / 网络运行时，可同时被桌面端（Tauri）、团队中心（hub）与无头 runner 链接。

pub mod acceptance;
pub mod capsule;
pub mod capsule_category;
pub mod context_window;
pub mod crypto;
pub mod drift;
pub mod feishu;
pub mod ids;
pub mod migration;
pub mod model;
pub mod plugin_pkg;
pub mod protocol;
pub mod remote;
pub mod replica;
pub mod requirements;
pub mod sanitize;
pub mod store;
pub mod store_mcp;
pub mod store_pkg;
pub mod agent_layouts;
pub mod store_scan;
pub mod sync;
pub mod title;
pub mod usage_model;

pub use store::{Store, StoreError};

/// 当前数据库 schema 版本（与 `store::migrations::MIGRATIONS` 长度一致）。
pub const SCHEMA_VERSION: i64 = store::migrations::MIGRATIONS.len() as i64;
pub mod bot;
pub mod phone;
pub mod private_file;
pub mod wake_page;
pub mod mesh;
