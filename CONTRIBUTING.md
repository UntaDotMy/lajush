# Contributing

Status: current
Owner role: Documentation
Review date: 23 December 2026

## Contribution process

1. Open or reference an issue describing the problem, expected behaviour, platform and evidence.
2. Keep each pull request focused on one change.
3. Add or update tests for behaviour changes and regression tests for defects.
4. Update user documentation, changelog and release notes in the same pull request when behaviour, configuration, limitations or installation changes.
5. Ensure continuous integration passes on the exact pull-request head, including sibling jobs and supported operating systems.
6. Address review findings and record unresolved limitations honestly.
7. Answer the issue: say what was found, and which pull request fixes it. Whoever reported an issue that proved right, or had a pull request merged, is added to [CONTRIBUTORS.md](CONTRIBUTORS.md) in that pull request, with the picture of the account (`https://avatars.githubusercontent.com/u/<number>`, the number is the `id` at `https://api.github.com/users/<account>`) and the new count in the badge of the README.

## Documentation standard

Documentation must be professional, factual and free of personal names and casual pronouns; [CONTRIBUTORS.md](CONTRIBUTORS.md) names GitHub accounts. Benchmark claims require method, versions, sample count, lane definitions, raw-result location and limitations. A limitation must not be removed until a merged fix and verification evidence exist.

## Code comments, `@param` and documentation

New or changed comment blocks are at most two physical lines. Summary or
explanatory logic comments using `//` are prohibited; summaries belong in
the documentation. Every named parameter must have an exact `@param` in a
doc comment of at most two lines. An independent reviewer checks compliance
and the single operations coordinator is the final gate. Documentation and,
where applicable, the changelog are updated in the same pull request, or a
no-documentation-impact justification is recorded as a
`Doc-Impact-Approved: <reason>` line in the pull-request body and approved
by an independent reviewer; the workflow honours it only with that approved
review. The full standard is
[docs/code-comment-standard.md](docs/code-comment-standard.md), checked on
the pull-request diff by the `Code comment gate` workflow, which is
advisory at server level until a repository ruleset requires it
(`scripts/check_code_comments.py`).

## Security reports

Do not publish vulnerability details in a public issue before coordinated disclosure. Follow `SECURITY.md`.

## Changes to the documentation alone

A pull request that touches nothing but `docs/`, `site/`, `release-notes/` and
the documents beside the README builds and tests no program. The `docs` job of
the `ci` workflow checks that links and anchors lead somewhere
(`python3 tools/check_docs.py`, which takes nothing between backticks for a
link), that the install lines name the pinned release,
and, if their pages are touched, that the lists of commands and clients are
lajush's own. It takes a minute or two. One other file is enough for the whole
run. After the merge `dev` is tested in full, as a release needs that.

## Build and test

The supported toolchain is Rust 1.99.0. Build with `cargo build --release`. A C compiler is needed too, for PCRE2 (`rg -P` and `grep -P`): on Windows the one in the Visual Studio Build Tools, which Rust's linker comes from. `.cargo/config.toml` has PCRE2 built from the source its crate carries, for a system's `libpcre2` may be older and would have to be there to run lajush; the `oracle` workflow builds ripgrep and GNU grep with the same.

The Linux programs that are published are static. To build and test the same: install `musl-tools` and Python 3, run `rustup target add x86_64-unknown-linux-musl` (or `aarch64-…`), and give cargo `--target x86_64-unknown-linux-musl`, or set `CARGO_BUILD_TARGET` to it; the program is then in `target/x86_64-unknown-linux-musl/release`. A plain `cargo build` makes one that uses the system's C library and starts more slowly.

Run the test suite with `cargo test --workspace --locked` and formatting checks
with `cargo fmt --check` before opening a pull request. Platform-specific
behaviour must be verified in continuous integration on the supported
operating systems; a local pass on one platform does not prove the other.

A test on Linux that starts a program and looks at its name or its arguments
starts it with `job::started`: `spawn` returns a moment before the process has
them, up to 11 ms on a busy machine. A process that the shell is about to turn
into a program has the shell's name for as long. So has a job that a command
starts with `&` when the reply comes, in bash too: `tests/mcp.rs` waits for it
with `all_there`. What other tests start holds
copies of this one's pipes for a moment, so a pipe may stay open a little after
its last writer has closed it.

A test that limits how long some work takes measures the processor time of its
own thread with `job::own_time_used`, not the time on the clock, which passes
for others too. A test that waits for a thread or a process it has just started
gives it a minute, not the few milliseconds that lajush itself would wait.
A script that is compared with bash has one answer in bash, on a busy machine
too: which of two jobs ends first is for the script to say, with a file that they
wait for.

What the GNU tools, jq, ripgrep and fd answer is recorded in `tests/oracle/`: a
question per line in `TOOL.probes`, the answers in `TOOL.json`. The `oracle`
workflow, started by hand on the branch, builds the tools and records; copy only
the files whose answers changed, and never edit one. A question that starts
programs at the same time must make them wait for each other, by a file as the
ones about `xargs -P` do, never for a time: on a slow machine the order changes.
