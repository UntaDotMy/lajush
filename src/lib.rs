//! lajush: a fast native command runner and MCP server for AI agents, on
//! Windows and Linux.

mod ahead;
pub mod awk;
pub(crate) mod background;
pub(crate) mod backtrack;
mod backup;
pub mod bash_cli;
pub mod builtin_io;
pub mod bundled;
mod busy;
pub mod cache;
mod calm;
pub mod cat;
pub(crate) mod cfmt;
#[cfg(windows)]
pub mod chmod;
#[cfg(all(target_arch = "aarch64", target_env = "musl"))]
mod clear_cache;
pub mod cli;
pub mod client_process;
mod clock;
pub mod cmp;
pub mod column;
mod conditional;
pub mod config;
pub(crate) mod copy;
pub(crate) mod core_shell;
pub(crate) mod count;
pub mod cp;
pub mod cut;
pub mod cygpath;
pub mod date;
mod desk;
mod df;
pub mod diff;
#[cfg(target_os = "linux")]
mod direct;
pub mod dos2unix;
mod driver;
mod du;
pub mod ending;
pub mod engine;
pub mod env;
#[cfg(all(target_os = "linux", any(target_env = "musl", test)))]
mod error_texts;
pub(crate) mod exec_core;
pub mod fd;
pub mod fetch;
pub mod file;
pub mod find;
pub(crate) mod fnmatch;
pub(crate) mod fold;
mod foreground;
#[cfg(target_os = "linux")]
pub mod forked;
pub mod frame;
#[cfg(target_os = "linux")]
mod front;
pub(crate) mod getopt;
pub(crate) mod gnu_regex;
pub mod grep;
pub(crate) mod group;
pub mod gzip;
pub mod head;
mod helpers;
pub mod hook;
mod hosts;
pub(crate) mod html;
mod human;
pub mod iconv;
mod index;
pub(crate) mod input;
pub mod install;
#[cfg(windows)]
pub mod job;
#[cfg(unix)]
#[path = "job_unix.rs"]
pub mod job;
pub(crate) mod jobs;
pub mod jq;
pub mod jsonc;
pub mod kill;
pub(crate) mod launch;
pub mod layout;
pub(crate) mod ldouble;
mod line_search;
pub mod ln;
pub mod ls;
pub mod mcp;
pub mod mdblock;
#[cfg(target_os = "linux")]
pub mod memory;
pub mod mkdir;
pub mod mktemp;
pub(crate) mod mode;
#[cfg(windows)]
mod moment;
mod mounts;
pub mod mv;
pub mod nohup;
mod orphans;
#[cfg(unix)]
mod os_signals;
#[cfg(windows)]
#[path = "os_signals_windows.rs"]
mod os_signals;
pub mod outline;
pub mod output;
pub mod patch;
pub mod pathname;
pub(crate) mod patient;
pub(crate) mod pcre;
pub mod peek;
#[cfg(windows)]
pub mod pgrep;
#[cfg(windows)]
pub mod pipe;
#[cfg(unix)]
#[path = "pipe_unix.rs"]
pub mod pipe;
pub(crate) mod pipe_reader;
#[cfg(target_os = "linux")]
mod plain;
pub(crate) mod pool;
pub(crate) mod popen;
pub(crate) mod posix_match;
pub(crate) mod program;
pub mod proto;
pub mod provenance;
#[cfg(windows)]
pub mod ps;
pub mod psub;
pub mod realpath;
pub mod relay;
pub mod rev;
pub mod rg;
pub mod rm;
#[cfg(target_os = "linux")]
mod room;
pub mod same;
pub mod sed;
pub mod self_exe;
pub mod seq;
pub mod session;
pub mod single_process;
pub mod sleep;
pub mod sort;
pub mod spawner;
pub mod stamp;
#[cfg(target_os = "linux")]
mod stand_in;
pub mod startup_trace;
pub mod stat;
mod stop;
pub mod strings;
pub(crate) mod system;
pub mod tail;
pub mod tar;
pub mod text;
mod text_out;
pub mod timeout;
pub mod toml_text;
pub(crate) mod tool;
pub mod touch;
pub mod tr;
pub mod tree;
pub mod uname;
pub mod uniq;
mod unread;
pub mod unzip;
pub mod update;
pub mod usage;
pub(crate) mod utf8;
mod walk;
mod ways;
pub mod wc;
pub mod websearch;
mod when;
pub mod which;
pub mod winpath;
pub mod worker;
pub mod xargs;
pub mod xxd;
mod xz;
pub mod zip;

/// Every first argument the `lajush` CLI accepts as its own. A bundled command
/// name must never be one of these (checked by a test in [`bundled`]); the
/// CLI rejects any other first argument that is not a bundled name.
/// `worker` and `timeout-run` are internal: lajush starts itself with them.
pub const SUBCOMMANDS: &[&str] = &[
    "--help",
    "--version",
    "core",
    "hook",
    "install",
    "mcp",
    "run",
    "run_batch",
    "timeout-run",
    "uninstall",
    "update",
    "usage",
    "verify",
    "worker",
];
