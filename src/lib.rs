//! lajush: a fast native Windows command runner and MCP server for AI agents.

#[cfg(windows)]
pub mod awk;
pub mod bash_cli;
pub mod builtin_io;
pub mod bundled;
pub mod cat;
pub mod config;
pub mod cut;
pub(crate) mod backtrack;
pub(crate) mod count;
pub mod engine;
#[cfg(windows)]
pub mod find;
pub mod frame;
pub(crate) mod cfmt;
pub(crate) mod fnmatch;
pub(crate) mod getopt;
pub(crate) mod gnu_regex;
pub mod grep;
pub mod head;
#[cfg(windows)]
pub mod job;
pub mod ls;
pub mod sed;
pub mod stamp;
#[cfg(windows)]
pub mod mcp;
#[cfg(windows)]
pub mod update;
pub mod output;
pub mod pathname;
pub(crate) mod popen;
pub(crate) mod posix_match;
pub(crate) mod program;
pub mod proto;
pub mod seq;
pub mod sort;
pub mod tail;
#[cfg(windows)]
pub mod timeout;
pub mod tr;
pub mod uniq;
pub(crate) mod utf8;
pub mod wc;
#[cfg(windows)]
pub mod session;
pub mod winpath;
#[cfg(windows)]
pub mod worker;

/// Every first argument the `lajush` CLI accepts as its own. A bundled command
/// name must never be one of these (checked by a test in [`bundled`]); the
/// CLI rejects any other first argument that is not a bundled name.
/// `worker` and `timeout-run` are internal: lajush starts itself with them.
pub const SUBCOMMANDS: &[&str] = &["--version", "mcp", "run", "timeout-run", "update", "worker"];
