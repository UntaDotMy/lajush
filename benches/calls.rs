//! Per-call cost of one command in lajush, fastsh, PowerShell 7 and 5.1 kept
//! warm, and Git Bash and PowerShell 7 started anew for every call, the six
//! interleaved in every round so drift hits all of them.
//!
//! Run with `FASTSH_EXE=<path> cargo bench --bench calls`; `LAJUSH_BENCH_BASH`
//! names Git Bash's `bash.exe` (default `C:\Program Files\Git\bin\bash.exe`).
//! lajush and fastsh answer over MCP stdio (`<exe> mcp`, tool `run`); warm
//! PowerShell runs as one `-Command -` process per edition that reads a
//! command, then an end marker. The new-process columns run `bash -c <cmd>`
//! and `pwsh -NoProfile -NonInteractive -Command <cmd>`, one process a call.
//! Every contender's first answer must hold the row's expected text, without
//! an error, before anything is timed. The table goes to standard output and,
//! when `GITHUB_STEP_SUMMARY` is set, to that file too; a wrong answer fails
//! the run once the table is out.
//!
//! lajush runs twice: with its answer cache and same-output notes off
//! (`LAJUSH_CACHE=off`, `LAJUSH_SAME_MIN=off`), the column the verdict
//! uses, so every call does the work; and with both on, as an agent gets it,
//! in the last column, where a repeated read-only call is answered from
//! memory. The verdict leaves that column out.
//!
//! A round times calls until 100 ms have passed (at least 3 calls) and keeps
//! the median call. A row is won only when lajush's slowest round is faster
//! than every other contender's fastest; lost when its fastest round is
//! slower than some other's slowest; otherwise undecided. A tie is a loss.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

/// Bash command, its PowerShell equivalent, and text every answer must hold.
const ROWS: &[(&str, &str, &str)] = &[
    ("true", "$null", ""),
    ("head -5 f300.txt", "Get-Content f300.txt -TotalCount 5", "line 5"),
    ("cat f300.txt", "Get-Content f300.txt", "line 300"),
    ("tail -5 f300.txt", "Get-Content f300.txt -Tail 5", "line 296"),
    ("tail -5 big.txt", "Get-Content big.txt -Tail 5", "line 105000"),
    ("cat f300.txt | tail -5", "Get-Content f300.txt | Select-Object -Last 5", "line 296"),
    ("cat big.txt | tail -5", "Get-Content big.txt | Select-Object -Last 5", "line 105000"),
    ("tail -c 100 big.txt", "Get-Content big.txt -Tail 9", "line 105000"),
    ("tail -n 50000 big.txt | grep -c 7", "(Get-Content big.txt -Tail 50000 | Select-String 7).Count", "23756"),
    ("tail -n +100000 big.txt | grep -c 7", "(Get-Content big.txt | Select-Object -Skip 99999 | Select-String 7).Count", "1355"),
    ("grep -n 'line 29' f300.txt", "Select-String 'line 29' f300.txt", "299:"),
    ("grep -c . big.txt", "(Select-String . big.txt).Count", "105000"),
    ("grep -n 'line 1049' big.txt | tail -1", "Select-String 'line 1049' big.txt | Select-Object -Last 1", "104999:"),
    ("wc -l big.txt", "(Get-Content big.txt).Count", "105000"),
    ("wc big.txt", "Get-Content big.txt | Measure-Object -Line -Word -Character", "210000"),
    ("sed -n 5p f300.txt", "(Get-Content f300.txt)[4]", "line 5"),
    ("ls", "Get-ChildItem -Name", "f300.txt"),
    ("sort f300.txt | head -3", "Get-Content f300.txt | Sort-Object | Select-Object -First 3", "line 10"),
    ("cut -c1-6 f300.txt | tail -1", "(Get-Content f300.txt -Tail 1).Substring(0, 6)", "line 3"),
    ("cut -d' ' -f2 big.txt | tail -1", "Get-Content big.txt | ForEach-Object { $_.Split(' ')[1] } | Select-Object -Last 1", "105000"),
    ("uniq f300.txt | wc -l", "(Get-Content f300.txt | Get-Unique).Count", "300"),
    ("uniq big.txt | tail -1", "Get-Content big.txt | Get-Unique | Select-Object -Last 1", "line 105000"),
    ("tr a-z A-Z < f300.txt | head -1", "(Get-Content f300.txt -TotalCount 1).ToUpper()", "LINE 1"),
    ("find . -name '*.txt'", "Get-ChildItem -Recurse -Filter *.txt -Name", "f300.txt"),
    ("awk 'BEGIN{}'", "$null", ""),
    ("awk 'END{print NR}' big.txt", "(Get-Content big.txt).Count", "105000"),
    ("awk '{print $2}' f300.txt | tail -1", "(Get-Content f300.txt -Tail 1).Split(' ')[1]", "300"),
    ("awk '{s += length($0)} END {print s}' big.txt", "(Get-Content big.txt | Measure-Object -Property Length -Sum).Sum", "1043895"),
];

const ROUNDS: usize = 7;
const ROUND_TIME: Duration = Duration::from_millis(100);
const MARKER: &str = "@@LAJUSH-BENCH-END@@";

/// One way of running a command, kept warm between calls.
enum Runner {
    /// An MCP stdio server and the name of its command argument.
    Mcp { input: ChildStdin, output: BufReader<ChildStdout>, arg: &'static str, next_id: u64 },
    /// A PowerShell reading commands from standard input.
    Shell { input: ChildStdin, output: BufReader<ChildStdout> },
    /// A new process for every call: `exe`, then `args`, then the command;
    /// `bash` says whether it takes the bash command or the PowerShell one.
    Fresh { exe: PathBuf, args: &'static [&'static str], bash: bool, dir: PathBuf },
}

struct Contender {
    name: &'static str,
    /// The warm process, if the contender keeps one.
    child: Option<Child>,
    runner: Runner,
}

impl Contender {
    fn mcp(name: &'static str, exe: &Path, arg: &'static str, dir: &Path, envs: &[(&str, &str)]) -> Self {
        let mut child = Command::new(exe)
            .arg("mcp")
            .current_dir(dir)
            .env("FASTSH_NO_METRICS", "1")
            .envs(envs.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap_or_else(|e| panic!("start {}: {e}", exe.display()));
        let input = child.stdin.take().expect("piped stdin");
        let output = BufReader::new(child.stdout.take().expect("piped stdout"));
        let mut c = Self { name, child: Some(child), runner: Runner::Mcp { input, output, arg, next_id: 1 } };
        c.request(
            "initialize",
            serde_json::json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "bench", "version": "0"}}),
        );
        c.send(&serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        c
    }

    fn shell(name: &'static str, exe: &str, dir: &Path) -> Self {
        let mut child = Command::new(exe)
            .args(["-NoProfile", "-NonInteractive", "-Command", "-"])
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap_or_else(|e| panic!("start {exe}: {e}"));
        let input = child.stdin.take().expect("piped stdin");
        let output = BufReader::new(child.stdout.take().expect("piped stdout"));
        Self { name, child: Some(child), runner: Runner::Shell { input, output } }
    }

    fn fresh(name: &'static str, exe: PathBuf, args: &'static [&'static str], bash: bool, dir: &Path) -> Self {
        Self { name, child: None, runner: Runner::Fresh { exe, args, bash, dir: dir.to_path_buf() } }
    }

    /// One message, one write.
    fn send(&mut self, msg: &serde_json::Value) {
        let Runner::Mcp { input, .. } = &mut self.runner else { unreachable!("send is for MCP") };
        let mut text = msg.to_string();
        text.push('\n');
        input.write_all(text.as_bytes()).expect("write to server");
        input.flush().expect("flush to server");
    }

    fn request(&mut self, method: &str, params: serde_json::Value) -> serde_json::Value {
        let Runner::Mcp { next_id, .. } = &mut self.runner else { unreachable!("request is for MCP") };
        let id = *next_id;
        *next_id += 1;
        self.send(&serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let Runner::Mcp { output, .. } = &mut self.runner else { unreachable!() };
        let mut line = String::new();
        loop {
            line.clear();
            assert!(output.read_line(&mut line).expect("read from server") > 0, "server ended");
            let v: serde_json::Value = serde_json::from_str(&line).expect("JSON reply");
            if v["id"] == id {
                return v;
            }
        }
    }

    /// Runs `bash` (MCP) or `ps` (PowerShell); returns the answer's text and
    /// whether it reports an error.
    fn call(&mut self, bash: &str, ps: &str) -> (String, bool) {
        match &mut self.runner {
            Runner::Mcp { arg, .. } => {
                let arg = *arg;
                let reply = self.request("tools/call", serde_json::json!({"name": "run", "arguments": {arg: bash}}));
                let result = &reply["result"];
                let text = result["content"].as_array().map_or_else(String::new, |c| c.iter().filter_map(|x| x["text"].as_str()).collect());
                let failed = result.is_null() || result["isError"] == serde_json::json!(true) || text.contains("[stderr]");
                (text, failed)
            }
            Runner::Shell { input, output } => {
                writeln!(input, "{ps}\n'{MARKER}'").expect("write to PowerShell");
                input.flush().expect("flush to PowerShell");
                let mut text = String::new();
                let mut line = String::new();
                loop {
                    line.clear();
                    assert!(output.read_line(&mut line).expect("read from PowerShell") > 0, "PowerShell ended");
                    if line.trim_end() == MARKER {
                        return (text, false);
                    }
                    text.push_str(&line);
                }
            }
            Runner::Fresh { exe, args, bash: takes_bash, dir } => {
                let cmd = if *takes_bash { bash } else { ps };
                let out = Command::new(exe.as_path())
                    .args(*args)
                    .arg(cmd)
                    .current_dir(dir.as_path())
                    .stdin(Stdio::null())
                    .output()
                    .unwrap_or_else(|e| panic!("start {}: {e}", exe.display()));
                let failed = !out.status.success() || !out.stderr.is_empty();
                (String::from_utf8_lossy(&out.stdout).into_owned(), failed)
            }
        }
    }
}

/// Median, fastest and slowest round of one contender, in ms per call.
#[derive(Clone, Copy)]
struct Spread {
    median: f64,
    min: f64,
    max: f64,
}

fn spread(mut rounds: Vec<f64>) -> Spread {
    rounds.sort_by(f64::total_cmp);
    Spread { median: rounds[rounds.len() / 2], min: rounds[0], max: rounds[rounds.len() - 1] }
}

/// The median call of one round.
fn round(c: &mut Contender, bash: &str, ps: &str) -> f64 {
    let mut calls = Vec::new();
    let start = Instant::now();
    while calls.len() < 3 || start.elapsed() < ROUND_TIME {
        let t = Instant::now();
        c.call(bash, ps);
        calls.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    calls.sort_by(f64::total_cmp);
    calls[calls.len() / 2]
}

/// Writes the inputs every row reads: f300.txt and big.txt.
fn fixtures() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lajush-bench-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create the bench folder");
    let lines = |n: u32| (1..=n).map(|i| format!("line {i}\n")).collect::<String>();
    std::fs::write(dir.join("f300.txt"), lines(300)).expect("write f300.txt");
    std::fs::write(dir.join("big.txt"), lines(105_000)).expect("write big.txt");
    dir
}

fn main() {
    let fastsh = std::env::var_os("FASTSH_EXE").expect("set FASTSH_EXE to the fastsh release exe");
    let git_bash = std::env::var_os("LAJUSH_BENCH_BASH").map_or_else(|| PathBuf::from(r"C:\Program Files\Git\bin\bash.exe"), PathBuf::from);
    let bash_version = Command::new(&git_bash).arg("--version").output().unwrap_or_else(|e| panic!("start {}: {e}", git_bash.display()));
    let bash_version = String::from_utf8_lossy(&bash_version.stdout).lines().next().unwrap_or_default().to_owned();
    let dir = fixtures();
    let lajush = Path::new(env!("CARGO_BIN_EXE_lajush"));
    let mut all = [
        Contender::mcp("lajush", lajush, "command", &dir, &[("LAJUSH_CACHE", "off"), ("LAJUSH_SAME_MIN", "off")]),
        Contender::mcp("fastsh", Path::new(&fastsh), "cmd", &dir, &[]),
        Contender::shell("pwsh 7", "pwsh", &dir),
        Contender::shell("PowerShell 5.1", "powershell", &dir),
        Contender::fresh("Git Bash, new process", git_bash, &["-c"], true, &dir),
        Contender::fresh("pwsh 7, new process", PathBuf::from("pwsh"), &["-NoProfile", "-NonInteractive", "-Command"], false, &dir),
        Contender::mcp("lajush, cache and notes on", lajush, "command", &dir, &[]),
    ];
    let names: Vec<&str> = all.iter().map(|c| c.name).collect();
    let mut table =
        format!("| bash command | PowerShell command | {} | verdict |\n|---|---|{}---|\n", names.join(" | "), "---|".repeat(all.len()));
    let mut any_wrong = false;
    for &(bash, ps, expect) in ROWS {
        // A `|` ends a table cell even inside backticks.
        let (bash_cell, ps_cell) = (bash.replace('|', "\\|"), ps.replace('|', "\\|"));
        let mut wrong = Vec::new();
        for c in &mut all {
            let (text, failed) = c.call(bash, ps);
            println!("{bash:?} {}: {:?}", c.name, text.chars().take(120).collect::<String>());
            // lajush ends its answer with the exit status.
            let bad_exit = c.name.starts_with("lajush") && !text.contains("[exit 0 ·");
            if failed || bad_exit || !text.contains(expect) {
                wrong.push(c.name);
            }
        }
        if !wrong.is_empty() {
            any_wrong = true;
            table += &format!("| `{bash_cell}` | `{ps_cell}` | {}wrong answer: {} |\n", " | ".repeat(all.len()), wrong.join(", "));
            continue;
        }
        // One discarded round warms every contender up.
        for c in &mut all {
            round(c, bash, ps);
        }
        let mut rounds = vec![Vec::new(); all.len()];
        for _ in 0..ROUNDS {
            for (c, r) in all.iter_mut().zip(&mut rounds) {
                r.push(round(c, bash, ps));
            }
        }
        let spreads: Vec<Spread> = rounds.into_iter().map(spread).collect();
        let ours = spreads[0];
        // The last column is lajush itself, with its cache on.
        let others = &spreads[1..spreads.len() - 1];
        let verdict = if others.iter().all(|s| ours.max < s.min) {
            "won"
        } else if others.iter().any(|s| ours.min > s.max) {
            "lost"
        } else {
            "undecided"
        };
        let cells: Vec<String> = spreads.iter().map(|s| format!("{:.3} ({:.3}–{:.3})", s.median, s.min, s.max)).collect();
        table += &format!("| `{bash_cell}` | `{ps_cell}` | {} | {verdict} |\n", cells.join(" | "));
    }
    let note = format!(
        "\nms per call: median of {ROUNDS} rounds (fastest–slowest round); each round's value is its median call. Git Bash: {bash_version}.\n"
    );
    println!("\n{table}{note}");
    if let Some(path) = std::env::var_os("GITHUB_STEP_SUMMARY") {
        let mut f = std::fs::OpenOptions::new().append(true).create(true).open(path).expect("open the step summary");
        write!(f, "{table}{note}").expect("write the step summary");
    }
    for c in &mut all {
        if let Some(child) = &mut c.child {
            let _ = child.kill();
        }
    }
    let _ = std::fs::remove_dir_all(dir);
    assert!(!any_wrong, "some row had a wrong answer; see the table");
}
