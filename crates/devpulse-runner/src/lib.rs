//! DevPulse v2 执行侧：多 Agent 发现与驱动（原生 Codex/Claude/Grok + 统一 ACP）、派活引擎、git 操作与项目规范。

pub mod agents;
pub mod apifox;
pub mod appserver;
pub mod attach;
pub mod auto_archive;
pub mod capsule;
pub mod catalog;
pub mod coauthor;
pub mod codex;
pub mod codex_config;
pub mod commit_flow;
pub mod connectors;
pub mod drift;
pub mod engine;
pub mod env;
pub mod env_guard;
pub mod feishu;
pub mod fork;
pub mod git;
pub mod grafana;
pub mod guardrail;
pub mod history;
pub mod hooks;
pub mod jobs;
pub mod kb_health;
pub mod kb_mcp;
pub mod kb_qa;
pub mod knowledge;
pub mod mcp_loopback;
pub mod pds;
pub mod project;
pub mod quota;
pub mod requirements;
pub mod storage;
pub mod sync;

pub use engine::{DispatchInput, Engine, EngineEvent, EngineSettings, EventSink, RuntimeMode};
