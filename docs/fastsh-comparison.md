# lajush and fastsh compared

Status: current for v0.0.12
Owner role: Documentation
Review date: 25 December 2026

[fastsh](https://github.com/QwinkleTee/fastsh) is a command runner and MCP server for Windows 10 and 11, written in Rust under the MIT licence. This page puts lajush v0.0.11 and fastsh 2.0.3, the newest release when it was written, side by side: the same commands, the same machine, the same protocol.

## At a glance

| | lajush | fastsh 2.0.3 |
|---|---|---|
| systems | Windows and Linux, x64 and arm64 | Windows, x64 and arm64 |
| language | bash, held against 9,576 recorded answers of bash 5.2 | commands that look like bash's or PowerShell's |
| whole pieces of work, best time | 20 of 20 | 0 of 20 |
| a new server and its first `echo` | 5.8 ms | 12 ms |
| `echo` of a server that runs | 0.17 ms | 0.73 ms |
| memory after the work | 16.4 MB | 19.8 MB |
| right after a file changed | 105 of 105 | 90 of 105 |
| processes left after the end | 0 | 0 |

## Whole pieces of work

[The run](https://github.com/UntaDotMy/lajush/actions/runs/51858319764) on GitHub's `windows-latest` runner on 25 December 2026, in milliseconds (median of 15 rounds):

| Work | lajush | fastsh 2.0.3 | times as fast |
|---|---:|---:|---:|
| search a repository, few hits | **0.95** | 1.5 | 1.6 |
| search a repository, count hits | **4.3** | 5.4 | 1.3 |
| files that hold a word | **1.2** | 2.1 | 1.8 |
| find files by name | **2.0** | 12 | 5.9 |
| list a folder | **0.67** | 1.9 | 2.9 |
| read part of a long file | **0.49** | 1.9 | 3.8 |
| read the end of a log | **0.45** | 1.3 | 2.9 |
| count errors in a log | **3.8** | 7.5 | 1.9 |
| most frequent path in a log | **31** | 91 | 2.9 |
| sum a column of a log | **30** | 113 | 3.7 |
| sort and count a log | **29** | 258 | 8.8 |
| compare two files | **0.64** | 1.8 | 2.8 |
| a loop in the shell | **1.2** | 3.5 | 2.9 |
| git status | **25** | 42 | 1.6 |
| git log | **19** | 36 | 1.8 |
| a job left in the background | **14** | 155 | 11 |
| long output | **4.3** | 128 | 30 |
| ten questions at once | **8.3** | 19 | 2.3 |
| ten commands at once | **221** | 604 | 2.7 |
| a new server's first search | **34** | 83 | 2.4 |

lajush ran with its answer cache off, so that every call did the work; fastsh with the cache that it keeps in memory. [The benchmark](benchmark.md) has the commands, the slowest and fastest round of each, and Git Bash and both PowerShells beside them.

## Small calls

The same run, in milliseconds (median):

| | lajush | fastsh 2.0.3 | times as fast |
|---|---:|---:|---:|
| a new server and its first `echo` | **5.8** | 12 | 2.1 |
| a new server and its first `head -5` | **5.9** | 12 | 2.1 |
| a new server and its first `grep -n` | **6.2** | 15 | 2.5 |
| `true` | **0.16** | 0.74 | 4.7 |
| `echo hello-agent` | **0.17** | 0.73 | 4.3 |
| `head -5 f300.txt` | **0.26** | 1.1 | 4.2 |
| `grep -n 'line 29' f300.txt` | **0.28** | 3.4 | 12 |
| 20 `echo` at once | **1.7** | 3.2 | 2.0 |
| `seq 1 100000` | **3.6** | 63 | 18 |

## Right after a change

A server that remembers files has to notice when one changes. In each row another program changed a file and the same search was asked for at once; the table counts the right answers.

| change | lajush | fastsh 2.0.3 |
|---|---:|---:|
| a file is written anew | 15 of 15 | 15 of 15 |
| a line is added to a file | 15 of 15 | 15 of 15 |
| a file is written anew and keeps its size and time | 15 of 15 | 15 of 15 |
| a new file | 15 of 15 | 15 of 15 |
| a file is deleted | 15 of 15 | 15 of 15 |
| a file is renamed and another takes its name | 15 of 15 | 15 of 15 |
| a program writes to the log that it has open | 15 of 15 | 0 of 15 |

An agent that waits for a line in a log which a server holds open sees it with lajush as soon as it is written.

## What a reply costs

46 commands with much to say (searches, whole files, listings, `git log`, a test run, a build) were asked for twice, and seven of them once more in one `run_batch`: lajush sent 375,813 bytes, fastsh 504,806. The first answers are longer with lajush (362,047 bytes against 256,743), as it sends up to 30,000 bytes whole and an agent need not ask for the rest; the second ones take 13,766 bytes against 248,063, as what the agent has already seen is not sent again ([run](https://github.com/UntaDotMy/lajush/actions/runs/51856243869)).

## How to repeat it

`tools/bench_rivals.py` times the pieces of work and `tools/bench_fastsh.py` the small calls; both take the path of a fastsh program with `--fastsh`. The `bench` workflow downloads the pinned release, checks its SHA-256 and runs both. The comparison of v0.0.8 with fastsh v1.4.3 stands in [the documents of v0.0.10](https://github.com/UntaDotMy/lajush/blob/v0.0.10/docs/fastsh-comparison.md).
