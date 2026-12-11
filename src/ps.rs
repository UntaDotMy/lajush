//! `ps`: lists the running Windows processes, one line each: the process
//! id, its parent's id and the program (its full path when it can be read,
//! else its file name). Windows processes have no terminal, owner or
//! process group as Cygwin's `ps` shows them, so its common options (`-e`,
//! `-f`, `-a`, `-W`, `aux`, …) all give this list; `-p PID[,PID…]` keeps
//! the processes named. Use it to find a process for `kill`.

use std::io::Write;

use crate::tool::{Io, broken_pipe, tool};

tool!(Ps, "ps", "list running processes", run);

fn run(io: &mut Io, args: &[&str]) -> u8 {
    let mut only: Option<Vec<u32>> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        i += 1;
        let list = if let Some(rest) = a.strip_prefix("-p").filter(|r| !r.is_empty()) {
            Some(rest.to_owned())
        } else if a == "-p" || a == "--pid" {
            i += 1;
            args.get(i - 1).map(|s| (*s).to_owned())
        } else {
            a.strip_prefix("--pid=").map(str::to_owned)
        };
        match list {
            Some(list) => {
                let mut ids = only.take().unwrap_or_default();
                for part in list.split([',', ' ']).filter(|p| !p.is_empty()) {
                    match part.parse() {
                        Ok(id) => ids.push(id),
                        Err(_) => {
                            io.complain("ps", &format!("process ID list syntax error: {part}"));
                            return 1;
                        }
                    }
                }
                only = Some(ids);
            }
            None if a.starts_with('-') || a.chars().all(|c| "auxefwlWjs".contains(c)) => {}
            None => {
                io.complain("ps", &format!("unknown option: {a}"));
                return 1;
            }
        }
    }
    let list = match crate::job::processes() {
        Ok(list) => list,
        Err(e) => {
            io.complain_io("ps", "process list", &e);
            return 1;
        }
    };
    let mut text = String::from("    PID    PPID COMMAND\n");
    let mut shown = 0;
    for p in &list {
        if only.as_ref().is_some_and(|ids| !ids.contains(&p.pid)) {
            continue;
        }
        shown += 1;
        let command = p.image.as_deref().map_or_else(|| p.name.clone(), |image| image.replace('\\', "/"));
        text.push_str(&format!("{:>7} {:>7} {command}\n", p.pid, p.parent));
    }
    if let Err(e) = io.out.write_all(text.as_bytes()) {
        return if broken_pipe(&e) { crate::builtin_io::BROKEN_PIPE_STATUS } else { 1 };
    }
    // As procps: a -p list naming no running process gives status 1.
    u8::from(only.is_some() && shown == 0)
}
