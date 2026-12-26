# Benchmark

Status: current for v0.0.13
Owner role: Documentation
Review date: 25 December 2026

## v0.0.11: whole pieces of work on Windows

[The run](https://github.com/UntaDotMy/lajush/actions/runs/51858319764) of `tools/bench_rivals.py` on 25 December 2026, on GitHub's `windows-latest` runner: lajush against fastsh 2.0.3, Git Bash (GNU bash 5.3.20), PowerShell 7.6.11 and Windows PowerShell 5.1.26100.34029. The method is [below](#whole-pieces-of-work). Median (fastest–slowest) of 15 rounds in milliseconds, and the bytes of the answer.

| work | command | lajush | fastsh | bash | PowerShell 7 | PowerShell 5.1 | lajush, cache on | verdict |
|---|---|---:|---:|---:|---:|---:|---:|---|
| search a repository, few hits | `grep -rn needle_in_the_haystack src` | 0.95 (0.85–1.51), 1,113 B | 1.48 (1.40–4.15), 1,115 B | 178.52 (174.68–209.49), 1,094 B | 108.69 (105.44–251.29), 2,228 B | 269.43 (263.43–332.98), 2,228 B | 1.13 (1.07–1.42), 1,113 B | ahead |
| search a repository, count hits | `grep -rn TODO src \| wc -l` | 4.26 (4.08–5.60), 23 B | 5.40 (5.20–7.03), 25 B | 193.00 (186.82–201.72), 5 B | 114.03 (112.39–125.73), 5 B | 267.12 (263.17–281.64), 5 B | 4.43 (4.28–11.28), 23 B | ahead |
| files that hold a word | `grep -rl needle_in_the_haystack src \| sort` | 1.16 (1.07–1.41), 470 B | 2.07 (1.99–2.20), 471 B | 182.34 (180.81–260.66), 452 B | 105.06 (102.28–111.02), 1,586 B | 262.65 (260.37–287.13), 1,586 B | 1.40 (1.37–1.47), 470 B | won |
| find files by name | `find . -name '*.rs' -path './src/*' \| wc -l` | 1.96 (1.82–2.19), 23 B | 11.51 (10.49–13.16), 24 B | 89.28 (88.28–109.60), 4 B | 10.59 (9.95–12.44), 4 B | 25.50 (24.64–26.14), 4 B | 2.05 (1.81–2.14), 23 B | won |
| list a folder | `ls src \| wc -l` | 0.67 (0.45–0.84), 21 B | 1.93 (1.65–1.98), 22 B | 50.70 (49.21–61.64), 3 B | 2.12 (1.74–2.23), 3 B | 2.97 (2.37–3.24), 3 B | 0.82 (0.55–0.92), 21 B | won |
| read part of a long file | `sed -n '2490,2520p' long2.rs` | 0.49 (0.44–0.62), 1,329 B | 1.86 (1.81–2.31), 1,330 B | 35.13 (34.39–188.93), 1,311 B | 9.69 (8.41–12.78), 1,311 B | 16.17 (14.87–23.43), 1,311 B | 0.42 (0.39–0.48), 1,329 B | won |
| read the end of a log | `tail -n 20 access.log` | 0.45 (0.33–0.53), 1,665 B | 1.30 (1.17–1.41), 1,666 B | 33.51 (32.59–46.10), 1,647 B | 2.27 (1.92–2.56), 1,647 B | 3.25 (2.82–3.88), 1,647 B | 0.39 (0.29–0.44), 1,665 B | won |
| count errors in a log | `grep -c '" 500 ' access.log` | 3.83 (3.37–4.42), 23 B | 7.45 (5.84–7.98), 24 B | 56.58 (55.83–79.03), 5 B | 45.33 (44.39–51.83), 5 B | 120.66 (118.56–132.18), 5 B | 0.46 (0.44–0.50), 23 B | won |
| most frequent path in a log | `awk '{c[$7]++} END {for (k in c) print c[k], k}' access.log \| sort -rn \| head -n 1` | 30.76 (30.59–34.53), 37 B | 90.63 (89.84–133.32), 136 B | 114.01 (112.65–115.91), 18 B | 204.43 (201.22–243.93), 18 B | 396.58 (390.64–401.54), 18 B | 31.14 (30.66–31.79), 37 B | won |
| sum a column of a log | `awk '{s += $10} END {print s}' access.log` | 30.32 (29.94–32.69), 30 B | 113.29 (110.66–122.14), 32 B | 104.83 (104.01–131.80), 11 B | 274.85 (271.17–286.81), 11 B | 389.70 (384.58–414.33), 11 B | 30.69 (30.49–41.70), 30 B | won |
| sort and count a log | `cut -d' ' -f7 access.log \| sort \| uniq -c \| sort -rn \| head -n 1` | 29.39 (28.96–33.60), 40 B | 257.90 (251.39–269.41), 42 B | 360.78 (351.06–587.64), 21 B | 1328.89 (1298.14–1390.54), 18 B | 1160.69 (1149.10–1183.23), 18 B | 0.49 (0.43–0.51), 40 B | won |
| compare two files | `diff long2.rs long.rs && echo same` | 0.64 (0.60–0.89), 23 B | 1.77 (1.72–2.47), 24 B | 50.40 (49.46–176.79), 5 B | 35.35 (30.06–54.66), 5 B | 42.34 (38.16–82.83), 5 B | 0.95 (0.89–1.09), 23 B | won |
| a loop in the shell | `s=0; for i in $(seq 1 1000); do s=$((s + i)); done; echo $s` | 1.22 (0.94–1.40), 25 B | 3.51 (3.26–3.68), 26 B | 44.76 (43.99–62.76), 7 B | 2.08 (1.60–6.39), 7 B | 3.21 (2.68–4.25), 7 B | 1.37 (1.18–1.63), 25 B | won |
| git status | `git status --short` | 25.27 (24.99–44.23), 30 B | 41.69 (41.24–43.23), 31 B | 53.80 (52.43–113.73), 11 B | 35.11 (34.17–339.28), 11 B | 36.40 (35.41–47.98), 11 B | 25.59 (24.78–31.12), 30 B | ahead |
| git log | `git log --oneline -n 5` | 19.41 (19.09–19.95), 40 B | 35.65 (35.39–42.76), 41 B | 47.37 (46.73–65.44), 21 B | 29.25 (28.60–36.74), 21 B | 29.98 (29.48–31.64), 21 B | 19.64 (19.36–75.05), 40 B | won |
| a job left in the background | `sleep 5 & echo done` | 13.94 (4.28–16.81), 58 B | 155.11 (153.22–159.82), 114 B | 5041.66 (5039.89–5082.19), 5 B | 143.13 (137.99–155.69), 5 B | 95.85 (77.94–106.32), 5 B | 12.43 (3.35–19.46), 59 B | won |
| long output | `seq 1 200000` | 4.33 (4.16–6.47), 6,167 B | 127.82 (126.51–154.50), 6,667 B | 41.04 (40.40–171.49), 1,288,895 B | 9393.51 (9344.16–9448.74), 1,288,895 B | 9679.14 (9587.30–9787.12), 1,288,895 B | 5.55 (5.20–7.39), 6,168 B | won |
| ten questions at once | `run_batch of ten rows above: searches, a list, parts of files, counts, a loop` | 8.35 (7.72–15.67), 5,046 B | 19.44 (17.41–23.89), 5,244 B | 918.08 (897.67–1006.49), 4,533 B | 444.41 (431.81–475.04), 6,801 B | 1063.05 (1030.94–1104.89), 6,801 B | 6.52 (6.27–15.20), 5,046 B | won |
| ten commands at once | `run_batch of 10 × `sleep 0.2`` | 220.72 (213.99–223.58), 526 B | 603.58 (603.35–603.94), 738 B | 2459.27 (2432.94–2684.26), 50 B | 2057.09 (2043.52–2084.16), 50 B | 2059.69 (2046.57–2086.23), 50 B | 217.81 (212.63–224.57), 526 B | won |
| a new server's first search | `grep -rn needle_in_the_haystack src` | 34.07 (30.18–43.84), 1,113 B | 82.92 (75.81–96.67), 1,114 B | 193.94 (179.30–228.31), 1,094 B | 529.31 (515.19–541.39), 2,228 B | 570.21 (554.66–606.77), 2,228 B | 34.76 (29.72–50.31), 1,113 B | won |

20 pieces of work: 17 won, 3 ahead. Memory after the work: lajush 16.4 MB in one process, lajush, cache on 16.4 MB in one process, fastsh 19.8 MB in one process. Processes left 7 s after the servers were closed: lajush 0, fastsh 0.

| change | lajush | fastsh | bash | lajush, cache on |
|---|---:|---:|---:|---:|
| a file is written anew | 15 of 15 | 15 of 15 | 15 of 15 | 15 of 15 |
| a line is added to a file | 15 of 15 | 15 of 15 | 15 of 15 | 15 of 15 |
| a file is written anew and keeps its size and time | 15 of 15 | 15 of 15 | 15 of 15 | 15 of 15 |
| a new file | 15 of 15 | 15 of 15 | 15 of 15 | 15 of 15 |
| a file is deleted | 15 of 15 | 15 of 15 | 15 of 15 | 15 of 15 |
| a file is renamed and another takes its name | 15 of 15 | 15 of 15 | 15 of 15 | 15 of 15 |
| a program writes to the log that it has open | 15 of 15 | 0 of 15 | 15 of 15 | 15 of 15 |

## v0.0.11: whole pieces of work on Linux

[The same script](https://github.com/UntaDotMy/lajush/actions/runs/51858329869) on GitHub's `ubuntu-latest` runner, against bash with the native programs and against PowerShell 7. Median (fastest–slowest) of 7 rounds in milliseconds, and the bytes of the answer.

| work | command | lajush | bash | PowerShell 7 | lajush, cache on | verdict |
|---|---|---:|---:|---:|---:|---|
| search a repository, few hits | `grep -rn needle_in_the_haystack src` | 5.31 (4.90–7.83), 1,110 B | 18.27 (18.03–19.47), 1,094 B | 107.72 (99.43–120.03), 1,598 B | 7.62 (5.22–8.55), 1,110 B | won |
| search a repository, count hits | `grep -rn TODO src \| wc -l` | 5.80 (5.55–6.08), 21 B | 17.67 (17.02–18.39), 5 B | 110.73 (109.78–116.22), 5 B | 6.13 (5.58–7.91), 21 B | won |
| files that hold a word | `grep -rl needle_in_the_haystack src \| sort` | 5.91 (5.35–8.60), 468 B | 17.09 (16.78–18.01), 452 B | 111.78 (103.37–117.42), 956 B | 5.83 (5.70–8.79), 468 B | won |
| find files by name | `find . -name '*.rs' -path './src/*' \| wc -l` | 2.52 (2.33–3.68), 20 B | 9.17 (8.52–18.56), 4 B | 19.82 (18.24–27.12), 4 B | 2.75 (2.53–2.91), 20 B | won |
| list a folder | `ls src \| wc -l` | 0.28 (0.26–0.43), 19 B | 4.79 (4.38–5.11), 3 B | 2.88 (2.28–3.02), 3 B | 0.47 (0.32–0.60), 19 B | won |
| read part of a long file | `sed -n '2490,2520p' long2.rs` | 0.35 (0.19–0.69), 1,327 B | 3.19 (3.09–5.83), 1,311 B | 20.11 (17.02–34.63), 1,311 B | 0.22 (0.17–0.67), 1,327 B | won |
| read the end of a log | `tail -n 20 access.log` | 0.17 (0.14–0.24), 1,663 B | 3.74 (3.63–4.14), 1,647 B | 1.85 (1.70–2.11), 1,647 B | 0.12 (0.09–0.16), 1,663 B | won |
| count errors in a log | `grep -c '" 500 ' access.log` | 1.75 (1.60–1.81), 21 B | 13.54 (13.00–14.01), 5 B | 55.33 (52.75–116.52), 5 B | 0.19 (0.13–0.20), 21 B | won |
| most frequent path in a log | `awk '{c[$7]++} END {for (k in c) print c[k], k}' access.log \| sort -rn \| head -n 1` | 19.27 (18.75–19.79), 35 B | 40.27 (39.73–53.76), 18 B | 237.07 (146.13–262.79), 18 B | 19.28 (19.12–21.80), 35 B | won |
| sum a column of a log | `awk '{s += $10} END {print s}' access.log` | 20.46 (19.83–23.74), 28 B | 42.60 (41.35–44.49), 11 B | 167.74 (162.61–289.23), 11 B | 20.25 (19.79–20.86), 28 B | won |
| sort and count a log | `cut -d' ' -f7 access.log \| sort \| uniq -c \| sort -rn \| head -n 1` | 25.43 (23.90–27.88), 38 B | 43.96 (42.26–53.14), 21 B | 1269.37 (1157.32–1358.77), 18 B | 0.21 (0.19–0.23), 38 B | won |
| compare two files | `diff long2.rs long.rs && echo same` | 0.24 (0.15–0.43), 21 B | 3.15 (2.54–3.36), 5 B | 32.28 (27.64–50.72), 5 B | 0.45 (0.27–0.49), 21 B | won |
| a loop in the shell | `s=0; for i in $(seq 1 1000); do s=$((s + i)); done; echo $s` | 0.62 (0.59–0.79), 23 B | 5.22 (5.09–5.66), 7 B | 1.64 (1.16–5.82), 7 B | 0.79 (0.70–1.00), 23 B | won |
| git status | `git status --short` | 5.12 (4.62–6.76), 27 B | 5.78 (5.58–6.86), 11 B | 13.37 (12.85–13.85), 11 B | 5.25 (4.88–6.07), 27 B | ahead |
| git log | `git log --oneline -n 5` | 1.83 (1.67–2.05), 37 B | 2.69 (2.55–2.90), 21 B | 10.20 (10.02–10.73), 21 B | 2.06 (1.76–2.28), 37 B | won |
| a job left in the background | `sleep 5 & echo done` | 2.36 (0.88–6.42), 54 B | 5005.00 (5003.56–5007.71), 5 B | 3.57 (3.15–16.67), 5 B | 1.98 (1.01–5.21), 54 B | ahead |
| long output | `seq 1 200000` | 2.69 (2.49–2.91), 6,135 B | 6.04 (5.18–6.28), 1,288,895 B | 1080.73 (1041.39–1102.11), 1,288,895 B | 4.06 (3.84–4.23), 6,135 B | won |
| ten questions at once | `run_batch of ten rows above: searches, a list, parts of files, counts, a loop` | 17.19 (15.84–23.50), 5,044 B | 86.61 (83.18–91.65), 4,533 B | 270.39 (262.31–291.19), 5,541 B | 17.23 (15.72–18.86), 5,044 B | won |
| ten commands at once | `run_batch of 10 × `sleep 0.2`` | 216.46 (216.01–217.65), 524 B | 2044.61 (2044.26–2044.96), 50 B | 2010.80 (2010.34–2011.89), 50 B | 216.40 (215.68–217.41), 524 B | won |
| a new server's first search | `grep -rn needle_in_the_haystack src` | 6.72 (6.18–7.05), 1,110 B | 18.43 (18.12–20.57), 1,094 B | 339.66 (331.19–388.33), 1,598 B | 6.95 (6.44–7.76), 1,110 B | won |

20 pieces of work: 18 won, 2 ahead. Memory after the work: lajush 27.2 MB in 2 processes, lajush, cache on 26.4 MB in 2 processes. Processes left 7 s after the servers were closed: lajush 0.

| change | lajush | bash | lajush, cache on |
|---|---:|---:|---:|
| a file is written anew | 7 of 7 | 7 of 7 | 7 of 7 |
| a line is added to a file | 7 of 7 | 7 of 7 | 7 of 7 |
| a file is written anew and keeps its size and time | 7 of 7 | 7 of 7 | 7 of 7 |
| a new file | 7 of 7 | 7 of 7 | 7 of 7 |
| a file is deleted | 7 of 7 | 7 of 7 | 7 of 7 |
| a file is renamed and another takes its name | 7 of 7 | 7 of 7 | 7 of 7 |
| a program writes to the log that it has open | 7 of 7 | 7 of 7 | 7 of 7 |

## v0.0.13 against v0.0.12 and the native programs

As in the next section, in two runs of 9 rounds with the versions changing places, on 4 cores of a Xeon at 2.3 GHz with Ubuntu 24.04, a faster machine than there: compare the columns of one table, not two tables. v0.0.13 is as fast as v0.0.12 in these commands.

| | lajush 0.0.13 | lajush 0.0.12 | native |
|---|---:|---:|---:|
| `grep -rn needle src` | **3.5** | 3.6 | 12 |
| `grep -rn TODO src` | **3.9** | 3.8 | 11 |
| `find /usr/share -name '*.txt'` | **7.7** | 7.8 | 23 |
| `du -sh /usr/lib` | **5.5** | 5.6 | 17 |
| `ls -lR src` | **3.5** | 3.6 | 7.1 |
| `wc -l src/*/*` | **8.1** | 8.1 | 18 |
| `sort -n`, 400,000 lines | **19** | 19 | 59 |
| `sort`, a log of 13 MB | **25** | 25 | 54 |
| `awk '{c[$7]++}'`, 200,000 lines | **23** | 23 | 38 |
| `sed 's/GET/PUT/'`, 200,000 lines | **12** | 13 | 84 |
| `cut -d' ' -f7 \| sort \| uniq -c` | **27** | 27 | 65 |
| `jq -c .`, 1.2 MB | **12** | 12 | 42 |
| `sha256sum`, 20 MB | **12** | 12 | 15 |
| `gzip -c`, 16 MB | **67** | 69 | 240 |
| `tar czf`, 2,000 files | **143** | 142 | 504 |
| `xz -1 -c`, 13 MB | **136** | 139 | 395 |
| a loop of 200,000 steps | **72** | 72 | 330 |
| `while read`, 20,000 lines | **62** | 62 | 269 |
| `xargs -n1 basename`, 1,000 names | **5.7** | 5.6 | 1,005 |
| 200 `$(expr …)` | **13** | 13 | 253 |
| 300 programs started one by one | **278** | 274 | 284 |
| 500 jobs with `&` and `wait` | **26** | 27 | 48 |

What v0.0.13 mends, asked of a running server, in milliseconds:

| Command | v0.0.12 | v0.0.13 |
|---|---:|---:|
| `sort <(/bin/echo b) <(/bin/echo a)` | timed out | 3.1 |
| `grep -c a <(/bin/echo a)` | timed out | 1.4 |
| `. <(/bin/echo echo hi)` | timed out | 1.8 |
| `coproc C { /bin/echo a; }; cat <&${C[0]}` | timed out | 1.7 |
| `seq 300000 > >(/bin/true)` | timed out | 1.6 |
| `mapfile a < <(/bin/echo a)` | 20.4 | 1.4 |

A second thread that sees programs end costs a command with programs as jobs 0.03 to 0.06 ms: eight of them and `wait` took 3.06 ms in place of 3.00 (medians of 400, the second of three runs).

## v0.0.12 against v0.0.11 and the native programs

As in the next section, on the same machine, in two runs of 9 rounds: for the second the two versions changed places, as whichever server is asked first is up to a tenth slower in small commands. Each number is the mean of the medians of both runs, in milliseconds. v0.0.12 changes nothing that these commands run through, and is as fast as v0.0.11.

| | lajush 0.0.12 | lajush 0.0.11 | native |
|---|---:|---:|---:|
| `grep -rn needle src` | **6.0** | 6.1 | 18 |
| `grep -rn TODO src` | **6.7** | 6.8 | 16 |
| `find /usr/share -name '*.txt'` | **12** | 12 | 34 |
| `du -sh /usr/lib` | **12** | 12 | 33 |
| `ls -lR src` | **5.6** | 5.9 | 11 |
| `wc -l src/*/*` | **16** | 15 | 31 |
| `sort -n`, 400,000 lines | **29** | 28 | 82 |
| `sort`, a log of 13 MB | **44** | 43 | 84 |
| `awk '{c[$7]++}'`, 200,000 lines | **32** | 32 | 44 |
| `sed 's/GET/PUT/'`, 200,000 lines | **16** | 16 | 102 |
| `cut -d' ' -f7 \| sort \| uniq -c` | **37** | 37 | 82 |
| `jq -c .`, 1.2 MB | **16** | 17 | 51 |
| `sha256sum`, 20 MB | **16** | 16 | 18 |
| `gzip -c`, 16 MB | **85** | 83 | 275 |
| `tar czf`, 2,000 files | **177** | 186 | 570 |
| `xz -1 -c`, 13 MB | **208** | 214 | 577 |
| a loop of 200,000 steps ¹ | **84** | 92 | 353 |
| `while read`, 20,000 lines | **69** | 68 | 286 |
| `xargs -n1 basename`, 1,000 names | **6.2** | 6.5 | 1,306 |
| 200 `$(expr …)` | **16** | 16 | 310 |
| 300 programs started one by one | **342** | 342 | 350 |
| 500 jobs with `&` and `wait` | **34** | 35 | 60 |

¹ The median over 12 servers of each version, 9 rounds each: one server takes 71 to 109 ms for it, whichever version it is.

## v0.0.11 against v0.0.10 and the native programs

Each command was given to the running MCP server of both versions, with the answer cache off, and to a new `bash -c` with the programs of Ubuntu 24.04 (GNU coreutils 9.4, grep 3.11, findutils 4.9.0, mawk 1.3.4, jq 1.7.1, xz 5.4.5). They took turns; medians of 9 rounds in milliseconds on 4 cores of a Xeon at 2.1 GHz.

| | lajush 0.0.11 | lajush 0.0.10 | native |
|---|---:|---:|---:|
| `grep -rn needle src` | **5.9** | 14 | 19 |
| `grep -rn TODO src` | **6.4** | 30 | 17 |
| `find /usr/share -name '*.txt'` | **13** | 74 | 32 |
| `du -sh /usr/lib` | **12** | 56 | 33 |
| `ls -lR src` | **6.1** | 17 | 11 |
| `wc -l src/*/*` | **16** | 48 | 33 |
| `sort -n`, 400,000 lines | **27** | 201 | 77 |
| `sort`, a log of 13 MB | **41** | 64 | 79 |
| `awk '{c[$7]++}'`, 200,000 lines | **28** | 55 | 46 |
| `sed 's/GET/PUT/'`, 200,000 lines | **15** | 32 | 96 |
| `cut -d' ' -f7 \| sort \| uniq -c` | **34** | 42 | 79 |
| `jq -c .`, 1.2 MB | **16** | 49 | 48 |
| `sha256sum`, 20 MB | **16** | 23 | 19 |
| `gzip -c`, 16 MB | **76** | 404 | 285 |
| `tar czf`, 2,000 files | **169** | 722 | 596 |
| `xz -1 -c`, 13 MB | **172** | 485 | 534 |
| a loop of 200,000 steps | **85** | 576 | 407 |
| `while read`, 20,000 lines | **76** | 452 | 320 |
| `xargs -n1 basename`, 1,000 names | **6.8** | 58 | 1,181 |
| 200 `$(expr …)` | **16** | 1,148 | 295 |
| 300 programs started one by one | **301** | 1,118 | 320 |
| 500 jobs with `&` and `wait` | **33** | 124 | 62 |

## v0.0.11: small calls

[The same Windows run](https://github.com/UntaDotMy/lajush/actions/runs/51858319764), `tools/bench_fastsh.py`: what a call costs that has next to nothing to do. Medians in milliseconds of 1,000 calls each (50 for the batch, 20 for the last row).

| | lajush, a server | fastsh 2.0.3, a server | lajush, an open `bash` | Git Bash, open | PowerShell 7, open | PowerShell 5.1, open |
|---|---:|---:|---:|---:|---:|---:|
| a new server and its first `echo` | 5.8 | 12 | 7.6 | 27 | 269 | 187 |
| a new server and its first `head -5` | 5.9 | 12 | 7.7 | 33 | 268 | 185 |
| a new server and its first `grep -n` | 6.2 | 15 | 7.9 | 40 | 279 | 193 |
| `true` | 0.16 | 0.74 | 0.07 | 0.11 | 0.87 | 1.2 |
| `echo hello-agent` | 0.17 | 0.73 | 0.09 | 0.14 | 0.65 | 1.4 |
| `head -5 f300.txt` | 0.26 | 1.1 | 0.17 | 15 | 1.1 | 2.1 |
| `grep -n 'line 29' f300.txt` | 0.28 | 3.4 | 0.18 | 21 | 1.6 | 2.7 |
| 20 `echo` at once | 1.7 | 3.2 | 2.1 | 5.8 | 19 | 36 |
| `seq 1 100000` | 3.6 | 63 | 22 | 45 | 4,699 | 4,777 |

A server answers over MCP: it takes a request, runs it in a fresh shell and sends a reply with its status. An open shell reads one line after another from a pipe and keeps its variables. lajush can be used either way, so each way stands beside those of its kind: lajush's server beside fastsh's, and lajush as `bash` beside the shells kept open.

### 28 small commands

`cargo bench --bench calls`, in the same run: milliseconds per call, the median of 7 rounds with the fastest and slowest round in brackets; each round's value is its median call. lajush's cache and its notes are off but in the last column but one, which the verdict leaves out. `f300.txt` holds 300 lines, `big.txt` 105,000. The new-process columns run from the start of a process to its exit.

| bash command | PowerShell command | lajush | fastsh | pwsh 7 | PowerShell 5.1 | Git Bash, new process | pwsh 7, new process | lajush, cache and notes on | verdict |
|---|---|---|---|---|---|---|---|---|---|
| `true` | `$null` | 0.110 (0.109–0.132) | 0.869 (0.848–0.923) | 0.435 (0.422–0.657) | 0.970 (0.961–1.080) | 30.463 (27.883–113.848) | 231.202 (209.116–243.363) | 0.116 (0.112–0.136) | won |
| `head -5 f300.txt` | `Get-Content f300.txt -TotalCount 5` | 0.206 (0.204–0.210) | 1.170 (1.149–1.195) | 0.926 (0.907–0.974) | 1.713 (1.702–1.730) | 35.342 (32.499–38.019) | 272.591 (266.088–303.984) | 0.132 (0.131–0.166) | won |
| `cat f300.txt` | `Get-Content f300.txt` | 0.206 (0.203–0.211) | 1.143 (1.133–1.160) | 13.374 (12.918–13.848) | 17.108 (17.025–17.895) | 36.490 (36.121–38.024) | 296.410 (291.906–319.299) | 0.145 (0.143–0.147) | won |
| `tail -5 f300.txt` | `Get-Content f300.txt -Tail 5` | 0.206 (0.205–0.207) | 1.123 (1.114–1.141) | 0.930 (0.925–0.957) | 1.733 (1.724–1.776) | 37.135 (35.384–38.420) | 276.984 (271.589–281.040) | 0.134 (0.132–0.143) | won |
| `tail -5 big.txt` | `Get-Content big.txt -Tail 5` | 0.207 (0.205–0.210) | 1.119 (1.113–1.139) | 0.929 (0.925–1.000) | 1.734 (1.721–1.777) | 35.953 (34.173–36.870) | 272.281 (271.181–279.446) | 0.133 (0.132–0.137) | won |
| `cat f300.txt \| tail -5` | `Get-Content f300.txt \| Select-Object -Last 5` | 0.293 (0.290–0.300) | 1.360 (1.340–1.389) | 1.620 (1.599–1.674) | 3.002 (2.989–3.137) | 52.837 (51.961–61.519) | 289.641 (282.265–302.546) | 0.133 (0.131–0.138) | won |
| `cat big.txt \| tail -5` | `Get-Content big.txt \| Select-Object -Last 5` | 0.839 (0.832–0.854) | 4.765 (4.654–4.803) | 462.471 (334.945–652.521) | 443.753 (432.731–460.128) | 54.198 (52.902–58.252) | 950.564 (936.245–962.937) | 0.134 (0.132–0.138) | won |
| `tail -c 100 big.txt` | `Get-Content big.txt -Tail 9` | 0.206 (0.205–0.215) | 1.080 (1.071–1.089) | 1.106 (1.096–1.194) | 1.945 (1.931–2.353) | 34.820 (32.589–37.269) | 274.692 (265.449–279.906) | 0.134 (0.132–0.139) | won |
| `tail -n 50000 big.txt \| grep -c 7` | `(Get-Content big.txt -Tail 50000 \| Select-String 7).Count` | 0.746 (0.741–0.755) | 4.109 (4.008–4.152) | 216.968 (197.448–232.950) | 329.412 (326.232–343.326) | 59.318 (58.529–60.265) | 676.324 (644.486–702.164) | 0.133 (0.131–0.136) | won |
| `tail -n +100000 big.txt \| grep -c 7` | `(Get-Content big.txt \| Select-Object -Skip 99999 \| Select-String 7).Count` | 0.845 (0.838–0.860) | 8.555 (8.294–8.890) | 488.553 (322.927–673.517) | 462.308 (452.570–475.964) | 63.476 (60.236–68.281) | 997.474 (989.278–1032.936) | 0.133 (0.131–0.133) | won |
| `grep -n 'line 29' f300.txt` | `Select-String 'line 29' f300.txt` | 0.247 (0.245–0.254) | 3.232 (2.998–3.374) | 1.756 (1.732–2.108) | 4.917 (4.872–5.399) | 43.468 (42.074–46.128) | 314.086 (308.470–339.567) | 0.137 (0.134–0.138) | won |
| `grep -c . big.txt` | `(Select-String . big.txt).Count` | 0.552 (0.546–0.626) | 7.663 (7.117–7.954) | 176.314 (160.846–208.456) | 123.305 (94.738–213.426) | 44.982 (43.891–46.760) | 482.299 (461.123–485.627) | 0.131 (0.130–0.137) | won |
| `grep -n 'line 1049' big.txt \| tail -1` | `Select-String 'line 1049' big.txt \| Select-Object -Last 1` | 0.541 (0.539–0.559) | 3.564 (3.450–4.908) | 10.461 (10.226–10.705) | 14.200 (13.942–14.458) | 54.145 (53.111–57.577) | 338.170 (332.411–352.315) | 0.135 (0.132–0.141) | won |
| `wc -l big.txt` | `(Get-Content big.txt).Count` | 0.309 (0.307–0.317) | 1.216 (1.201–1.246) | 701.259 (640.920–752.210) | 681.130 (583.650–699.608) | 34.284 (32.781–36.029) | 1153.887 (1138.457–1169.226) | 0.133 (0.130–0.135) | won |
| `wc big.txt` | `Get-Content big.txt \| Measure-Object -Line -Word -Character` | 0.396 (0.396–0.408) | 1.971 (1.960–1.987) | 524.607 (432.447–730.519) | 477.688 (470.107–495.785) | 46.133 (45.596–47.362) | 948.420 (941.819–958.025) | 0.131 (0.129–0.133) | won |
| `sed -n 5p f300.txt` | `(Get-Content f300.txt)[4]` | 0.210 (0.207–0.211) | 1.146 (1.139–1.163) | 1.248 (1.240–1.293) | 2.327 (2.304–2.376) | 34.290 (32.328–37.548) | 271.470 (265.958–298.564) | 0.132 (0.130–0.136) | won |
| `ls` | `Get-ChildItem -Name` | 0.230 (0.227–0.233) | 0.853 (0.850–0.880) | 1.080 (1.071–1.091) | 1.525 (1.511–1.574) | 33.725 (32.370–35.566) | 262.571 (260.972–274.298) | 0.229 (0.227–0.232) | won |
| `sort f300.txt \| head -3` | `Get-Content f300.txt \| Sort-Object \| Select-Object -First 3` | 0.330 (0.327–0.333) | 1.461 (1.433–1.480) | 1.906 (1.871–1.950) | 3.465 (3.441–3.577) | 51.275 (49.681–52.448) | 288.901 (284.086–298.845) | 0.133 (0.131–0.137) | won |
| `cut -c1-6 f300.txt \| tail -1` | `(Get-Content f300.txt -Tail 1).Substring(0, 6)` | 0.297 (0.296–0.304) | 1.449 (1.442–1.455) | 0.772 (0.761–0.804) | 1.544 (1.540–1.572) | 53.177 (49.780–63.351) | 273.934 (270.050–282.479) | 0.132 (0.131–0.138) | won |
| `cut -d' ' -f2 big.txt \| tail -1` | `Get-Content big.txt \| ForEach-Object { $_.Split(' ')[1] } \| Select-Object -Last 1` | 3.073 (3.041–3.082) | 25.334 (23.855–26.347) | 1489.567 (1432.429–1690.806) | 857.708 (844.559–862.243) | 60.681 (60.000–62.643) | 1406.564 (1387.715–1441.180) | 0.132 (0.131–0.137) | won |
| `uniq f300.txt \| wc -l` | `(Get-Content f300.txt \| Get-Unique).Count` | 0.297 (0.295–0.303) | 1.417 (1.414–1.463) | 1.604 (1.587–1.625) | 2.967 (2.957–3.038) | 51.222 (48.897–61.649) | 290.764 (286.940–295.184) | 0.131 (0.130–0.136) | won |
| `uniq big.txt \| tail -1` | `Get-Content big.txt \| Get-Unique \| Select-Object -Last 1` | 2.587 (2.572–2.627) | 16.121 (15.833–16.946) | 1278.725 (1251.831–1326.925) | 673.281 (661.128–688.899) | 69.168 (68.203–70.033) | 1153.317 (1144.534–1160.992) | 0.132 (0.130–0.133) | won |
| `tr a-z A-Z < f300.txt \| head -1` | `(Get-Content f300.txt -TotalCount 1).ToUpper()` | 0.275 (0.272–0.282) | 1.335 (1.332–1.365) | 0.752 (0.747–0.756) | 1.510 (1.505–1.546) | 51.487 (49.105–55.010) | 272.949 (271.000–282.321) | 0.277 (0.274–0.290) | won |
| `find . -name '*.txt'` | `Get-ChildItem -Recurse -Filter *.txt -Name` | 0.236 (0.235–0.243) | 3.210 (3.186–3.238) | 1.489 (1.459–1.504) | 1.733 (1.727–1.759) | 41.185 (40.781–44.586) | 263.708 (261.373–269.772) | 0.236 (0.233–0.242) | won |
| `awk 'BEGIN{}'` | `$null` | 0.227 (0.223–0.238) | 1.053 (1.048–1.064) | 0.425 (0.422–0.427) | 0.971 (0.965–1.074) | 32.938 (32.702–36.207) | 206.891 (206.118–221.515) | 0.231 (0.226–0.235) | won |
| `awk 'END{print NR}' big.txt` | `(Get-Content big.txt).Count` | 0.398 (0.395–0.411) | 13.728 (13.714–13.932) | 631.575 (588.474–673.087) | 594.936 (582.831–699.715) | 39.831 (37.107–42.165) | 1112.257 (1087.734–1129.054) | 0.416 (0.405–0.435) | won |
| `awk '{print $2}' f300.txt \| tail -1` | `(Get-Content f300.txt -Tail 1).Split(' ')[1]` | 0.440 (0.438–0.458) | 1.571 (1.555–1.586) | 0.789 (0.762–0.798) | 1.547 (1.542–1.590) | 61.279 (50.684–63.727) | 275.093 (273.477–284.481) | 0.458 (0.442–0.480) | won |
| `awk '{s += length($0)} END {print s}' big.txt` | `(Get-Content big.txt \| Measure-Object -Property Length -Sum).Sum` | 5.530 (5.510–5.654) | 35.786 (35.599–37.218) | 760.662 (498.742–1084.949) | 1055.035 (1046.074–1067.070) | 47.558 (46.485–49.934) | 1251.408 (1242.085–1261.921) | 5.541 (5.513–5.577) | won |

lajush wins all 28: its slowest round beats every other contender's fastest.

## How the small calls are measured

The `bench` workflow builds lajush from the checked-out source, downloads the pinned fastsh release and checks its SHA-256, and runs all contenders on the same Windows runner. A pull request that touches the product or the harness runs 100 calls per lane and command, a dispatch by hand 1,000.

- **Warm** means one server or shell per lane that stays, after a warm-up that isn't measured. **A new server** means a fresh process per sample: for MCP the time ends at the complete first response, for a shell at its exit.
- The lanes take turns in counterbalanced batches. Failures are counted and never replaced; percentiles are nearest-rank over the successful samples, with the scheduled, attempted and failed ones beside them.
- The batch sends 20 different `echo`: one `run_batch` for lajush and fastsh, 20 lines one after another for a shell.
- The last row runs `seq 1 100000` (`1..100000` in PowerShell). A server may shorten what it returns; a shell returns all of it. The bytes returned, divided by four, stand for the tokens, and are not a provider's count.
- The artifact holds the source SHA, start and end in UTC, versions, platform, method, raw samples and summary. The SHA is that of the checked-out `HEAD`, so a pull request's run names the merge commit that it tested.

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

Medians of 9 rounds on 25 December 2026, on 4 cores of a Xeon at 2.1 GHz
(Linux x86_64), against the static builds of jq 1.8.1 and 1.7.1 that jq's
project gives out, in milliseconds:

| `jq` … | lajush, ms | jq 1.8.1, ms | jq 1.7.1, ms |
|---|---:|---:|---:|
| `-n 1` | 1.2 | 2.0 | 2.1 |
| `length big.json` | 37.2 | 84.6 | 91.8 |
| `-c . big.json` | 50.7 | 99.9 | 113.0 |
| `. big.json` | 54.0 | 119.1 | 149.6 |
| `-c . lines.json` | 90.9 | 244.1 | 273.8 |
| `-c '.[]' big.json` | 43.7 | 102.5 | 115.5 |
| `-c 'map(select(.id > 5))\|length' big.json` | 41.3 | 96.2 | 103.2 |
| `-c 'group_by(.tags[1])\|length' big.json` | 67.7 | 126.5 | 135.6 |
| `-c --stream . big.json` | 81.5 | 230.9 | 263.0 |
| `-r '.[]\|.name\|ascii_downcase\|test("9+")' big.json` | 40.9 | 203.7 | 231.1 |
| `-n 'reduce range(1000000) as $i (0; . + $i)'` | 49.7 | 191.2 | 261.5 |
| `-n '[range(300000)]\|sort\|length'` | 10.1 | 111.5 | 131.2 |
| `-c '.[0]' huge.json` | 575.9 | 984.1 | 1007.6 |

`-n 1` is all process start: `lajush run` starts a whole shell for it and
is still done before native jq (1.2 ms against 2.0). An agent calls the running
MCP server instead, which starts nothing. Reading 2,000,000 lines of JSON (142 MB)
for one field took 2.2 s and 12 MiB of memory at its peak, against 5.1 s and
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

On Linux the server is the fast path for agents, for it starts nothing per
command; a command line of its own starts faster than a new native bash too.
See the [MCP reference](mcp.md#linux-the-server-is-the-fast-path).
