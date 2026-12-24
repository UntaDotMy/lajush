# Benchmark

Status: current for v0.0.11; the first table of small calls is the record of v0.0.1
Owner role: Documentation
Review date: 24 December 2026

## v0.0.11: whole pieces of work on Windows

[The run](https://github.com/UntaDotMy/lajush/actions/runs/51577488303) of `tools/bench_rivals.py` on 24 December 2026, on GitHub's `windows-latest` runner. The method is [below](#whole-pieces-of-work). Median (fastest–slowest) of 5 rounds in milliseconds, and the bytes of the answer.

| work | command | lajush | fastsh | bash | lajush, cache on | verdict |
|---|---|---:|---:|---:|---:|---|
| search a repository, few hits | `grep -rn needle_in_the_haystack src` | 35.89 (35.20–39.64), 1,113 B | 1.83 (1.74–2.13), 1,115 B | 274.59 (263.99–305.94), 1,094 B | 36.33 (35.54–41.35), 1,113 B | lost |
| search a repository, count hits | `grep -rn TODO src \| wc -l` | 36.69 (35.47–37.94), 24 B | 6.77 (6.54–6.99), 24 B | 290.17 (278.96–308.04), 5 B | 37.26 (36.98–37.84), 24 B | lost |
| files that hold a word | `grep -rl needle_in_the_haystack src \| sort` | 34.99 (34.58–37.69), 471 B | 2.61 (2.56–2.69), 471 B | 279.80 (275.93–304.30), 452 B | 35.38 (34.31–36.10), 471 B | lost |
| find files by name | `find . -name '*.rs' -path './src/*' \| wc -l` | 21.37 (21.13–29.93), 23 B | 16.05 (14.19–16.84), 24 B | 127.57 (125.85–136.72), 4 B | 21.51 (21.32–22.56), 23 B | lost |
| list a folder | `ls src \| wc -l` | 1.12 (0.76–1.24), 21 B | 2.44 (2.24–2.58), 22 B | 65.09 (64.61–70.86), 3 B | 1.09 (0.80–1.14), 21 B | won |
| read part of a long file | `sed -n '2490,2520p' long2.rs` | 0.75 (0.63–0.77), 1,329 B | 2.17 (2.15–2.20), 1,330 B | 43.52 (42.92–47.96), 1,311 B | 0.48 (0.44–0.58), 1,329 B | won |
| read the end of a log | `tail -n 20 access.log` | 0.56 (0.48–0.60), 1,665 B | 1.64 (1.56–1.66), 1,666 B | 42.01 (41.94–42.10), 1,647 B | 0.50 (0.43–0.56), 1,665 B | won |
| count errors in a log | `grep -c '" 500 ' access.log` | 3.74 (3.62–3.88), 23 B | 7.97 (6.28–9.09), 24 B | 70.37 (69.86–71.54), 5 B | 0.50 (0.42–0.56), 23 B | won |
| most frequent path in a log | `awk '{c[$7]++} END {for (k in c) print c[k], k}' access.log \| sort -rn \| head -n 1` | 36.38 (35.72–36.68), 37 B | 113.68 (113.13–115.89), 136 B | 147.92 (144.63–148.42), 18 B | 36.71 (35.57–39.78), 37 B | won |
| sum a column of a log | `awk '{s += $10} END {print s}' access.log` | 35.05 (34.89–35.09), 30 B | 143.39 (142.30–151.60), 32 B | 134.78 (133.90–137.50), 11 B | 35.82 (35.10–39.83), 30 B | won |
| sort and count a log | `cut -d' ' -f7 access.log \| sort \| uniq -c \| sort -rn \| head -n 1` | 46.12 (44.15–51.84), 40 B | 294.48 (286.02–306.99), 42 B | 423.90 (416.32–437.57), 21 B | 0.53 (0.52–0.66), 40 B | won |
| compare two files | `diff long2.rs long.rs && echo same` | 0.87 (0.80–0.93), 23 B | 2.03 (1.85–2.46), 24 B | 64.23 (63.03–70.19), 5 B | 0.94 (0.78–1.00), 23 B | won |
| a loop in the shell | `s=0; for i in $(seq 1 1000); do s=$((s + i)); done; echo $s` | 5.04 (4.74–7.06), 25 B | 4.47 (4.03–5.19), 26 B | 59.42 (56.29–66.74), 7 B | 5.32 (4.87–7.94), 25 B | behind |
| git status | `git status --short` | 44.96 (44.18–45.39), 30 B | 53.70 (53.62–54.87), 31 B | 69.45 (68.31–74.90), 11 B | 44.96 (44.07–47.63), 30 B | won |
| git log | `git log --oneline -n 5` | 42.05 (36.54–49.85), 40 B | 49.22 (45.61–56.30), 41 B | 60.44 (59.81–66.53), 21 B | 37.01 (36.63–44.79), 40 B | ahead |
| a job left in the background | `sleep 5 & echo done` | 103.01 (101.27–108.87), 60 B | 158.62 (154.24–165.57), 114 B | 5052.53 (5051.28–5066.99), 5 B | 104.85 (102.67–109.08), 60 B | won |
| long output | `seq 1 200000` | 8.65 (8.10–9.40), 8,170 B | 176.95 (172.39–178.41), 6,667 B | 52.11 (51.42–54.34), 1,288,895 B | 9.92 (8.79–13.67), 8,169 B | won |
| ten commands at once | `run_batch of 10 × `sleep 0.2`` | 235.93 (235.39–245.41), 526 B | 603.89 (603.80–604.13), 738 B | 2583.87 (2563.80–2589.05), 50 B | 244.67 (235.41–246.35), 526 B | won |
| a new server's first search | `grep -rn needle_in_the_haystack src` | 46.03 (45.43–48.66), 1,113 B | 90.75 (85.90–91.78), 1,114 B | 271.57 (264.09–282.46), 1,094 B | 47.00 (46.52–50.01), 1,113 B | won |

19 pieces of work: 13 won, 1 ahead, 1 behind, 4 lost. Memory after the work: lajush 29.2 MB in 2 process(es), fastsh 23.3 MB in 1 process(es). Processes left 7 s after the servers were closed: lajush 0, fastsh 0.

| change | lajush | fastsh | bash | lajush, cache on |
|---|---:|---:|---:|---:|
| a file is written anew | 5 of 5 | 5 of 5 | 5 of 5 | 5 of 5 |
| a line is added to a file | 5 of 5 | 5 of 5 | 5 of 5 | 5 of 5 |
| a file is written anew and keeps its size and time | 5 of 5 | 5 of 5 | 5 of 5 | 5 of 5 |
| a new file | 5 of 5 | 5 of 5 | 5 of 5 | 5 of 5 |
| a file is deleted | 5 of 5 | 5 of 5 | 5 of 5 | 5 of 5 |
| a file is renamed and another takes its name | 5 of 5 | 5 of 5 | 5 of 5 | 5 of 5 |
| a program writes to the log that it has open | 5 of 5 | 0 of 5 | 5 of 5 | 5 of 5 |

The rows that are lost are searches over many files: fastsh keeps the files in memory, up to 64 MB of them, and lajush reads them each time. The last table shows what that costs in right answers.

## v0.0.1: small calls

[Run 48611577046](https://github.com/UntaDotMy/lajush/actions/runs/48611577046) of [`bench.yml`](../.github/workflows/bench.yml) on 2026-12-10.
- **Machine:** GitHub-hosted `windows-latest` runner (image windows-2025-vs2026 20261207.335.1), commit 4ac3b86.
- **Contenders:**
  - lajush 0.0.1;
  - [fastsh](https://github.com/QwinkleTee/fastsh) v1.4.2, the release exe with its checksum checked;
  - PowerShell 7 (`pwsh`) and Windows PowerShell 5.1, each kept warm as one `-Command -` process;
  - without lajush: Git Bash (the runner's `C:\Program Files\Git\bin\bash.exe`, GNU bash 5.3.20) as `bash -c <command>`, and `pwsh -NoProfile -NonInteractive -Command <command>`, each a new process for every call.

| bash command | PowerShell command | lajush | fastsh | pwsh 7 | PowerShell 5.1 | Git Bash, new process | pwsh 7, new process | verdict |
|---|---|---|---|---|---|---|---|---|
| `true` | `$null` | 0.246 (0.242–0.284) | 0.301 (0.293–0.353) | 0.578 (0.566–0.915) | 1.463 (1.424–1.494) | 36.811 (36.628–42.778) | 275.421 (273.159–303.205) | won |
| `head -5 f300.txt` | `Get-Content f300.txt -TotalCount 5` | 0.354 (0.340–0.395) | 0.787 (0.748–0.814) | 1.461 (1.351–1.769) | 2.995 (2.677–3.192) | 54.628 (51.799–68.355) | 407.535 (367.543–431.942) | won |
| `cat f300.txt` | `Get-Content f300.txt` | 0.437 (0.407–0.470) | 0.893 (0.840–0.897) | 32.378 (31.680–33.214) | 42.028 (38.690–44.411) | 51.473 (49.087–54.855) | 443.826 (437.224–455.255) | won |
| `tail -5 f300.txt` | `Get-Content f300.txt -Tail 5` | 0.415 (0.395–0.459) | 0.857 (0.787–0.865) | 1.516 (1.349–1.703) | 2.946 (2.666–3.254) | 121.839 (56.052–462.725) | 432.550 (341.231–714.435) | won |
| `tail -5 big.txt` | `Get-Content big.txt -Tail 5` | 0.434 (0.399–0.458) | 0.837 (0.818–0.866) | 1.573 (1.499–1.889) | 3.103 (3.020–3.469) | 95.449 (52.800–362.654) | 419.615 (391.771–480.074) | won |
| `cat f300.txt \| tail -5` | `Get-Content f300.txt \| Select-Object -Last 5` | 0.633 (0.565–0.664) | 1.126 (0.965–1.223) | 2.259 (2.086–2.380) | 4.737 (4.429–4.823) | 72.975 (65.637–108.437) | 369.025 (360.409–444.767) | won |
| `cat big.txt \| tail -5` | `Get-Content big.txt \| Select-Object -Last 5` | 1.303 (1.233–1.372) | 6.764 (6.696–7.037) | 499.008 (371.468–663.842) | 627.262 (622.616–633.879) | 70.518 (69.824–72.850) | 1232.207 (1221.159–1249.684) | won |
| `tail -c 100 big.txt` | `Get-Content big.txt -Tail 9` | 0.369 (0.367–0.384) | 0.757 (0.742–0.820) | 1.620 (1.582–1.656) | 3.000 (2.980–3.052) | 43.235 (42.059–44.436) | 340.167 (339.156–346.167) | won |
| `tail -n 50000 big.txt \| grep -c 7` | `(Get-Content big.txt -Tail 50000 \| Select-String 7).Count` | 1.582 (1.564–1.637) | 3.363 (3.320–3.406) | 248.396 (231.949–260.510) | 456.857 (445.488–466.313) | 78.854 (77.469–80.456) | 874.823 (856.223–901.677) | won |
| `tail -n +100000 big.txt \| grep -c 7` | `(Get-Content big.txt \| Select-Object -Skip 99999 \| Select-String 7).Count` | 1.259 (1.240–1.292) | 7.754 (7.610–8.224) | 551.761 (393.918–714.215) | 669.212 (665.348–683.548) | 84.572 (79.445–94.365) | 1280.833 (1262.137–1287.336) | won |
| `grep -n 'line 29' f300.txt` | `Select-String 'line 29' f300.txt` | 0.400 (0.386–0.430) | 3.000 (2.955–3.095) | 2.685 (2.605–2.881) | 7.241 (7.027–8.541) | 56.439 (54.271–66.157) | 408.660 (400.541–418.737) | won |
| `grep -c . big.txt` | `(Select-String . big.txt).Count` | 4.232 (4.181–4.270) | 9.354 (8.856–9.473) | 195.560 (147.392–245.404) | 158.473 (155.347–204.080) | 57.402 (56.881–80.600) | 586.693 (581.978–663.571) | won |
| `grep -n 'line 1049' big.txt \| tail -1` | `Select-String 'line 1049' big.txt \| Select-Object -Last 1` | 0.772 (0.757–0.797) | 3.268 (3.204–3.672) | 11.372 (10.988–12.050) | 20.995 (20.001–21.318) | 71.446 (69.585–77.470) | 450.477 (424.136–453.112) | won |
| `wc -l big.txt` | `(Get-Content big.txt).Count` | 0.501 (0.489–0.559) | 0.968 (0.931–0.984) | 786.310 (688.928–847.923) | 851.074 (789.812–937.626) | 45.291 (43.949–45.527) | 1355.994 (1324.648–1431.672) | won |
| `wc big.txt` | `Get-Content big.txt \| Measure-Object -Line -Word -Character` | 0.577 (0.571–0.605) | 1.790 (1.766–1.849) | 707.339 (531.854–831.496) | 660.151 (650.354–675.084) | 61.220 (59.523–65.107) | 1234.596 (1213.814–1238.627) | won |
| `sed -n 5p f300.txt` | `(Get-Content f300.txt)[4]` | 0.376 (0.374–0.380) | 0.808 (0.801–0.814) | 1.583 (1.547–1.707) | 3.376 (3.311–3.510) | 43.075 (41.591–44.705) | 350.323 (342.423–355.941) | won |
| `ls` | `Get-ChildItem -Name` | 0.364 (0.360–0.370) | 0.463 (0.447–0.475) | 1.612 (1.592–1.680) | 2.246 (2.212–2.494) | 43.374 (42.250–44.857) | 340.628 (336.547–345.963) | won |
| `sort f300.txt \| head -3` | `Get-Content f300.txt \| Sort-Object \| Select-Object -First 3` | 0.612 (0.603–0.621) | 1.056 (1.050–1.084) | 2.479 (2.427–2.578) | 4.990 (4.968–5.121) | 66.977 (65.803–75.370) | 376.668 (372.920–382.194) | won |
| `cut -c1-6 f300.txt \| tail -1` | `(Get-Content f300.txt -Tail 1).Substring(0, 6)` | 0.566 (0.553–0.577) | 1.060 (1.035–1.104) | 1.032 (1.019–1.079) | 2.237 (2.207–2.253) | 68.224 (64.311–77.858) | 350.303 (348.038–358.128) | won |
| `cut -d' ' -f2 big.txt \| tail -1` | `Get-Content big.txt \| ForEach-Object { $_.Split(' ')[1] } \| Select-Object -Last 1` | 4.385 (4.322–4.423) | 31.820 (30.160–32.690) | 1652.120 (1489.188–1739.612) | 1238.731 (1227.932–1256.045) | 79.967 (78.668–81.989) | 1694.827 (1682.144–1726.798) | won |
| `uniq f300.txt \| wc -l` | `(Get-Content f300.txt \| Get-Unique).Count` | 0.546 (0.538–0.563) | 1.040 (1.027–1.069) | 1.943 (1.911–1.997) | 4.299 (4.217–4.405) | 69.234 (65.543–79.364) | 383.120 (377.947–390.385) | won |
| `uniq big.txt \| tail -1` | `Get-Content big.txt \| Get-Unique \| Select-Object -Last 1` | 3.660 (3.587–3.699) | 31.710 (30.933–32.316) | 1263.353 (1245.083–1271.769) | 959.891 (956.352–976.012) | 90.388 (89.748–92.459) | 1402.382 (1390.110–1408.070) | won |
| `tr a-z A-Z < f300.txt \| head -1` | `(Get-Content f300.txt -TotalCount 1).ToUpper()` | 0.507 (0.499–0.512) | 0.958 (0.940–1.084) | 1.019 (1.009–1.095) | 2.216 (2.214–2.342) | 68.885 (66.312–80.480) | 360.717 (353.411–372.458) | won |
| `find . -name '*.txt'` | `Get-ChildItem -Recurse -Filter *.txt -Name` | 0.418 (0.407–0.421) | 2.976 (2.954–3.229) | 2.216 (2.197–2.242) | 2.590 (2.560–2.663) | 57.075 (55.857–59.061) | 354.412 (346.918–355.727) | won |
| `awk 'BEGIN{}'` | `$null` | 0.356 (0.351–0.358) | 0.753 (0.737–0.760) | 0.572 (0.558–0.594) | 1.429 (1.424–1.464) | 44.714 (43.130–45.179) | 272.394 (267.717–276.792) | won |
| `awk 'END{print NR}' big.txt` | `(Get-Content big.txt).Count` | 12.594 (12.365–12.659) | 22.015 (21.889–22.162) | 832.448 (726.827–888.735) | 860.222 (831.668–886.828) | 53.479 (52.749–54.954) | 1410.612 (1385.710–1421.090) | won |
| `awk '{print $2}' f300.txt \| tail -1` | `(Get-Content f300.txt -Tail 1).Split(' ')[1]` | 0.843 (0.834–0.853) | 1.160 (1.148–1.215) | 1.047 (1.036–1.109) | 2.287 (2.254–2.389) | 75.603 (70.570–82.695) | 373.285 (366.659–385.068) | won |
| `awk '{s += length($0)} END {print s}' big.txt` | `(Get-Content big.txt \| Measure-Object -Property Length -Sum).Sum` | 30.128 (29.832–30.312) | 51.612 (51.214–52.090) | 992.435 (721.953–1122.454) | 1608.425 (1596.397–1630.844) | 63.667 (60.646–67.560) | 1604.664 (1582.255–1637.969) | won |

**How to read the table**
- **Times** are ms per call: lajush and fastsh over MCP, warm PowerShell over stdin with an end marker after each command, the new-process columns from starting the process to its exit. Each is the median of 7 rounds, with the fastest and slowest round in brackets. Each round's value is its median call.
- **Verdict:**
  - **won:** lajush's slowest round beats every other contender's fastest;
  - **lost:** lajush's fastest round is slower than some contender's slowest;
  - **undecided:** anything else.
- **Input files:** `f300.txt` holds 300 lines; `big.txt` holds 105,000 lines.
- **Shared runners vary.** Read the numbers as a comparison within this one run.
- **Tool time only.** The new-process columns time starting the process and running the command, nothing around it; none of these times include the agent's round trip.

**No row is lost in this run:** lajush wins all 28. `true` measures the cost of a call itself: 0.246 ms here, against fastsh v1.4.2's 0.301 ms, 36.8 ms for a new Git Bash process and 275 ms for a new `pwsh` process.

## Windows four-shell comparison method

The `bench` workflow builds lajush from the checked-out source, downloads
pinned fastsh v2.0.3 and verifies its SHA-256, and measures native Git
Bash and PowerShell 7 on the same GitHub Windows runner. Pull requests
touching the harness, workflow, landing page or product source run
warm/process-cold at n=100 per lane and command, batch at n=50 and
output at n=10. Manual dispatch runs warm/process-cold at n=1000, batch
at n=50 and output at n=20.

Warm means one persistent MCP server or shell per lane after an
unmeasured warm-up. Process-cold means a fresh process per sample; MCP
timing ends at the complete first response and excludes teardown, while
native timing ends at process exit. Lanes rotate in counterbalanced
batches. Failures are counted and never replaced; percentiles are
nearest-rank over successful samples, with scheduled, attempted and
failure counts beside them.

Batch sends 20 unique echo results: one MCP `run_batch` call for lajush
and fastsh, and 20 sequential warm-shell calls for Git Bash and
PowerShell. Output runs `seq 1 100000` (`1..100000` in PowerShell) and
measures returned text after timing. MCP servers may cap returned text;
native shells return full stdout. Returned bytes divided by four is a
token-size proxy, not a provider tokenizer count. The artifact records
source SHA, start/finish UTC, versions, platform, method, raw samples
and summary. The source SHA is read from the checked-out Git `HEAD`, so a
PR run can correctly identify the tested merge commit instead of its head branch.

## Whole pieces of work

The same workflow then runs `tools/bench_rivals.py`: what agents give a shell
in practice, not what a small call costs. On a made-up repository of 2,000
files, a log of 200,000 lines and two long source files it searches, lists,
reads a part, counts and sums, compares files, asks git, leaves a job in the
background, prints a long output, sends ten commands at once and takes the
first answer of a new server.

- **Lanes:** lajush with its answer cache off, so that every call does the
  work; fastsh's MCP server as it comes, with the cache it keeps in memory;
  Git Bash, a process a call. lajush with its cache on is shown beside them
  and counts for nothing.
- **Right answers only.** The script knows each answer, for it made the
  files. A lane that answers wrongly is marked so and cannot win the row.
- **won** means that lajush's slowest round beats every rival's fastest,
  **lost** that its fastest round is slower than some rival's slowest;
  **ahead** and **behind** go by the median where the rounds overlap.
- **Right after a change.** Another program writes a file anew, adds a line to
  it, replaces it and keeps its size and time, makes, deletes or renames one,
  or writes to a log that it has open; the search made at once after must see
  it. A server that answers from memory without looking gives the old text. The
  table says how many answers of each lane were right.
- The memory in use after the work and the processes left after the servers
  were closed are written below the table.

It also runs on Linux, without fastsh, which has no Linux build:
`python3 tools/bench_rivals.py --lajush target/release/lajush`.

## The built-in jq

`tools/bench_jq.py` times the built-in `jq` against native builds of jq on
inputs it makes itself: `big.json` (20,000 objects in one array, indented,
2.9 MB), `lines.json` (80,000 objects, one a line) and `huge.json` (20 such
arrays). Every sample is a new process: `lajush run --cap 0 "jq …"` against
the native program itself, with output to a file. The programs take turns,
and the run stops if an answer differs, so each row is the same output to
the byte. Run it with
`python3 tools/bench_jq.py target/release/lajush "jq 1.8.1=PATH" --rounds 15`.

Medians of 15 rounds on 22 December 2026, on a shared 4-core Xeon at
2.1 GHz (Linux x86_64), against the static builds of jq 1.8.1 and 1.7.1
that jq's project gives out. lajush was built with thin LTO, not with the
settings of a release:

| `jq` … | lajush, ms | jq 1.8.1, ms | jq 1.7.1, ms |
|---|---:|---:|---:|
| `-n 1` | 5.2 | 2.7 | 3.4 |
| `length big.json` | 64.0 | 124.2 | 163.7 |
| `-c . big.json` | 88.6 | 137.6 | 161.0 |
| `. big.json` | 84.1 | 166.4 | 220.8 |
| `-c . lines.json` | 142.5 | 344.2 | 412.1 |
| `-c '.[]' big.json` | 72.5 | 155.8 | 194.5 |
| `-c 'map(select(.id > 5))\|length' big.json` | 78.4 | 145.1 | 186.8 |
| `-c 'group_by(.tags[1])\|length' big.json` | 89.0 | 170.7 | 203.5 |
| `-c --stream . big.json` | 166.8 | 458.9 | 432.2 |
| `-r '.[]\|.name\|ascii_downcase\|test("9+")' big.json` | 69.4 | 383.5 | 450.3 |
| `-n 'reduce range(1000000) as $i (0; . + $i)'` | 62.0 | 329.7 | 421.0 |
| `-n '[range(300000)]\|sort\|length'` | 17.9 | 174.4 | 230.7 |
| `-c '.[0]' huge.json` | 872.5 | 1513.7 | 1464.1 |

`-n 1` is all process start: a new `lajush run` starts a whole shell for
it, which costs about 2.5 ms more than native jq. An agent calls the
running MCP server instead, where `jq -n 1` took 0.32 ms and
`echo … | jq .a` 0.66 ms (medians of 60 calls), against 5.8 ms for a new
`bash -c` with native jq. Reading 2,000,000 lines of JSON (142 MB) for
one field took 2.2 s and 12 MiB of memory at its peak, against 5.1 s and
2.4 MiB for jq 1.8.1; before this engine it took 15.9 s and 3.1 GiB.

These are one machine's figures. They say how the programs compare on these
filters, not what another machine or filter gives.

## Linux benchmark gate

The `bench-linux` workflow runs on every push and pull request to
`dev` and on demand. It builds the release binary on an Ubuntu runner,
runs the GNU differential test (`tools/differential_gnu.py`: the
built-in `grep`, `jq`, `rg` and `awk` against the native tools where
installed, comparing status, stdout and stderr), then measures with
`tools/bench_linux.py`:

- cold CLI: `lajush run true`, `lajush run echo hello` and an `awk`
  sum over 2,000 lines, each a new process, against `bash -c` with
  the same command (native `awk` for the awk lane). Each cold pair alternates
  which tool goes first. Both must exit zero, produce no stderr and return the
  exact fixture stdout: empty for `true`, `hello` plus LF for echo, or the sum
  2001000 plus LF for awk. Validation is outside the timer; a mismatch aborts
  the gate instead of being scored as fast;
- fault injection: timeout and background containment (no late
  marker file), a bad configuration value, a broken output pipe,
  mixed `run_batch` statuses, a `--after` dependency that must not
  run, and the awk sum matching native output;
- startup trace: median stage offsets from `main` over traced cold
  `true` runs (`LAJUSH_STARTUP_TRACE=1`), reported as evidence for
  where cold time goes; only missing stages fail the gate;
- MCP warm: `true` and `echo hello` through one resident MCP server;
- `run_batch` with 20 `echo x` commands over MCP and over the CLI,
  against 20 sequential `bash -c` processes;
- resident memory of the idle MCP server and the largest cold child;
- reply bytes for `seq 1 100000` over MCP and the CLI against native
  bash (a token proxy of bytes/4 is reported alongside).

Method and limits: five rounds per lane, samples interleaved between
lajush and native within each round so both share runner load; the
reported p50 is the median of the per-round medians and p95 covers all
samples. Shared runners are noisy, so the gate thresholds are regression
tripwires set from measured runner figures, not precise speed
claims. Cold CLI is gated on absolute overhead (at most native bash
plus 4 ms and at most 10 ms) rather than a ratio, because native
bash is about 1 ms on the runner and a ratio flips on denominator
noise: the first measured gate run was 3.595 ms against 1.127 ms
native, a 3.19x ratio for 2.47 ms of overhead. MCP warm `true` and
`echo hello` are gated at 2 ms and warm `true` must beat a cold
native bash; `run_batch` CLI is gated at 3 ms per command; the awk lane is
gated at native plus 6 ms and at most 20 ms; every fault check
must pass; idle MCP
RSS at 32 MiB; the `seq 1 100000` MCP reply at 8192 bytes. p95 is
reported, not gated. A passing gate therefore means "no material
regression on this runner", not a precise speed claim; the raw samples summary
(`bench-linux.json`) and table (`bench-linux.md`) are uploaded as the
`bench-linux` artifact and written to the run summary.

On Linux the warm MCP path is the default fast path for agents; the
cold CLI pays a fresh process per command (roughly 3 ms more than a
new native bash for small commands in local measurement). See
[MCP reference](mcp.md) for the measured figures and their limits.
