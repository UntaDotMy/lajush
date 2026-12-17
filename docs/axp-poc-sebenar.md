# POC sebenar AXP lawan MCP — 18 Disember 2026

AXP Agent Execution Protocol `v1.0.0-beta.1`, sandbox `kernel-lsm`,
mount MCP lajush + codegraphV melalui bridge. Tugas sebenar atas
workspace repo POC (41 fail Rust, index codegraphV 162 node) yang
ditulis khas untuk POC ini; salinan checkout repo sedia ada tidak
diproses selepas semakan risiko pelaksanaan sistem, jadi repo POC
ialah repo kecil baharu, bukan repo produk penuh. Skrip:
`workspace/company/scratch/axp-poc/poc.py`, angka mentah
`results.json` dalam folder sama. Latency AXP termasuk `job.start`
dan attach SSE untuk dapat output, kerana AXP hanya pulangkan status
job pada `job.start`.

## Ketepatan output (8 tugas sebenar)

| Tugas | Output sama MCP | Nota |
|---|---|---|
| find `*.rs` | Ya | 41 fail |
| grep `pub fn process_item` | Ya | |
| git log/status | Tidak | Sandbox AXP sekat `/etc/gitconfig`, git dalam sandbox gagal baca config; MCP terus berjaya |
| run_batch 3 perintah | Hampir | Kandungan sama, beza kecil ekor output |
| error `ls` tidak wujud | Ya | Exit/stderr sama |
| codegraphV status | Hampir | Angka sama 162 node/161 edge/41 fail, beza kecil ekor |
| codegraphV search | Ya | |
| codegraphV explore | Ya | |

## Kelajuan warm p50 (ms, n=15 setiap tugas)

| Tugas | MCP terus | AXP bridge spawn | AXP bridge persistent |
|---|---:|---:|---:|
| find | 0.58 | 96.47 | 112.30 |
| grep | 2.09 | 180.25 | 93.15 |
| git log | 130.35 | 184.90 | 227.01 |
| batch | 0.50 | 106.55 | 70.27 |
| error ls | 0.19 | 105.34 | 83.95 |
| cgv status | 373.93 | 539.46 | 581.62 |
| cgv search | 0.52 | 385.78 | 106.70 |
| cgv explore | 16.85 | 356.96 | 128.84 |

p95 AXP spawn 263–821 ms; persistent 141–1,989 ms (cgv status
paling bising). MCP p95 0.48–610 ms, kebanyakan bawah 10 ms kecuali
git dan cgv status yang memang berat di kedua-dua laluan.

Cold echo: MCP server baharu p50 3.92 ms; AXP sesi baharu p50
86.51 ms. Setup: MCP initialize lajush 4 ms, codegraphV 13 ms;
AXP serve start 51 ms, session.open 8 ms.

Bridge persistent rapatkan jurang codegraphV (search 386→107 ms,
explore 357→129 ms) tetapi tidak hapuskan kos spawn bridge Python
dalam sandbox setiap panggilan. AXP kekal 30–500x perlahan MCP
terus untuk tugas ringan.

## Throughput dan load (40 panggilan, concurrency 1/5/10/20)

| Laluan | 1 | 5 | 10 | 20 | Berjaya |
|---|---:|---:|---:|---:|---|
| MCP terus (panggilan/s) | 1,028 | 2,631 | 745 | 3,317 | 40/40 semua |
| AXP spawn bridge | 9.57 | 15.03 | 16.31 | 15.46 | 40/40 semua |
| AXP persistent (20 sahaja) | — | — | — | 18.49 | 40/40 |

AXP tepu sekitar 15–18 panggilan/s; tambah concurrency tidak
tambah throughput. MCP terus dua susunan magnitud lebih laju.

## RAM dan kebocoran

- RSS puncak bawah beban: `axp serve` 16.0–18.2 MB, MCP lajush
  16.2–17.4 MB, MCP codegraphV 46.6 MB, bridge daemon 12.9 MB
  (tambah pool 8 server MCP warm di dalamnya).
- Selepas 150 panggilan setiap laluan: AXP 17,832→17,872 KB
  (+40 KB), MCP lajush 17,364→17,368 KB (+4 KB). Tiada kebocoran
  material dalam ujian ini.

## Token / bait

- Discovery: MCP `tools/list` lajush 2,942 B + codegraphV 8,640 B
  = 11,582 B. AXP `axp.index` 474 B + describe 5 tool 759 B
  = 1,233 B. AXP jimat lebih kurang 89% bait discovery, tetapi
  skema mount generik, bukan skema penuh sebenar.
- Respons 8 tugas: MCP 4,517 B lawan AXP 11,175 B. AXP lebih besar
  kerana bungkus job/status/attach SSE. Penjimatan discovery AXP
  habis dimakan overhead per panggilan selepas lebih kurang
  12 panggilan tugas seperti ini.

## Kebolehpercayaan dan keselamatan

- Cancel: job `sleep 30` dibatalkan, status akhir `killed`. MCP
  tiada cancel setara dalam ujian ini.
- Attach log: SSE pulangkan frame log base64 dan terminal;
  sambung semula dari offset berfungsi pada semakan manual.
- Artifact: PUT 1,700 B berjaya, GET range `bytes=0-9` pulangkan
  10 bait tepat selepas grant `artifact.read(*)`.
- Grant escape bawah beban: 20/20 percubaan `cat /etc/hostname`
  serentak ditolak sandbox. Tetapi sandbox yang sama pecahkan
  git (`/etc/gitconfig` disekat), jadi tugas sebenar yang perlu
  config sistem akan gagal melalui AXP.
- Kadar berjaya panggilan biasa 100% kedua-dua laluan dalam POC.

## Verdict

Kekal MCP protokol utama untuk lajush dan codegraphV. AXP menang
discovery, grant fail-closed, cancel dan artifact, tetapi kalah
besar latency (30–500x tugas ringan), throughput (15–18 lawan
745–3,317 panggilan/s), bait per panggilan, dan keserasian tugas
sebenar (git pecah dalam sandbox). Bridge persistent membantu
codegraphV tetapi tidak cukup. Sokongan AXP natif belum berbaloi;
adaptasi idea discovery dua peringkat dan grant ke MCP, semak
semula bila AXP 1.0.0 stabil atau mount MCP natif tanpa bridge
spawn wujud. Branch `test/axp-experiment` kedua-dua repo kekal
rekod PR draft, tiada merge.
