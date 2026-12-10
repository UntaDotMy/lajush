//! Where the time of one short call goes: each stage of lajush's call path
//! timed on its own, in microseconds. Measurement only; nothing is judged.

use std::io::{Read, Write};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::channel;
use std::time::Instant;

use lajush::config::Config;
use lajush::session::{Session, WorkerProgram};

const CALLS: usize = 2000;
const ROUNDS: usize = 5;

/// Median of `ROUNDS` rounds, each the median of `CALLS` timed calls, in µs.
fn stage(mut f: impl FnMut()) -> f64 {
    for _ in 0..CALLS / 10 {
        f();
    }
    let mut rounds: Vec<f64> = (0..ROUNDS)
        .map(|_| {
            let mut t: Vec<f64> = (0..CALLS)
                .map(|_| {
                    let s = Instant::now();
                    f();
                    s.elapsed().as_secs_f64() * 1e6
                })
                .collect();
            t.sort_by(f64::total_cmp);
            t[CALLS / 2]
        })
        .collect();
    rounds.sort_by(f64::total_cmp);
    rounds[ROUNDS / 2]
}

fn main() {
    let mut table = String::from("| stage | µs |\n|---|---|\n");
    let mut row = |name: &str, us: f64| {
        println!("{name}: {us:.1} µs");
        table += &format!("| {name} | {us:.1} |\n");
    };

    // A wake of another thread and back, over std channels.
    let (to_b, b_in) = channel::<()>();
    let (to_a, a_in) = channel::<()>();
    std::thread::spawn(move || {
        while b_in.recv().is_ok() {
            let _ = to_a.send(());
        }
    });
    row(
        "thread round trip (mpsc)",
        stage(|| {
            to_b.send(()).unwrap();
            a_in.recv().unwrap();
        }),
    );
    drop(to_b);

    // The same over two anonymous pipes.
    let (mut b_r, mut a_w) = std::io::pipe().unwrap();
    let (mut a_r, mut b_w) = std::io::pipe().unwrap();
    std::thread::spawn(move || {
        let mut byte = [0u8];
        while b_r.read_exact(&mut byte).is_ok() {
            if b_w.write_all(&byte).is_err() {
                return;
            }
        }
    });
    let mut byte = [0u8];
    row(
        "thread round trip (pipes)",
        stage(|| {
            a_w.write_all(&[1]).unwrap();
            a_r.read_exact(&mut byte).unwrap();
        }),
    );
    drop(a_w);

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    row(
        "spawn_blocking round trip, from a task",
        stage(|| {
            rt.block_on(async { tokio::spawn(async { tokio::task::spawn_blocking(|| ()).await.unwrap() }).await.unwrap() });
        }),
    );
    row(
        "empty task round trip (baseline for the row above)",
        stage(|| {
            rt.block_on(async { tokio::spawn(async {}).await.unwrap() });
        }),
    );

    let template = rt.block_on(lajush::engine::new_shell()).unwrap();
    row("shell clone + drop", stage(|| drop(template.clone())));
    let mut spare: Vec<_> = Vec::new();
    row("run_string(\"true\") on a clone (clone not timed)", {
        let mut total = Vec::new();
        for _ in 0..ROUNDS {
            let mut t = Vec::new();
            for _ in 0..CALLS {
                let mut shell = template.clone();
                let params = shell.default_exec_params();
                let s = Instant::now();
                let _ = rt.block_on(shell.run_string("true", &brush_core::SourceInfo::default(), &params));
                t.push(s.elapsed().as_secs_f64() * 1e6);
                drop(params);
                spare.push(shell);
                if spare.len() > 64 {
                    spare.clear();
                }
            }
            t.sort_by(f64::total_cmp);
            total.push(t[CALLS / 2]);
        }
        total.sort_by(f64::total_cmp);
        total[ROUNDS / 2]
    });
    spare.clear();

    let program = WorkerProgram { program: env!("CARGO_BIN_EXE_lajush").into(), args: vec!["worker".into()], envs: Vec::new() };
    let mut session = Session::new(Config::default(), program);
    let flag = AtomicBool::new(false);
    for command in ["true", "echo hi"] {
        row(
            &format!("Session::run({command:?}), no MCP"),
            stage(|| {
                let o = session.run(command, None, None, Some(&flag));
                assert!(o.stderr.is_empty(), "{}", o.stderr);
            }),
        );
    }

    println!("\n{table}");
    if let Some(path) = std::env::var_os("GITHUB_STEP_SUMMARY") {
        let mut f = std::fs::OpenOptions::new().append(true).create(true).open(path).unwrap();
        write!(f, "\n### Stages of one call\n\n{table}").unwrap();
    }
}
