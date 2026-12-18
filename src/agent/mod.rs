//! Claude Code and Codex shown as a page instead of a terminal. The agents
//! run headless, talking JSON on pipes; [`transcript`] turns what they say
//! into one conversation, and [`view`] draws it.

pub mod attachments;
pub mod claude;
pub mod codex;
pub mod commands;
pub mod models;
pub mod process;
pub mod remote;
pub mod review;
pub mod style;
mod thread_find;
pub mod tools;
pub mod transcript;
pub mod view;

pub use view::{AgentEvent, AgentOptions, AgentView};
