//! Amber core: the vault index and the agent tools, shared by the CLI, the MCP server and the app.
pub mod config;
pub mod graph;
pub mod index;
pub mod parse;
pub mod query;
pub mod scan;
pub mod tools;
pub mod ui;

#[cfg(test)]
mod tests;
