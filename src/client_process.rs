//! Which program a hook or a server of lajush works for, from the processes that run: whether the client that asks a hook has lajush's
//! tools ([`tools_are_there`]), and which programs of a client were open before it got them ([`without_tools`]).

use std::collections::HashMap;
use std::path::Path;

use crate::job::{self, ProcessEntry};

/// Programs that only start another one: what they run works for whoever started them.
const SHELLS: [&str; 11] = ["sh", "bash", "dash", "zsh", "ksh", "ash", "fish", "busybox", "cmd", "powershell", "pwsh"];

/// The processes that run, by their ID, and what tells when one started, for a system that gives a parent's ID to another process once the parent has ended.
struct Tree(HashMap<u32, ProcessEntry>, fn(u32) -> Option<u64>);

impl Tree {
    /// All that run now.
    fn now() -> std::io::Result<Self> {
        let all = job::processes()?.into_iter().map(|process| (process.pid, process)).collect();
        Ok(Self(all, if cfg!(windows) { job::process_start_time } else { |_| None }))
    }

    /// What started a process, if it still runs and is no system process: one that started later only has its ID. @param pid: the process.
    fn parent(&self, pid: u32) -> Option<&ProcessEntry> {
        let parent = self.0.get(&self.0.get(&pid)?.parent).filter(|p| p.pid > 1 && p.pid != pid && stem(&p.name) != "systemd")?;
        let later = self.1(parent.pid) > self.1(pid);
        (!later).then_some(parent)
    }

    /// The program that a process of lajush works for: the first above it that is neither lajush nor a shell. @param pid: the process.
    fn client(&self, pid: u32) -> Option<u32> {
        let mut at = self.parent(pid)?;
        while is_lajush(at) || is_shell(at) {
            at = self.parent(at.pid)?;
        }
        Some(at.pid)
    }

    /// A process and those above it, up to one that `goes_on` says no to. @param pid: the process. @param goes_on: asked with each pair, the lower first.
    fn up(&self, pid: u32, goes_on: impl Fn(&ProcessEntry, &ProcessEntry) -> bool) -> Vec<u32> {
        let mut line = vec![pid];
        let mut at = self.0.get(&pid);
        while let Some(low) = at {
            at = self.parent(low.pid).filter(|high| goes_on(low, high) && !line.contains(&high.pid));
            line.extend(at.map(|high| high.pid));
        }
        line
    }

    /// The processes of the client itself: one, and those above it that run the same program (a window's helper and the application). @param client: the one.
    fn own(&self, client: u32) -> Vec<u32> {
        self.up(client, |low, high| low.image.is_some() && low.image == high.image)
    }

    /// The client and all above it, up to a shell: what a person or an agent ran in a terminal is no part of the terminal's application. @param client: its process.
    fn above(&self, client: u32) -> Vec<u32> {
        self.up(client, |_, high| !is_shell(high) && !is_lajush(high))
    }

    /// Whether two programs are parts of one client: the one that asks a hook and the one that runs a server may be two helpers of it.
    /// @param one: a client's process. @param other: another's.
    fn are_one(&self, one: u32, other: u32) -> bool {
        // @param a: some processes. @param b: others.
        let meet = |a: &[u32], b: &[u32]| a.iter().any(|pid| b.contains(pid));
        meet(&self.own(one), &self.above(other)) || meet(&self.own(other), &self.above(one))
    }

    /// The clients that lajush's MCP servers work for. @param argument: gives a process's first argument.
    fn served(&self, argument: impl Fn(u32) -> Option<String>) -> Vec<u32> {
        let servers = self.0.values().filter(|p| is_lajush(p) && argument(p.pid).as_deref() == Some("mcp"));
        servers.filter_map(|server| self.client(server.pid)).collect()
    }

    /// Whether the client that a hook works for has a server of lajush. @param hook: the hook's process. @param argument: as in [`Tree::served`].
    fn has_tools(&self, hook: u32, argument: impl Fn(u32) -> Option<String>) -> bool {
        self.client(hook).is_some_and(|client| self.served(argument).into_iter().any(|served| self.are_one(client, served)))
    }
}

/// A program's name in small letters, without `.exe`. @param name: its name.
fn stem(name: &str) -> String {
    let name = name.to_ascii_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).to_owned()
}

/// @param process: any. @returns whether it only starts others.
fn is_shell(process: &ProcessEntry) -> bool {
    SHELLS.contains(&stem(&process.name).as_str())
}

/// @param process: any. @returns whether it is lajush, under whatever name an update left the running program.
fn is_lajush(process: &ProcessEntry) -> bool {
    let image = process.image.as_deref().and_then(|image| Path::new(image).file_name()?.to_str());
    [image, Some(process.name.as_str())].into_iter().flatten().any(|name| stem(name) == "lajush" || name.starts_with("lajush.exe"))
}

/// Whether the client that started this process has lajush's tools: an MCP server of lajush runs for it. Not where that cannot be told, as a client without them has no shell but its own.
pub fn tools_are_there() -> bool {
    Tree::now().is_ok_and(|tree| tree.has_tools(std::process::id(), job::first_argument))
}

/// The programs of a client that run (one that has ended has no image) without lajush's tools, each with its ID and when it started. @param name: what the client's program or the folder it is in has in its name.
/// @param profile: the home folder, whose own name says nothing. @param is_ours: whether a process uses the settings asked about.
pub fn without_tools(name: &str, profile: &Path, is_ours: impl Fn(u32) -> bool) -> Vec<(u32, u64)> {
    let Ok(tree) = Tree::now() else { return Vec::new() };
    let mut served = Vec::new();
    for client in tree.served(job::first_argument) {
        served.extend(tree.own(client));
    }
    // @param path: a program or script.
    let named = |path: &str| {
        let path = Path::new(path);
        path.strip_prefix(profile).unwrap_or(path).to_string_lossy().to_ascii_lowercase().contains(name)
    };
    let mut open: Vec<(u32, u64)> = tree
        .0
        .values()
        .filter(|p| p.pid != std::process::id() && !is_lajush(p) && !is_shell(p) && !served.contains(&p.pid))
        .filter(|p| {
            let runs_script = ["node", "bun"].contains(&stem(&p.name).as_str());
            let image = p.image.as_deref();
            (image.is_some() || cfg!(windows))
                && (stem(&p.name).contains(name)
                    || image.is_some_and(named)
                    || runs_script && job::first_argument(p.pid).is_some_and(|script| named(&script)))
        })
        .filter(|p| job::process_alive(p.pid) && is_ours(p.pid))
        .filter_map(|p| Some((p.pid, job::process_start_time(p.pid)?)))
        .collect();
    open.sort_unstable();
    open
}

#[cfg(test)]
mod tests {
    use super::*;

    /// @param processes: each one's ID, its parent's, and its program. @returns them as a tree.
    fn tree(processes: &[(u32, u32, &str)]) -> Tree {
        // @param pid: a process. @param parent: what started it. @param image: its program.
        let entry = |&(pid, parent, image): &(u32, u32, &str)| {
            let name = image.rsplit('/').next().unwrap().to_owned();
            (pid, ProcessEntry { pid, parent, name, image: Some(image.to_owned()) })
        };
        Tree(processes.iter().map(entry).collect(), |_| None)
    }

    /// IDs from 900 on are servers', the other ones of lajush are hooks'. @param pid: a process.
    fn argument(pid: u32) -> Option<String> {
        Some(if pid >= 900 { "mcp" } else { "hook" }.to_owned())
    }

    /// A terminal and its shell.
    const TERMINAL: [(u32, u32, &str); 3] = [(1, 0, "/init"), (10, 1, "/bin/term"), (11, 10, "/bin/bash")];

    #[test]
    fn a_session_with_a_server_has_the_tools_and_an_older_one_beside_it_has_not() {
        let mut all = TERMINAL.to_vec();
        all.extend([(20, 11, "/a/claude"), (21, 20, "/bin/sh"), (22, 21, "/l/lajush")]);
        all.extend([(30, 11, "/a/claude"), (32, 30, "/l/lajush"), (900, 30, "/l/lajush"), (901, 900, "/l/v1/lajush")]);
        let tree = tree(&all);
        assert!(tree.has_tools(32, argument), "its own server");
        assert!(!tree.has_tools(22, argument), "the server is the other session's");
        assert_eq!(tree.client(901), Some(30), "a server that the launcher started works for the launcher's client");
    }

    #[test]
    fn helpers_of_one_application_are_one_client() {
        let all = [
            (1, 0, "/init"),
            (40, 1, "/c/cursor"),
            (41, 40, "/c/cursor"),
            (42, 41, "/l/lajush"),
            (43, 40, "/c/cursor"),
            (900, 43, "/l/lajush"),
            (50, 1, "/g/app"),
            (51, 50, "/g/server"),
            (902, 51, "/l/lajush"),
            (52, 50, "/g/app"),
            (53, 52, "/l/lajush"),
        ];
        let tree = tree(&all);
        assert!(tree.has_tools(42, argument), "two helpers under one application");
        assert!(tree.has_tools(53, argument), "a server run by a helper that is another program");
    }

    #[test]
    fn a_client_run_in_an_application_s_terminal_is_no_part_of_the_application() {
        let all = [
            (1, 0, "/init"),
            (40, 1, "/c/cursor"),
            (42, 40, "/l/lajush"),
            (43, 40, "/bin/bash"),
            (44, 43, "/a/claude"),
            (900, 44, "/l/lajush"),
        ];
        assert!(!tree(&all).has_tools(42, argument));
        assert!(!tree(&TERMINAL).has_tools(11, argument), "no client and no server");
    }

    #[test]
    fn a_server_whose_client_has_gone_works_for_none() {
        let all = [(1, 0, "/init"), (20, 1, "/a/claude"), (22, 20, "/l/lajush"), (900, 1, "/l/lajush")];
        assert!(!tree(&all).has_tools(22, argument));
    }

    /// The time that 20 started is after all others'. @param pid: a process.
    fn started(pid: u32) -> Option<u64> {
        Some(if pid == 20 { 7 } else { 5 })
    }

    #[test]
    fn a_process_that_got_the_id_of_an_ended_parent_is_none() {
        let mut tree = tree(&[(1, 0, "/init"), (20, 1, "/a/claude"), (900, 20, "/l/lajush")]);
        assert_eq!(tree.client(900), Some(20));
        tree.1 = started;
        assert_eq!(tree.client(900), None);
    }
}
